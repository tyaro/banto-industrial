//! T2-4 の統合テスト（docs/hub/tag-server-design.md §6 全体）: `banto-plc-write`
//! の読み書き両対応シミュレータ + `banto-broker` 経由での
//! `POST /api/v1/values/{tag}` 安全ゲート一式の E2E。
//!
//! `tests/integration.rs`/`tests/stream.rs` と同じ理由（各 `tests/*.rs` は
//! 独立したクレートとしてコンパイルされ、private helper を共有できない）で
//! `fast_options`/`wait_until` 相当をこのファイル内に複製している。
//! `TempEnv` は `tests/common/mod.rs` に集約済み（2026-08-08、テスト一時
//! ディレクトリリークの根治）。
//!
//! テスト構成（実装指示 §6 のテスト計画1〜4に対応。5「再起動安全」は
//! `banto_hub_core::write_control` 自身の単体テスト
//! （`a_new_write_control_from_a_persisted_enabled_state_is_disabled` 等）で
//! 既に確認済みなのでここでは重複させない）:
//! 1. E2E ハッピーパス
//! 2. ゲート網羅
//! 3. レート制限（タグ毎・全体）
//! 4. log-before-write（成功/失敗）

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
use banto_hub_core::audit_spool;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_hub_core::computed::{ComputedEngine, ServerTagStore};
use banto_hub_core::controller::{CollectionController, CollectionState, RunMode};
use banto_hub_core::db::init_db;
use banto_hub_core::grpc::{GrpcServer, GrpcService};
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::rest::api_router;
use banto_hub_core::settings::SettingsService;
use banto_hub_core::users::UsersService;
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::{self, WriteControl};
use banto_plc::slmp::address::SlmpDevice;
use banto_plc_write::slmp::simulator::Simulator;
use banto_server::{AuthState, Identity};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService,
};
use banto_tstore::SystemClock;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::broadcast;
use tower::ServiceExt;

mod common;
#[path = "write/opcua_client.rs"]
mod opcua_client;
use common::TempEnv;

const CLIENT_HEADER: (&str, &str) = ("X-Banto-Client", "banto");

/// Temp-dir prefix passed to `TempEnv::new` (see `tests/common/mod.rs`).
const TEMP_ENV_PREFIX: &str = "banto-hub-write-it";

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

fn slmp_conn_input(name: &str, port: u16) -> PlcConnectionInput {
    PlcConnectionInput {
        name: name.to_string(),
        protocol: "slmp".to_string(),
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

fn modbus_conn_input(name: &str, port: u16) -> PlcConnectionInput {
    PlcConnectionInput {
        protocol: "modbus-tcp".to_string(),
        ..slmp_conn_input(name, port)
    }
}

fn group_input(name: &str, conn_id: i64, period_ms: i64) -> CollectionGroupInput {
    CollectionGroupInput {
        name: name.to_string(),
        plc_connection_id: conn_id,
        period_ms,
        enabled: true,
        writable: true,
        query_sql: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn tag_input(
    name: &str,
    group_id: i64,
    address: &str,
    data_type: &str,
    writable: bool,
    enabled: bool,
) -> TagInput {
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
        enabled,
        writable: Some(writable),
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

struct TestApp {
    /// #945 のレビュー: 拒否の監査を読む前に `flush` で待つため。
    write_audit: WriteAuditService,
    router: Router,
    admin_token: String,
    pool: SqlitePool,
    manager: Arc<CollectorManager>,
    write_control: Arc<WriteControl>,
    /// #131 (2026-09-01): the SAME `Arc` `manager`'s internals hold - needed
    /// so a test can reach `HubSessions::write_handle_for` directly, the way
    /// `tests/t15_write_peek.rs`/`tests/t9_simulation.rs` already do, to
    /// exercise the broker session below `write_path::execute_write`'s own
    /// gates.
    sessions: Arc<HubSessions>,
    /// #433: `write_control` の状態ファイル（`env.data_dir()` の中）。
    state_file: std::path::PathBuf,
    /// #437: the audit service the router uses (with the spool).
    audit: AuditLogService,
    /// #437: the data dir (the spool lives in it).
    data_dir: std::path::PathBuf,
    /// 製品と同じ入口で収集を起こす（router には渡さない - これらの試験は
    /// わざとコントローラのゲートの無い router を使う）。
    controller: Arc<CollectionController>,
    _env: TempEnv,
}

// See `tests/common/mod.rs`'s module doc ("Why `TestApp` also needs
// `shutdown_test_app`") for why this is required, not optional.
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

    /// 収集開始の直後は PLC への接続がまだのことがあり、その間の書込みは 502 に
    /// なる。書込みの成功を期待する試験は、書く前にここで接続を待つ
    /// （書込み自体はやり直さない）。
    async fn wait_connected(&self) {
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM plc_connections")
            .fetch_all(&self.pool)
            .await
            .unwrap();
        assert!(!ids.is_empty(), "PLC 接続が未登録");
        for id in ids {
            assert!(
                wait_until(Duration::from_secs(10), || async {
                    self.manager.broker_status(id)
                        == Some(banto_broker::BrokerConnectionStatus::Connected)
                })
                .await,
                "PLC 接続 {id} が Connected にならない"
            );
        }
    }
}

async fn test_app(label: &str) -> TestApp {
    let env = TempEnv::new(TEMP_ENV_PREFIX, label);
    let pool = init_db(env.registry_path()).await.expect("init_db");

    let users = UsersService::new(Db::Sqlite(pool.clone()));
    // #437: built exactly the way `crate::runtime` builds it (the spool in
    // the data dir, `banto_hub_core::audit_spool`), so the tests below
    // exercise the production wiring.
    let audit = audit_spool::build_audit_service(Db::Sqlite(pool.clone()), &env.data_dir());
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
    let admin_token = auth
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
    // T2-4 (docs/hub/tag-server-design.md §6-6): this fixture constructs the
    // live flag disabled - each test explicitly calls
    // `write_control.enable()` when it needs writes accepted (or exercises
    // the REST enable endpoint directly, see `rest_enable_disable_round_trip`).
    // #433: built the way `crate::runtime` builds it (with the state file in
    // the data dir), so the REST tests below exercise both saves.
    let state_file = write_control::state_file_path(&env.data_dir());
    let write_control = Arc::new(WriteControl::restore(
        write_control::StartupDecision {
            enabled: false,
            warning: None,
        },
        state_file.clone(),
    ));
    let write_audit = WriteAuditService::new(pool.clone());
    let write_audit_handle = write_audit.clone();
    let mqtt = Arc::new(banto_hub_core::mqtt::MqttPublisher::new(manager.clone()));
    let api_keys = ApiKeysService::new(pool.clone());
    // T4: `tests/grpc.rs` が gRPC 経由の書き込みゲートを検証するので、この
    // ファイルは REST 経路のみ - ただし `api_router` の T4 引数（`GrpcServer`)は必須のため構築だけする
    // (`apply`は呼ばない = listen しない)。
    let grpc_service = GrpcService::new(
        manager.clone(),
        api_keys.clone(),
        audit.clone(),
        write_audit.clone(),
        write_control.clone(),
    );
    let grpc_server = Arc::new(GrpcServer::new(grpc_service));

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
        audit.clone(),
        PlcConnectionService::new(pool.clone()),
        CollectionGroupService::new(pool.clone()),
        TagService::new(pool.clone()),
        api_keys,
        manager.clone(),
        auth,
        local_admin,
        events_tx,
        write_control.clone(),
        write_audit,
        mqtt,
        grpc_server,
        banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
    );

    let controller = Arc::new(CollectionController::new(manager.clone()));
    TestApp {
        write_audit: write_audit_handle,
        router,
        admin_token,
        pool,
        manager,
        write_control,
        sessions,
        state_file,
        audit,
        data_dir: env.data_dir(),
        controller,
        _env: env,
    }
}

async fn get_json(router: &Router, path: &str, bearer: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::get(path)
                .header("Authorization", format!("Bearer {bearer}"))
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

/// admin 管理系エンドポイント用（CSRF ヘッダ必須）。
async fn admin_post(router: &Router, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post(path)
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

/// `/api/v1/*` 用（CSRF ヘッダ不要 - 設計 §5.1/§5.6）。`bearer` は `bh_...`
/// API キーでもセッション token でもよい。
async fn v1_post(router: &Router, path: &str, bearer: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post(path)
                .header("Authorization", format!("Bearer {bearer}"))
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

/// admin 管理系エンドポイント用の `POST`（body なし、まだ CSRF は必要）。
async fn admin_post_empty(router: &Router, path: &str, token: &str) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post(path)
                .header("Authorization", format!("Bearer {token}"))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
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

/// タグ・グループ・接続を1本作って収集開始まで済ませ、`(tag_id,
/// external_name)` を返す共通フィクスチャ。
#[allow(clippy::too_many_arguments)]
async fn make_tag(
    app: &TestApp,
    conn_name: &str,
    protocol: &str,
    port: u16,
    tag_name: &str,
    address: &str,
    data_type: &str,
    writable: bool,
    enabled: bool,
) -> (i64, String) {
    let conn_input = if protocol == "slmp" {
        slmp_conn_input(conn_name, port)
    } else {
        modbus_conn_input(conn_name, port)
    };
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(conn_input)
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input(
            tag_name, group.id, address, data_type, writable, enabled,
        ))
        .await
        .unwrap();
    app.commit_and_start().await;
    (tag.id, format!("{conn_name}.fast.{tag_name}"))
}

// ---------------------------------------------------------------------------
// 1. E2E ハッピーパス: writable SLMP タグへ write スコープキーで書き込み ->
//    シミュレータに値が届く -> 収集で読み戻して /api/v1/values に反映される
//    (読み書き単一セッションの実証)。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_write_then_collection_reads_the_value_back_through_the_same_broker_session() {
    let app = test_app("e2e-happy").await;
    let sim = Simulator::start().await;

    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1234 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["tag"], external_name);
    assert_eq!(body["result"], "ok");

    assert_eq!(
        sim.get_word(SlmpDevice::D, 100),
        1234,
        "value must land on the wire"
    );

    // 読み書き単一セッションの実証: 収集(banto-collect, broker 経由読み取り)
    // が同じセッションで値を読み戻す。
    let tag_key = format!("tag:{tag_id}");
    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get(&tag_key))
                .map(|s| s.value)
                == Some(Some(1234.0))
        })
        .await,
        "collection should read back the value the write endpoint just wrote"
    );

    let (status, json) = get_json(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &app.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["v"], 1234.0);
    assert_eq!(json["q"], "good");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 1b. #131 (2026-09-01): the same E2E happy path, but for a Modbus TCP tag -
