//! 本物の Hub をプロセス内に立てる試験の共通の手順（tests/hub_integration.rs と
//! tests/e2e_plc_sim.rs が使う。設計 §10 の注「Hub の結合の試験は最小に」）。
//!
//! `banto_hub_core::rest::api_router` を `banto_server::start` で立てる（Hub のサイドカーの
//! `tests/sidecar.rs` と同じ立て方）。収集の周期・再接続は試験向けに短くする。
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use banto_collect::{BackoffConfig, CollectorOptions};
use banto_hub_core::api_keys::ApiKeysService;
use banto_hub_core::audit::AuditLogService;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubDrivers, HubSessions};
use banto_hub_core::computed::{ComputedEngine, ServerTagStore};
use banto_hub_core::db::{init_db, Db};
use banto_hub_core::grpc::{GrpcServer, GrpcService};
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::rest::{api_router, user_session_lookup};
use banto_hub_core::settings::SettingsService;
use banto_hub_core::users::UsersService;
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::WriteControl;
use banto_hub_core::write_rate::{WriteRateLimitConfig, WriteRateLimiter};
use banto_server::{AuthState, Identity, ServerConfig, SessionValidation};
use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
use tokio::sync::broadcast;

pub struct TestHub {
    pub server: banto_server::RunningServer,
    pub manager: Arc<CollectorManager>,
    pub pool: sqlx::SqlitePool,
    /// 設置ごとの id（`GET /api/v1/status` の `hub_id`）。
    pub hub_id: String,
    /// `read` の API キー（警報サーバーの `[hub]` の `api_key`）。
    pub api_key: String,
    _dir: tempfile::TempDir,
}

impl TestHub {
    pub fn url(&self) -> String {
        format!("http://{}", self.server.local_addr())
    }

    pub async fn shutdown(self) {
        self.server.stop().await;
        self.manager.shutdown().await;
        self.pool.close().await;
    }
}

/// 本物の Hub を一時のフォルダとポート 0 で立てる。`drivers` は PLC のドライバ
/// （PLC 無しなら `HubDrivers::none()`、模擬 PLC につなぐなら組み込みのドライバ）。
pub async fn test_hub(drivers: HubDrivers) -> TestHub {
    let dir = tempfile::Builder::new()
        .prefix("banto-alarm-server-hub-it-")
        .tempdir()
        .unwrap();
    let pool = init_db(dir.path().join("registry.sqlite3")).await.unwrap();
    let users = UsersService::new(Db::Sqlite(pool.clone()));
    let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
    let verify_users = users.clone();
    let auth = AuthState::new(
        move |u: String, p: String| {
            let users = verify_users.clone();
            Box::pin(async move {
                match users.verify(&u, &p).await {
                    Ok(Some(identity)) => Some(Identity {
                        id: identity.username,
                        name: identity.display_name,
                        role: identity.role.to_string(),
                        account_id: None,
                    }),
                    _ => None,
                }
            })
        },
        SessionValidation::lookup(user_session_lookup(users.clone())),
    );
    let sessions = Arc::new(HubSessions::new(
        banto_broker::BackoffConfig::default(),
        drivers,
    ));
    let manager = Arc::new(CollectorManager::new(
        pool.clone(),
        dir.path().join("data"),
        Arc::new(banto_tstore::SystemClock),
        CollectorOptions {
            backoff: BackoffConfig {
                base: Duration::from_millis(20),
                max: Duration::from_millis(100),
            },
            connect_timeout: Duration::from_millis(500),
            response_timeout: Duration::from_millis(500),
            writer_options: banto_tstore::WriterOptions {
                max_buffered_rows: 1,
                flush_interval_ms: 0,
            },
        },
        sessions,
        Arc::new(BrokerSimRegistry::new()),
        Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new()))),
    ));
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&pool).await.unwrap())
        .await
        .unwrap();
    let hub_id = manager.hub_id().await.unwrap().to_owned();

    let (events_tx, _rx) = broadcast::channel(16);
    let write_control = Arc::new(WriteControl::new(false));
    let write_audit = WriteAuditService::new(pool.clone());
    let mqtt = Arc::new(banto_hub_core::mqtt::MqttPublisher::new(manager.clone()));
    let api_keys = ApiKeysService::new(pool.clone());
    let api_key = api_keys
        .issue("alarm-server-it", vec!["read".into()], None)
        .await
        .unwrap()
        .key;
    let rate_limiter = Arc::new(tokio::sync::Mutex::new(WriteRateLimiter::new(
        WriteRateLimitConfig::default(),
    )));
    let grpc_server = Arc::new(GrpcServer::new(GrpcService::new(
        manager.clone(),
        api_keys.clone(),
        audit.clone(),
        write_audit.clone(),
        write_control.clone(),
        rate_limiter.clone(),
        events_tx.clone(),
    )));
    let local_admin = LocalAdminService::load(
        SettingsService::new(Db::Sqlite(pool.clone())),
        users.clone(),
        auth.clone(),
    )
    .await
    .unwrap();
    let router = api_router(
        users,
        audit,
        PlcConnectionService::new(pool.clone()),
        CollectionGroupService::new(pool.clone()),
        TagService::new(pool.clone()),
        api_keys,
        manager.clone(),
        auth,
        local_admin,
        events_tx,
        write_control,
        write_audit,
        mqtt,
        grpc_server,
        rate_limiter,
        // 実運用の `default` プロファイルを名乗らない。
        format!("alarm-server-it-{}", std::process::id()),
    );
    let server = banto_server::start(
        ServerConfig {
            bind: "127.0.0.1".into(),
            port: 0,
        },
        router,
    )
    .await
    .unwrap();
    TestHub {
        server,
        manager,
        pool,
        hub_id,
        api_key,
        _dir: dir,
    }
}
