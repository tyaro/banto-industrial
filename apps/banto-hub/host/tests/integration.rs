//! T0-1 の統合テスト: 実際の axum `Router`（`tower::ServiceExt::oneshot`
//! 経由）+ Modbus TCP シミュレータ（`banto_plc::modbus::simulator`）を使った
//! E2E。足場（`TempEnv`/`fast_options`/`wait_until`）は
//! `crates/banto-collect/tests/integration.rs` を流用している。

use banto_hub_core::db::Db;
use banto_hub_core::rest::user_session_lookup;
use banto_server::SessionValidation;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use axum::Router;
use banto_collect::{BackoffConfig, CollectorOptions};
use banto_hub_core::api_keys::ApiKeysService;
use banto_hub_core::audit::AuditLogService;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_hub_core::computed::{ComputedEngine, ServerTagStore};
use banto_hub_core::controller::{CollectionController, CollectionState, RunMode};
use banto_hub_core::db::init_db;
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::rest::api_router;
use banto_hub_core::settings::{
    HubSettingsExt, SettingsService, DEFAULT_PORT, DEFAULT_RETENTION_DAYS,
};
use banto_hub_core::users::UsersService;
use banto_plc::modbus::simulator::Simulator;
use banto_plc::slmp::address::SlmpDevice;
use banto_plc::slmp::simulator::Simulator as SlmpSimulator;
use banto_server::{AuthState, Identity};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService,
};
use banto_tstore::SystemClock;
use serde_json::Value;
use sqlx::SqlitePool;
use tokio::sync::broadcast;
use tower::ServiceExt;

mod common;
use common::TempEnv;

const CLIENT_HEADER: (&str, &str) = ("X-Banto-Client", "banto");

/// Temp-dir prefix passed to `TempEnv::new` - identifies this file's
/// directories among any left behind by a panicking test (see
/// `tests/common/mod.rs`'s module doc for why `TempEnv::drop`'s retry can't
/// always save a panicking test).
const TEMP_ENV_PREFIX: &str = "banto-hub-it";

/// Fast timings so the E2E tests finish quickly (mirrors
/// `banto-collect`'s own `fast_options`).
fn fast_options() -> CollectorOptions {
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
    }
}

fn conn_input(name: &str, port: u16) -> PlcConnectionInput {
    PlcConnectionInput {
        name: name.to_string(),
        protocol: "modbus-tcp".to_string(),
        host: "127.0.0.1".to_string(),
        port: port as i64,
        unit_id: 1,
        enabled: true,
        simulation: false,

        word_order: "low_high".to_string(),
        cpu_type: None,
        database: None,
        username: None,
        secrets: Default::default(),
        settings: None,
    }
}

/// I8 (2026-08-05, crates/banto-collect の SLMP 対応): the `"slmp"` twin of
/// [`conn_input`], used by [`e2e_read_slmp_via_rest_after_commit`].
fn slmp_conn_input(name: &str, port: u16) -> PlcConnectionInput {
    PlcConnectionInput {
        protocol: "slmp".to_string(),
        ..conn_input(name, port)
    }
}

fn group_input(name: &str, conn_id: i64, period_ms: i64) -> CollectionGroupInput {
    CollectionGroupInput {
        name: name.to_string(),
        plc_connection_id: conn_id,
        period_ms,
        enabled: true,
        default_writable: true,
        query_sql: None,
    }
}