//    proves banto-broker's new "modbus-tcp" driver actually lets a Modbus
//    connection's writable tag be written through
//    POST /api/v1/values/{tag}, landing on the wire via
//    `banto_plc_write::modbus::simulator::Simulator`. #131 left Modbus reads
//    on banto-collect's own direct `ModbusTcpClient`, so the collection
//    read-back below used to travel over a SECOND socket to the same external
//    simulator process (the two-socket tradeoff docs/hub/tag-server-design.md §6
//    item 5 accepted at the time). **#337 (2026-09-08) reversed that**: reads
//    and writes now share the one broker session, exactly like the SLMP test
//    above, so this test is now a genuine "読み書き単一セッション" round trip
//    for Modbus too (see `banto_collect::broker_client_factory`'s doc comment -
//    then `banto_hub_core::broker_glue::hub_client_factory`, gone in
//    R2b-3a-3 -, and `tests/integration.rs`'s
//    `modbus_collection_uses_exactly_one_socket` for the socket-count
//    assertion itself).
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_modbus_write_then_collection_reads_the_value_back() {
    let app = test_app("e2e-modbus-happy").await;
    let sim = banto_plc_write::modbus::simulator::Simulator::start().await;

    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "modbus-tcp",
        sim.addr.port(),
        "temp01",
        "40001",
        "u16",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1234 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["tag"], external_name);
    assert_eq!(body["result"], "ok");

    assert_eq!(
        sim.get_holding_register(0),
        1234,
        "value must land on the wire (via the broker's modbus-tcp driver)"
    );

    // 収集が同じシミュレータから読み戻すことの確認。#131 当時これは
    // 「書き込みは broker、読み取りは直接クライアント」の別々のソケット
    // 経由だったが、#337(2026-09-08)以降は同じ broker セッション1本を
    // 共有する - SLMP と同じ「読み書き単一セッション」の往復になった。
    let tag_key = format!("tag:{tag_id}");
    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get(&tag_key))
                .map(|s| s.value)
                == Some(Some(1234.0))
        })
        .await,
        "collection should read back the value the write endpoint just wrote"
    );

    let (status, json) = get_json(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &app.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["v"], 1234.0);
    assert_eq!(json["q"], "good");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 1c. #131 (2026-09-01) simulation-safety regression test for the Part 1 fix
//    to `BrokerSimRegistry::resolve`: a Modbus connection with
//    `simulation = true` must have its broker session dial the in-process
//    MODBUS-speaking simulator `BrokerSimRegistry` substitutes, NOT the
//    connection's configured (real, unreachable in this test) host/port, and
//    NOT (the bug that fix closed) an SLMP-speaking simulator mismatched
//    against the Modbus wire protocol the broker's Modbus connection actually
//    speaks.
//
//    #363 (2026-09-15 オーナー決定) rewrote what "success" means here. The
//    original version of this test could not use `POST /api/v1/values/{tag}`
//    at all, because `write_path::execute_write`'s old gate 4
//    (`WriteRejection::SimulationWriteRejected`) rejected every write to a
//    `simulation = true` PLC tag, and the in-process simulator was read-only
//    on the wire - so the strongest available assertion was a *well-formed*
//    `WriteResult::Bad(ModbusException { code: 1 })` from the broker-direct
//    path (proof the broker had dialed a peer that speaks valid Modbus TCP
//    framing). Both halves of that are gone: the gate is removed and
//    `banto_plc::modbus::simulator::Simulator` now serves FC5/6/15/16 and
//    holds what was written against the ramp task. So this test now takes
//    the ordinary REST route and asserts the whole thing end to end - the
//    write is accepted, it lands on the substituted Modbus simulator, and it
//    reads back through `read-now` - which subsumes the old assertion (a
//    value can only read back if the broker dialed a real Modbus-speaking
//    peer) while also covering the new contract.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simulated_modbus_connection_write_lands_on_the_in_process_simulator_and_reads_back() {
    let app = test_app("e2e-modbus-sim-write").await;

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(PlcConnectionInput {
            simulation: true,
            // Port 1 is a privileged port nothing in this test suite listens
            // on - connecting to it fails fast (connection refused) rather
            // than hanging, so if the Part 1 fix ever regressed and this
            // dialed the connection's own host/port instead of the
            // simulator, the test would fail fast rather than time out.
            ..modbus_conn_input("line1", 1)
        })
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    // Offset 16 ("40017") is deliberately outside
    // the value layer's generated window so this test says
    // nothing about the held set either way - that is
    // `tests/t9_simulation_write.rs`'s subject. Here the point is only that
    // the substituted simulator speaks Modbus writes at all.
    TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "40017", "u16", true, true))
        .await
        .unwrap();
    app.commit_and_start().await;
    app.write_control.enable();

    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .broker_status(conn.id)
                .map(|s| s == banto_broker::BrokerConnectionStatus::Connected)
                .unwrap_or(false)
        })
        .await,
        "the broker session should reach Connected against the substituted simulator, not hang \
         trying to dial the unreachable real host/port"
    );

    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &["write:line1.fast.temp01", "read:line1.fast.temp01"],
    )
    .await;
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/line1.fast.temp01",
        &key,
        json!({ "v": 4242 }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "#363: a write to a simulated connection is applied, not rejected: {body:?}"
    );
    assert_eq!(body["result"], "ok");

    // The broker session is still peekable and Modbus-speaking (the #131
    // property), and a read through it returns what was just written.
    assert!(
        app.sessions.write_handle_for(conn.id).is_some(),
        "a live broker session should be peekable for this connection"
    );
    let (status, read_now) = get_json(
        &app.router,
        "/api/v1/values/line1.fast.temp01/read-now",
        &key,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read_now:?}");
    assert_eq!(
        read_now["v"], 4242.0,
        "the written value must read back off the in-process simulator"
    );
}

// ---------------------------------------------------------------------------
// 2. ゲート網羅
// ---------------------------------------------------------------------------

