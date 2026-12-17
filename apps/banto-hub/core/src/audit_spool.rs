//! #437: 監査の保留（banto v6.5.0 の `AuditLogService::with_spool`、banto
//! ADR-0019）を banto-hub に配線する場所。
//!
//! ## 何を解くか
//!
//! 緊急停止（`POST /api/write-control/disable`）は、DB が応答しなくても、
//! それまで有効だったセッションなら受け付ける（#431）。停止の状態は DB と
//! 状態ファイルの 2 か所に記録する（#433）。しかし監査（`audit_log`）は同じ
//! DB に書くので、DB 全体が落ちているあいだの監査は残らず、`record` が DB の
//! 応答を待つあいだ停止の応答も待たされていた。
//!
//! banto の保留を付けると、`AuditLogService::record` を通る監査（REST・MCP・
//! gRPC のすべて。緊急停止と書き込み制御の変更を含む）は:
//!
//! - INSERT を最大 [`SpoolConfig::timeout`]（既定 3 秒）だけ待ち、失敗・時間切れ
//!   なら [`spool_dir`] に 1 件 1 ファイルで退避して戻る（要求を待たせない）。
//! - 後で同じ `pending_id` で `audit_log` に流し込まれる（`detail.spooled = true`）。
//!   時間切れの INSERT が遅れて完了しても、`pending_id` の一意インデックス
//!   （マイグレーション `0008`）で 1 行になる。
//!
//! 流し込みのきっかけは 3 つ: 起動時（`crate::runtime::HubRuntime::start` が
//! マイグレーションの後に 1 回 `flush_spool` を呼ぶ）、監査の書き込みの成功、
//! 定期実行（[`spawn_flusher`]、`SpoolConfig::flush_interval`（既定 30 秒）ごと）。
//!
//! 定期実行は banto の `AuditLogService::spawn_spool_flusher` を使わず Hub の側で持つ。banto の
//! ものは止める合図の口が無く `abort()` で止めるしかないが、流し込みは DB を触るので途中で
//! 落とせない（`crate::background_task`）。公開の `flush_spool()` を周期で呼び、合図で止める。
//!
//! ## 置き場所
//!
//! データディレクトリ（`BANTO_HUB_DATA` 等の上書き適用後の実効値）の中の
//! [`SPOOL_DIR_NAME`]。書き込み受付の状態ファイル
//! （`crate::write_control::state_file_path`）と同じ「DB ごとのファイルは
//! データディレクトリに置く」決まり（profile ごとに DB とデータディレクトリが
//! 1 組）。tstore の剪定・一覧（`banto_tstore::files`）はファイル名が
//! `YYYYMMDD-NNN.sqlite3` のファイルしか見ないので、サブディレクトリは触られない。
//! 中身は監査の内容そのもの（`detail` を含む）なので、データディレクトリと同じ
//! 扱いで守る（profile の ACL は継承で掛かる、`crate::profile_grant`）。
//!
//! ## 作れなかったとき
//!
//! 保留ディレクトリを作れない・読めない（[`AuditLogService::with_spool`] の
//! `Err`）ときは、起動を止めずに**保留なし**（従来の `record`。失敗は標準
//! エラー出力にだけ残り、DB が応答しなければ `record` も待つ）で続け、
//! `[WARN]` をログに出す。緊急停止や収集を、監査の退避先が無いことを理由に
//! 使えなくするほうが危ないと判断した（データディレクトリに書けない構成では
//! 状態ファイル・tstore も同じく書けず、それぞれのログが出る）。
//!
//! 昇格プロセス（`crate::service_elevated` の `banto-hub-elev.exe`）は自前の
//! `AuditLogService` を作るが、`try_record`（監査に失敗したら操作も失敗させる）
//! しか使わず、`try_record` は保留を通らないので、保留を付けない。同じ理由で
//! ログの出口（`with_log_sink`）も付けない: `try_record` は失敗を呼び出し元に
//! `Err` で返し、行を出すのは `record` と保留だけ。
//!
//! ## 警告行の行き先
//!
//! banto の `AuditLogService` は、監査の記録失敗と保留の警告行（保留した・流し
//! 込んだ・捨てた・書けない・隔離した・読めない・流し込みに失敗した）を既定では
//! `eprintln!` に出す。標準エラーの無い Windows サービスではどこにも届かない
//! ので、[`build_audit_service`] は `with_log_sink` で
//! [`crate::hub_log::log_err_line`]（標準エラー + サービスログファイルへの
//! ミラー）に向ける。ミラーはサービスモードのときだけ（コンソールでは従来どおり
//! 標準エラーのみ）。

use std::path::{Path, PathBuf};

use std::time::Duration;

use tokio::time::MissedTickBehavior;

use crate::audit::{AuditLogService, SpoolConfig};
use crate::background_task::{next_tick_or_stop, SignalledTask};
use crate::db::Db;
use crate::hub_log::log_err_line;

/// データディレクトリの中の、監査の保留ディレクトリの名前。
pub const SPOOL_DIR_NAME: &str = "audit-spool";

/// 保留の中の、読めない保留ファイルの退避先フォルダの名前（#623 PR5）。banto の
/// `banto-admin-services` の `audit::spool` の `QUARANTINE_DIR` と同じ値でなければならない:
/// banto が読めない保留ファイルを `<spool>/quarantine/` へ**パスで**
/// `create_dir_all` → `rename` するので、ここで同じ名前のフォルダを先に握っておく
/// （`crate::profile_lock::DIR_AUDIT_QUARANTINE`）。banto 側の名前が変わったら合わせる。
pub const QUARANTINE_DIR_NAME: &str = "quarantine";

/// `data_dir`（実効値）の中の監査の保留ディレクトリ。
pub fn spool_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SPOOL_DIR_NAME)
}