fn tag_input(name: &str, group_id: i64, address: &str, data_type: &str) -> TagInput {
    TagInput {
        comment: None,
        name: name.to_string(),
        collection_group_id: group_id,
        address: address.to_string(),
        data_type: data_type.to_string(),
        string_length: None,
        string_encoding: "utf8".to_string(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: 0,
        enabled: true,
        writable: false,
        write_kind: None,
        tag_kind: "plc".to_string(),
        expression: None,
        retain: false,
        expected_revision: None,
    }
}

/// Poll `predicate` every 20ms until it returns true or `timeout` elapses.
async fn wait_until<F, Fut>(timeout: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if predicate().await {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Everything one E2E test needs: a logged-in admin token, the assembled
/// `Router`, the registry pool (to seed I1 rows directly, faster/less
/// verbose than round-tripping every fixture through REST), the
/// `CollectorManager` (to commit the catalog directly rather than only via a
/// CRUD write, per T0-1's "再構築" test case), and the owning `TempEnv`
/// (kept alive for the whole test via the return tuple).
struct TestApp {
    router: Router,
    token: String,
    pool: SqlitePool,
    manager: Arc<CollectorManager>,
    /// T2-2 (docs/hub/tag-server-design.md §6-5): the broker session directory
    /// `manager` was built with - exposed so a test can inspect broker-side
    /// state directly (e.g. `sessions.status_watch`) without going through
    /// REST, the way `e2e_slmp_session_survives_a_reapply_via_broker` below
    /// does.
    sessions: Arc<HubSessions>,
    /// 製品と同じ入口で収集を起こす（router には渡さない - これらの試験は
    /// わざとコントローラのゲートの無い router を使う）。
    controller: Arc<CollectionController>,
    _env: TempEnv,
}

// `tests/common/mod.rs`'s module doc ("Why `TestApp` also needs
// `shutdown_test_app`"): without this, the background collector tasks
// `manager` spawned stay alive past this test's scope and keep the
// registry `SqlitePool` connections they hold checked out, so
// `TempEnv::drop`'s retry can never succeed.
impl Drop for TestApp {
    fn drop(&mut self) {
        common::shutdown_test_app(&self.manager, &self.pool);
    }
}

impl TestApp {
    /// 登録の後に catalog を commit して、通常運転（`Configured`）で収集を
    /// 起こす（製品の「設定を保存 → 収集開始」と同じ順。収集中なら live apply）。
    /// 起動に失敗すると `start` は `Ok(Faulted)` を返すので、`Running` まで確かめる。
    async fn commit_and_start(&self) {
        self.controller
            .commit_catalog_and_apply_live()
            .await
            .expect("commit catalog after seeding");
        let status = self
            .controller
            .start(RunMode::Configured)
            .await
            .expect("収集を開始できる");
        assert_eq!(status.state, CollectionState::Running, "{status:?}");
    }
}

async fn test_app(label: &str) -> TestApp {
    let env = TempEnv::new(TEMP_ENV_PREFIX, label);
    let pool = init_db(env.registry_path()).await.expect("init_db");

    let users = UsersService::new(Db::Sqlite(pool.clone()));
    let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
    users
        .create_user(
            "testadmin",
            "password123",
            "管理者",
            banto_hub_core::users::Role::Admin,
        )
        .await
        .expect("setup_first_user");

    let verify_users = users.clone();
    let verify_users_lookup = users.clone();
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
        SessionValidation::lookup(user_session_lookup(verify_users_lookup)),
    );
    let token = auth
        .login("testadmin", "password123")
        .await
        .expect("admin login");

    let sessions = Arc::new(HubSessions::new(
        banto_broker::BackoffConfig::default(),
        common::hub_drivers(),
    ));
    let sim_registry = Arc::new(BrokerSimRegistry::new());
    let computed = Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new())));
    let manager = Arc::new(CollectorManager::new(
        pool.clone(),
        env.data_dir(),
        Arc::new(SystemClock),
        fast_options(),
        sessions.clone(),
        sim_registry,
        computed,
    ));
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&pool).await.unwrap())
        .await
        .expect("initial catalog commit");

    let (events_tx, _rx) = broadcast::channel(16);
    // T2-4: WriteControl always constructs disabled (docs/hub/tag-server-design.md
    // §6-6) - no persisted state to read for a fresh test DB either way.
    let write_control = Arc::new(banto_hub_core::write_control::WriteControl::new(false));
    let write_audit = banto_hub_core::write_audit::WriteAuditService::new(pool.clone());
    let mqtt = Arc::new(banto_hub_core::mqtt::MqttPublisher::new(manager.clone()));
    let api_keys = ApiKeysService::new(pool.clone());
    // T4: this file exercises T0/T1 REST/WS behaviour only (`tests/grpc.rs`
    // covers gRPC) - `api_router`'s T4 arguments (the REST/gRPC-shared
    // rate_limiter and `GrpcServer`) are still required, so construct them
    // without ever calling `apply` (never binds a port).
    let rate_limiter = Arc::new(tokio::sync::Mutex::new(
        banto_hub_core::write_rate::WriteRateLimiter::new(
            banto_hub_core::write_rate::WriteRateLimitConfig::default(),
        ),
    ));
    let grpc_service = banto_hub_core::grpc::GrpcService::new(
        manager.clone(),
        api_keys.clone(),
        audit.clone(),
        write_audit.clone(),
        write_control.clone(),
        rate_limiter.clone(),
        events_tx.clone(),
    );
    let grpc_server = Arc::new(banto_hub_core::grpc::GrpcServer::new(grpc_service));
    let settings = SettingsService::new(Db::Sqlite(pool.clone()));
    let local_admin = LocalAdminService::load(settings, users.clone(), auth.clone())
        .await
        .expect("LocalAdminService::load");
    local_admin
        .lock_down()
        .await
        .expect("lock_down the test environment");

    let router = api_router(
        users,
        audit,
        manager.plc_connections(),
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
        banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
    );

    let controller = Arc::new(CollectionController::new(manager.clone()));
    TestApp {
        router,
        token,
        pool,
        manager,
        sessions,
        controller,
        _env: env,
    }
}

async fn get_json(router: &Router, path: &str, token: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::get(path)
                .header("Authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// `POST`/`PUT` through the admin surface - needs both the bearer token AND
/// the `X-Banto-Client` CSRF header (unlike `/api/v1/*`).
async fn write_json(
    router: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {token}"))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

// ---------------------------------------------------------------------------
// 1. E2E 読み取り: シミュレータ -> レジストリ -> catalog commit -> /api/v1/values/{tag}
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_read_via_rest_after_commit() {
    let app = test_app("e2e-read").await;
    let sim = Simulator::start().await;
    sim.set_holding_register(0, 1234); // 40001

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "i16"))
        .await
        .unwrap();

    app.commit_and_start().await;

    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get("tag:1"))
                .map(|s| s.value)
                == Some(Some(1234.0))
        })
        .await,
        "collector should observe the simulator value"
    );

    let (status, json) =
        get_json(&app.router, "/api/v1/values/line1.fast.temp01", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["tag"], "line1.fast.temp01");
    assert_eq!(json["v"], 1234.0);
    assert_eq!(json["q"], "good");

    // The metadata view must select the collector even when the server store
    // contains a conflicting value for the same stable key.
    let collect = app.manager.current_values().unwrap();
    let map = app.manager.tag_map();
    let entry = map.get("line1.fast.temp01").unwrap();
    let store = ServerTagStore::new();
    store.set(&entry.tag_key, Some(-1.0), banto_collect::Quality::Bad, 1);
    let view = banto_hub_core::hub::read_current_view(entry, Some(&collect), &store, 0);
    assert_eq!(view.value, Some(1234.0));
    assert_eq!(view.source_time_ms, Some(view.timestamp_ms));
    assert!(view.quality_since_ms.is_some());
    let mut disabled = entry.clone();
    disabled.enabled = false;
    let view = banto_hub_core::hub::read_current_view(&disabled, Some(&collect), &store, 0);
    assert_eq!((view.source_time_ms, view.quality_since_ms), (None, None));
    let missing = banto_hub_core::hub::read_current_view(entry, None, &store, 0);
    assert_eq!(
        (missing.source_time_ms, missing.quality_since_ms),
        (None, None)
    );

    // Keep the last collector sample while stopping its feed, so its derived
    // Stale metadata can be checked through the hub without polling races.
    app.manager.shutdown().await;
    assert!(
        wait_until(Duration::from_secs(5), || async {
            collect.get(&entry.tag_key).unwrap().quality == banto_collect::Quality::Stale
        })
        .await
    );
    let stale = banto_hub_core::hub::read_current_view(entry, Some(&collect), &store, 0);
    assert_eq!(stale.quality, banto_collect::Quality::Stale);
    assert_eq!(stale.source_time_ms, Some(stale.timestamp_ms));
    assert_eq!(stale.quality_since_ms, Some(stale.timestamp_ms + 251));
    assert_eq!(
        banto_hub_core::hub::read_current_view(entry, Some(&collect), &store, 0),
        stale
    );

    sim.stop();
}