/// #711: 書込み監査の `rejected` 行を (外部名, tag_id, detail) で返す。
async fn rejected_rows(app: &TestApp) -> Vec<(String, i64, String)> {
    // 拒否の監査は周期の書き手が書く(#945 の総点検)。読む前に今すぐ 1 周期ぶん書く。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let (status, listed) = admin_post(
        &app.router,
        "/api/write-audit/list",
        &app.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed:?}");
    listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["result"] == "rejected")
        .map(|r| {
            assert_eq!(r["action"], "write");
            (
                r["externalNameSnapshot"].as_str().unwrap().to_string(),
                r["tagId"].as_i64().unwrap(),
                r["detail"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_undefined_tag_is_404() {
    let app = test_app("gate-404").await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:nope.nope.nope"]).await;

    let (status, _body) = v1_post(
        &app.router,
        "/api/v1/values/nope.nope.nope",
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // #711: catalog に無いタグの拒否も監査に残る（tag_id は 0）。
    assert_eq!(
        rejected_rows(&app).await,
        vec![("nope.nope.nope".to_string(), 0, "not_found".to_string())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_writable_false_is_403_not_writable() {
    let app = test_app("gate-not-writable").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        false,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::published_key(&app.pool, "writer", &[]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "not_writable");
    // #711: 書込み不可の拒否も監査に残る。同じ組の繰り返しは 1 行にまとまる。
    for _ in 0..3 {
        let (status, _) = v1_post(
            &app.router,
            &format!("/api/v1/values/{external_name}"),
            &key,
            json!({ "v": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        rejected_rows(&app).await,
        vec![(
            external_name.clone(),
            tag_id,
            "not_writable（60 秒の窓で計 4 件）".to_string()
        )]
    );
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_disabled_tag_is_409_tag_disabled() {
    let app = test_app("gate-disabled").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        false,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "tag_disabled");
    // #711: 無効なタグへの拒否も監査に残る。
    assert_eq!(
        rejected_rows(&app).await,
        vec![(external_name.clone(), tag_id, "tag_disabled".to_string())]
    );
    sim.stop();
}

/// #131 (2026-09-01) regression note: this test used to be named
/// `gate_modbus_connection_is_501_write_unsupported_protocol` and asserted a
/// Modbus tag write was rejected at the protocol gate (`write_path.rs` gate
/// 5, formerly a literal `conn.protocol != "slmp"` check) with a 501. That
/// premise is now false - `banto_broker` registered a `"modbus-tcp"` driver
/// (#131), `write_path::execute_write`'s protocol gate is now
/// `HubSessions::is_broker_managed`, and a Modbus tag no longer trips it
/// at all. Renamed (matching how `crates/banto-broker`'s own
/// `supervisor_rejects_a_modbus_tcp_connection` was renamed to
/// `supervisor_rejects_an_unsupported_protocol_connection` in the same PR)
/// to pin down what actually happens now instead of deleting the coverage:
/// the connection points at a port nothing listens on (15099, same as
/// before), so the write now passes the protocol gate, reaches the broker
/// session (which the collection start spawned but which never manages to connect), and
/// fails at the broker call itself with `WriteRejection::WriteFailed` (502) -
/// proving the gate genuinely passed rather than the write succeeding for
/// the wrong reason (e.g. some other gate silently absorbing the rejection).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_modbus_connection_now_passes_the_protocol_gate_and_fails_only_at_the_broker_call() {
    let app = test_app("gate-modbus").await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "modbus-tcp",
        15099,
        "temp01",
        "40001",
        "i16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body:?}");
    assert_eq!(body["error"], "write_failed");
}

/// A tag whose address no driver can read as writable is refused at gate 2
/// (`not_writable`), before the protocol gate, even when the stored
/// `tags.writable` is set: the catalog carries the effective answer
/// (`write_permission`, docs/simple-tag-setup-design.md §4.2). Before that
/// (#131, 2026-09-01) this row passed gate 2 and was refused by the protocol
/// gate with a 501 `write_unsupported_protocol`; that gate stays as a second
/// line of defence. Exercised with a connection whose protocol has no
/// `banto_broker` driver, `"virtual"`
/// (`banto_tags::ALLOWED_PROTOCOLS` allows it at the registry layer, but
/// `HubSessions::is_broker_managed` does not, so it is a genuine
/// still-unsupported protocol string, unlike `"modbus-tcp"` above). A `plc`
/// tag cannot normally be placed under any `"virtual"`-protocol connection
/// (`banto_tags::tag::validate_tag_kind_placement` rejects it unconditionally
/// - "plc タグは予約接続（calc/mem）配下に作成できません" - regardless of the
/// connection's name), so this test bypasses the registry service layer with
/// a raw SQL `UPDATE` after creating an ordinary Modbus connection/group/tag
/// through the normal API, mirroring this codebase's existing convention for
/// exercising a defensive/otherwise-unreachable-via-CRUD branch (see
/// `crates/banto-tags/src/plc_connection.rs`'s
/// `the_sql_check_accepts_nothing_beyond_allowed_protocols`-style tests).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_unsupported_broker_protocol_is_403_not_writable() {
    let app = test_app("gate-unsupported-protocol").await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "modbus-tcp",
        15099,
        "temp01",
        "40001",
        "i16",
        true,
        true,
    )
    .await;

    // Bypass PlcConnectionService (which enforces ALLOWED_PROTOCOLS = the SQL
    // CHECK's list, `"modbus-tcp" | "slmp" | "virtual"`) to land on a
    // protocol string the SQL CHECK still allows but `banto_broker` has no
    // driver for - "virtual" is the only such string in ALLOWED_PROTOCOLS
    // today, so this is not a fully synthetic value, just one the registry
    // layer would otherwise never let a `plc`-kind tag's connection use.
    sqlx::query("UPDATE plc_connections SET protocol = 'virtual' WHERE name = 'line1'")
        .execute(&app.pool)
        .await
        .expect("hand-edit the connection's protocol");
    app.controller
        .commit_catalog_and_apply_live()
        .await
        .expect("commit catalog after hand-edit");

    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["error"], "not_writable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_writes_disabled_is_503_and_audited() {
    let app = test_app("gate-writes-disabled").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    // write_control は既定 disabled のまま(app.write_control.enable() を呼ばない)。
    let (key, key_id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "writes_disabled");

    let (status, listed) = admin_post(
        &app.router,
        "/api/write-audit/list",
        &app.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = listed["rows"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|r| r["tagId"].as_i64() == Some(tag_id) && r["apiKeyId"].as_i64() == Some(key_id))
        .expect("a hub_write_audit row should exist");
    assert_eq!(row["action"], "write");
    assert_eq!(row["result"], "suppressed_disabled");
    sim.stop();
}

/// T20-3a 監査対応(2026-09-05)の回帰ガード: バッチの事前ゲート
/// all-or-nothing を実現するため、gate 1〜4・値型 present を
/// `resolve_write_target` へ、gate 7(値変換・型対称性)を `convert_value`
/// へそれぞれ抽出したリファクタの初版は、`execute_write`(単票)でも
/// gate 7 を gate 5(write_control off)より前に動かしてしまい、
/// 「write_control off ＋ 型不一致の値」が本来の 503(writes_disabled)では
/// なく 422(unsupported_value_type)になる回帰を生んでいた。この場合の
/// 意味論は「書き込みが無効なら値の妥当性を見る前に拒否する」(gate 7 は
/// gate 5/6 の**後**)であるべきで、`execute_write`は現在この元の順序
/// (resolve → gate 5 → gate 6 → convert_value → gate 8)を厳密に守って
/// いる - この回帰が再発したら 422 で失敗する形で固定する(数値タグに
/// bool を送るケースを使う - 単体では `gate_bool_value_to_a_numeric_tag_is_422`
/// が 422 を返すことを別途固定している、その対になるテスト)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_writes_disabled_wins_over_a_type_mismatched_value_and_stays_503() {
    let app = test_app("gate-writes-disabled-vs-type-mismatch").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    // write_control は既定 disabled のまま(app.write_control.enable() を呼ばない)。
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    // "temp01" は数値タグ(u16)だが、真偽値(型不一致 - 単体なら 422 の原因)
    // を送る。write_control が off の間は、値の型を見るより先に 503 で
    // 拒否されるのが元の(かつ正しい)挙動。
    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": true }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "writes_disabled must win over a type-mismatched value (422 would be the regression): {body:?}"
    );
    assert_eq!(body["error"], "writes_disabled");
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_read_only_scope_key_cannot_write() {
    let app = test_app("gate-read-only").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "reader", &["read"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "missing_write_scope");
    // #711: スコープ外の拒否も監査に残る（タグは実在するので tag_id が入る）。
    assert_eq!(
        rejected_rows(&app).await,
        vec![(
            external_name.clone(),
            tag_id,
            "missing_write_scope".to_string()
        )]
    );
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_session_token_cannot_write() {
    let app = test_app("gate-session-token").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &app.admin_token,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "session_token_cannot_write");
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_mismatched_write_scope_is_403() {
    let app = test_app("gate-mismatch").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    // このキーは別タグへの write スコープしか持たない。
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.other"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "missing_write_scope");
    sim.stop();
}

/// 監査レビュー指摘(2026-08-06)への対応: gate 7 は data_type と
/// リクエスト値の型の対称性を検査する - 暗黙の型変換はしない
/// (`crate::write_path`のモジュール doc comment 参照)。bit タグへ数値を
/// 書く要求(旧実装は `raw != 0.0` で暗黙に bool 化していた)は 422。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_numeric_value_to_a_bit_tag_is_422() {
    let app = test_app("gate-num-to-bit").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "flag",
        "M50",
        "bit",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.flag"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["error"], "unsupported_value_type");
    assert_eq!(body["detail"], "bit タグには true/false を指定してください");
    sim.stop();
}

/// 上のペア: 数値タグへ真偽値を書く要求も同様に 422(型の対称性)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_bool_value_to_a_numeric_tag_is_422() {
    let app = test_app("gate-bool-to-num").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": true }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["error"], "unsupported_value_type");
    assert_eq!(
        body["detail"],
        "数値タグに真偽値は指定できません。数値を指定してください"
    );
    sim.stop();
}

/// bit タグへ真偽値を書く要求は引き続き成功する(型が一致する正常系)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_bool_value_to_a_bit_tag_is_ok() {
    let app = test_app("gate-bool-to-bit").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "flag",
        "M50",
        "bit",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.flag"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"], "ok");
    assert!(sim.get_bit(SlmpDevice::M, 50), "the bit should be set");
    sim.stop();
}

// ---------------------------------------------------------------------------
// 3. レート制限
// ---------------------------------------------------------------------------

/// 通常のタグには頻度の上限が無い(2026-12-16 オーナー決定): 同じタグへ API キーで 150 回
/// 続けて書いても全部通り、キーは止まらず、同じキーの読取りも通る。拒否の行も残らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_writes_to_one_tag_are_never_limited_or_tripped() {
    let app = test_app("no-rate-limit").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();
    let (key, key_id) =
        common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01", "read"]).await;

    for i in 0..150 {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{external_name}"),
            &key,
            json!({ "v": i }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "write {i} should succeed: {body:?}");
    }
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 149);

    let (status, body) = get_json(&app.router, "/api/v1/tags", &key).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let tripped: Option<String> =
        sqlx::query_scalar("SELECT tripped_at FROM api_keys WHERE id = ?")
            .bind(key_id)
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(tripped, None, "the key must not be tripped");
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let rejected: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit WHERE result = 'rejected'")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(rejected, 0);

    sim.stop();
}

/// 全体の上限もない: 40 個のタグへ 1 回ずつ書いても全部通る(以前は 31 個目で止まった)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn there_is_no_global_rate_limit_across_tags() {
    let app = test_app("rate-global").await;
    let sim = Simulator::start().await;

    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    let tags = TagService::new(app.pool.clone());
    let scopes_owned: Vec<String> = (0..40).map(|i| format!("write:line1.fast.t{i}")).collect();
    for i in 0..40 {
        tags.create(tag_input(
            &format!("t{i}"),
            group.id,
            &format!("D{}", 100 + i),
            "u16",
            true,
            true,
        ))
        .await
        .unwrap();
    }
    app.commit_and_start().await;
    app.wait_connected().await;
    app.write_control.enable();
    let scopes: Vec<&str> = scopes_owned.iter().map(String::as_str).collect();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &scopes).await;

    for i in 0..40 {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/line1.fast.t{i}"),
            &key,
            json!({ "v": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "t{i}: {body:?}");
    }

    sim.stop();
}

