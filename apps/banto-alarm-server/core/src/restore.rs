//! DB をバックアップから戻す（P4c-2、2026-12-09 オーナーのレビュー）。実行ファイルの
//! サブコマンド `banto-alarm-server restore --from <バックアップのファイル>` から呼ぶ。
//!
//! ## なぜ履歴の id を新しくするか
//!
//! 古い順の追いつきの口（§7.3）は、取り手のカーソル（履歴の id ＋通番）が今の履歴の
//! 続きかを、履歴の id と振った最大（`sqlite_sequence`）で見分ける。同じ履歴の通番 80 の
//! 時点のバックアップを戻し、取り手が 100 まで取った後に新しいイベントで 105 まで進むと、
//! カーソル 100 は「同じ履歴の、振った範囲の中」に見え、戻した後に新しく振った 81〜100 が
//! `reset` も `gap` も無く抜ける。だから**サポートする復元は配信を再開する前に履歴の世代
//! （履歴の id）を新しくする**。取り手は `history_changed` を受けて新しい履歴として最初から
//! 取り込み、前の履歴と重なる分はイベントの id で重複を除く。ふつうの再起動では履歴の id は
//! 変わらない。DB のファイルを手でコピーして戻すのはサポートしない（`cursor_ahead` で
//! 一部しか検知できない）。
//!
//! ## 手順（banto の復元の仕組みをそのまま使う）
//!
//! 入れ替えは banto の `BackupService`（Hub・ChronoGazer と同じ予約と適用、ADR-0034 §9）:
//!
//! 1. データのフォルダの排他を取る（警報サーバーが動いていれば取れないので何もしない）。
//! 2. 渡されたファイルを予約する（`stage_restore_from_bytes`: 一時のファイルに書いて
//!    整合性・必須の表・この app の migration の履歴を確かめてから
//!    `backups/alarm-server.db/restore-pending.sqlite3` へ rename）。migration の基準を
//!    参加用の 6 にし、警報の表（`history`）も必須にする。
//! 3. **予約したファイルの履歴の id を新しい UUID にする**（今の DB には触れていない）。
//! 4. 適用する（`apply_pending_restore_at_startup`: もう一度確かめ、今の DB を
//!    `pre-restore-*` に写し、`-wal`・`-shm` を消して、予約を DB の名前へ rename）。
//! 5. 戻した DB を開いて migration を当て、履歴の id が 3 で振ったものかを確かめ、監査に
//!    `restore_applied` を残す。
//!
//! **途中で失敗したとき**: 入れ替え（4 の rename）より前に止まれば今の DB はそのまま
//! （予約は取り消す。取り消せずに残っても、警報サーバーの起動は予約を適用しないので、
//! 次の `restore` が上書きする）。履歴の id の付け替え（3）は入れ替えより前に予約の写しに
//! 対して行うので、「バックアップの中身と古い履歴の id」の組み合わせ（黙って欠ける状態）が
//! DB の名前に置かれることはない。

use std::path::{Path, PathBuf};

use banto_admin_services::audit::{record_on_sqlite, AuditEntry, ACTOR_KIND_CLI};
use banto_admin_services::backup::{
    BackupService, CandidateCheck, CandidateVerdict, MigrationManifest,
};
use banto_core::BantoError;
use banto_storage::Db;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
use sqlx::{ConnectOptions, Connection};

use crate::store::{self, DB_FILE_NAME};
use crate::update::{has_local_users, migration_plan_for_file, MigrationPlan, LOCAL_USERS_REASON};

/// 参加用の組を見分ける 6 本。旧版と同じ業務の表（0101 以降）は判定材料にしない。
pub const BASELINE_MIGRATION_VERSION: i64 = 6;

/// 監査の行の `origin`。
const ORIGIN_CLI: &str = "cli";

/// 戻した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    /// 戻した DB に振った、新しい履歴の id。
    pub history_id: String,
    /// 入れ替える前の DB の控え（`backups/alarm-server.db/` の中の名前）。今の DB が
    /// 無かったときは `None`。
    pub pre_restore_backup_file_name: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error(
        "データのフォルダを使えません（警報サーバーが動いているなら止めてから、もう一度\
         実行してください）。何も変更していません: {0}"
    )]
    Locked(String),
    #[error("バックアップのファイル {path} を読めません。何も変更していません: {source}")]
    ReadSource {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("このファイルからは戻せません。何も変更していません: {0}")]
    Refused(String),
    /// 入れ替えの前に止まった（今の DB はそのまま）。
    #[error("戻せませんでした。今の DB はそのままです: {0}")]
    NotApplied(String),
    /// 入れ替えた後の確かめ・監査に失敗した（DB は戻してあり、履歴の id は新しい）。
    #[error("DB は戻し、履歴の id は新しくしましたが、その後の確かめに失敗しました: {0}")]
    AfterSwap(String),
}