// ---------------------------------------------------------------------------
// 1a-2. T19 S2-b (UX-38, docs/hub/banto-hub-t19-design.md §3.4「親の削除は
//       『定義のみ・履歴は残す』」): カスケード削除しても banto-tstore の
//       実データは無傷 - このクレートは tags/collection_groups/
//       plc_connections の3テーブルしか触らない (banto-tags は
//       banto-tstore に依存しない、banto-tstore の lib.rs doc comment
//       「この crate が意図的に依存しないもの」節) ので構造的に保証される
//       はずだが、それを実データで固定するのがこのテスト。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_connection_with_tags_cascades_and_preserves_tstore_history() {
    let app = test_app("cascade-history").await;
    let sim = Simulator::start().await;
    sim.set_holding_register(0, 777); // 40001

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "i16"))
        .await
        .unwrap();

    app.commit_and_start().await;

    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get("tag:1"))
                .map(|s| s.value)
                == Some(Some(777.0))
        })
        .await,
        "collector should observe the simulator value before we delete its registry rows"
    );

    // Stop the collector so the sample is flushed to disk before we read the
    // tstore file directly, and so the DELETE below (which requires
    // collection to be `Stopped`) is applied immediately rather than queued.
    app.manager.shutdown().await;
    sim.stop();

    let data_dir = app._env.data_dir();
    let rows_before = read_all_group_rows(&data_dir).await;
    assert!(
        rows_before.iter().any(|r| r.values[0] == Some(777.0)),
        "a sample should already be on disk before the delete: {rows_before:?}"
    );

    // The connection has a group and a tag - the pre-UX-38 behavior would
    // reject this with a Validation error ("収集グループが1件あるため削除
    // できません"). It must now succeed and remove the connection, its
    // group, and its tag in one call.
    let (status, _json) = write_json(
        &app.router,
        "DELETE",
        &format!("/api/plc-connections/{}", conn.id),
        &app.token,
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    assert!(
        PlcConnectionService::new(app.pool.clone())
            .get(conn.id)
            .await
            .is_err(),
        "the connection definition should be gone"
    );
    assert!(
        CollectionGroupService::new(app.pool.clone())
            .get(group.id)
            .await
            .is_err(),
        "the group definition should be gone with its connection"
    );

    // The point of the test: the tstore file - a completely separate
    // storage engine that never heard about the DELETE - still has the
    // sample recorded before the registry rows were removed.
    let rows_after = read_all_group_rows(&data_dir).await;
    assert_eq!(
        rows_after.len(),
        rows_before.len(),
        "cascade-deleting the registry rows must not touch tstore history"
    );
    assert!(
        rows_after.iter().any(|r| r.values[0] == Some(777.0)),
        "the recorded sample must survive the cascade delete: {rows_after:?}"
    );
}

/// Read every row of the (single) collection group's data files in
/// `data_dir`, the same way `crates/banto-collect/tests/integration.rs`'s
/// helper of the same name does (all files, since tstore switches files per
/// local date and a run can cross midnight, #343).
async fn read_all_group_rows(data_dir: &std::path::Path) -> Vec<banto_tstore::Sample> {
    let files = banto_tstore::list_data_files(data_dir).expect("list files");
    assert!(!files.is_empty(), "expected at least one data file");
    let mut rows = Vec::new();
    for file in &files {
        let reader = banto_tstore::TsReader::open(&file.path)
            .await
            .expect("open reader");
        let group_key = reader.groups()[0].key.clone();
        rows.extend(
            reader
                .read_range(&group_key, 0, i64::MAX)
                .await
                .expect("read range"),
        );
    }
    rows.sort_by_key(|row| row.ptime_ms);
    rows
}

// ---------------------------------------------------------------------------
// 1b. E2E 読み取り (SLMP, I8): シミュレータ -> レジストリ -> catalog commit ->
//     /api/v1/values/{tag} - the SLMP twin of `e2e_read_via_rest_after_commit`,
//     proving banto-collect's SLMP wiring reaches all the way through the hub.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_read_slmp_via_rest_after_commit() {
    let app = test_app("e2e-read-slmp").await;
    let sim = SlmpSimulator::start().await;
    sim.set_word(SlmpDevice::D, 100, 4321);

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "i16"))
        .await
        .unwrap();

    app.commit_and_start().await;

    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get("tag:1"))
                .map(|s| s.value)
                == Some(Some(4321.0))
        })
        .await,
        "collector should observe the SLMP simulator value"
    );

    let (status, json) =
        get_json(&app.router, "/api/v1/values/line1.fast.temp01", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["tag"], "line1.fast.temp01");
    assert_eq!(json["v"], 4321.0);
    assert_eq!(json["q"], "good");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 1c. E2E ブローカーセッション維持 (T2-2, docs/hub/tag-server-design.md §6-5):