// ---------------------------------------------------------------------------
// 4. log-before-write
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn successful_write_leaves_an_ok_audit_row() {
    let app = test_app("audit-ok").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();
    let (key, key_id) = common::published_key(&app.pool, "writer", &[]).await;

    let (status, _body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 42 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, listed) = admin_post(
        &app.router,
        "/api/write-audit/list",
        &app.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = listed["rows"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|r| r["tagId"].as_i64() == Some(tag_id) && r["apiKeyId"].as_i64() == Some(key_id))
        .expect("an audit row for this write should exist");
    assert_eq!(row["action"], "write");
    assert_eq!(row["result"], "ok");
    assert_eq!(row["valueRequested"], 42.0);
    assert_eq!(row["externalNameSnapshot"], external_name);

    sim.stop();
}

/// broker が(未接続で)止まっている状態での書き込みは 502 + audit が
/// failed のまま(log-before-write: 先に failed で挿入され、成功しなければ
/// 更新されない安全側の記録)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_while_broker_is_down_is_502_and_audit_stays_failed() {
    let app = test_app("audit-failed").await;

    // わざと誰も listen していないポートを使う(TcpListener を bind して
    // すぐ drop することで、テスト実行中は極めて高い確率で未使用のままの
    // ローカルポート番号を得る - シミュレータを一切起動しない)。
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };

    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        closed_port,
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, key_id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 7 }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body:?}");
    assert_eq!(body["error"], "write_failed");

    let (status, listed) = admin_post(
        &app.router,
        "/api/write-audit/list",
        &app.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = listed["rows"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|r| r["tagId"].as_i64() == Some(tag_id) && r["apiKeyId"].as_i64() == Some(key_id))
        .expect("an audit row for this attempted write should exist");
    assert_eq!(row["action"], "write");
    assert_eq!(
        row["result"], "failed",
        "log-before-write must leave the row failed when the broker is unreachable"
    );
}

// ---------------------------------------------------------------------------
// 補足: 書き込み受付トグルの REST 経路自体(admin 限定・監査・
// /api/v1/status への反映)。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_enable_disable_round_trip_and_reflects_in_status() {
    let app = test_app("write-control-rest").await;

    let (status, json) = get_json(&app.router, "/api/v1/status", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["write_enabled"], false);
    assert_eq!(json["write_was_enabled_before_restart"], false);

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/enable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["write_enabled"], true);

    let (status, json) = get_json(&app.router, "/api/v1/status", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["write_enabled"], true);

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["write_enabled"], false);
    assert_eq!(body["persistence_warning"], Value::Null, "{body:?}");

    let (status, json) = get_json(&app.router, "/api/v1/status", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["write_enabled"], false);
    assert_eq!(json["write_persistence_warning"], Value::Null);

    // #433: both saves happened - a restart starts stopped without a warning.
    let decision = write_control::load_startup_decision(&app.pool, &app.state_file).await;
    assert_eq!(
        decision,
        write_control::StartupDecision {
            enabled: false,
            warning: None
        }
    );
}

/// #340 レビュー対応（2026-09-14）: `enabled_persisted` が次回起動時の
/// ライブ値そのものになったため、enable は永続化に成功したときだけ
/// ライブフラグを立てる。`persist_enabled` を強制失敗させ、500
/// `write_control_persist_failed` を返しつつライブフラグは disabled の
/// ままであることを確認する（ハンドラが panic しないことも同時に確認する）。
///
/// banto v1.7.0 #204 以降、管理 REST のセッションも**要求ごとに DB
/// （`users`）と照合する**ため、以前のように pool を丸ごと閉じると、
/// ハンドラに届く前に認証の照合が失敗する（500、セッションは残す）。MCP 版
/// （`tests/mcp.rs`）と同じく `write_control_state` テーブルだけを drop し、
/// `users`（→認証）と `audit_log`（→監査）は生かしたまま `persist_enabled`
/// の UPDATE だけを失敗させる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_enable_returns_500_and_stays_disabled_when_persistence_fails() {
    let app = test_app("write-control-persist-fail-enable").await;
    assert!(!app.write_control.is_enabled());

    sqlx::query("DROP TABLE write_control_state")
        .execute(&app.pool)
        .await
        .expect("drop write_control_state");

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/enable", &app.admin_token).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body:?}");
    assert_eq!(body["error"], "write_control_persist_failed");
    assert!(
        !app.write_control.is_enabled(),
        "enable must not flip the live flag when persistence fails"
    );
}

/// #433: 停止を DB に保存できなくても、状態ファイルに保存できれば停止は
/// 成功（200）で、DB に保存できなかったことを応答・状態・監査に出す。
/// その後に再起動すると、DB は「有効」のままでも停止で起動する。
/// 上のテストと同じ理由（#204 の要求ごとの照合）で、pool を閉じずに
/// `write_control_state` だけを退避させる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_disable_saved_only_to_the_file_is_200_and_survives_a_restart() {
    let app = test_app("write-control-persist-fail-disable").await;
    app.write_control.enable();
    assert!(app.write_control.is_enabled());

    sqlx::query("ALTER TABLE write_control_state RENAME TO write_control_state_away")
        .execute(&app.pool)
        .await
        .expect("move write_control_state away");

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["write_enabled"], false);
    let warning = body["persistence_warning"].as_str().expect("a warning");
    assert!(warning.contains("DB: 失敗"), "{warning}");
    assert!(
        !app.write_control.is_enabled(),
        "disable must fail closed (live flag stays off) even when the DB save fails"
    );

    let (_, json) = get_json(&app.router, "/api/v1/status", &app.admin_token).await;
    assert!(json["write_persistence_warning"].is_string(), "{json}");

    let (result, detail): (String, String) = sqlx::query_as(
        "SELECT result, detail FROM audit_log          WHERE action = 'disable' AND resource = 'write_control' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.pool)
    .await
    .expect("disable audit row");
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(result, "ok");
    assert_eq!(detail["persisted"], true, "{detail}");
    assert_eq!(detail["persistedDb"], false, "{detail}");
    assert_eq!(detail["persistedFile"], true, "{detail}");
    assert!(detail["dbError"].is_string(), "{detail}");

    // The DB comes back still saying "enabled"; the restart must start stopped.
    sqlx::query("ALTER TABLE write_control_state_away RENAME TO write_control_state")
        .execute(&app.pool)
        .await
        .expect("restore write_control_state");
    assert!(write_control::load_persisted_enabled(&app.pool)
        .await
        .unwrap());
    let decision = write_control::load_startup_decision(&app.pool, &app.state_file).await;
    assert!(!decision.enabled, "the stop survives the restart");
    assert!(decision.warning.is_some(), "the mismatch is reported");
}

