//! 停止中の Hub の OPC UA を無効にする CLI `banto-hub disable-opcua`（#1017、
//! docs/hub/opcua-security-design.md §6）。
//!
//! データのフォルダを控えから戻すと、OPC UA の信頼の一覧も控えの時点に戻り、信頼をやめた
//! 相手がつながれるようになる。起動してから無効にするのでは、その前に入られるので、起動の
//! 前に設定 DB を書き換える。
//!
//! - [`crate::first_admin`] と同じく、起動と同じ profile の排他を取る（動いている Hub は
//!   設定と listener をメモリに持っていて、ここからは止められない）。
//! - 書く前に、DB が既存の Hub の設定 DB で、別の profile のものでないことを確かめる
//!   （場所の違う DB に書いて「無効にした」と誤解させない）。
//! - 変えるのは `enabled` と、まだ保存されていないエンドポイントの選択だけ。証明書・信頼の
//!   一覧・API キーは触らない。
//! - 設定と監査の行は 1 つのトランザクションで書く。

use std::path::Path;

use banto_core::BantoError;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;

use crate::audit::AuditEntry;
use crate::first_admin::{builtin_admin_id, cli_audit_entry, lock_profile_for_cli};

/// 無効にした結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisabledOpcUa {
    /// 実行の前に有効だったか。
    pub previous_enabled: bool,
}

/// migration を当て終えた Hub の設定 DB で、OPC UA を無効にする（モジュール doc）。
/// 既に無効でも成功し、監査の行を残す。
pub async fn disable_opcua_and_audit_on(pool: &SqlitePool) -> Result<DisabledOpcUa, BantoError> {
    // BEGIN IMMEDIATE: 最初の文から書き込みのロックを取る。
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(banto_storage::storage_error)?;
    let previous = crate::settings::disable_opcua_on(&mut tx).await?;
    let builtin_admin_id = builtin_admin_id(&mut tx).await?;
    crate::audit::record_on_sqlite(
        &mut tx,
        &AuditEntry {
            entity_id: Some("1"),
            detail: Some(serde_json::json!({
                "enabled": false,
                "previousEnabled": previous.enabled,
                "via": "disable-opcua",
                "secureEndpoint": previous.secure_endpoint,
                "signOnlyEndpoint": previous.sign_only_endpoint,
                "plainEndpoint": previous.plain_endpoint,
                "requireApiKey": previous.require_api_key,
            })),
            ..cli_audit_entry(builtin_admin_id, "update", "opcua_settings")
        },
    )
    .await?;
    tx.commit().await.map_err(banto_storage::storage_error)?;
    Ok(DisabledOpcUa {
        previous_enabled: previous.enabled,
    })
}

/// 失敗。DB を書ける形で開く前か後かで、利用者に言えることが違う。
#[derive(Debug)]
pub enum DisableOpcUaError {
    /// 書く前に断った。DB の中身は変わっていない（読んで確かめるときに、SQLite の補助の
    /// ファイル `-shm` ができることはある）。
    Refused(BantoError),
    /// `init_db` 以降の失敗。OPC UA の設定と監査は変わっていないが、migration は済んで
    /// いることがある。
    AfterOpen(BantoError),
}

impl DisableOpcUaError {
    /// 失敗の理由。
    pub fn reason(&self) -> &BantoError {
        match self {
            Self::Refused(err) | Self::AfterOpen(err) => err,
        }
    }

    /// 何が変わっていないか（利用者向けの 1 文）。
    pub fn unchanged(&self) -> &'static str {
        match self {
            Self::Refused(_) => "設定 DB の中身は変更していません",
            Self::AfterOpen(_) => {
                "OPC UA の設定と監査ログは変更していません（DB の移行は済んでいることがあります）"
            }
        }
    }
}

/// CLI の `disable-opcua` の本体。排他と DB は、返る前に閉じて離す。
///
/// `warn_outside_profile` は、DB が profile の配置の外にあるときに、確かめを終えて書き始める前に
/// 1 回だけ呼ぶ（書くのに失敗しても伝わるように）。このとき profile の排他では、その DB を使う
/// Hub が止まっていることを確かめられない。
pub async fn run_disable_opcua(
    config: &crate::runtime::HubConfig,
    warn_outside_profile: impl FnOnce(),
) -> Result<DisabledOpcUa, DisableOpcUaError> {
    // 排他は profile のフォルダを作るので、場所の誤りはその前に断る。
    let outside_profile = check_db_location(config).map_err(DisableOpcUaError::Refused)?;
    let _lock = lock_profile_for_cli(config).map_err(DisableOpcUaError::Refused)?;
    require_hub_db(Path::new(&config.db_path))
        .await
        .map_err(DisableOpcUaError::Refused)?;
    if outside_profile {
        warn_outside_profile();
    }
    let pool = crate::db::init_db_with_registry(&config.db_path, &config.drivers.registry)
        .await
        .map_err(|err| DisableOpcUaError::AfterOpen(err.into()))?;
    let result = disable_opcua_and_audit_on(&pool).await;
    // Windows は開いた SQLite のファイルを握るので、排他を離す前に閉じる。
    pool.close().await;
    result.map_err(DisableOpcUaError::AfterOpen)
}