//     SLMP 接続の読み取りが banto-broker 経由であることと、catalog の commit を跨いでも
//     同じセッション（同じ broker タスク）が維持されることを検証する。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_slmp_session_survives_a_reapply_via_broker() {
    let app = test_app("e2e-slmp-broker-session").await;
    let sim = SlmpSimulator::start().await;
    sim.set_word(SlmpDevice::D, 100, 111);

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("t1", group.id, "D100", "u16"))
        .await
        .unwrap();

    app.commit_and_start().await;

    // The value is readable through REST - proof the read actually went
    // through the broker-backed `BrokerReadClient`
    // (`CollectorManager::apply_run`'s client factory routes every SLMP
    // connection through `banto_broker` - see hub.rs's doc comment).
    assert!(
        wait_until(Duration::from_secs(10), || async {
            let (status, body) =
                get_json(&app.router, "/api/v1/values/line1.fast.t1", &app.token).await;
            status == StatusCode::OK && body["v"] == 111.0
        })
        .await,
        "t1 should read 111 through the broker-backed SLMP session"
    );

    // Exactly one broker session exists for this connection.
    assert_eq!(app.sessions.connection_count(), 1);
    let mut status = app
        .sessions
        .status_watch(conn.id)
        .expect("a broker session should exist for this connection");
    status
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .expect("broker session should report Connected");

    // Simulate an unrelated registry edit (a second tag added to the SAME
    // connection's group) and commit again - the whole point of T2-2 is
    // that this must NOT reopen the SLMP session.
    sim.set_word(SlmpDevice::D, 102, 222);
    TagService::new(app.pool.clone())
        .create(tag_input("t2", group.id, "D102", "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;

    // Still exactly one broker session: `ensure_connection` reused the
    // existing task instead of spawning a second one for the same
    // connection id (`HubSessions`'s "Session sync policy" doc comment).
    assert_eq!(
        app.sessions.connection_count(),
        1,
        "the SLMP session must survive the catalog commit, not be reopened"
    );

    // Value continuity through the surviving session: both the pre-existing
    // tag and the newly-added one read correctly after the catalog commit.
    assert!(
        wait_until(Duration::from_secs(10), || async {
            let (s1, b1) = get_json(&app.router, "/api/v1/values/line1.fast.t1", &app.token).await;
            let (s2, b2) = get_json(&app.router, "/api/v1/values/line1.fast.t2", &app.token).await;
            s1 == StatusCode::OK && b1["v"] == 111.0 && s2 == StatusCode::OK && b2["v"] == 222.0
        })
        .await,
        "both tags should read correctly after the catalog commit - the session never dropped"
    );

    // `/api/v1/status` sources an SLMP connection's status from the broker
    // (rest.rs's `v1_status` doc comment) and reports it connected
    // throughout, matching the session continuity proven above.
    let (status_code, status_json) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status_code, StatusCode::OK);
    let entry = status_json["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == conn.id)
        .expect("connection should appear in /api/v1/status");
    assert_eq!(entry["status"], "connected");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 1d. 設定の変更で broker のセッションを張り直す（#790、R2b-3a-2 の後追い）:
//     再構築（`sync_broker_sessions_from`: resolve の changed → remove → ensure）を
//     通して、作り直したハンドルの指紋が新しい設定のものになり、シミュレータが
//     新しい接続を受けることを確かめる。
// ---------------------------------------------------------------------------

/// 保存済みの接続から、新しいセッションが持つはずの指紋を作る。
async fn expected_fingerprint(app: &TestApp, id: i64) -> Option<banto_broker::SettingsFingerprint> {
    let conn = PlcConnectionService::new(app.pool.clone())
        .get(id)
        .await
        .unwrap();
    app.sessions.dial_fingerprint(
        &conn.protocol,
        Some(&conn),
        &banto_tags::settings_to_api(&conn.settings),
    )
}

/// 今のハンドルの指紋。
fn live_fingerprint(app: &TestApp, id: i64) -> Option<banto_broker::SettingsFingerprint> {
    app.sessions
        .handle_for(id)
        .and_then(|h| h.settings_fingerprint())
}

/// シミュレータが `accepted` 本目の接続を受けるまで待つ（期限つき）。accept の件数は
/// シミュレータの別タスクが更新するので、クライアント側の Connected の直後に見ると
/// まだ数えられていないことがある。
async fn wait_accepted(sim: &Simulator, accepted: usize, why: &str) {
    assert!(
        wait_until(Duration::from_secs(10), || async {
            sim.connection_count() >= accepted
        })
        .await,
        "{why}: シミュレータが {accepted} 本目の接続を受けた（受けた接続 {}）",
        sim.connection_count()
    );
}

/// 再構築の後、ハンドルの指紋が保存済みの設定のものになり、シミュレータが
/// `accepted` 本目の接続を受けるまで待つ。前の指紋 `before` とは違うこと。
async fn assert_redialed(
    app: &TestApp,
    sim: &Simulator,
    id: i64,
    before: Option<banto_broker::SettingsFingerprint>,
    accepted: usize,
    why: &str,
) -> Option<banto_broker::SettingsFingerprint> {
    let want = expected_fingerprint(app, id).await;
    assert!(want.is_some(), "{why}");
    assert_ne!(want, before, "{why}: 設定が変われば指紋も変わる");
    assert!(
        wait_until(Duration::from_secs(10), || async {
            live_fingerprint(app, id) == want
        })
        .await,
        "{why}: 作り直したハンドルは新しい設定の指紋を持つ"
    );
    wait_accepted(sim, accepted, why).await;
    assert_eq!(
        app.sessions.connection_count(),
        1,
        "{why}: セッションは 1 本"
    );
    want
}

/// 収集するグループ（タグは無くてよい、`connections_with_collected_groups`）を作って
/// 再構築し、最初のセッションが接続するまで待つ。
async fn start_session(app: &TestApp, conn_id: i64) {
    CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    app.commit_and_start().await;
    app.sessions
        .status_watch(conn_id)
        .expect("a broker session")
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .expect("Connected");
}

/// 設定は同じで protocol だけ変える。保存の入口は protocol ごとに平らな欄から
/// `settings` を組み直す（modbus は `unit_id` を持ち slmp は持たない）ので、同じ
/// `settings` のまま protocol だけ違う行は列を直接書いて作る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_protocol_only_change_redials_the_broker_session_with_the_new_driver() {
    let app = test_app("redial-protocol").await;
    let sim = Simulator::start().await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let settings = serde_json::json!({ "host": "127.0.0.1", "port": sim.addr.port() }).to_string();
    let set_row = |protocol: &'static str| {
        let pool = app.pool.clone();
        let settings = settings.clone();
        async move {
            sqlx::query("UPDATE plc_connections SET protocol = ?, settings = ? WHERE id = ?")
                .bind(protocol)
                .bind(settings)
                .bind(conn.id)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    set_row("modbus-tcp").await;
    start_session(&app, conn.id).await;
    let first = live_fingerprint(&app, conn.id);
    assert_eq!(first, expected_fingerprint(&app, conn.id).await);
    wait_accepted(&sim, 1, "最初のセッション").await;
    assert_eq!(sim.connection_count(), 1);

    // 同じ設定の再構築は張り直さない。
    app.commit_and_start().await;
    assert_eq!(live_fingerprint(&app, conn.id), first);

    set_row("slmp").await;
    app.commit_and_start().await;
    assert_redialed(&app, &sim, conn.id, first, 2, "protocol だけの変更").await;
    sim.stop();
}

/// Modbus の `unit_id`、続けて `word_order` を変える（保存の入口を通す）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modbus_unit_id_or_word_order_change_redials_the_broker_session() {
    let app = test_app("redial-modbus").await;
    let sim = Simulator::start().await;
    let service = PlcConnectionService::new(app.pool.clone());
    let conn = service
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    start_session(&app, conn.id).await;
    let first = live_fingerprint(&app, conn.id);
    assert_eq!(first, expected_fingerprint(&app, conn.id).await);
    wait_accepted(&sim, 1, "最初のセッション").await;
    assert_eq!(sim.connection_count(), 1);

    let mut input = conn_input("line1", sim.addr.port());
    input.unit_id = 2;
    service.update(conn.id, input.clone()).await.unwrap();
    app.commit_and_start().await;
    let second = assert_redialed(&app, &sim, conn.id, first, 2, "unit_id の変更").await;

    input.word_order = "high_low".to_string();
    service.update(conn.id, input).await.unwrap();
    app.commit_and_start().await;
    assert_redialed(&app, &sim, conn.id, second, 3, "word_order の変更").await;
    sim.stop();
}

// ---------------------------------------------------------------------------
// 2. catalog: 外部名・address・安定ID・revision
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_exposes_external_name_address_and_stable_ids() {
    let app = test_app("catalog").await;
    let sim = Simulator::start().await;

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "i16"))
        .await
        .unwrap();
    app.commit_and_start().await;

    let (status, json) = get_json(&app.router, "/api/v1/tags", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    // `test_app()` already committed the still-empty registry (revision 1);
    // seeding the fixture and committing again here is a second generation.
    assert_eq!(json["revision"], 2);
    let tags = json["tags"].as_array().unwrap();
    assert_eq!(tags.len(), 1);
    let entry = &tags[0];
    assert_eq!(entry["external_name"], "line1.fast.temp01");
    assert_eq!(entry["address"], "40001");
    assert_eq!(entry["ids"], serde_json::json!([conn.id, group.id, tag.id]));
    assert_eq!(entry["enabled"], true);
    // T2-3 (docs/hub/tag-server-design.md §4/§6 item 1): catalog exposes
    // per-tag write opt-in - `tag_input()`'s fixture defaults to
    // `writable: false`, same pre-T2 behaviour as every other catalog field.
    assert_eq!(entry["writable"], false);

    sim.stop();
}