/// #433: 停止をどちらにも保存できなかったときだけ 500
/// `write_control_persist_failed`（書き込みは止まったまま）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_disable_saved_nowhere_returns_500_but_stays_disabled() {
    let app = test_app("write-control-persist-fail-disable-both").await;
    app.write_control.enable();

    sqlx::query("DROP TABLE write_control_state")
        .execute(&app.pool)
        .await
        .expect("drop write_control_state");
    // A directory where the state file should be: it can be neither written
    // nor read.
    std::fs::create_dir_all(&app.state_file).unwrap();

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body:?}");
    assert_eq!(body["error"], "write_control_persist_failed");
    assert!(!app.write_control.is_enabled());
}

/// #433: 再開は、状態ファイルに書けないと（DB に書けても）停止のまま。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rest_enable_stays_disabled_when_the_state_file_cannot_be_written() {
    let app = test_app("write-control-persist-fail-enable-file").await;
    assert!(!app.write_control.is_enabled());
    std::fs::create_dir_all(&app.state_file).unwrap();

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/enable", &app.admin_token).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body:?}");
    assert_eq!(body["error"], "write_control_persist_failed");
    assert!(
        !app.write_control.is_enabled(),
        "enable must not flip the live flag when the file save fails"
    );
}

// ---------------------------------------------------------------------------
// T20 ①a (docs/hub/banto-hub-t20-design.md §3.1, 案A): 文字列タグへの単票書き込み
// (`POST /api/v1/values/{tag}`)。`make_tag`/`tag_input`(数値/bit 専用)とは別
// に string タグ専用のフィクスチャを立て、UTF-8/Shift-JIS それぞれで
// シミュレータのワイヤに正しいバイト列が届くことを確認する - `encode.rs`の
// ユニットテストが証明済みの符号化ロジックが、実際に REST -> write_path ->
// broker -> banto-plc-write という実経路を通っても壊れないことの E2E 証拠。
// 記録計(banto-collect の`current_values`)は数値専用のまま(案Aの境界)なので、
// 数値タグの happy path テストと違って読み戻し検証は行わない。
// ---------------------------------------------------------------------------

/// `tag_input`(数値/bit 専用)の string タグ版。`writable`/`enabled`は常に
/// true(このファイルの string タグテストは全て書き込み成功系のため)。
fn string_tag_input(
    name: &str,
    group_id: i64,
    address: &str,
    string_length: i64,
    string_encoding: &str,
) -> TagInput {
    TagInput {
        string_length: Some(string_length),
        string_encoding: string_encoding.to_string(),
        ..tag_input(name, group_id, address, "string", true, true)
    }
}

/// `make_tag`の string タグ版。
async fn make_string_tag(
    app: &TestApp,
    conn_name: &str,
    port: u16,
    tag_name: &str,
    address: &str,
    string_length: i64,
    string_encoding: &str,
) -> String {
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input(conn_name, port))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(string_tag_input(
            tag_name,
            group.id,
            address,
            string_length,
            string_encoding,
        ))
        .await
        .unwrap();
    app.commit_and_start().await;
    format!("{conn_name}.fast.{tag_name}")
}

/// The raw bytes landed at `words` consecutive `D`-device words on `sim`,
/// low byte first per word (mirrors `encode_string_value`'s packing - see
/// that function's doc comment in `banto-plc-write/src/encode.rs`).
fn read_wire_bytes(sim: &Simulator, start: u32, words: u16) -> Vec<u8> {
    (0..words as u32)
        .flat_map(|i| sim.get_word(SlmpDevice::D, start + i).to_le_bytes())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn string_tag_write_lands_utf8_bytes_on_the_wire() {
    let app = test_app("string-write-utf8").await;
    let sim = Simulator::start().await;

    let words = 5u16; // "テスト" is 9 UTF-8 bytes; 5 words (10 bytes) leaves 1 NUL pad byte.
    let external_name = make_string_tag(
        &app,
        "line1",
        sim.addr.port(),
        "recipe",
        "D3000",
        words as i64,
        "utf8",
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.recipe"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": "テスト" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"], "ok");

    let landed = read_wire_bytes(&sim, 3000, words);
    let mut expected = "テスト".as_bytes().to_vec();
    expected.resize(words as usize * 2, 0x00);
    assert_eq!(
        landed, expected,
        "UTF-8 bytes must land on the wire, NUL-padded, low byte first"
    );

    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn string_tag_write_lands_shift_jis_bytes_on_the_wire() {
    let app = test_app("string-write-sjis").await;
    let sim = Simulator::start().await;

    let words = 4u16; // "テスト" is 6 Shift-JIS bytes; 4 words (8 bytes) leaves 2 NUL pad bytes.
    let external_name = make_string_tag(
        &app,
        "line1",
        sim.addr.port(),
        "recipe",
        "D3000",
        words as i64,
        "shift_jis",
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.recipe"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": "テスト" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"], "ok");

    let landed = read_wire_bytes(&sim, 3000, words);
    // "テスト" in Shift-JIS = [0x83, 0x65, 0x83, 0x58, 0x83, 0x67] (same
    // fixed value `banto-plc-write/src/encode.rs`'s own unit tests pin down -
    // hardcoded here rather than pulling in `encoding_rs` as a direct
    // dependency of this test crate just to recompute it).
    let mut expected: Vec<u8> = vec![0x83, 0x65, 0x83, 0x58, 0x83, 0x67];
    expected.resize(words as usize * 2, 0x00);
    assert_eq!(
        landed, expected,
        "Shift-JIS bytes must land on the wire, NUL-padded, low byte first"
    );

    sim.stop();
}

/// gate 7 の型対称性(string タグには文字列のみ): 数値を string タグへ書こう
/// とすると 422 `unsupported_value_type`(convert_value のdoc comment参照)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn string_tag_rejects_a_numeric_value_as_422() {
    let app = test_app("string-write-type-mismatch").await;
    let sim = Simulator::start().await;

    let external_name =
        make_string_tag(&app, "line1", sim.addr.port(), "recipe", "D3000", 4, "utf8").await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.recipe"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 123 }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["error"], "unsupported_value_type");

    sim.stop();
}

/// 型対称性の逆方向: 文字列を数値タグへ書こうとすると 422。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn numeric_tag_rejects_a_string_value_as_422() {
    let app = test_app("numeric-write-rejects-string").await;
    let sim = Simulator::start().await;

    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": "not a number" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["error"], "unsupported_value_type");

    sim.stop();
}

/// 文字列長超過は 422 相当の範囲エラー(`value_out_of_range`)- broker を
/// 呼ぶ前の事前チェック(`build_plc_string_write_request`のdoc comment参照)
/// で弾かれ、ワイヤには一切触れない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn string_tag_write_over_capacity_is_a_value_out_of_range_error() {
    let app = test_app("string-write-overflow").await;
    let sim = Simulator::start().await;

    // 1 word = 2 bytes capacity; "ABC" (3 ASCII bytes) does not fit.
    let external_name =
        make_string_tag(&app, "line1", sim.addr.port(), "recipe", "D3000", 1, "utf8").await;
    app.write_control.enable();

    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.recipe"]).await;

    // Seed the word so we can prove it was never touched.
    sim.set_word(SlmpDevice::D, 3000, 0xBEEF);

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": "ABC" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(body["error"], "value_out_of_range");
    assert_eq!(
        sim.get_word(SlmpDevice::D, 3000),
        0xBEEF,
        "an out-of-range string write must never touch the wire"
    );

    sim.stop();
}

// ---------------------------------------------------------------------------
// #431: DB が応答しないときの緊急停止（banto v1.7.0 #204 の照合の例外）

/// `users` を一時的に読めなくする（照合だけを失敗させる。`write_control_state`
/// と `audit_log` は生かすので、停止の永続化と監査は動く）。
async fn break_users(pool: &SqlitePool) {
    sqlx::query("ALTER TABLE users RENAME TO users_away")
        .execute(pool)
        .await
        .expect("rename users");
}

async fn restore_users(pool: &SqlitePool) {
    sqlx::query("ALTER TABLE users_away RENAME TO users")
        .execute(pool)
        .await
        .expect("restore users");
}

/// #431: DB がセッションを照合できないあいだも、それまで有効だった管理者の
/// セッションなら緊急停止（disable）は通り、監査に「照合できなかったため、
/// 停止のみ例外で許可」の印が残る。再開（enable）は例外にしない（500 のまま、
/// 書き込みは止まったまま）。知らないトークンは例外でも通さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disable_is_accepted_while_the_session_cannot_be_verified_but_enable_is_not() {
    let app = test_app("write-control-unverified-stop").await;
    app.write_control.enable();
    assert!(app.write_control.is_enabled());

    break_users(&app.pool).await;

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/enable", &app.admin_token).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "enable is not an exception: {body:?}"
    );

    let (status, _) = admin_post_empty(
        &app.router,
        "/api/write-control/disable",
        "not-a-known-token",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "unknown token is never excepted"
    );
    assert!(app.write_control.is_enabled());

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["write_enabled"], false);
    assert!(!app.write_control.is_enabled(), "writes are stopped");

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/enable", &app.admin_token).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body:?}");
    assert!(!app.write_control.is_enabled(), "enable stays refused");

    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'disable' AND resource = 'write_control' \
         ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.pool)
    .await
    .expect("disable audit row");
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(
        detail["sessionCheck"], "unverified_stop_exception",
        "{detail}"
    );
    assert_eq!(detail["enabled"], false);

    // The session survived the outage: once the DB answers, it works again
    // (and a normal disable carries no exception mark).
    restore_users(&app.pool).await;
    let (status, _) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'disable' AND resource = 'write_control' \
         ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert!(detail.get("sessionCheck").is_none(), "{detail}");
}

