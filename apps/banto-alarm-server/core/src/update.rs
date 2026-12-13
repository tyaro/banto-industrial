//! 更新の前の確かめと DB の控え（P7c-1 のオーナーのレビュー、設計 §6「P7c で決めたこと」の更新）。
//!
//! temp-scada のインストーラは、稼働中のサービスを止めて exe を置き換える。途中で失敗したときに
//! 旧い版へ戻せるよう、次の 2 つを実行ファイルのサブコマンドから呼ぶ。
//!
//! - **migration の判定**（[`migration_plan`]、`check` が使う）: 新しい exe が今の DB に
//!   migration を新しく当てるかを、**DB を書き換えずに**読み取り専用の接続で判定する。
//!   sqlx の `_sqlx_migrations` を読み、この版の migration の一覧と比べる。読み取り専用の
//!   接続は WAL の読み手なので、動いているサービスと両立する（止める前に実行できる）。開けない・
//!   読めないときは [`MigrationPlan::Unknown`]（手順は安全側＝控えを取る）。
//! - **DB の控え**（[`run_backup`]、`backup` が使う）: データのフォルダの排他を取り（動いて
//!   いれば断る）、migration を当てずに今の DB を開いて、banto の `BackupService::create`
//!   （`VACUUM INTO`。`-wal` の中身も含めて 1 つのファイルにそろう）で
//!   `backups\alarm-server.db\banto-*.sqlite3` に写す。置き場の機微な子 `backups\` の中なので、
//!   P7a の規則（[`crate::place`]）で守られる。戻すときは旧い exe の `restore --from <控え>`
//!   （履歴の id を新しくする。[`crate::restore`]。DB のファイルを手で戻すのはサポートしない）。
//! - **戻し方の判定**（[`rollback_for`]、`check --after-stop` が使う。P7c-1 の再レビュー）:
//!   止めた直後と失敗の後の、**新しい exe の** `check` の判定（[`MigrationPlan::state`]）を比べ、
//!   DB に手が入ったかで戻し方を分ける（exe だけ・控えから `restore`・退避）。旧い exe は
//!   `check` を持たない版でありうるので、判定は新しい exe だけで行う。
//! - **DB の退避**（[`run_set_aside`]、`set-aside-db` が使う）: 更新の試みで初めて作られた DB
//!   （止めた直後は `new-db`）を、消さずに `backups\set-aside-<時刻>\` へ移す。旧い exe は起動で
//!   新しい DB を作る（旧い版の知らない migration の当たった DB を残さない）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use banto_admin_services::backup::BackupService;
use banto_storage::Db;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection};

use crate::store::DB_FILE_NAME;

/// この版が今の DB に migration を当てるか（[`migration_plan`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationPlan {
    /// DB がまだ無い（新規。控えは要らない）。
    NoDb,
    /// 当てる物は無い（exe だけを戻せる）。
    UpToDate,
    /// この版で新しく当てる（戻すなら DB の控えが要る）。当てる版の番号。
    WillApply(Vec<i64>),
    /// この版では起動できない DB（この版の知らない migration・中身の違う migration・途中で
    /// 止まった migration）。理由。
    Refused(String),
    /// 判定できない（開けない・読めない）。理由。手順は控えを取る側に倒す。
    Unknown(String),
}