/// banto-hub の監査サービスを組む: [`spool_dir`] に保留を付ける
/// （[`SpoolConfig::default`]: 3 秒・10,000 件・30 秒）。保留を開けなければ
/// `[WARN]` をログに出して保留なしで返す（モジュール doc「作れなかったとき」）。
///
/// 起動時の流し込み（`flush_spool`）と定期実行（[`spawn_flusher`]）は
/// 呼び出し側（`crate::runtime::HubRuntime::start`）が行う。
pub fn build_audit_service(db: Db, data_dir: &Path) -> AuditLogService {
    let dir = spool_dir(data_dir);
    // 監査の記録失敗と保留の警告行（banto が `eprintln!` していたもの）を、サービス
    // ログ（`banto-hub-service.log`）にも写す。標準エラーの無い Windows サービス
    // では、これが無いと行がどこにも届かない。保留が付いたかどうかによらず付ける。
    match AuditLogService::new(db.clone())
        .with_log_sink(log_err_line)
        .with_spool(&dir, SpoolConfig::default())
    {
        Ok(audit) => audit,
        Err(err) => {
            log_err_line(&format!(
                "banto-hub: [WARN] 監査の保留ディレクトリ（{}）を使えません。DB に書けない\
                 監査は保留されず失われます: {err}",
                dir.display()
            ));
            AuditLogService::new(db).with_log_sink(log_err_line)
        }
    }
}

/// 監査の保留の定期の流し込み（既定の周期）。止めるのは合図（`abort` しない）。
pub fn spawn_flusher(audit: &AuditLogService) -> SignalledTask {
    spawn_flusher_every(audit, SpoolConfig::default().flush_interval)
}

/// [`spawn_flusher`] の周期を指定する版。最初の即時の tick は捨てる（起動時の流し込みは
/// 呼び出し側が済ませる）。保留の無い構成では `flush_spool` が何もしないので、そのまま回す。
/// `flush_spool` の中は、流し込んだ件数・中断をログに出す（banto の `flush_locked`）ので、
/// ここは `Err`（保留ディレクトリを読めない）だけを出す。banto の `flush_spool_if_idle` と同じ文言。
/// 走っている流し込みは途中で落とさない。
pub fn spawn_flusher_every(audit: &AuditLogService, period: Duration) -> SignalledTask {
    let audit = audit.clone();
    SignalledTask::spawn(move |mut stop| async move {
        let mut tick = tokio::time::interval(period);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick.tick().await; // 最初の tick は即時
        while next_tick_or_stop(&mut tick, &mut stop).await {
            if let Err(err) = audit.flush_spool().await {
                log_err_line(&format!(
                    "banto: 監査ログの保留分を流し込めませんでした: {err}"
                ));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_spool_lives_in_the_data_dir_and_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::init_db_memory().await.unwrap();
        let audit = build_audit_service(Db::Sqlite(pool), dir.path());
        assert!(dir.path().join(SPOOL_DIR_NAME).is_dir());
        assert_eq!(audit.spool_backlog().count, 0);
    }

    /// 保留ディレクトリを作れない（同名のファイルがある）ときは、起動を
    /// 止めずに保留なしで返す。（ログの出口 `with_log_sink` は、保留が付いたか
    /// どうかによらず付く。出口が行を受け取る挙動そのものは `hub_log` が
    /// プロセス全体の `OnceLock` に書き込み、テストから差し替えられないため、
    /// banto 側のテストに任せる。）
    #[tokio::test]
    async fn an_unusable_spool_dir_falls_back_to_no_spool() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SPOOL_DIR_NAME), b"not a directory").unwrap();
        let pool = crate::db::init_db_memory().await.unwrap();
        let audit = build_audit_service(Db::Sqlite(pool), dir.path());
        assert!(audit.spool_backlog().count == 0, "no spool");
    }

    /// 保留ファイルが定期の回で DB に入り、合図で止まる。
    #[tokio::test]
    async fn the_periodic_flush_writes_spooled_entries_and_stops_on_signal() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::init_db_memory().await.unwrap();
        let audit = build_audit_service(Db::Sqlite(pool.clone()), dir.path());
        // INSERT を失敗させて保留へ回す（表を一時的に改名）。
        sqlx::query("ALTER TABLE audit_log RENAME TO audit_log_away")
            .execute(&pool)
            .await
            .unwrap();
        audit
            .record(crate::audit::AuditEntry {
                actor_username: Some("t"),
                actor_id: None,
                actor_uid: None,
                actor_role: None,
                actor_kind: None,
                action: "spool_test",
                resource: "test",
                entity_id: None,
                detail: None,
                origin: "rest",
                result: "ok",
            })
            .await;
        assert_eq!(audit.spool_backlog().count, 1, "the entry was spooled");
        sqlx::query("ALTER TABLE audit_log_away RENAME TO audit_log")
            .execute(&pool)
            .await
            .unwrap();

        let mut task = spawn_flusher_every(&audit, Duration::from_millis(20));
        let count = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM audit_log WHERE action = 'spool_test'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        tokio::time::timeout(Duration::from_secs(30), async {
            while count().await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the spooled entry reaches the DB");
        assert!(task.stop_and_join(Duration::from_secs(10)).await);
        pool.close().await;
        assert!(pool.is_closed());
    }

    /// 保留が無い構成でも回り、合図で止まる。
    #[tokio::test]
    async fn the_flusher_without_a_spool_stops_on_signal() {
        let pool = crate::db::init_db_memory().await.unwrap();
        let audit = AuditLogService::new(Db::Sqlite(pool));
        let mut task = spawn_flusher_every(&audit, Duration::from_millis(5));
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(task.stop_and_join(Duration::from_secs(10)).await);
    }
}