/// DB のファイルがあり、選んでいる profile のものと食い違わないことを確かめる。返すのは
/// 「profile の配置の外か」。
///
/// 排他は root と profile で取るが、開く DB は `BANTO_DB` で別に決まる。別の profile の DB を
/// 指していると、その Hub が動いていても排他が取れてしまう。
fn check_db_location(config: &crate::runtime::HubConfig) -> Result<bool, BantoError> {
    const CHECK_PLACE: &str =
        "場所（BANTO_HUB_ROOT・BANTO_HUB_PROFILE・BANTO_DB）を確かめてください";
    let path = &config.db_path;
    let problem = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => None,
        Ok(_) => Some("ファイルではありません".to_owned()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some("ありません".to_owned()),
        Err(err) => Some(format!("確かめられません（{err}）")),
    };
    if let Some(problem) = problem {
        return Err(BantoError::Other(format!(
            "設定 DB が{problem}: {path}。{CHECK_PLACE}"
        )));
    }
    let db = std::fs::canonicalize(path).map_err(|err| {
        BantoError::Other(format!(
            "設定 DB の本当の場所を確かめられません（{err}）: {path}"
        ))
    })?;
    // 排他（`lock_profile_for_cli`）と同じ root の解き方。
    let root = crate::profile_paths::resolve_hub_root_from_env();
    let paths = crate::profile_paths::resolve_profile_paths(&root, &config.profile_id)
        .map_err(|err| BantoError::Other(format!("profile の場所を決められません: {err}")))?;
    // まだ無い profile なら `None`（どの DB とも一致しない）。
    let selected = std::fs::canonicalize(paths.profile_dir.join("config")).ok();
    match profile_config_dir_of(&db) {
        Some(dir) if selected.as_deref() != Some(dir) => Err(BantoError::Other(format!(
            "設定 DB は、選んでいる profile（{}: {}）ではなく、別の profile のものです: {}。\
             {CHECK_PLACE}",
            config.profile_id,
            paths.profile_dir.display(),
            db.display()
        ))),
        Some(_) => Ok(false),
        None => Ok(!selected.is_some_and(|dir| db.starts_with(dir))),
    }
}

/// `db`（canonicalize 済み）が `<root>/profiles/<id>/config/…` の形なら、その config フォルダ。
/// `BANTO_HUB_ROOT` の誤りも見つけるため、root に依らず形で見分ける。
fn profile_config_dir_of(db: &Path) -> Option<&Path> {
    let named = |dir: &Path, name: &str| {
        dir.file_name().is_some_and(|found| {
            if cfg!(windows) {
                found.eq_ignore_ascii_case(name)
            } else {
                found == name
            }
        })
    };
    db.ancestors().skip(1).find(|dir| {
        named(dir, "config")
            && dir
                .parent()
                .and_then(Path::parent)
                .is_some_and(|profiles| named(profiles, "profiles"))
    })
}

/// 対応しているすべての版の Hub の DB にあり、ほかの用途の DB には無い表。スキーマ整理
/// （2026-10-02。それより前は旧形式として断る）の最初の版からあり、作り直す migration
/// （0107〜0115）も名前を変えない。
const HUB_ONLY_TABLE: &str = "hub_write_audit";