impl MigrationPlan {
    /// インストーラが読むキー（`db-migration=<key>`）。
    pub fn key(&self) -> &'static str {
        match self {
            Self::NoDb => "new-db",
            Self::UpToDate => "none",
            Self::WillApply(_) => "apply",
            Self::Refused(_) => "refused",
            Self::Unknown(_) => "unknown",
        }
    }

    /// 比べるための状態（`db-state=<state>` の行）。止めた直後と失敗の後で同じなら、新しい exe は
    /// DB に手を入れていない（[`rollback_for`]）。`apply` は当てる版も含める（いくつか当てて
    /// 止まったときに違いが出るように）。`refused`・`unknown` は理由を含めない。
    pub fn state(&self) -> String {
        match self {
            Self::WillApply(versions) => format!(
                "apply:{}",
                versions
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            other => other.key().to_string(),
        }
    }

    /// [`Self::state`] を読み戻す（`check --after-stop` の引数）。`refused`・`unknown` の理由は空。
    pub fn parse_state(state: &str) -> Option<Self> {
        match state {
            "new-db" => Some(Self::NoDb),
            "none" => Some(Self::UpToDate),
            "refused" => Some(Self::Refused(String::new())),
            "unknown" => Some(Self::Unknown(String::new())),
            other => {
                let list = other.strip_prefix("apply:")?;
                let versions = list
                    .split(',')
                    .map(|version| version.parse::<i64>().ok())
                    .collect::<Option<Vec<_>>>()?;
                (!versions.is_empty()).then_some(Self::WillApply(versions))
            }
        }
    }

    /// 説明の行（`db-migration=<key>` で始まる 1 行）。
    pub fn line(&self) -> String {
        let key = self.key();
        match self {
            Self::NoDb => format!("db-migration={key}（DB はまだありません。控えは要りません）"),
            Self::UpToDate => format!(
                "db-migration={key}（この版は DB に migration を新しく当てません。失敗したら exe だけを戻せます）"
            ),
            Self::WillApply(versions) => format!(
                "db-migration={key}（この版は DB に migration {} を新しく当てます。戻すには DB の控えが要るので、止めた後に backup で取ります）",
                versions
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("・")
            ),
            Self::Refused(reason) => {
                format!("db-migration={key}（この版ではこの DB で起動できません: {reason}）")
            }
            Self::Unknown(reason) => format!(
                "db-migration={key}（判定できません: {reason}。当てるものとして扱い、止めた後に backup で控えを取ります）"
            ),
        }
    }
}

/// この版の migration（版 → checksum）。down は除く。
fn known_migrations() -> BTreeMap<i64, Vec<u8>> {
    crate::store::migrator()
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .map(|migration| (migration.version, migration.checksum.to_vec()))
        .collect()
}

/// 当てた migration の行（版・成功したか・checksum）。
type AppliedRow = (i64, bool, Vec<u8>);

/// 当てた migration とこの版の一覧を比べる（純関数）。
fn compare(applied: &[AppliedRow], known: &BTreeMap<i64, Vec<u8>>) -> MigrationPlan {
    let mut problems = Vec::new();
    for (version, success, checksum) in applied {
        match known.get(version) {
            None => problems.push(format!(
                "migration {version} はこの版にありません（より新しい版で当てた DB）"
            )),
            Some(_) if !success => {
                problems.push(format!("migration {version} が途中で止まっています"))
            }
            Some(expected) if expected != checksum => {
                problems.push(format!("migration {version} の中身がこの版と違います"))
            }
            Some(_) => {}
        }
    }
    if !problems.is_empty() {
        return MigrationPlan::Refused(problems.join("、"));
    }
    let pending: Vec<i64> = known
        .keys()
        .filter(|version| !applied.iter().any(|(applied, _, _)| applied == *version))
        .copied()
        .collect();
    if pending.is_empty() {
        MigrationPlan::UpToDate
    } else {
        MigrationPlan::WillApply(pending)
    }
}

/// この版が `data_dir` の DB に migration を当てるかを、DB を書き換えずに判定する（モジュール
/// doc）。排他は取らない（動いているサービスと両立する）。
pub async fn migration_plan(data_dir: &Path) -> MigrationPlan {
    migration_plan_for_file(&data_dir.join(DB_FILE_NAME)).await
}