// ---------------------------------------------------------------------------
// 3. 未定義タグ 404 / 未収集(無効)タグは bad
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undefined_tag_is_404_and_disabled_tag_reads_bad() {
    let app = test_app("undefined-disabled").await;
    let sim = Simulator::start().await;

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    let mut disabled = tag_input("offline", group.id, "40002", "i16");
    disabled.enabled = false;
    TagService::new(app.pool.clone())
        .create(disabled)
        .await
        .unwrap();
    app.commit_and_start().await;

    let (status, _json) = get_json(&app.router, "/api/v1/values/nope.nope.nope", &app.token).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, json) =
        get_json(&app.router, "/api/v1/values/line1.fast.offline", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["q"], "bad");
    assert!(json["v"].is_null());

    sim.stop();
}

// ---------------------------------------------------------------------------
// 4. CRUD 経由の再構築: revision 増加、新タグが catalog に出る
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creating_a_tag_via_rest_bumps_revision_and_appears_in_catalog() {
    let app = test_app("crud-commit").await;
    let sim = Simulator::start().await;

    let (status, conn_json) = write_json(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.token,
        serde_json::json!({ "protocol": "modbus-tcp", "name": "line1", "settings": { "host": "127.0.0.1", "port": sim.addr.port() } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conn_json:?}");
    let conn_id = conn_json["id"].as_i64().unwrap();

    let (status, before) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    let revision_after_connection = before["revision"].as_u64().unwrap();
    assert!(revision_after_connection >= 1);

    let (status, group_json) = write_json(
        &app.router,
        "POST",
        "/api/collection-groups",
        &app.token,
        serde_json::json!({ "name": "fast", "plcConnectionId": conn_id, "periodMs": 100 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group_json:?}");
    let group_id = group_json["id"].as_i64().unwrap();

    let (status, tag_json) = write_json(
        &app.router,
        "POST",
        "/api/tags",
        &app.token,
        serde_json::json!({
            "name": "temp01",
            "collectionGroupId": group_id,
            "address": "40001",
            "dataType": "i16",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tag_json:?}");

    let (status, after) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    let revision_after_tag = after["revision"].as_u64().unwrap();
    assert!(
        revision_after_tag > revision_after_connection,
        "creating the tag (which makes the group collectible) should bump revision again"
    );

    let (status, tags) = get_json(&app.router, "/api/v1/tags", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&str> = tags["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["external_name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"line1.fast.temp01"));

    sim.stop();
}

// ---------------------------------------------------------------------------
// 4b. T2-3: writable フラグの REST 経由の作成・catalog 反映・既存ペイロード互換
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creating_a_tag_with_writable_true_appears_writable_in_catalog() {
    let app = test_app("crud-writable").await;
    let sim = Simulator::start().await;

    let (_, conn_json) = write_json(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.token,
        serde_json::json!({ "protocol": "modbus-tcp", "name": "line1", "settings": { "host": "127.0.0.1", "port": sim.addr.port() } }),
    )
    .await;
    let conn_id = conn_json["id"].as_i64().unwrap();

    let (_, group_json) = write_json(
        &app.router,
        "POST",
        "/api/collection-groups",
        &app.token,
        serde_json::json!({ "name": "fast", "plcConnectionId": conn_id, "periodMs": 100 }),
    )
    .await;
    let group_id = group_json["id"].as_i64().unwrap();

    // Explicit `"writable": true` - the opt-in this endpoint's `TagPayload`
    // added in T2-3 (design §6 item 1/§10-2).
    let (status, tag_json) = write_json(
        &app.router,
        "POST",
        "/api/tags",
        &app.token,
        serde_json::json!({
            "name": "setpoint01",
            "collectionGroupId": group_id,
            "address": "40001",
            "dataType": "i16",
            "writable": true,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tag_json:?}");
    assert_eq!(tag_json["writable"], true);

    let (status, tags) = get_json(&app.router, "/api/v1/tags", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    let entry = tags["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["external_name"] == "line1.fast.setpoint01")
        .expect("the writable tag should appear in the catalog");
    assert_eq!(
        entry["writable"], true,
        "catalog should surface the writable flag (design §4)"
    );

    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creating_a_tag_with_a_pre_t2_payload_still_works_and_defaults_writable_to_false() {
    let app = test_app("crud-legacy-payload").await;
    let sim = Simulator::start().await;

    let (_, conn_json) = write_json(
        &app.router,
        "POST",
        "/api/plc-connections",
        &app.token,
        serde_json::json!({ "protocol": "modbus-tcp", "name": "line1", "settings": { "host": "127.0.0.1", "port": sim.addr.port() } }),
    )
    .await;
    let conn_id = conn_json["id"].as_i64().unwrap();

    let (_, group_json) = write_json(
        &app.router,
        "POST",
        "/api/collection-groups",
        &app.token,
        serde_json::json!({ "name": "fast", "plcConnectionId": conn_id, "periodMs": 100 }),
    )
    .await;
    let group_id = group_json["id"].as_i64().unwrap();

    // Design §10-2: "既存の API クライアントのペイロードは無変更で通る" - no
    // `writable`/`tagKind`/`expression`/`retain` field at all, exactly what a
    // pre-T2-3 client still sends.
    let (status, tag_json) = write_json(
        &app.router,
        "POST",
        "/api/tags",
        &app.token,
        serde_json::json!({
            "name": "temp01",
            "collectionGroupId": group_id,
            "address": "40001",
            "dataType": "i16",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tag_json:?}");
    assert_eq!(tag_json["writable"], false);
    assert_eq!(tag_json["tagKind"], "plc");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 5. 不正構成で旧構成維持: last_error が /api/v1/status に出る + 旧タグは読める
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_config_keeps_the_old_collector_and_surfaces_last_config_error() {
    let app = test_app("invalid-config").await;
    let sim = Simulator::start().await;
    sim.set_holding_register(0, 777); // 40001

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("good_tag", group.id, "40001", "i16"))
        .await
        .unwrap();
    app.commit_and_start().await;

    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get("tag:1"))
                .map(|s| s.value)
                == Some(Some(777.0))
        })
        .await,
        "good_tag should read its value before the bad catalog commit"
    );
    let (status, before) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    let revision_before = before["revision"].as_u64().unwrap();

    // "99999" has an unknown Modbus area prefix - passes banto-tags'
    // non-empty-only validation but fails at `build_config` time (same
    // fixture `banto-collect`'s own `invalid_address_is_a_config_error`
    // test uses).
    TagService::new(app.pool.clone())
        .create(tag_input("bad_tag", group.id, "99999", "i16"))
        .await
        .unwrap();
    let err = app
        .controller
        .commit_catalog_and_apply_live()
        .await
        .expect_err("an unparsable address should fail the catalog commit");
    assert!(!err.is_empty());

    let (status, after) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["revision"].as_u64().unwrap(), revision_before);
    assert!(!after["last_config_error"].is_null());

    // The old collector (with only good_tag) must still be running and
    // readable through REST.
    //
    // Bound-wait before the hard assert (H7 ⑤, same pattern as 2a96f20):
    // quality is derived at *read* time as period(100ms) x
    // STALE_PERIOD_FACTOR(2.5) = 250ms of grace (`banto_collect::current`),
    // not pushed by the collector. The old collector's own polling task was
    // never touched by the rejected catalog commit above (it keeps running
    // unchanged), but on a busy CI runner its scheduling can still lag past
    // that 250ms grace window between the failed catalog commit and this
    // read, making good_tag transiently look "stale" even though the
    // collector never actually stopped. We only care that good_tag is (or
    // promptly becomes) good/777 again, not the exact timing, so absorb the
    // scheduling jitter with a bound-wait immediately before the existing
    // hard assertions rather than weakening them.
    assert!(
        wait_until(Duration::from_secs(8), || async {
            let (s, v) = get_json(
                &app.router,
                "/api/v1/values/line1.fast.good_tag",
                &app.token,
            )
            .await;
            s == StatusCode::OK && v["v"] == 777.0 && v["q"] == "good"
        })
        .await,
        "good_tag should remain/become good after the rejected catalog commit, even under scheduling jitter"
    );
    let (status, value) = get_json(
        &app.router,
        "/api/v1/values/line1.fast.good_tag",
        &app.token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["v"], 777.0);
    assert_eq!(value["q"], "good");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 6. settings の既定値
// ---------------------------------------------------------------------------

// `tests/common/mod.rs`'s module doc: `TempEnv::drop`'s retry needs a
// multi-thread runtime, so - unlike most standalone `#[tokio::test]`
// functions that don't touch a `TempEnv` - this one can't use the bare
// single-threaded default.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_defaults_are_port_8722_and_retention_7_days() {
    let env = TempEnv::new(TEMP_ENV_PREFIX, "settings-defaults");
    let pool = init_db(env.registry_path()).await.expect("init_db");
    let settings = SettingsService::new(Db::Sqlite(pool));

    assert_eq!(DEFAULT_PORT, 8722);
    assert_eq!(DEFAULT_RETENTION_DAYS, 7);

    let server = settings.hub_server_config().await.unwrap();
    assert_eq!(server.port, DEFAULT_PORT);
    assert_eq!(server.bind, "127.0.0.1");

    let store = settings.store_config().await.unwrap();
    assert_eq!(store.retention_days, Some(DEFAULT_RETENTION_DAYS));
    assert_eq!(store.data_dir, "./data");
}

// ---------------------------------------------------------------------------
// T19 S3-b（docs/hub/banto-hub-t19-design.md §3.9、UX-46「サーバー状態の拡充」）:
// `GET /api/v1/status` の `system`（CPU%・メモリ）がもっともらしい値で
// 載ることを確認する。CPU% は初回サンプルで 0 になりうる
// （`crate::system_info::SystemInfoSampler`のモジュール doc comment参照）
// ため `>= 0.0` のみを検証し、メモリはプロセス RSS・ホスト使用/総量が
// いずれも正の値で、使用量が総量を超えないことを確認する。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_reports_plausible_system_cpu_and_memory() {
    let app = test_app("status-system-info").await;

    let (status_code, status_json) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status_code, StatusCode::OK);

    let system = &status_json["system"];
    let cpu_percent = system["cpu_percent"].as_f64().expect("cpu_percent");
    assert!(cpu_percent >= 0.0, "cpu_percent must not be negative");

    let process_memory_bytes = system["process_memory_bytes"]
        .as_u64()
        .expect("process_memory_bytes");
    assert!(
        process_memory_bytes > 0,
        "this process's own RSS should be non-zero"
    );

    let host_used = system["host_memory_used_bytes"]
        .as_u64()
        .expect("host_memory_used_bytes");
    let host_total = system["host_memory_total_bytes"]
        .as_u64()
        .expect("host_memory_total_bytes");
    assert!(host_total > 0, "host total memory should be non-zero");
    assert!(
        host_used <= host_total,
        "host used memory ({host_used}) must not exceed total ({host_total})"
    );
}

// ---------------------------------------------------------------------------
// #337 (2026-09-08): Modbus TCP 接続は収集中も**ソケット1本**しか使わない。
//
// 顛末: #131 で Modbus TCP の書き込み/ステータスが broker セッション経由に
// なった一方、*収集読み取り*だけは banto-collect の直結 `ModbusTcpClient`
// のままだったため、収集を開始した Modbus 接続は「broker セッション1本 +
// 収集用の直結1本」の**2本**を張っていた。「多くの Modbus TCP サーバは
// 同時接続を許す」という当時の前提は、許さない機器では機能不全になる:
// オムロン KM-D1-ETN 電力量モニタ（マニュアル KANC-718B 12-1）は1対1接続
// しか受け付けず、実機では broker セッションが先に張られたまま12秒無通信で
// 居座り、収集用の2本目が即切断され、以後1秒ごとに再接続→即切断を繰り返して
// 全タグが Bad のままになった（TCP プロキシで観測）。
//
// 修正（案1、2026-09-08 オーナー決定、docs/hub/tag-server-design.md §6-5）は
// Modbus の収集読み取りも SLMP と同様 broker セッションへ相乗りさせること。
// このテストはその結果を固定する: 「収集が実際に成立している（値が Good で
// 取れている）状態で、シミュレータが受理した接続は累計1本だけ」。値が取れる
// ところまで待つのが重要 - 接続0本でも「1本より少ない」は成立してしまうので、
// 「収集が成立したうえで1本」でなければ回帰を捕まえられない。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn modbus_collection_uses_exactly_one_socket() {
    let app = test_app("modbus-single-socket").await;
    let sim = Simulator::start().await;
    sim.set_holding_register(0, 4321); // 40001

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "i16"))
        .await
        .unwrap();

    app.commit_and_start().await;

    // 収集が実際に成立していること（= 少なくとも1本は張られ、読めている）。
    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get("tag:1"))
                .map(|s| s.value)
                == Some(Some(4321.0))
        })
        .await,
        "collector should observe the simulator value through the broker session"
    );

    // broker セッションもこの接続について確かに1本張られている（=「収集用
    // 1本だけで、broker が張っていない」という別の壊れ方でも通ってしまう
    // ことを防ぐ）。
    assert_eq!(
        app.sessions.connection_count(),
        1,
        "the Modbus connection should have exactly one broker session"
    );

    // 本命: シミュレータが受理した接続の累計が1本。修正前はここが 2 になる
    // （broker セッション + 収集用の直結クライアント）。
    assert_eq!(
        sim.connection_count(),
        1,
        "a collecting Modbus connection must occupy exactly one socket (#337)"
    );

    sim.stop();
}

