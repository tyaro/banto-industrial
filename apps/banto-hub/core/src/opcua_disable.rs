//! 停止中の Hub の OPC UA を無効にする CLI `banto-hub disable-opcua`（#1017、
//! docs/hub/opcua-security-design.md §6）。
//!
//! データのフォルダを控えから戻すと、OPC UA の信頼の一覧も控えの時点に戻り、信頼をやめた
//! 相手がつながれるようになる。起動してから無効にするのでは、その前に入られるので、起動の
//! 前に設定 DB を書き換える。
//!
//! - [`crate::first_admin`] と同じく、起動と同じ profile の排他を取る（動いている Hub は
//!   設定と listener をメモリに持っていて、ここからは止められない）。
//! - DB が無ければ作らずに失敗する（場所の違う新しい DB を「無効にした」と誤解させない）。
//! - 変えるのは `enabled` と、まだ保存されていないエンドポイントの選択だけ。証明書・信頼の
//!   一覧・API キーは触らない。
//! - 設定と監査の行は 1 つのトランザクションで書く。

use banto_core::BantoError;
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

/// CLI の `disable-opcua` の本体。排他と DB は、返る前に閉じて離す。
pub async fn run_disable_opcua(
    config: &crate::runtime::HubConfig,
) -> Result<DisabledOpcUa, BantoError> {
    let _lock = lock_profile_for_cli(config)?;
    require_db_file(&config.db_path)?;
    let pool = crate::db::init_db_with_registry(&config.db_path, &config.drivers.registry)
        .await
        .map_err(BantoError::from)?;
    let result = disable_opcua_and_audit_on(&pool).await;
    // Windows は開いた SQLite のファイルを握るので、排他を離す前に閉じる。
    pool.close().await;
    result
}

/// `init_db` は無い DB を新しく作るので、その前にファイルがあることを確かめる。
fn require_db_file(path: &str) -> Result<(), BantoError> {
    let problem = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => "ファイルではありません".to_owned(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => "ありません".to_owned(),
        Err(err) => format!("確かめられません（{err}）"),
    };
    Err(BantoError::Other(format!(
        "設定 DB が{problem}: {path}。場所（BANTO_HUB_ROOT・BANTO_HUB_PROFILE・BANTO_DB）を\
         確かめてください"
    )))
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