/// #431: 失効が**確認できた**セッションは、DB が応答していても緊急停止を
/// 拒否する（例外は「照合できない」ときだけ）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_session_cannot_stop_writes() {
    let app = test_app("write-control-revoked-stop").await;
    app.write_control.enable();

    let (status, body) = admin_post(
        &app.router,
        "/api/users",
        &app.admin_token,
        json!({
            "username": "admin2",
            "password": "password123",
            "displayName": "Admin 2",
            "role": "admin",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let admin2_id = body["id"].as_i64().unwrap();
    let (status, body) = admin_post(
        &app.router,
        "/api/auth/login",
        "",
        json!({ "username": "admin2", "password": "password123" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let admin2_token = body["token"].as_str().unwrap().to_string();

    let (status, _) = admin_post(
        &app.router,
        &format!("/api/users/{admin2_id}/reset-password"),
        &app.admin_token,
        json!({ "newPassword": "reset-password1" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) =
        admin_post_empty(&app.router, "/api/write-control/disable", &admin2_token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        app.write_control.is_enabled(),
        "a revoked session stops nothing"
    );
}

// ---------------------------------------------------------------------------
// #437: DB 全体が応答しない・使えないあいだの緊急停止の監査（banto v6.5.0 の
// 監査の保留、`banto_hub_core::audit_spool`）

/// The spool files waiting in `data_dir` (`<pending_id>.json`; the
/// `quarantine/` directory and `.json.tmp` files are not entries).
fn spooled_files(data_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let dir = audit_spool::spool_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "json"))
        .collect()
}

async fn count_stop_rows(pool: &SqlitePool, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE action = 'disable' AND resource = 'write_control'"
    )))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn rename_table(pool: &SqlitePool, from: &str, to: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE {from} RENAME TO {to}"
    )))
    .execute(pool)
    .await
    .unwrap_or_else(|err| panic!("rename {from} -> {to}: {err}"));
}

/// #437 完了条件 1（失敗型）: `audit_log`・`users`・`write_control_state` が
/// 使えないあいだ（DB 全体の障害）も、それまで有効だったセッションの緊急停止は
/// 200 で、監査は保留ファイルに 1 件退避される（`audit_log` にはまだ無い）。
/// 状態 API は保留の件数を出す。表が戻って流し込むと、#431 の印
/// （`sessionCheck = unverified_stop_exception`）と `spooled = true` の付いた
/// 停止の行が**ちょうど 1 件**入り、流し込み直し・再起動（同じデータ
/// ディレクトリでサービスを組み直す）でも増えない。
///
/// 反証（PR 本文）: `audit_spool::build_audit_service` の `with_spool` を外すと、
/// 復旧後の「ちょうど 1 件」で落ちる（監査は標準エラー出力に出るだけで失われる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_audit_written_while_the_db_is_down_lands_exactly_once_after_recovery() {
    let app = test_app("audit-spool-db-down").await;
    app.write_control.enable();
    // The status API is read with an API key: the session check needs
    // `users`, which is about to go away (`api_keys` stays).
    let (reader, _) = common::legacy_key(&app.pool, "status-reader", &["read"]).await;
    assert!(spooled_files(&app.data_dir).is_empty());

    rename_table(&app.pool, "audit_log", "audit_log_away").await;
    rename_table(&app.pool, "users", "users_away").await;
    rename_table(&app.pool, "write_control_state", "write_control_state_away").await;

    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(!app.write_control.is_enabled(), "writes are stopped");

    assert_eq!(
        count_stop_rows(&app.pool, "audit_log_away").await,
        0,
        "the audit could not reach the table"
    );
    assert_eq!(spooled_files(&app.data_dir).len(), 1, "spooled once");

    let (status, json) = get_json(&app.router, "/api/v1/status", &reader).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["audit_pending_count"], 1, "{json}");
    assert!(json["audit_pending_oldest_ts"].is_string(), "{json}");
    assert_eq!(json["audit_dropped_count"], 0, "{json}");
    assert_eq!(json["audit_failed_count"], 0, "{json}");

    rename_table(&app.pool, "audit_log_away", "audit_log").await;
    rename_table(&app.pool, "users_away", "users").await;
    rename_table(&app.pool, "write_control_state_away", "write_control_state").await;

    let report = app.audit.flush_spool().await.expect("flush");
    assert_eq!(report.flushed, 1, "{report:?}");
    assert_eq!(report.remaining, 0, "{report:?}");
    assert!(spooled_files(&app.data_dir).is_empty());

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT result, detail FROM audit_log \
         WHERE action = 'disable' AND resource = 'write_control'",
    )
    .fetch_all(&app.pool)
    .await
    .unwrap();
    assert_eq!(
        rows.len(),
        1,
        "exactly one stop row after recovery: {rows:?}"
    );
    let detail: Value = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(rows[0].0, "ok");
    assert_eq!(
        detail["sessionCheck"], "unverified_stop_exception",
        "{detail}"
    );
    assert_eq!(detail["spooled"], true, "{detail}");
    assert_eq!(detail["enabled"], false, "{detail}");

    let (status, json) = get_json(&app.router, "/api/v1/status", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["audit_pending_count"], 0, "{json}");
    assert_eq!(json["audit_pending_oldest_ts"], Value::Null, "{json}");
    let response = app
        .router
        .clone()
        .oneshot(
            HttpRequest::get("/api/status")
                .header("Authorization", format!("Bearer {}", app.admin_token))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["auditPendingCount"], 0, "{json}");
    assert_eq!(json["auditDroppedCount"], 0, "{json}");

    // Flushing again, and a "restart" (a new service on the same data dir,
    // the way `HubRuntime::start` flushes at startup), add nothing.
    let report = app.audit.flush_spool().await.expect("flush again");
    assert_eq!(report.flushed, 0, "{report:?}");
    let restarted = audit_spool::build_audit_service(Db::Sqlite(app.pool.clone()), &app.data_dir);
    let report = restarted
        .flush_spool()
        .await
        .expect("flush after a restart");
    assert_eq!(report.flushed, 0, "{report:?}");
    assert_eq!(count_stop_rows(&app.pool, "audit_log").await, 1);
}

/// #437 完了条件 2（応答なし型）: pool の接続をすべて握って DB を固める
/// （読み取りも書き込みも接続を待つ）。緊急停止は、セッションの照合（5 秒）+
/// 停止の DB 保存（5 秒）+ 監査（3 秒、保留）の上限内で 200 を返す。
/// 接続を離すと、打ち切った監査の INSERT が遅れて完了し得るが、流し込みと
/// 合わせて停止の行は**ちょうど 1 件**。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stop_answers_within_the_bound_while_the_db_hangs_and_audits_once() {
    let app = test_app("audit-spool-db-hang").await;
    app.write_control.enable();

    let max = app.pool.options().get_max_connections();
    let mut held = Vec::new();
    for _ in 0..max {
        held.push(app.pool.acquire().await.expect("hold a connection"));
    }

    let started = std::time::Instant::now();
    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/disable", &app.admin_token).await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(!app.write_control.is_enabled(), "writes are stopped");
    assert!(
        elapsed < Duration::from_secs(16),
        "the stop must answer within ~5 + 5 + 3 s, took {elapsed:?}"
    );
    assert_eq!(app.audit.spool_backlog().count, 1);
    assert_eq!(spooled_files(&app.data_dir).len(), 1);

    drop(held);

    let report = app.audit.flush_spool().await.expect("flush");
    assert_eq!(report.remaining, 0, "{report:?}");
    assert!(spooled_files(&app.data_dir).is_empty());
    // The timed-out INSERT may complete just after the flush; give it the
    // chance to (it then hits `ON CONFLICT (pending_id) DO NOTHING`).
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count_stop_rows(&app.pool, "audit_log").await, 1);
}

/// `write_control` の監査行（`action` ごと）。
async fn write_control_audit_rows(pool: &SqlitePool, action: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT result, detail FROM audit_log          WHERE action = ? AND resource = 'write_control' ORDER BY id",
    )
    .bind(action)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// 別の接続で DB の書き込みロックを握る（`BEGIN IMMEDIATE`）。停止・再開の
/// DB 保存は（状態ファイルの保存の後で）これの解放を待つ（busy_timeout 5 秒の
/// 内に離す）。読み取り（セッションの照合）は WAL なので止まらない。
async fn hold_db_write_lock(pool: &SqlitePool) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
    let mut conn = pool.acquire().await.expect("acquire");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .expect("BEGIN IMMEDIATE");
    conn
}

async fn release_db_write_lock(mut conn: sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    sqlx::query("COMMIT")
        .execute(&mut *conn)
        .await
        .expect("COMMIT");
}