// ---------------------------------------------------------------------------
// #344 (2026-09-15): PLC 到達不能の間、`collect_events` はフラップしない。
//
// 症状（v0.2.0-alpha.7、実機で抜線して実測）: 到達不能の間、接続ごとに毎秒
// `plc_reconnected` と `plc_disconnected` が1組ずつ積まれ続けた（2接続で
// 60秒に220件 ≒ 13,000件/時）。原因は `broker_glue::BrokerReadClient::connect`
// が broker セッションの実状態を見ずに常に即 `Ok` を返していたこと -
// 収集ティックの `read_batch` が broker の `Disconnected` で落ちる →
// `plc_disconnected` → 直後の再接続が無条件に成功 → `plc_reconnected` →
// 次のティックでまた失敗、の繰り返し。broker 自身の再接続（12〜15秒間隔）
// とは無関係の、収集周期ぴったりのフラップだった。
//
// 修正後に固定すべき事実はこの3つで、どれか1つでも欠けると回帰を見逃す:
//   (a) 断のあいだ `plc_disconnected` はちょうど1件（継続は再記録しない）
//   (b) 断のあいだ `plc_reconnected` は0件（復帰していないのだから）
//   (c) 実際に復帰したら `plc_reconnected` がちょうど1件で、値が Good に戻る
// シミュレータを**同じポートで**再起動するのが (c) の肝 - 別ポートでは
// 「PLC が戻ってきた」ことにならない（`Simulator::start_on` はこのために
// 追加した）。
// ---------------------------------------------------------------------------