/// この app の migration の一覧（復元の候補の検査に渡す）。
pub fn migration_manifest() -> MigrationManifest {
    MigrationManifest::new(
        crate::store::migrator()
            .iter()
            .filter(|migration| !migration.migration_type.is_down_migration())
            .map(|migration| (migration.version, migration.checksum.to_vec())),
        BASELINE_MIGRATION_VERSION,
    )
    .with_required_tables(["settings", "audit_log", "ui_settings", "history"])
    .with_candidate_check(CandidateCheck::new(|path| async move {
        // 参加用の履歴があっても users が残っていたら、入れ替え後の起動で止まる。
        // 警報の表を作った 0101 も履歴に必要だが、組を見分ける基準には含めない。
        match migration_plan_for_file(&path).await {
            MigrationPlan::Refused(reason) => Ok(CandidateVerdict::Rejected(reason)),
            MigrationPlan::WillApply(versions) if versions.contains(&101) => Ok(
                CandidateVerdict::Rejected("警報サーバーの migration 0101 がありません".into()),
            ),
            MigrationPlan::Unknown(reason) => Err(BantoError::Storage(reason)),
            MigrationPlan::NoDb => Err(BantoError::Storage("復元候補がありません".into())),
            _ => Ok(CandidateVerdict::Accepted),
        }
    }))
}

/// CLI の `restore` の本体（モジュール doc の手順）。
pub async fn run_restore(data_dir: &Path, from: &Path) -> Result<Restored, RestoreError> {
    std::fs::create_dir_all(data_dir).map_err(|err| {
        RestoreError::NotApplied(format!(
            "データのフォルダ {} を作れません: {err}",
            data_dir.display()
        ))
    })?;
    let _lock = crate::lock::acquire(data_dir, crate::lock::HOST_KIND_CONSOLE)
        .map_err(|err| RestoreError::Locked(err.to_string()))?;
    // 更新の巻き戻しでは、戻した exe が知らない新しい版の DB へ復元する。
    // 復元先はローカルの利用者の表だけを確かめ、組の判定・破損時の扱いは banto に任せる。
    let db_path = data_dir.join(DB_FILE_NAME);
    if db_path.is_file() {
        let users = async {
            let mut conn = SqliteConnectOptions::new()
                .filename(&db_path)
                .read_only(true)
                .create_if_missing(false)
                .connect()
                .await?;
            let result = has_local_users(&mut conn).await;
            let _ = conn.close().await;
            result
        }
        .await;
        match users {
            Ok(true) => return Err(RestoreError::NotApplied(LOCAL_USERS_REASON.into())),
            Ok(false) => {}
            // 開く時も読む時も、SQLite の基本コードが CORRUPT / NOTADB なら上流で扱う。
            Err(sqlx::Error::Database(err))
                if matches!(
                    err.code()
                        .and_then(|code| code.parse::<i32>().ok())
                        .map(|code| code & 0xff),
                    Some(11 | 26)
                ) => {}
            Err(err) => return Err(RestoreError::NotApplied(err.to_string())),
        }
    }
    let bytes = tokio::fs::read(from)
        .await
        .map_err(|source| RestoreError::ReadSource {
            path: from.to_path_buf(),
            source,
        })?;
    // 予約・取り消しは DB の pool を使わない（SQLite であることの確かめだけ）。今の DB を
    // 開かないよう、メモリの DB を渡す（ChronoGazer の起動時の復旧と同じ）。
    let memory = banto_storage::connect_sqlite_memory()
        .await
        .map_err(|err| RestoreError::NotApplied(err.to_string()))?;
    let backup = BackupService::new(db_path.clone(), Db::Sqlite(memory.clone()))
        .with_migrations(migration_manifest());
    let result = swap_in(&backup, &db_path, &bytes).await;
    memory.close().await;
    let (history_id, pre_restore) = result?;
    // 入れ替えた後: 開いて migration を当て、履歴の id を確かめ、監査を残す。
    let pool = store::open(data_dir)
        .await
        .map_err(|err| RestoreError::AfterSwap(err.to_string()))?;
    let checked = after_swap(&pool, &history_id, pre_restore.as_deref(), from).await;
    pool.close().await;
    checked?;
    Ok(Restored {
        history_id,
        pre_restore_backup_file_name: pre_restore,
    })
}

/// 予約 → 予約の写しの履歴の id を付け替え → 適用。`(新しい履歴の id, 適用前の控え)`。
async fn swap_in(
    backup: &BackupService,
    db_path: &Path,
    bytes: &[u8],
) -> Result<(String, Option<String>), RestoreError> {
    backup
        .stage_restore_from_bytes(bytes)
        .await
        .map_err(|err| RestoreError::Refused(err.to_string()))?;
    let pending = BackupService::pending_restore_file(db_path)
        .map_err(|err| RestoreError::NotApplied(err.to_string()))?;
    let history_id = match renew_history_id(&pending).await {
        Ok(id) => id,
        Err(err) => {
            return Err(RestoreError::NotApplied(
                with_cancel(backup, format!("履歴の id を新しくできません: {err}")).await,
            ))
        }
    };
    match BackupService::apply_pending_restore_at_startup(db_path, &migration_manifest()).await {
        Ok(Some(applied)) => {
            let pre = Some(applied.pre_restore_backup_file_name).filter(|name| !name.is_empty());
            Ok((history_id, pre))
        }
        // 予約が検査に通らず、banto が予約を消した。
        Ok(None) => Err(RestoreError::NotApplied(
            "予約したファイルが適用の前の検査に通りませんでした".to_owned(),
        )),
        Err(err) => Err(RestoreError::NotApplied(
            with_cancel(backup, err.to_string()).await,
        )),
    }
}