/// 2026-10-10 監査: 停止の要求の途中（状態ファイルに保存し、DB の保存を
/// 待っている間）でクライアントが切断しても、停止は最後まで行われ、監査の
/// 行は**ちょうど 1 件**残る（監査は停止と同じ別タスクの中で書く）。
///
/// 反証（コミットメッセージ）: 監査を `follow_up` からハンドラ（`await` の後）
/// に戻すと、監査の行が 0 件のままで落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_whose_client_disconnects_mid_operation_is_still_audited_once() {
    let app = test_app("write-control-disconnect-stop").await;
    let (status, body) =
        admin_post_empty(&app.router, "/api/write-control/enable", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(app.write_control.is_enabled());
    assert!(write_control_audit_rows(&app.pool, "disable")
        .await
        .is_empty());

    let blocker = hold_db_write_lock(&app.pool).await;
    let caller = {
        let router = app.router.clone();
        let token = app.admin_token.clone();
        tokio::spawn(async move {
            admin_post_empty(&router, "/api/write-control/disable", &token).await
        })
    };
    let state_file = app.state_file.clone();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let state_file = state_file.clone();
            async move {
                write_control::read_state_file(&state_file).await
                    == write_control::FileStartupState::Disabled
            }
        })
        .await,
        "the stop saved to the state file and is waiting for the DB"
    );
    assert!(!caller.is_finished());
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(!app.write_control.is_enabled());
    release_db_write_lock(blocker).await;

    let pool = app.pool.clone();
    assert!(
        wait_until(Duration::from_secs(10), || {
            let pool = pool.clone();
            async move { !write_control_audit_rows(&pool, "disable").await.is_empty() }
        })
        .await,
        "the disconnected stop must still be audited"
    );
    // 遅れて増えないこと。
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rows = write_control_audit_rows(&app.pool, "disable").await;
    assert_eq!(rows.len(), 1, "exactly one stop row: {rows:?}");
    assert_eq!(rows[0].0, "ok", "{rows:?}");
    let detail: Value = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(detail["enabled"], false, "{detail}");
    assert_eq!(detail["persistedDb"], true, "{detail}");
    assert_eq!(detail["persistedFile"], true, "{detail}");
    assert!(spooled_files(&app.data_dir).is_empty());
    assert!(!app.write_control.is_enabled());
    assert!(
        !write_control::load_persisted_enabled(&app.pool)
            .await
            .unwrap(),
        "the stop reached the DB"
    );
}

/// 再開の要求の途中（状態ファイルに「再開の途中」を書き、DB の保存を待って
/// いる間）でクライアントが切断しても、再開は最後まで行われ、監査の行は
/// ちょうど 1 件残る。反証は上と同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_whose_client_disconnects_mid_operation_is_still_audited_once() {
    let app = test_app("write-control-disconnect-resume").await;
    assert!(!app.write_control.is_enabled());
    assert!(write_control_audit_rows(&app.pool, "enable")
        .await
        .is_empty());

    let blocker = hold_db_write_lock(&app.pool).await;
    let caller = {
        let router = app.router.clone();
        let token = app.admin_token.clone();
        tokio::spawn(
            async move { admin_post_empty(&router, "/api/write-control/enable", &token).await },
        )
    };
    let state_file = app.state_file.clone();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let state_file = state_file.clone();
            async move {
                write_control::read_state_file(&state_file).await
                    == write_control::FileStartupState::ResumePending
            }
        })
        .await,
        "the resume wrote 'resume pending' and is waiting for the DB"
    );
    assert!(!caller.is_finished());
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    release_db_write_lock(blocker).await;

    let pool = app.pool.clone();
    assert!(
        wait_until(Duration::from_secs(10), || {
            let pool = pool.clone();
            async move { !write_control_audit_rows(&pool, "enable").await.is_empty() }
        })
        .await,
        "the disconnected resume must still be audited"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rows = write_control_audit_rows(&app.pool, "enable").await;
    assert_eq!(rows.len(), 1, "exactly one resume row: {rows:?}");
    assert_eq!(rows[0].0, "ok", "{rows:?}");
    let detail: Value = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(detail["enabled"], true, "{detail}");
    assert!(
        app.write_control.is_enabled(),
        "the resume ran to completion"
    );
    assert_eq!(
        write_control::read_state_file(&app.state_file).await,
        write_control::FileStartupState::Enabled
    );
}

// ---------------------------------------------------------------------------
// #1201: correlation_id・on_behalf_of・audit_id
// ---------------------------------------------------------------------------

/// 監査の `(correlation_id, operator_claim)` を id で読む。
async fn claim_columns(app: &TestApp, audit_id: i64) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT correlation_id, operator_claim FROM hub_write_audit WHERE id = ?")
        .bind(audit_id)
        .fetch_one(&app.pool)
        .await
        .expect("the audit row must exist")
}