/// `collect_events` に積まれた `kind` の件数。
async fn count_collect_events(pool: &SqlitePool, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM collect_events WHERE kind = ?")
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plc_events_do_not_flap_while_the_plc_is_unreachable() {
    let app = test_app("344-event-flap").await;
    let sim = Simulator::start().await;
    let plc_addr = sim.addr;
    sim.set_holding_register(0, 4321); // 40001

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input("line1", plc_addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40001", "i16"))
        .await
        .unwrap();

    app.commit_and_start().await;

    let good = || async {
        app.manager
            .current_values()
            .and_then(|c| c.get("tag:1"))
            .map(|s| (s.value, s.quality))
            == Some((Some(4321.0), banto_collect::Quality::Good))
    };
    assert!(
        wait_until(Duration::from_secs(10), good).await,
        "collection should be running and Good before the outage"
    );

    // --- 断: PLC を落とす（listener も既存ソケットも切る） -------------------
    sim.stop();

    assert!(
        wait_until(Duration::from_secs(5), || async {
            count_collect_events(&app.pool, "plc_disconnected").await >= 1
        })
        .await,
        "the outage should be recorded as plc_disconnected"
    );

    let collect = app.manager.current_values().unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || async {
            collect.get("tag:1").unwrap().quality == banto_collect::Quality::Bad
        })
        .await
    );
    let map = app.manager.tag_map();
    let entry = map.get("line1.fast.temp01").unwrap();
    let store = ServerTagStore::new();
    let bad = banto_hub_core::hub::read_current_view(entry, Some(&collect), &store, 0);
    assert!(bad.source_time_ms.is_some());
    assert!(bad.quality_since_ms.is_some());

    // (a)/(b): 5秒以上そのまま放置しても、増えるのは「何も」であること。
    // 修正前はこの5秒（周期100ms）で50組前後積み上がっていた。
    tokio::time::sleep(Duration::from_secs(5)).await;
    let later_bad = banto_hub_core::hub::read_current_view(entry, Some(&collect), &store, 0);
    assert_eq!(later_bad.source_time_ms, bad.source_time_ms);
    assert_eq!(later_bad.quality_since_ms, bad.quality_since_ms);
    assert!(later_bad.timestamp_ms > bad.timestamp_ms);
    assert_eq!(
        count_collect_events(&app.pool, "plc_disconnected").await,
        1,
        "one outage must stay exactly one plc_disconnected, however many ticks \
         fail inside it (#344)"
    );
    assert_eq!(
        count_collect_events(&app.pool, "plc_reconnected").await,
        0,
        "nothing has reconnected - the PLC is still down (#344)"
    );

    // `/api/v1/status` は broker の答え（= 物理セッションは再接続待ち）。
    let (status_code, status_json) = get_json(&app.router, "/api/v1/status", &app.token).await;
    assert_eq!(status_code, StatusCode::OK);
    let entry = status_json["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == conn.id)
        .expect("connection should appear in /api/v1/status")
        .clone();
    assert_eq!(
        entry["status"], "reconnecting",
        "the broker should report the session as reconnecting while the PLC is down"
    );

    // --- 復帰: 同じポートで PLC を戻す -------------------------------------
    // `stop()` が切ったソケットが短時間ポートを掴んでいることがあるので、
    // 束の間の AddrInUse は再試行で越える（`Simulator::start_on` の doc 参照）。
    let sim = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match Simulator::start_on(plc_addr).await {
                Ok(sim) => break sim,
                Err(err) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "could not re-bind the simulator on {plc_addr}: {err}"
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    };
    sim.set_holding_register(0, 4321);

    // (c): broker のバックオフ（1s → 30s）を待ち切ったうえで、ちょうど1件。
    assert!(
        wait_until(Duration::from_secs(60), || async {
            count_collect_events(&app.pool, "plc_reconnected").await >= 1
        })
        .await,
        "the collector should report exactly one plc_reconnected once the PLC is back"
    );
    assert!(
        wait_until(Duration::from_secs(10), good).await,
        "values should be Good again after the reconnect"
    );
    assert_eq!(
        count_collect_events(&app.pool, "plc_reconnected").await,
        1,
        "the recovery must be announced exactly once (#344)"
    );
    assert_eq!(
        count_collect_events(&app.pool, "plc_disconnected").await,
        1,
        "the whole outage was still one disconnect (#344)"
    );

    sim.stop();
}