/// 起動前と復元候補の検査で、同じ読み取り専用の判定を使う。
pub(crate) async fn migration_plan_for_file(db_path: &Path) -> MigrationPlan {
    match std::fs::symlink_metadata(db_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return MigrationPlan::Unknown(format!(
                "{} がファイルではありません",
                db_path.display()
            ))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return MigrationPlan::NoDb,
        Err(err) => {
            return MigrationPlan::Unknown(format!(
                "{} を確かめられません: {err}",
                db_path.display()
            ))
        }
    }
    let mut conn = match SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true)
        .create_if_missing(false)
        .connect()
        .await
    {
        Ok(conn) => conn,
        Err(err) => {
            return MigrationPlan::Unknown(format!(
                "{} を読み取り専用で開けません: {err}",
                db_path.display()
            ))
        }
    };
    // 過去の版の利用者を含む DB は履歴が欠けていても参加用 DB に変換しない。
    match has_local_users(&mut conn).await {
        Ok(false) => {}
        Ok(true) => return MigrationPlan::Refused(LOCAL_USERS_REASON.into()),
        Err(err) => return MigrationPlan::Unknown(format!("利用者の表を確認できません: {err}")),
    }
    let result = read_applied(&mut conn).await;
    let _ = conn.close().await;
    match result {
        Ok(applied) => compare(&applied, &known_migrations()),
        Err(err) => MigrationPlan::Unknown(format!("migration の記録を読めません: {err}")),
    }
}

pub(crate) const LOCAL_USERS_REASON: &str = "旧版の利用者の表がある DB は使えません。旧 DB を保管し、新しいデータフォルダで共通認証を設定してください";

pub(crate) async fn has_local_users(
    conn: &mut sqlx::SqliteConnection,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'users' COLLATE NOCASE)",
    ).fetch_one(conn).await
}

async fn read_applied(conn: &mut sqlx::SqliteConnection) -> Result<Vec<AppliedRow>, sqlx::Error> {
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(&mut *conn)
    .await?;
    if exists.is_none() {
        // migration を 1 つも当てていない DB（すべて当てる）。
        return Ok(Vec::new());
    }
    sqlx::query_as("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")
        .fetch_all(&mut *conn)
        .await
}

/// 更新の途中で失敗したときの DB の戻し方（[`rollback_for`]。exe はどの場合も旧い exe に戻す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackAction {
    /// DB に手は入っていない。exe だけを戻す（履歴の id は変わらない）。
    ExeOnly,
    /// 元からあった DB に migration が当たった（かもしれない）。`backup` の控えから
    /// `restore --from` で戻す（履歴の id は新しくなる）。
    RestoreBackup,
    /// 更新の試みで初めて作られた DB（かもしれない）。`set-aside-db` で退避し、旧い exe の
    /// 起動で新しく作らせる。
    SetAsideDb,
}

impl RollbackAction {
    /// インストーラが読むキー（`rollback=<key>`）。
    pub fn key(self) -> &'static str {
        match self {
            Self::ExeOnly => "exe-only",
            Self::RestoreBackup => "restore",
            Self::SetAsideDb => "set-aside",
        }
    }
}

/// [`rollback_for`] の答え。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rollback {
    /// 戻し方。
    pub action: RollbackAction,
    /// 判定できたか（偽なら安全側に倒した。運用者に出す）。
    pub determined: bool,
}

/// 更新の途中で失敗したときの DB の戻し方を決める（純関数。設計 §6「P7c で決めたこと」の表）。
///
/// - `after_stop`: 止めた直後（置き換える前）の新しい exe の `check` の判定。`unknown` なら
///   `backup` を取っている（`refused` ならそこで中止しているので、ここには来ない）。
/// - `after_failure`: 失敗の後にサービスを止めてから、もう一度新しい exe の `check` で判定した
///   もの。`None` は `check` が判定まで行けなかった（設定・置き場の失敗など）。
///
/// 規則: この版が migration を当てない DB（`none`）なら DB に手は入らないので exe だけ。止めた
/// 直後と同じ判定なら手は入っていないので exe だけ。手が入った（`apply`・`new-db` から `none`
/// などへ変わった）なら、元の DB があれば控えから戻し、無かったなら退避する。判定できない
/// ときは安全側（控えがある＝`apply`・`unknown` なら戻し、無い＝`new-db` なら退避）。
pub fn rollback_for(after_stop: &MigrationPlan, after_failure: Option<&MigrationPlan>) -> Rollback {
    use MigrationPlan::{NoDb, Refused, Unknown, UpToDate, WillApply};
    let unchanged = after_failure == Some(after_stop);
    match after_stop {
        UpToDate => Rollback {
            action: RollbackAction::ExeOnly,
            determined: true,
        },
        NoDb | WillApply(_) if unchanged => Rollback {
            action: RollbackAction::ExeOnly,
            determined: true,
        },
        NoDb => Rollback {
            action: RollbackAction::SetAsideDb,
            determined: matches!(after_failure, Some(UpToDate | WillApply(_))),
        },
        WillApply(_) => Rollback {
            action: RollbackAction::RestoreBackup,
            determined: matches!(after_failure, Some(UpToDate | WillApply(_))),
        },
        Unknown(_) | Refused(_) => Rollback {
            action: RollbackAction::RestoreBackup,
            determined: false,
        },
    }
}