async fn audit_row_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_with_correlation_id_returns_audit_id_and_leaves_the_claims_in_the_audit_row() {
    let app = test_app("correlation-ok").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 42, "correlation_id": "job-7:a.b_c-d", "on_behalf_of": " 山田（ライン 2） " }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"], "ok");
    assert_eq!(body["correlation_id"], "job-7:a.b_c-d");
    let audit_id = body["audit_id"].as_i64().expect("audit_id is a number");
    assert!(audit_id > 0);
    assert_eq!(
        claim_columns(&app, audit_id).await,
        (
            Some("job-7:a.b_c-d".to_string()),
            // 前後の空白はそのまま(trim しない)。
            Some(" 山田（ライン 2） ".to_string())
        )
    );

    // 申告が無い要求: correlation_id は応答に出ず、2 列は NULL。
    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 43, "correlation_id": null }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(body.get("correlation_id").is_none(), "{body:?}");
    let audit_id = body["audit_id"].as_i64().unwrap();
    assert_eq!(claim_columns(&app, audit_id).await, (None, None));
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_correlation_id_or_on_behalf_of_is_422_and_leaves_no_audit_row() {
    let app = test_app("correlation-invalid").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;
    let before = audit_row_count(&app).await;

    let long_id = "a".repeat(65);
    for (body, code) in [
        (
            json!({ "v": 1, "correlation_id": "" }),
            "invalid_correlation_id",
        ),
        (
            json!({ "v": 1, "correlation_id": long_id }),
            "invalid_correlation_id",
        ),
        (
            json!({ "v": 1, "correlation_id": "a b" }),
            "invalid_correlation_id",
        ),
        (
            json!({ "v": 1, "on_behalf_of": "" }),
            "invalid_on_behalf_of",
        ),
        (
            json!({ "v": 1, "on_behalf_of": "a\nb" }),
            "invalid_on_behalf_of",
        ),
    ] {
        let (status, got) = v1_post(
            &app.router,
            &format!("/api/v1/values/{external_name}"),
            &key,
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?} {got:?}");
        assert_eq!(got["error"], code, "{body:?}");
        assert!(got.get("audit_id").is_none(), "{got:?}");
    }
    app.write_audit.write_pending().await.unwrap();
    assert_eq!(audit_row_count(&app).await, before, "no audit row, no wire");
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_after_sending_carries_the_audit_id_and_correlation_id() {
    let app = test_app("correlation-failed").await;
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        closed_port,
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;

    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{external_name}"),
        &key,
        json!({ "v": 7, "correlation_id": "c-fail", "on_behalf_of": "鈴木" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body:?}");
    assert_eq!(body["error"], "write_failed");
    assert_eq!(body["correlation_id"], "c-fail");
    let audit_id = body["audit_id"]
        .as_i64()
        .expect("audit_id on a post-send failure");
    assert_eq!(
        claim_columns(&app, audit_id).await,
        (Some("c-fail".to_string()), Some("鈴木".to_string()))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejection_before_sending_has_no_audit_id_and_keeps_the_first_claim_in_the_window() {
    let app = test_app("correlation-rejected").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        "slmp",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        false,
        true,
    )
    .await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"]).await;
    for id in ["first", "second", "third"] {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{external_name}"),
            &key,
            json!({ "v": 1, "correlation_id": id, "on_behalf_of": format!("op-{id}") }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
        assert_eq!(body["error"], "not_writable");
        assert!(body.get("audit_id").is_none(), "{body:?}");
        assert_eq!(body["correlation_id"], id);
    }
    app.write_audit.write_pending().await.unwrap();
    let rows: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT correlation_id, operator_claim FROM hub_write_audit WHERE result = 'rejected'",
    )
    .fetch_all(&app.pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![(Some("first".to_string()), Some("op-first".to_string()))],
        "the window keeps the first request's claims"
    );
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_404_for_an_unknown_tag_keeps_its_shape_and_carries_the_correlation_id() {
    let app = test_app("correlation-404").await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "writer", &["write:nope.nope.nope"]).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/nope.nope.nope",
        &key,
        json!({ "v": 1, "correlation_id": "c-404" }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body["kind"], "not_found", "{body:?}");
    assert_eq!(body["resource"], "tags");
    assert_eq!(body["id"], "nope.nope.nope");
    assert_eq!(body["correlation_id"], "c-404");

    // 申告が無いときは今まで通り(欄は出ない)。
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/nope.nope.nope",
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.get("correlation_id").is_none(), "{body:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_write_scope_403_carries_the_correlation_id() {
    let app = test_app("correlation-403").await;
    app.write_control.enable();
    let (key, _id) = common::legacy_key(&app.pool, "reader", &["read"]).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/line1.fast.temp01",
        &key,
        json!({ "v": 1, "correlation_id": "c-403" }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["error"], "missing_write_scope");
    assert_eq!(body["correlation_id"], "c-403");

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/line1.fast.temp01",
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.get("correlation_id").is_none(), "{body:?}");
}

// ---------------------------------------------------------------------------
// #1502 段 1b(docs/hub/hub-heartbeat-write-design.md §7「hub の一巡」): 生存信号の
// タグへ 1 秒ごと相当の書込みを続けると、監査の行は最初・失敗(1 件ずつ)・回復だけで、
// `GET /api/heartbeats` が回数と最後の失敗を見せる。失敗は模擬 PLC の終了コードで起こす。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn heartbeat_loop_audits_only_first_failures_and_recovery() {
    let app = test_app("heartbeat-loop").await;
    let sim = Simulator::start().await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", sim.addr.port()))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 1_000))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(TagInput {
            write_kind: Some("heartbeat".to_string()),
            ..tag_input("alive", group.id, "D200", "u16", true, true)
        })
        .await
        .unwrap();
    app.commit_and_start().await;
    app.wait_connected().await;
    app.write_control.enable();
    let external_name = "line1.fast.alive";
    let (key, key_id) = common::legacy_key(&app.pool, "scada", &["write:line1.fast.alive"]).await;

    // 12 回(5・6 回目は終了コードで断られる)。上限は 1 秒に 2 回なので 550 ms あける。
    for n in 1..=12u16 {
        if n == 5 {
            sim.inject_end_code(SlmpDevice::D, 200, 0xC051);
        }
        if n == 7 {
            sim.clear_end_code(SlmpDevice::D, 200);
        }
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{external_name}"),
            &key,
            json!({ "v": n }),
        )
        .await;
        if n == 5 || n == 6 {
            assert_eq!(status, StatusCode::BAD_GATEWAY, "write {n}: {body:?}");
            assert_eq!(body["error"], "write_failed", "write {n}");
            assert!(
                body["audit_id"].is_i64(),
                "a failure leaves a row: {body:?}"
            );
        } else {
            assert_eq!(status, StatusCode::OK, "write {n}: {body:?}");
            assert_eq!(
                body.get("audit_id").is_some(),
                n == 1 || n == 7,
                "write {n}: only milestones carry an audit_id: {body:?}"
            );
            assert_eq!(sim.get_word(SlmpDevice::D, 200), n, "write {n}");
        }
        tokio::time::sleep(Duration::from_millis(550)).await;
    }

    let (status, listed) = admin_post(
        &app.router,
        "/api/write-audit/list",
        &app.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed:?}");
    let mut rows: Vec<&Value> = listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["tagId"].as_i64() == Some(tag.id))
        .collect();
    rows.sort_by_key(|r| r["id"].as_i64());
    let summary: Vec<(String, String, Option<f64>)> = rows
        .iter()
        .map(|r| {
            (
                r["action"].as_str().unwrap().to_string(),
                r["result"].as_str().unwrap().to_string(),
                r["valueRequested"].as_f64(),
            )
        })
        .collect();
    let hb = |result: &str, v: f64| ("heartbeat".to_string(), result.to_string(), Some(v));
    assert_eq!(
        summary,
        vec![
            hb("ok", 1.0),
            hb("failed", 5.0),
            hb("failed", 6.0),
            hb("ok", 7.0)
        ]
    );
    let reason = |row: &Value| -> String {
        let detail: Value = serde_json::from_str(row["detail"].as_str().unwrap()).unwrap();
        detail["reason"].as_str().unwrap().to_string()
    };
    assert_eq!(reason(rows[0]), "first");
    assert_eq!(reason(rows[3]), "recovered");
    assert!(rows.iter().all(|r| r["apiKeyId"].as_i64() == Some(key_id)));

    let (status, beats) = get_json(&app.router, "/api/heartbeats", &app.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{beats:?}");
    let beat = &beats[0];
    assert_eq!(beat["externalName"], external_name);
    assert_eq!(beat["target"], "plc");
    assert_eq!(beat["okCount"], 10);
    assert_eq!(beat["consecutiveFailures"], 0);
    assert_eq!(beat["lastValue"], 12.0);
    assert_eq!(beat["writer"]["apiKeyId"], key_id);
    assert_eq!(beat["lastFailure"]["result"], "failed");
    assert!(beat["secondsSinceLastOk"].as_f64().unwrap() < 5.0, "{beat}");

    // API キーからも自分のタグが見える(U1)。
    let (status, own) = get_json(&app.router, "/api/heartbeats", &key).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(own.as_array().unwrap().len(), 1);

    sim.stop();
}

async fn admin_get(app: &TestApp, path: &str) -> (StatusCode, Value) {
    let request = HttpRequest::get(path)
        .header("Authorization", format!("Bearer {}", app.admin_token))
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// グループの書込みの許可を `writable` にする（今の内容を確認してから）。
async fn switch_group_write(app: &TestApp, group: i64, writable: bool) -> Value {
    let path = format!("/api/collection-groups/{group}/write-permission");
    let (status, shown) = admin_get(app, &path).await;
    assert_eq!(status, StatusCode::OK, "{shown:?}");
    let response = app
        .router
        .clone()
        .oneshot(
            HttpRequest::put(&path)
                .header("Authorization", format!("Bearer {}", app.admin_token))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .header("content-type", "application/json")
                .header(
                    "x-banto-expected-write-permission",
                    shown["confirmation"].as_str().unwrap(),
                )
                .body(Body::from(json!({ "writable": writable }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body:?}");
    body
}

/// 受入 2・12（docs/simple-tag-setup-design.md §8）: ロックダウンの後の収集中に、グループの
/// 書込みを止める。模擬 PLC へ何も届かず、収集は続き、起動し直しても止まったまま。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_2_a_group_switched_off_while_collecting_reaches_no_plc() {
    let app = test_app("group-write-off").await;
    let sim = banto_plc_write::modbus::simulator::Simulator::start().await;
    let (tag_id, name) = make_tag(
        &app,
        "line1",
        "modbus-tcp",
        sim.addr.port(),
        "temp01",
        "40001",
        "u16",
        true,
        true,
    )
    .await;
    app.wait_connected().await;
    app.write_control.enable();
    let (key, _) = common::published_key(&app.pool, "writer", &[]).await;
    let group: i64 = sqlx::query_scalar("SELECT collection_group_id FROM tags WHERE id = ?")
        .bind(tag_id)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    let write = async |v: i64| {
        let path = format!("/api/v1/values/{name}");
        v1_post(&app.router, &path, &key, json!({ "v": v })).await
    };
    let collected = async |v: f64| {
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get(&format!("tag:{tag_id}")))
                .and_then(|s| s.value)
                == Some(v)
        })
        .await
    };
    let (status, body) = write(1).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(sim.get_holding_register(0), 1);

    let (running, sent) = (app.manager.running_revision(), sim.write_command_count());
    let off = switch_group_write(&app, group, false).await;
    assert_eq!(off["applied"], true);
    let (status, body) = write(2).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["error"], "not_writable");
    let (_, target) = admin_get(&app, &format!("/api/tags/{tag_id}/write-target")).await;
    let (status, body) = admin_post(
        &app.router,
        &format!("/api/tags/{tag_id}/write"),
        &app.admin_token,
        json!({ "v": 4, "expectedTarget": target["target"] }),
    )
    .await;
    assert!(!status.is_success(), "{status} {body:?}");
    assert_eq!(sim.write_command_count(), sent, "nothing reached the PLC");

    // 収集は同じ構成のまま続く。
    assert_eq!(app.manager.running_revision(), running);
    sim.set_holding_register(0, 55);
    assert!(collected(55.0).await, "collection goes on");

    // 起動し直した Hub と同じ順で DB を開き、catalog を作る。
    let drivers = common::hub_drivers();
    let pool =
        banto_hub_core::db::init_db_with_registry(app._env.registry_path(), &drivers.registry)
            .await
            .unwrap();
    let restarted = CollectorManager::new(
        pool.clone(),
        app._env.data_dir().join("restarted"),
        Arc::new(SystemClock),
        fast_options(),
        Arc::new(HubSessions::new(
            banto_broker::BackoffConfig::default(),
            drivers,
        )),
        Arc::new(BrokerSimRegistry::new()),
        Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new()))),
    );
    restarted
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&pool).await.unwrap())
        .await
        .unwrap();
    assert!(!restarted.tag_map().get(&name).unwrap().writable);
    pool.close().await;

    switch_group_write(&app, group, true).await;
    let (status, body) = write(5).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(sim.get_holding_register(0), 5);
    sim.stop();
}