/// 予約を取り消して理由に添える（取り消せなくても、警報サーバーの起動は予約を適用しない）。
async fn with_cancel(backup: &BackupService, reason: String) -> String {
    match backup.cancel_pending_restore().await {
        Ok(()) => reason,
        Err(err) => format!(
            "{reason}（予約を取り消せませんでした: {err}。警報サーバーの起動は予約を適用せず、\
             次の restore が上書きします）"
        ),
    }
}

/// 予約したファイル（今の DB ではない）の履歴の id を新しい UUID v4 にする。
///
/// ロールバックの journal で開く（`-wal`・`-shm` を予約の隣に残さない。戻した後の `open`
/// が WAL に戻す）。行が無い（1 度も起動していない DB の控え）なら入れる。
pub async fn renew_history_id(path: &Path) -> Result<String, String> {
    let id = crate::ids::random_uuid_v4().map_err(|err| err.to_string())?;
    let mut conn = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .journal_mode(SqliteJournalMode::Delete)
        .connect()
        .await
        .map_err(|err| err.to_string())?;
    let result = sqlx::query(
        "INSERT INTO history (singleton, history_id, created_at_ms) VALUES (1, ?, ?) \
         ON CONFLICT (singleton) DO UPDATE SET \
         history_id = excluded.history_id, created_at_ms = excluded.created_at_ms",
    )
    .bind(&id)
    .bind(store::now_ms())
    .execute(&mut conn)
    .await;
    // Windows は開いたファイルを rename させないので、結果に関わらず閉じる。
    let _ = conn.close().await;
    result.map_err(|err| err.to_string())?;
    Ok(id)
}

async fn after_swap(
    pool: &sqlx::SqlitePool,
    history_id: &str,
    pre_restore: Option<&str>,
    from: &Path,
) -> Result<(), RestoreError> {
    let after = |err: String| RestoreError::AfterSwap(err);
    let now = store::history_id(pool)
        .await
        .map_err(|err| after(err.to_string()))?;
    if now != history_id {
        return Err(after(format!(
            "戻した DB の履歴の id が {now} で、振った {history_id} と違います"
        )));
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| after(err.to_string()))?;
    record_on_sqlite(
        &mut tx,
        &AuditEntry {
            actor_username: None,
            actor_id: None,
            actor_uid: None,
            actor_role: None,
            actor_kind: Some(ACTOR_KIND_CLI),
            action: "restore_applied",
            resource: "backups",
            entity_id: None,
            detail: Some(serde_json::json!({
                "from": from.display().to_string(),
                "preRestoreBackupFileName": pre_restore,
                "historyId": history_id,
            })),
            origin: ORIGIN_CLI,
            result: "ok",
        },
    )
    .await
    .map_err(|err| after(err.to_string()))?;
    tx.commit().await.map_err(|err| after(err.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rollback_restores_a_joiner_backup_over_a_newer_joiner_database() {
        let target = tempfile::tempdir().unwrap();
        let pool = store::open(target.path()).await.unwrap();
        let previous = store::history_id(&pool).await.unwrap();
        pool.close().await;
        let path = target.path().join(DB_FILE_NAME);
        let backup = target.path().join("before-update.db");
        std::fs::copy(&path, &backup).unwrap();
        let pool = store::open(target.path()).await.unwrap();
        sqlx::query("INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
                     VALUES (9999, 'future', 1, X'0123', 1)")
            .execute(&pool).await.unwrap();
        pool.close().await;
        assert!(matches!(
            migration_plan_for_file(&path).await,
            MigrationPlan::Refused(_)
        ));
        let restored = run_restore(target.path(), &backup).await.unwrap();
        assert_ne!(restored.history_id, previous);
        let pool = store::open(target.path()).await.unwrap();
        assert_eq!(store::history_id(&pool).await.unwrap(), restored.history_id);
        pool.close().await;
    }

    #[tokio::test]
    async fn mixed_schema_is_rejected_before_the_destination_is_replaced() {
        let target = tempfile::tempdir().unwrap();
        let pool = store::open(target.path()).await.unwrap();
        let id = store::history_id(&pool).await.unwrap();
        pool.close().await;
        let path = target.path().join(DB_FILE_NAME);
        let before = std::fs::read(&path).unwrap();

        let source = tempfile::tempdir().unwrap();
        let pool = store::open(source.path()).await.unwrap();
        sqlx::query("CREATE TABLE Users (id INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let err = run_restore(target.path(), &source.path().join(DB_FILE_NAME))
            .await
            .unwrap_err();
        assert!(matches!(err, RestoreError::Refused(_)), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let pool = store::open(target.path()).await.unwrap();
        assert_eq!(store::history_id(&pool).await.unwrap(), id);
        pool.close().await;
    }
}