/// [`run_set_aside`] の失敗。
#[derive(Debug, thiserror::Error)]
pub enum SetAsideError {
    #[error(
        "データのフォルダを使えません（警報サーバーが動いているなら止めてから、もう一度\
         実行してください）。何も移していません: {0}"
    )]
    Locked(String),
    #[error("DB を退避できません: {0}")]
    Failed(String),
}

/// 退避する DB のファイル（DB と、その WAL・共有メモリ・journal）。
fn db_files() -> [String; 4] {
    [
        DB_FILE_NAME.to_string(),
        format!("{DB_FILE_NAME}-wal"),
        format!("{DB_FILE_NAME}-shm"),
        format!("{DB_FILE_NAME}-journal"),
    ]
}

/// 止まっている警報サーバーの DB（`alarm-server.db` と `-wal`・`-shm`・`-journal`）を
/// `backups\set-aside-<UTC の時刻>\` へ移す（更新の試みで初めて作られた DB を保全し、旧い exe に
/// 新しく作らせるため。[`RollbackAction::SetAsideDb`]）。データのフォルダの排他を取る（動いて
/// いれば断る）。中身は開かない（migration も当てない）。移すファイルが 1 つも無ければ `Ok(None)`。
/// 返すのは移した先のフォルダ。`backups\` は P7a の機微な子（木）なので、同じ規則で守られる。
pub fn run_set_aside(data_dir: &Path) -> Result<Option<PathBuf>, SetAsideError> {
    let _lock = crate::lock::acquire(data_dir, crate::lock::HOST_KIND_CONSOLE)
        .map_err(|err| SetAsideError::Locked(err.to_string()))?;
    let failed = SetAsideError::Failed;
    let mut present = Vec::new();
    for name in db_files() {
        let path = data_dir.join(&name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => present.push(name),
            Ok(_) => {
                return Err(failed(format!(
                    "{} がファイルではありません。何も移していません",
                    path.display()
                )))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(failed(format!(
                    "{} を確かめられません: {err}。何も移していません",
                    path.display()
                )))
            }
        }
    }
    if present.is_empty() {
        return Ok(None);
    }
    let backups = data_dir.join(crate::place::BACKUPS_DIR);
    std::fs::create_dir_all(&backups)
        .map_err(|err| failed(format!("{} を作れません: {err}", backups.display())))?;
    let stamp = utc_stamp(std::time::SystemTime::now());
    let mut target = None;
    for attempt in 0..100 {
        let name = if attempt == 0 {
            format!("set-aside-{stamp}")
        } else {
            format!("set-aside-{stamp}-{attempt}")
        };
        let dir = backups.join(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                target = Some(dir);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(failed(format!("{} を作れません: {err}", dir.display())));
            }
        }
    }
    let target = target.ok_or_else(|| failed("退避先の名前が尽きました".to_string()))?;
    // DB 本体は最後に移す（途中で失敗したとき、DB の無い WAL・journal を残すと、旧い exe が
    // 新しく作る DB に取り込まれうる。DB が残れば旧い exe は起動を断るので、気づける）。
    present.sort_by_key(|name| name == DB_FILE_NAME);
    for (index, name) in present.iter().enumerate() {
        if let Err(err) = std::fs::rename(data_dir.join(name), target.join(name)) {
            return Err(failed(format!(
                "{name} を {} へ移せません: {err}（移し終えた物: {}）",
                target.display(),
                if index == 0 {
                    "なし".to_string()
                } else {
                    present[..index].join("・")
                }
            )));
        }
    }
    Ok(Some(target))
}