/// 既存の Hub の設定 DB であることを、書かずに確かめる。`init_db` は空のファイルや別用途の
/// SQLite にも Hub の表を作ってしまうので、その前に断る。
async fn require_hub_db(path: &Path) -> Result<(), BantoError> {
    let exists = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        // 確かめられないときは「ある」とみなす（未反映の変更を見落とさない側）。
        Path::new(&name).try_exists().unwrap_or(true)
    };
    // WAL 形式の DB は、読むだけでも `-wal`・`-shm` ができる。未反映の変更を持つファイルが
    // 無いときに限り `immutable` で開いて、余計なファイルを残さない。
    let immutable = !exists("-wal") && !exists("-journal");
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true)
        .immutable(immutable);
    let unreadable = |err: BantoError| {
        BantoError::Other(format!(
            "Hub の設定 DB として読めません（{err}）: {}",
            path.display()
        ))
    };
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|err| unreadable(banto_storage::storage_error(err)))?;
    let checked = async {
        let legacy = crate::db::is_legacy_schema(&pool).await?;
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN (?, ?)",
        )
        .bind(crate::db::MIGRATIONS_TABLE)
        .bind(HUB_ONLY_TABLE)
        .fetch_one(&pool)
        .await
        .map_err(banto_storage::storage_error)?;
        Ok((legacy, marks))
    }
    .await;
    pool.close().await;
    let (legacy, marks) = checked.map_err(unreadable)?;
    if let Some(kind) = legacy {
        // `init_db` と同じ説明で断る。
        return Err(BantoError::Other(
            crate::db::LegacyDatabase {
                path: path.to_path_buf(),
                kind,
            }
            .to_string(),
        ));
    }
    if marks != 2 {
        return Err(BantoError::Other(format!(
            "Hub の設定 DB ではありません: {}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::settings::{read_opcua_config, HubSettingsExt, OpcUaSettings, SettingsService};

    async fn db() -> (SqlitePool, SettingsService) {
        let pool = crate::db::init_db_memory().await.unwrap();
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool.clone()));
        (pool, settings)
    }

    async fn rows(pool: &SqlitePool) -> BTreeMap<String, String> {
        sqlx::query_as("SELECT key, value FROM settings")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    async fn audit_details(pool: &SqlitePool) -> Vec<serde_json::Value> {
        sqlx::query_scalar::<_, String>(
            "SELECT detail FROM audit_log WHERE action = 'update' AND resource = 'opcua_settings' \
             AND entity_id = '1' AND origin = 'cli' AND actor_username = 'admin' \
             AND actor_kind = 'cli' AND actor_id IS NOT NULL",
        )
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|detail| serde_json::from_str(detail).unwrap())
        .collect()
    }

    fn selection(config: &OpcUaSettings) -> (bool, bool, bool) {
        (
            config.secure_endpoint,
            config.sign_only_endpoint,
            config.plain_endpoint,
        )
    }

    #[tokio::test]
    async fn disables_only_the_enabled_flag_and_audits_it() {
        let (pool, settings) = db().await;
        let enabled = OpcUaSettings {
            enabled: true,
            port: 14840,
            advertised_host: Some("opcua.example.local".to_owned()),
            sign_only_endpoint: true,
            ..OpcUaSettings::default()
        };
        settings.set_opcua_config(&enabled).await.unwrap();
        let before = rows(&pool).await;

        let disabled = disable_opcua_and_audit_on(&pool).await.unwrap();
        assert!(disabled.previous_enabled);
        let mut expected = before;
        expected.insert("opcua.enabled".to_owned(), "false".to_owned());
        assert_eq!(rows(&pool).await, expected);
        assert_eq!(
            audit_details(&pool).await,
            vec![serde_json::json!({
                "enabled": false,
                "previousEnabled": true,
                "via": "disable-opcua",
                "secureEndpoint": true,
                "signOnlyEndpoint": true,
                "plainEndpoint": false,
                "requireApiKey": false,
            })]
        );
    }

    #[tokio::test]
    async fn a_db_from_before_the_selection_stays_plain_only() {
        let (pool, settings) = db().await;
        settings.set("opcua.enabled", "true").await.unwrap();

        disable_opcua_and_audit_on(&pool).await.unwrap();
        let config = read_opcua_config(&pool).await.unwrap();
        assert!(!config.enabled);
        assert_eq!(selection(&config), (false, false, true));

        // 次の起動と、その後の有効化でも変わらない。
        assert!(settings
            .fix_opcua_endpoints(&config)
            .await
            .unwrap()
            .is_empty());
        settings.set("opcua.enabled", "true").await.unwrap();
        let config = read_opcua_config(&pool).await.unwrap();
        assert_eq!(selection(&config), (false, false, true));
    }

    #[tokio::test]
    async fn a_stored_selection_key_is_not_rewritten() {
        let (pool, settings) = db().await;
        settings.set("opcua.enabled", "true").await.unwrap();
        settings
            .set("opcua.sign_only_endpoint", "true")
            .await
            .unwrap();
        let before = selection(&read_opcua_config(&pool).await.unwrap());

        disable_opcua_and_audit_on(&pool).await.unwrap();
        let stored = rows(&pool).await;
        assert_eq!(stored["opcua.sign_only_endpoint"], "true");
        assert_eq!(selection(&read_opcua_config(&pool).await.unwrap()), before);
    }

    #[tokio::test]
    async fn an_already_disabled_db_succeeds() {
        let (pool, _settings) = db().await;
        for _ in 0..2 {
            let disabled = disable_opcua_and_audit_on(&pool).await.unwrap();
            assert!(!disabled.previous_enabled);
        }
        assert!(!read_opcua_config(&pool).await.unwrap().enabled);
        assert_eq!(audit_details(&pool).await.len(), 2);
    }

    #[tokio::test]
    async fn a_failed_write_leaves_nothing() {
        for trigger in [
            "CREATE TRIGGER refuse BEFORE INSERT ON audit_log \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
            "CREATE TRIGGER refuse BEFORE INSERT ON settings WHEN NEW.key = 'opcua.enabled' \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        ] {
            let (pool, settings) = db().await;
            settings.set("opcua.enabled", "true").await.unwrap();
            let before = rows(&pool).await;
            sqlx::query(trigger).execute(&pool).await.unwrap();

            disable_opcua_and_audit_on(&pool).await.unwrap_err();
            assert_eq!(rows(&pool).await, before, "{trigger}");
            assert!(audit_details(&pool).await.is_empty(), "{trigger}");
        }
    }
}
