//! Hub を立てる結合の試験（P3b、1 本だけ。設計 §10 の注「Hub の結合の試験は最小に」）。
//!
//! 本物の Hub（`banto_hub_core::rest::api_router` を `banto_server::start` で立てる。Hub の
//! サイドカーの `tests/sidecar.rs` と同じ立て方。PLC は無し）に、警報サーバーが
//! `banto-tagclient` で実際に購読し、`GET /api/v1/status` の `hub_id` を照合することを
//! 確かめる。定義のタグは Hub に無いので購読は `Unbound` になり、condition は未解決
//! （値の発報・復帰・通信断は tests/hub.rs が口を差し替えて確かめる）。
//!
//! 1. 設定の `hub_id` が Hub と同じ → 判定する（Engine は動作中、`hub_id_matches: true`）。
//! 2. 違う → 判定しない（Engine 単位の評価不能 `hub_mismatch`）。

use std::sync::Arc;
use std::time::Duration;

use banto_alarm_server_core::api::{EngineState, UnavailableReason};
use banto_alarm_server_core::config::HubConfig;
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::{start, Config, RunningServer};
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

struct TestHub {
    server: banto_server::RunningServer,
    manager: Arc<CollectorManager>,
    pool: sqlx::SqlitePool,
    hub_id: String,
    api_key: String,
    _dir: tempfile::TempDir,
}

impl TestHub {
    fn url(&self) -> String {
        format!("http://{}", self.server.local_addr())
    }

    async fn shutdown(self) {
        self.server.stop().await;
        self.manager.shutdown().await;
        self.pool.close().await;
    }
}

async fn test_hub() -> TestHub {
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
        HubDrivers::none(),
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

async fn alarm_server(hub: &TestHub, dir: &std::path::Path, hub_id: &str) -> RunningServer {
    definitions::seed(
        dir,
        hub_id,
        "project-a",
        1,
        &serde_json::json!([{
            "id": "alarm-1", "name": "alarm-1", "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": "Line1.Missing.Fault", "activeWhen": true },
            "ackMode": "manual",
        }]),
    )
    .await
    .unwrap();
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some(hub_id.to_owned());
    config.hub = Some(HubConfig {
        url: hub.url(),
        api_key: hub.api_key.clone(),
        tls_pinned_certs: Vec::new(),
    });
    start(config).await.unwrap()
}

async fn wait_for(server: &RunningServer, what: &str, check: impl Fn(&RunningServer) -> bool) {
    for _ in 0..500 {
        if check(server) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "{what} にならない: engine {:?}, hub {:?}",
        server.engine_status(),
        server.hub_status()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn it_subscribes_to_a_real_hub_and_checks_the_hub_id() {
    let hub = test_hub().await;
    let dir = tempfile::tempdir().unwrap();

    let server = alarm_server(&hub, dir.path(), &hub.hub_id).await;
    wait_for(&server, "同じ Hub で動作中", |s| {
        s.engine_status().state == EngineState::Running
            && s.hub_status()
                .is_some_and(|h| h.hub_id_matches == Some(true))
    })
    .await;
    let status = server.hub_status().unwrap();
    assert_eq!(status.observed_hub_id.as_deref(), Some(hub.hub_id.as_str()));
    assert_eq!(status.connection, "unbound", "定義のタグは Hub に無い");
    server.shutdown().await.unwrap();

    let server = alarm_server(&hub, dir.path(), "00000000-0000-4000-8000-000000000000").await;
    wait_for(&server, "別の Hub", |s| {
        s.engine_status().reason == Some(UnavailableReason::HubMismatch)
    })
    .await;
    assert_eq!(server.hub_status().unwrap().hub_id_matches, Some(false));
    server.shutdown().await.unwrap();

    hub.shutdown().await;
}