/// 退避先の名前に使う UTC の時刻（`20261209T123456.789Z`）。
fn utc_stamp(now: std::time::SystemTime) -> String {
    let since = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let at = time::OffsetDateTime::from_unix_timestamp(since.as_secs() as i64)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        since.subsec_millis()
    )
}

/// [`run_backup`] の失敗。
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error(
        "データのフォルダを使えません（警報サーバーが動いているなら止めてから、もう一度\
         実行してください）。控えは作っていません: {0}"
    )]
    Locked(String),
    #[error("DB の控えを作れません: {0}")]
    Failed(String),
}

/// 止まっている警報サーバーの DB の控えを `backups\alarm-server.db\` に作る（モジュール doc）。
/// migration は当てない（どの版の exe から呼んでも DB の中身を変えない）。DB が無ければ
/// `Ok(None)`（控えは要らない）。返すのは控えのファイルのパス（`restore --from` に渡す）。
pub async fn run_backup(data_dir: &Path) -> Result<Option<PathBuf>, BackupError> {
    let _lock = crate::lock::acquire(data_dir, crate::lock::HOST_KIND_CONSOLE)
        .map_err(|err| BackupError::Locked(err.to_string()))?;
    let db_path = data_dir.join(DB_FILE_NAME);
    match std::fs::symlink_metadata(&db_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(BackupError::Failed(format!(
                "{} がファイルではありません",
                db_path.display()
            )))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(BackupError::Failed(format!(
                "{} を確かめられません: {err}",
                db_path.display()
            )))
        }
    }
    let failed = |err: String| BackupError::Failed(err);
    // 排他を持っているので書き手はほかにいない。`-wal` が残っていれば開くときに取り込まれる。
    let pool = banto_storage::connect_sqlite(&db_path)
        .await
        .map_err(|err| failed(err.to_string()))?;
    let backup = BackupService::new(db_path.clone(), Db::Sqlite(pool.clone()));
    let created = backup.create().await;
    let dir = PathBuf::from(backup.backups_dir_display());
    pool.close().await;
    let created = created.map_err(|err| failed(err.to_string()))?;
    Ok(Some(dir.join(created.file_name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> BTreeMap<i64, Vec<u8>> {
        BTreeMap::from([(1, vec![1]), (2, vec![2]), (3, vec![3])])
    }

    #[test]
    fn the_plan_compares_the_applied_with_this_version() {
        let all = vec![(1, true, vec![1]), (2, true, vec![2]), (3, true, vec![3])];
        assert_eq!(compare(&all, &known()), MigrationPlan::UpToDate);
        assert_eq!(
            compare(&all[..1], &known()),
            MigrationPlan::WillApply(vec![2, 3])
        );
        assert_eq!(
            compare(&[], &known()),
            MigrationPlan::WillApply(vec![1, 2, 3])
        );
        // この版の知らない版・中身の違い・途中で止まった物は、この版では起動できない。
        let newer = [all.clone(), vec![(4, true, vec![4])]].concat();
        assert!(matches!(
            compare(&newer, &known()),
            MigrationPlan::Refused(_)
        ));
        let changed = vec![(1, true, vec![9])];
        assert!(matches!(
            compare(&changed, &known()),
            MigrationPlan::Refused(_)
        ));
        let dirty = vec![(1, false, vec![1])];
        assert!(matches!(
            compare(&dirty, &known()),
            MigrationPlan::Refused(_)
        ));
    }

    #[test]
    fn the_keys_are_stable() {
        assert!(MigrationPlan::NoDb
            .line()
            .starts_with("db-migration=new-db"));
        assert!(MigrationPlan::UpToDate
            .line()
            .starts_with("db-migration=none"));
        assert!(MigrationPlan::WillApply(vec![108])
            .line()
            .starts_with("db-migration=apply"));
        assert!(MigrationPlan::Refused(String::new())
            .line()
            .starts_with("db-migration=refused"));
        assert!(MigrationPlan::Unknown(String::new())
            .line()
            .starts_with("db-migration=unknown"));
    }

    #[test]
    fn the_state_round_trips() {
        for plan in [
            MigrationPlan::NoDb,
            MigrationPlan::UpToDate,
            MigrationPlan::WillApply(vec![107, 108]),
            MigrationPlan::Refused(String::new()),
            MigrationPlan::Unknown(String::new()),
        ] {
            assert_eq!(MigrationPlan::parse_state(&plan.state()), Some(plan));
        }
        assert_eq!(
            MigrationPlan::WillApply(vec![107, 108]).state(),
            "apply:107,108"
        );
        for bad in ["", "apply", "apply:", "apply:x", "apply:1,", "None"] {
            assert_eq!(MigrationPlan::parse_state(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_rollback_depends_on_whether_the_new_exe_touched_the_db() {
        use RollbackAction::{ExeOnly, RestoreBackup, SetAsideDb};
        let apply = MigrationPlan::WillApply(vec![2, 3]);
        let partly = MigrationPlan::WillApply(vec![3]);
        let none = MigrationPlan::UpToDate;
        let new_db = MigrationPlan::NoDb;
        let refused = MigrationPlan::Refused("dirty".into());
        let unknown = MigrationPlan::Unknown("locked".into());
        let sure = |action| Rollback {
            action,
            determined: true,
        };
        let unsure = |action| Rollback {
            action,
            determined: false,
        };
        // 新しい exe が起動する前の失敗（判定が変わらない）: exe だけ。
        assert_eq!(rollback_for(&apply, Some(&apply)), sure(ExeOnly));
        assert_eq!(rollback_for(&new_db, Some(&new_db)), sure(ExeOnly));
        // この版が migration を当てない DB: 何が起きても exe だけ（本物の DB を退避しない）。
        for after in [Some(&none), Some(&unknown), Some(&new_db), None] {
            assert_eq!(rollback_for(&none, after), sure(ExeOnly));
        }
        // 元の DB に当たった（全部・一部）: 控えから戻す。
        assert_eq!(rollback_for(&apply, Some(&none)), sure(RestoreBackup));
        assert_eq!(rollback_for(&apply, Some(&partly)), sure(RestoreBackup));
        // 更新の試みで作られた DB: 退避する。
        assert_eq!(rollback_for(&new_db, Some(&none)), sure(SetAsideDb));
        assert_eq!(rollback_for(&new_db, Some(&partly)), sure(SetAsideDb));
        // 判定できない: 安全側（控えがあれば戻し、無ければ退避）。
        for after in [Some(&refused), Some(&unknown), None] {
            assert_eq!(rollback_for(&apply, after), unsure(RestoreBackup));
            assert_eq!(rollback_for(&new_db, after), unsure(SetAsideDb));
            assert_eq!(rollback_for(&unknown, after), unsure(RestoreBackup));
        }
        assert_eq!(
            rollback_for(&unknown, Some(&unknown)),
            unsure(RestoreBackup)
        );
    }

    #[test]
    fn the_stamp_is_utc() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_765_283_696_789);
        assert_eq!(utc_stamp(at), "20251209T123456.789Z");
    }

    #[tokio::test]
    async fn set_aside_moves_the_db_files_under_backups() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        assert_eq!(run_set_aside(data_dir).unwrap(), None);
        assert!(!data_dir.join(crate::place::BACKUPS_DIR).exists());

        let pool = crate::store::open(data_dir).await.unwrap();
        // 動いている間（排他を持つ）は断り、何も移さない。
        let held = crate::lock::acquire(data_dir, crate::lock::HOST_KIND_CONSOLE).unwrap();
        assert!(matches!(
            run_set_aside(data_dir),
            Err(SetAsideError::Locked(_))
        ));
        drop(held);
        pool.close().await;
        assert!(data_dir.join(DB_FILE_NAME).is_file());
        std::fs::write(data_dir.join(format!("{DB_FILE_NAME}-journal")), b"x").unwrap();

        let target = run_set_aside(data_dir).unwrap().unwrap();
        assert!(
            target.starts_with(data_dir.join(crate::place::BACKUPS_DIR)),
            "{target:?}"
        );
        assert!(target
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("set-aside-"));
        assert!(target.join(DB_FILE_NAME).is_file());
        assert!(target.join(format!("{DB_FILE_NAME}-journal")).is_file());
        for name in db_files() {
            assert!(!data_dir.join(&name).exists(), "{name}");
        }
        assert_eq!(migration_plan(data_dir).await, MigrationPlan::NoDb);
        // もう一度: 移す物は無い。
        assert_eq!(run_set_aside(data_dir).unwrap(), None);
    }

    #[tokio::test]
    async fn the_plan_reads_the_db_without_changing_it_and_backup_copies_it() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        assert_eq!(migration_plan(data_dir).await, MigrationPlan::NoDb);
        assert_eq!(run_backup(data_dir).await.unwrap(), None);

        // この版で migration を当て終えた DB（開いたまま＝動いているサービスの代わり）。
        let pool = crate::store::open(data_dir).await.unwrap();
        let history = crate::store::history_id(&pool).await.unwrap();
        assert_eq!(migration_plan(data_dir).await, MigrationPlan::UpToDate);

        // 最後の migration を当てていない DB に見せる（判定は当てる版を返し、DB は変えない）。
        let last = *known_migrations().keys().last().unwrap();
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = ?")
            .bind(last)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            migration_plan(data_dir).await,
            MigrationPlan::WillApply(vec![last])
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows as usize, known_migrations().len() - 1);

        // 動いている間（排他を持つ）は控えを断る。
        let held = crate::lock::acquire(data_dir, crate::lock::HOST_KIND_CONSOLE).unwrap();
        assert!(matches!(
            run_backup(data_dir).await,
            Err(BackupError::Locked(_))
        ));
        drop(held);
        pool.close().await;

        // 止まっていれば控えを backups の下に作る。migration は当てない。
        let file = run_backup(data_dir).await.unwrap().unwrap();
        assert!(file.starts_with(data_dir.join("backups")), "{file:?}");
        assert_eq!(
            migration_plan(data_dir).await,
            MigrationPlan::WillApply(vec![last])
        );
        let mut copy = SqliteConnectOptions::new()
            .filename(&file)
            .read_only(true)
            .connect()
            .await
            .unwrap();
        let copied: String = sqlx::query_scalar("SELECT history_id FROM history")
            .fetch_one(&mut copy)
            .await
            .unwrap();
        let _ = copy.close().await;
        assert_eq!(copied, history);
    }

    #[cfg(not(feature = "update-test-fixture"))]
    #[test]
    fn the_default_build_has_a_plain_version() {
        assert!(!crate::VERSION.contains('+'), "{}", crate::VERSION);
    }

    #[cfg(feature = "update-test-fixture")]
    #[test]
    fn the_fixture_build_has_a_marked_version() {
        assert!(
            crate::VERSION.ends_with("+update-test-fixture"),
            "{}",
            crate::VERSION
        );
    }

    /// feature 無しの migrator（旧い版）で作った DB は、この版には 9000001 が当たる。
    #[cfg(feature = "update-test-fixture")]
    #[tokio::test]
    async fn the_fixture_version_applies_its_test_migration_to_an_old_db() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        let pool = banto_storage::connect_sqlite(data_dir.join(DB_FILE_NAME))
            .await
            .unwrap();
        // 旧い版: feature で足す migration を含まない一覧。
        sqlx::migrate!("./migrations-joiner-sqlite")
            .run(&pool)
            .await
            .unwrap();
        pool.close().await;
        let plan = migration_plan(data_dir).await;
        match &plan {
            MigrationPlan::WillApply(versions) => assert!(versions.contains(&9_000_001)),
            other => panic!("{other:?}"),
        }
        assert_eq!(plan.state(), "apply:9000001");

        // この版で開けば当たり、その後は none。
        let pool = crate::store::open(data_dir).await.unwrap();
        pool.close().await;
        let plan = migration_plan(data_dir).await;
        assert_eq!(plan, MigrationPlan::UpToDate);
        assert_eq!(plan.key(), "none");
    }
}
