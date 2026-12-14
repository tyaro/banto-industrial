//! T20-3a の統合テスト（docs/hub/banto-hub-t20-design.md §3.3「レシピ一括
//! 書き込み」）: `POST /api/v1/values/batch` の安全契約を固定する。
//!
//! `tests/write.rs`（単票の書き込みゲート網羅）と同じ理由（各
//! `tests/*.rs` は独立クレートとしてコンパイルされ private helper を
//! 共有できない）で `fast_options`/`TestApp` 相当をこのファイル内に複製
//! している。
//!
//! テスト構成（実装指示のテスト計画1〜8のうち、このファイルが担うもの。
//! 1「単票不変」は `tests/write.rs`/`tests/grpc.rs`/`tests/mcp.rs` が
//! すでに固定しているのでここでは重複させない）:
//! 2. 事前ゲート all-or-nothing（最重要）: 1エントリ NG なら他の正当な
//!    エントリも一切書かれない（監査行数不変・シミュレータ不変で確認）。
//!    NG の理由は not-writable（gate 2）と数値レンジ外（gate 7、2026-09-05
//!    実機検証で発覚した部分適用バグの是正テスト）の両方を固定する。
//! 3. バッチ成功・同一接続1ジョブ: 複数エントリが実機（シミュレータ）の
//!    ワイヤへ全て届く。
//! 4. 複数接続: 接続ごとにグルーピングされ、それぞれ書き込まれる。
//! 5. write_enabled off で全体拒否・無書込。
//! 6. レート制限超過で全体拒否・無書込（該当エントリのみ監査）。
//! 8. REST: 認証（write スコープ per entry・セッション token 403）、
//!    per-entry 応答、スコープ不足エントリ混在で全体拒否。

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
use banto_hub_core::grpc::{GrpcServer, GrpcService};
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::rest::api_router;
use banto_hub_core::settings::SettingsService;
use banto_hub_core::users::UsersService;
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::WriteControl;
use banto_hub_core::write_rate::{WriteRateLimitConfig, WriteRateLimiter};
use banto_plc::slmp::address::SlmpDevice;
use banto_plc_write::slmp::simulator::Simulator;
use banto_server::{AuthState, Identity};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService, MEM_CONNECTION_NAME, VIRTUAL_PROTOCOL,
};
use banto_tstore::SystemClock;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::broadcast;
use tower::ServiceExt;

mod common;
use common::TempEnv;

/// Temp-dir prefix passed to `TempEnv::new` (see `tests/common/mod.rs`).
const TEMP_ENV_PREFIX: &str = "banto-hub-t20-batch-it";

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
        writable,
        write_kind: None,
        tag_kind: "plc".to_string(),
        expression: None,
        retain: false,
        expected_revision: None,
    }
}

/// internal タグ用の `TagInput`(`tests/computed.rs`の同名ヘルパーと同じ
/// 形 - address 不要・`tag_kind: "internal"`・`banto_tags::MEM_CONNECTION_NAME`
/// 配下のグループにのみ作成できる)。PLC 接続・シミュレータが要らないので、
/// レート制限の record タイミングを検証するテスト(DB 直操作で1エントリを
/// 意図的に壊す)を単純化するために使う。
fn internal_tag_input(name: &str, group_id: i64, data_type: &str) -> TagInput {
    TagInput {
        comment: None,
        name: name.to_string(),
        collection_group_id: group_id,
        address: String::new(),
        data_type: data_type.to_string(),
        string_length: None,
        string_encoding: "utf8".to_string(),
        // internal タグは設定を持てるが工学値をそのまま保存する（#1542）。
        raw_lo: Some(0.0),
        raw_hi: Some(100.0),
        eng_lo: Some(0.0),
        eng_hi: Some(10.0),
        unit: None,
        decimals: 0,
        enabled: true,
        writable: true,
        write_kind: None,
        tag_kind: "internal".to_string(),
        expression: None,
        retain: false,
        expected_revision: None,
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
    /// 製品と同じ入口で収集を起こす（router には渡さない - これらの試験は
    /// わざとコントローラのゲートの無い router を使う）。
    controller: Arc<CollectionController>,
    _env: TempEnv,
}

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
    let write_control = Arc::new(WriteControl::new(false));
    let write_audit = WriteAuditService::new(pool.clone());
    let write_audit_handle = write_audit.clone();
    let mqtt = Arc::new(banto_hub_core::mqtt::MqttPublisher::new(manager.clone()));
    let api_keys = ApiKeysService::new(pool.clone());
    let rate_limiter = Arc::new(tokio::sync::Mutex::new(WriteRateLimiter::new(
        WriteRateLimitConfig::default(),
    )));
    let grpc_service = GrpcService::new(
        manager.clone(),
        api_keys.clone(),
        audit.clone(),
        write_audit.clone(),
        write_control.clone(),
        rate_limiter.clone(),
        events_tx.clone(),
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
        audit,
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
        rate_limiter,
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
        controller,
        _env: env,
    }
}

async fn admin_post(router: &Router, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post(path)
                .header("Authorization", format!("Bearer {token}"))
                .header("X-Banto-Client", "banto")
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

/// `write-audit/list` の全行数（`hub_write_audit` の総行数の代理 - この
/// crateのテストに管理系の直接カウント API が無いため一覧の長さで見る）。
async fn audit_row_count(router: &Router, admin_token: &str) -> usize {
    let (status, listed) =
        admin_post(router, "/api/write-audit/list", admin_token, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    listed["rows"].as_array().unwrap().len()
}

/// 書込み監査の総件数。拒否の監査は周期の書き手が書くので、数える前に今すぐ書き出す
/// (#945 の総点検)。既定ページの行数ではなく `total_count` で見る。
async fn write_audit_total(app: &TestApp) -> u64 {
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    app.write_audit
        .list(banto_core::ListParams::default())
        .await
        .expect("write_audit.list")
        .total_count
}

async fn audit_rows_for_tag(router: &Router, admin_token: &str, tag_id: i64) -> Vec<Value> {
    let (status, listed) =
        admin_post(router, "/api/write-audit/list", admin_token, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["tagId"].as_i64() == Some(tag_id))
        .cloned()
        .collect()
}

/// 1本の SLMP 接続 + 1グループを作り、`(group_id, group_name)` を返す -
/// 複数タグを同一接続へ足していくバッチテストの土台。`collection_groups.name`
/// はグローバルに UNIQUE(`crate::hub::TagMap`のdoc comment参照)なので、
/// グループ名は `{conn_name}-fast` にして複数接続を1テストに同居させても
/// 衝突しないようにする。外部名は `{conn.name}.{group.name}.{tag.name}`
/// (`crate::hub::read_current`が組み立てる形)なので、[`create_tag`]は
/// この関数が返す実際のグループ名を使って外部名を組み立てる。
async fn setup_connection(app: &TestApp, conn_name: &str, port: u16) -> (i64, String) {
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input(conn_name, port))
        .await
        .unwrap();
    let group_name = format!("{conn_name}-fast");
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input(&group_name, conn.id, 100))
        .await
        .unwrap();
    (group.id, group_name)
}

/// `setup_connection` が返した `(group_id, group_name)` の下へ1本タグを
/// 作り、catalog の commit と収集開始まで済ませて `(tag_id, external_name)` を返す。
#[allow(clippy::too_many_arguments)]
async fn create_tag(
    app: &TestApp,
    conn_name: &str,
    group_id: i64,
    group_name: &str,
    tag_name: &str,
    address: &str,
    data_type: &str,
    writable: bool,
    enabled: bool,
) -> (i64, String) {
    let tag = TagService::new(app.pool.clone())
        .create(tag_input(
            tag_name, group_id, address, data_type, writable, enabled,
        ))
        .await
        .unwrap();
    app.commit_and_start().await;
    (tag.id, format!("{conn_name}.{group_name}.{tag_name}"))
}

/// [`create_tag`]の string タグ版(T20 ①a、docs/hub/banto-hub-t20-design.md
/// §3.1)。`writable`/`enabled`は常に true。
#[allow(clippy::too_many_arguments)]
async fn create_string_tag(
    app: &TestApp,
    conn_name: &str,
    group_id: i64,
    group_name: &str,
    tag_name: &str,
    address: &str,
    string_length: i64,
    string_encoding: &str,
) -> (i64, String) {
    let tag = TagService::new(app.pool.clone())
        .create(TagInput {
            string_length: Some(string_length),
            string_encoding: string_encoding.to_string(),
            ..tag_input(tag_name, group_id, address, "string", true, true)
        })
        .await
        .unwrap();
    app.commit_and_start().await;
    (tag.id, format!("{conn_name}.{group_name}.{tag_name}"))
}

// ---------------------------------------------------------------------------
// 2. 事前ゲート all-or-nothing（最重要）
// ---------------------------------------------------------------------------

/// 3本のタグ(a, b: writable、bad: not-writable)を同一接続に登録し、
/// `[a, bad, b]` をバッチ書き込みする。1件でも NG(`bad`)があるので、
/// a・b も一切書かれないことを、監査行数不変・シミュレータのレジスタ不変
/// で決定的に確認する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_bad_entry_aborts_the_whole_batch_with_no_audit_rows_and_no_wire_writes() {
    let app = test_app("all-or-nothing").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (_tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "u16",
        true,
        true,
    )
    .await;
    // not-writable タグ - gate 2 で NG。
    let (_tag_bad, name_bad) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "bad",
        "D102",
        "u16",
        false,
        true,
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[
            &format!("write:{name_a}"),
            &format!("write:{name_b}"),
            &format!("write:{name_bad}"),
        ],
    )
    .await;

    let audit_before = audit_row_count(&app.router, &app.admin_token).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 111 },
                { "tag": name_bad, "v": 1 },
                { "tag": name_b, "v": 222 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0]["tag"], name_a);
    assert_eq!(writes[0]["ok"], false);
    assert_eq!(writes[0]["error"], "batch_aborted");
    assert_eq!(writes[1]["tag"], name_bad);
    assert_eq!(writes[1]["ok"], false);
    assert_eq!(writes[1]["error"], "not_writable");
    assert_eq!(writes[2]["tag"], name_b);
    assert_eq!(writes[2]["ok"], false);
    assert_eq!(writes[2]["error"], "batch_aborted");

    // 決定的固定その1: 書込みの監査行は入らない(suppressed 系すら発生しない)。
    // #711: NG だったエントリ自身の定義上の拒否だけが `rejected` で 1 行残る。
    // 拒否の監査は周期の書き手が書く(#945 の総点検)。読む前に今すぐ 1 周期ぶん書く。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let audit_after = audit_row_count(&app.router, &app.admin_token).await;
    assert_eq!(
        audit_before + 1,
        audit_after,
        "only the rejected entry is audited when the batch is aborted pre-gate"
    );

    // 決定的固定その2: シミュレータのレジスタが初期値(0)のまま - a・b
    // いずれも PLC へ届いていない。
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0, "tag a must not land");
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 0, "tag b must not land");

    sim.stop();
}

/// 2026-09-05 実機検証で発覚した不具合の是正テスト: 3本の i16 タグ
/// (a, b: 範囲内、bad: 範囲外 99999)を同一接続に登録し、`[a, bad, b]` を
/// バッチ書き込みする。`bad` は writable/enabled いずれも true(gate 1〜4は
/// 通過する)で、gate 7 の数値レンジ検査だけが NG になる点が上の
/// `one_bad_entry_aborts_...`(gate 2 の not-writable で NG)と異なる -
/// この違いが実機で見つかった不具合そのもの: レンジ外の判定が
/// `prepare_batch_entry`(事前ゲート)ではなく commit フェーズの
/// `build_plc_write_request` でしか行われていなかったため、a・b が
/// 先に書き込まれてから bad だけが弾かれる部分適用が発生していた
/// (実機で applied=2 を確認)。事前ゲート all-or-nothing が正しく機能して
/// いれば、bad の rejection は `value_out_of_range`、a・b は
/// `batch_aborted` になり、監査行・シミュレータのレジスタのいずれも
/// 変化しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn range_out_of_bounds_entry_aborts_the_whole_batch_with_no_audit_rows_and_no_wire_writes() {
    let app = test_app("range-out-of-bounds").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (_tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "i16",
        true,
        true,
    )
    .await;
    let (_tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "i16",
        true,
        true,
    )
    .await;
    // i16 の範囲([-32768, 32767])外 - gate 7 の数値レンジ検査で NG。
    let (_tag_bad, name_bad) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "bad",
        "D102",
        "i16",
        true,
        true,
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[
            &format!("write:{name_a}"),
            &format!("write:{name_b}"),
            &format!("write:{name_bad}"),
        ],
    )
    .await;

    let audit_before = audit_row_count(&app.router, &app.admin_token).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 111 },
                { "tag": name_bad, "v": 99999 },
                { "tag": name_b, "v": 222 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0]["tag"], name_a);
    assert_eq!(writes[0]["ok"], false);
    assert_eq!(writes[0]["error"], "batch_aborted");
    assert_eq!(writes[1]["tag"], name_bad);
    assert_eq!(writes[1]["ok"], false);
    assert_eq!(writes[1]["error"], "value_out_of_range");
    assert_eq!(writes[2]["tag"], name_b);
    assert_eq!(writes[2]["ok"], false);
    assert_eq!(writes[2]["error"], "batch_aborted");

    // 決定的固定その1: write_audit の行数が増えていない(1件も監査 insert
    // されていない - レンジ外の判定は commit フェーズに到達する前の
    // 事前ゲートで完結している)。
    // 拒否の監査は周期の書き手が書く(#945 の総点検)。読む前に今すぐ 1 周期ぶん書く。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let audit_after = audit_row_count(&app.router, &app.admin_token).await;
    assert_eq!(
        audit_before, audit_after,
        "no audit row should be inserted when the batch is aborted pre-gate"
    );

    // 決定的固定その2: シミュレータのレジスタが初期値(0)のまま - a・b
    // いずれも PLC へ届いていない(部分適用の再発防止)。
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0, "tag a must not land");
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 0, "tag b must not land");

    sim.stop();
}

/// 2026-09-05 監査対応(修正2): 同一バッチ内に同じ外部名が2回以上現れたら
/// DB にもレート制限にも一切触れず全体を拒否する - 重複していたタグには
/// `duplicate_tag_in_batch`、それ以外(このバッチでは無い)は
/// `batch_aborted`。1件も書かれない(レジスタ不変・監査行数不変)ことも
/// 決定的に確認する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn duplicate_tag_in_the_same_batch_aborts_the_whole_batch() {
    let app = test_app("duplicate-tag").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (_tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "u16",
        true,
        true,
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_a}"), &format!("write:{name_b}")],
    )
    .await;

    let audit_before = audit_row_count(&app.router, &app.admin_token).await;

    // "a" が2回現れる - 曖昧なレシピ(どちらの値が最終値か不定)。
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 111 },
                { "tag": name_b, "v": 222 },
                { "tag": name_a, "v": 333 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0]["tag"], name_a);
    assert_eq!(writes[0]["ok"], false);
    assert_eq!(writes[0]["error"], "duplicate_tag_in_batch");
    assert_eq!(writes[1]["tag"], name_b);
    assert_eq!(writes[1]["ok"], false);
    assert_eq!(writes[1]["error"], "batch_aborted");
    assert_eq!(writes[2]["tag"], name_a);
    assert_eq!(writes[2]["ok"], false);
    assert_eq!(writes[2]["error"], "duplicate_tag_in_batch");

    // 1件も書かれていない: 監査行数不変・レジスタ不変。
    // 拒否の監査は周期の書き手が書く(#945 の総点検)。読む前に今すぐ 1 周期ぶん書く。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let audit_after = audit_row_count(&app.router, &app.admin_token).await;
    assert_eq!(audit_before, audit_after);
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0);
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 0);

    sim.stop();
}

// ---------------------------------------------------------------------------
// 3. バッチ成功・同一接続1ジョブ
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_key_writes_only_when_saved_and_live_targets_match() {
    let app = test_app("same-conn-success").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_c, name_c) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "c",
        "D102",
        "u16",
        true,
        true,
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::published_key(&app.pool, "writer", &[]).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 111 },
                { "tag": name_b, "v": 222 },
                { "tag": name_c, "v": 333 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    for w in writes {
        assert_eq!(w["ok"], true, "{w:?}");
    }

    assert_eq!(sim.get_word(SlmpDevice::D, 100), 111);
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 222);
    assert_eq!(sim.get_word(SlmpDevice::D, 102), 333);

    // 公開範囲の受入 §10.23 (#1525)。保存後の反映に失敗した状態を、DB だけ
    // 更新して再現する。同じ新方式のキーで旧・新どちらの番地にも送らない。
    sqlx::query("UPDATE tags SET address = 'D103' WHERE id = ?")
        .bind(tag_a)
        .execute(&app.pool)
        .await
        .unwrap();
    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{name_a}"),
        &key,
        json!({ "v": 444 }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert_eq!(body["error"], "write_target_changed", "{body:?}");
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({"writes": [{"tag": name_b, "v": 555}, {"tag": name_a, "v": 666}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["writes"][0]["error"], "batch_aborted", "{body:?}");
    assert_eq!(
        body["writes"][1]["error"], "write_target_changed",
        "{body:?}"
    );
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 111);
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 222);
    assert_eq!(sim.get_word(SlmpDevice::D, 102), 333);
    assert_eq!(sim.get_word(SlmpDevice::D, 103), 0);

    sim.stop();
}

// ---------------------------------------------------------------------------
// 4. 複数接続
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_spanning_two_connections_writes_both() {
    let app = test_app("two-conn").await;
    let sim1 = Simulator::start().await;
    let sim2 = Simulator::start().await;

    let (group1, group1_name) = setup_connection(&app, "line1", sim1.addr.port()).await;
    let (group2, group2_name) = setup_connection(&app, "line2", sim2.addr.port()).await;
    let (_tag_a, name_a) = create_tag(
        &app,
        "line1",
        group1,
        &group1_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_b, name_b) = create_tag(
        &app,
        "line2",
        group2,
        &group2_name,
        "b",
        "D200",
        "u16",
        true,
        true,
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_a}"), &format!("write:{name_b}")],
    )
    .await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 41 },
                { "tag": name_b, "v": 42 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    for w in body["writes"].as_array().unwrap() {
        assert_eq!(w["ok"], true, "{w:?}");
    }

    assert_eq!(sim1.get_word(SlmpDevice::D, 100), 41);
    assert_eq!(sim2.get_word(SlmpDevice::D, 200), 42);

    sim1.stop();
    sim2.stop();
}

// ---------------------------------------------------------------------------
// 5. write_enabled off
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_disabled_rejects_the_whole_batch_and_audits_each_entry() {
    let app = test_app("writes-disabled").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "u16",
        true,
        true,
    )
    .await;

    // このテスト用アプリの write_control は `WriteControl::new(false)` で
    // 構築されているため disabled のまま(enable() を呼んでいない)。
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_a}"), &format!("write:{name_b}")],
    )
    .await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 1 },
                { "tag": name_b, "v": 2 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    for w in body["writes"].as_array().unwrap() {
        assert_eq!(w["ok"], false, "{w:?}");
        assert_eq!(w["error"], "writes_disabled");
    }

    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0);
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 0);

    let rows_a = audit_rows_for_tag(&app.router, &app.admin_token, tag_a).await;
    assert_eq!(rows_a.len(), 1);
    assert_eq!(rows_a[0]["result"], "suppressed_disabled");
    let rows_b = audit_rows_for_tag(&app.router, &app.admin_token, tag_b).await;
    assert_eq!(rows_b.len(), 1);
    assert_eq!(rows_b[0]["result"], "suppressed_disabled");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 6. レート制限
// ---------------------------------------------------------------------------

/// タグ a を単票書き込みで per_tag_max(既定10)ちょうどまで消費させた後、
/// `[a, b]` のバッチを送る - a は peek で既に超過、b は初めての書き込みだが
/// 「1件でも超過なら全体拒否」でどちらも拒否される。監査は超過した a のみ
/// (§3.3 の設計判断、`crate::write_path::execute_write_batch`のdoc
/// comment参照)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rate_limit_exceeded_by_one_entry_rejects_the_whole_batch() {
    let app = test_app("rate-limit-batch").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "u16",
        true,
        true,
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_a}"), &format!("write:{name_b}")],
    )
    .await;

    // 既定 per_tag_max=10: 単票で a をちょうど10件消費する。
    for i in 0..10 {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{name_a}"),
            &key,
            json!({ "v": i }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "seed write {i}: {body:?}");
    }
    let audit_before = audit_row_count(&app.router, &app.admin_token).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 999 },
                { "tag": name_b, "v": 1 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    assert_eq!(writes[0]["ok"], false);
    assert_eq!(writes[0]["error"], "rate_limited");
    assert_eq!(writes[1]["ok"], false);
    assert_eq!(writes[1]["error"], "rate_limited");

    // tag b は1件も書かれていない(レジスタは初期値のまま)。
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 0);

    // 監査: トリップの原因になった a には rate_limit_tripped が1行増える
    // が、b には増えない(このモジュールの doc comment 参照)。
    // 拒否の監査は周期の書き手が書く(#945 の総点検)。読む前に今すぐ 1 周期ぶん書く。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let audit_after = audit_row_count(&app.router, &app.admin_token).await;
    assert_eq!(audit_after, audit_before + 1);
    let rows_b = audit_rows_for_tag(&app.router, &app.admin_token, tag_b).await;
    assert!(
        rows_b.is_empty(),
        "tag b never exceeded on its own peek, so it should get no audit row: {rows_b:?}"
    );
    let rows_a = audit_rows_for_tag(&app.router, &app.admin_token, tag_a).await;
    let tripped_for_a = rows_a
        .iter()
        .filter(|r| r["action"] == "rate_limit_tripped")
        .count();
    assert_eq!(tripped_for_a, 1);

    sim.stop();
}

// ---------------------------------------------------------------------------
// 8. REST 認証
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_token_cannot_use_the_batch_endpoint() {
    let app = test_app("batch-session-token").await;
    let sim = Simulator::start().await;
    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (_tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &app.admin_token,
        json!({ "writes": [ { "tag": name_a, "v": 1 } ] }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "session_token_cannot_write");
    sim.stop();
}

/// 1件でも write スコープが無ければ、スコープを持つ他のエントリも一切
/// 書かれず全体を 403 で拒否する(REST 前段の all-or-nothing、設計 §3.3)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_write_scope_on_one_entry_rejects_the_whole_batch() {
    let app = test_app("batch-scope-mismatch").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (tag_a, name_a) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_b, name_b) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "b",
        "D101",
        "u16",
        true,
        true,
    )
    .await;

    app.write_control.enable();
    // このキーは a への write スコープしか持たない。
    let (key, _id) = common::legacy_key(&app.pool, "writer", &[&format!("write:{name_a}")]).await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 1 },
                { "tag": name_b, "v": 2 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["error"], "missing_write_scope");

    // a も一切書かれていない(スコープ不足エントリの混在で全体拒否)。
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0);
    let rows_a = audit_rows_for_tag(&app.router, &app.admin_token, tag_a).await;
    assert!(rows_a.is_empty());

    sim.stop();
}

/// #954: 件数上限ちょうど(`MAX_BATCH_WRITE_ENTRIES`)は件数検査を通る。
/// スコープの無いキーなので次段の 403 で止まる(=422 ではない)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_with_exactly_the_max_entries_passes_the_size_check() {
    let app = test_app("batch-max-entries").await;
    let (key, _id) = common::legacy_key(&app.pool, "noscope", &["write:other.g.t"]).await;
    let max = banto_hub_core::write_path::MAX_BATCH_WRITE_ENTRIES;
    let writes: Vec<Value> = (0..max)
        .map(|i| json!({ "tag": format!("x.y.t{i}"), "v": 1 }))
        .collect();
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({ "writes": writes }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["error"], "missing_write_scope");
}

/// #954: 上限+1 件は 422(既存の validation と同じ)。スコープ検査より前に断るので、
/// 拒否の監査(集計表・行予算)に何も入らず、書込み監査の総数は増えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_over_the_max_entries_is_422_and_records_no_audit_rows() {
    let app = test_app("batch-over-max-entries").await;
    let (key, _id) = common::legacy_key(&app.pool, "noscope", &["write:other.g.t"]).await;
    let max = banto_hub_core::write_path::MAX_BATCH_WRITE_ENTRIES;
    let before = write_audit_total(&app).await;
    let writes: Vec<Value> = (0..=max)
        .map(|i| json!({ "tag": format!("x.y.t{i}"), "v": 1 }))
        .collect();
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({ "writes": writes }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body:?}");
    assert_eq!(
        write_audit_total(&app).await,
        before,
        "over-limit batch must not write audit rows"
    );
}

// ---------------------------------------------------------------------------
// 9. レート制限 record のタイミング(2026-09-05 レビュー対応)
// ---------------------------------------------------------------------------

/// mem 予約接続配下に internal タグを1本作り、catalog の commit と収集開始まで済ませて
/// `(tag_id, external_name)` を返す(PLC 接続・シミュレータ不要 - record
/// タイミングの検証だけが目的なので internal タグで足りる)。
async fn create_internal_tag(
    app: &TestApp,
    group_id: i64,
    group_name: &str,
    tag_name: &str,
) -> (i64, String) {
    let tag = TagService::new(app.pool.clone())
        .create(internal_tag_input(tag_name, group_id, "u16"))
        .await
        .unwrap();
    app.commit_and_start().await;
    (
        tag.id,
        format!("{MEM_CONNECTION_NAME}.{group_name}.{tag_name}"),
    )
}

/// #1525: catalog に残った削除済みのタグは事前照合で拒否し、全件未消費。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_tag_aborts_the_batch_without_consuming_the_rate_budget() {
    check_internal_batch_budget(true).await;
}

/// commit 段階の監査失敗はその項目だけを拒否し、成功した項目の分だけ消費する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn record_only_happens_for_entries_that_actually_reach_insert_pending() {
    check_internal_batch_budget(false).await;
}

// どちらも scaling を設定した内部タグを単票・一括で書く。内部タグの catalog は
// 実効 scaling が常に None なので、DB の設定値をそのまま比べると誤って拒否される。
async fn check_internal_batch_budget(delete_tag: bool) {
    let app = test_app(if delete_tag {
        "missing-tag"
    } else {
        "record-timing"
    })
    .await;
    app.write_control.enable();

    // T6-2: `mem`(internal タグ用の予約接続)は実バイナリが起動時に自動
    // 用意する(`bin/banto-hub.rs::ensure_virtual_connection`) - このテスト
    // ハーネスはそのバイナリを起動しないので、`tests/computed.rs`と同じ
    // 手順で直接プロビジョニングする。
    PlcConnectionService::new(app.pool.clone())
        .create(PlcConnectionInput {
            name: MEM_CONNECTION_NAME.to_string(),
            protocol: VIRTUAL_PROTOCOL.to_string(),
            host: String::new(),
            port: 0,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .expect("mem connection should be provisioned");

    let mem_id = PlcConnectionService::new(app.pool.clone())
        .list(banto_core::ListParams::default())
        .await
        .unwrap()
        .rows
        .into_iter()
        .find(|c| c.name == MEM_CONNECTION_NAME)
        .unwrap()
        .id;
    let group_name = "t20-rate";
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input(group_name, mem_id, 1_000))
        .await
        .unwrap();

    let (_p1, name_p1) = create_internal_tag(&app, group.id, group_name, "p1").await;
    let (_p2, name_p2) = create_internal_tag(&app, group.id, group_name, "p2").await;
    let (_p3, name_p3) = create_internal_tag(&app, group.id, group_name, "p3").await;
    let (tag_a, name_a) = create_internal_tag(&app, group.id, group_name, "a").await;
    let (_tag_b, name_b) = create_internal_tag(&app, group.id, group_name, "b").await;
    let (_tag_d, name_d) = create_internal_tag(&app, group.id, group_name, "d").await;
    let (_tag_e, name_e) = create_internal_tag(&app, group.id, group_name, "e").await;

    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[
            &format!("write:{name_p1}"),
            &format!("write:{name_p2}"),
            &format!("write:{name_p3}"),
            &format!("write:{name_a}"),
            &format!("write:{name_b}"),
            &format!("write:{name_d}"),
            &format!("write:{name_e}"),
        ],
    )
    .await;

    // 1. グローバル上限(既定30)を28まで単票で埋める(per_tag_max=10 を
    // 個々のタグで超えないよう3タグに分散 - 10+10+8=28)。
    for _ in 0..10 {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{name_p1}"),
            &key,
            json!({ "v": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
    }
    for _ in 0..10 {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{name_p2}"),
            &key,
            json!({ "v": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
    }
    for _ in 0..8 {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{name_p3}"),
            &key,
            json!({ "v": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
    }

    if delete_tag {
        sqlx::query("DELETE FROM tags WHERE id = ?")
            .bind(tag_a)
            .execute(&app.pool)
            .await
            .unwrap();
    } else {
        // テスト専用 DB で a の監査だけ失敗させる。b の監査・書き込みは続く。
        sqlx::query(
            "CREATE TRIGGER refuse_a BEFORE INSERT ON hub_write_audit
             WHEN NEW.external_name_snapshot = 'mem.t20-rate.a'
             BEGIN SELECT RAISE(ABORT, 'audit failure for a'); END",
        )
        .execute(&app.pool)
        .await
        .unwrap();
    }

    // 3. [a, b] をバッチ書き込みする。
    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_a, "v": 1 },
                { "tag": name_b, "v": 1 },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    assert_eq!(writes[0]["tag"], name_a);
    assert_eq!(writes[0]["ok"], false, "{body:?}");
    assert_eq!(writes[1]["tag"], name_b);
    if delete_tag {
        assert_eq!(writes[0]["error"], "write_target_changed", "{body:?}");
        assert_eq!(writes[1]["ok"], false);
        assert_eq!(writes[1]["error"], "batch_aborted");
    } else {
        assert_eq!(writes[0]["error"], "audit_write_failed", "{body:?}");
        assert_eq!(writes[1]["ok"], true, "{body:?}");
    }

    // 28 件から、事前拒否なら 2 件、b だけ成功なら 1 件の余裕が残る。
    let remaining = if delete_tag {
        vec![&name_b, &name_d]
    } else {
        vec![&name_d]
    };
    for name in remaining {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/{name}"),
            &key,
            json!({ "v": 1 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name}: {body:?}");
    }

    // どちらもここで 30 件。次の書き込みで初めて 429。
    let (status, body) = v1_post(
        &app.router,
        &format!("/api/v1/values/{name_e}"),
        &key,
        json!({ "v": 1 }),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body:?}");
    assert_eq!(body["error"], "rate_limited");
}

// ---------------------------------------------------------------------------
// T20 ①a (docs/hub/banto-hub-t20-design.md §3.1): a recipe batch mixing numeric
// and string tags on the same connection - one `handle.write` job carries
// both `BatchWriteRequest::Numeric` and `BatchWriteRequest::String` entries,
// and both land on the simulator's wire correctly.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_mixing_a_string_tag_and_a_numeric_tag_lands_both_on_the_wire() {
    let app = test_app("mixed-string-numeric-batch").await;
    let sim = Simulator::start().await;

    let (group_id, group_name) = setup_connection(&app, "line1", sim.addr.port()).await;
    let (_tag_num, name_num) = create_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let (_tag_str, name_str) = create_string_tag(
        &app,
        "line1",
        group_id,
        &group_name,
        "recipe",
        "D3000",
        5,
        "utf8",
    )
    .await;

    app.write_control.enable();
    let (key, _id) = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_num}"), &format!("write:{name_str}")],
    )
    .await;

    let (status, body) = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({
            "writes": [
                { "tag": name_num, "v": 999 },
                { "tag": name_str, "v": "テスト" },
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let writes = body["writes"].as_array().unwrap();
    for w in writes {
        assert_eq!(w["ok"], true, "{w:?}");
    }

    assert_eq!(sim.get_word(SlmpDevice::D, 100), 999);
    let landed: Vec<u8> = (0..5)
        .flat_map(|i| sim.get_word(SlmpDevice::D, 3000 + i).to_le_bytes())
        .collect();
    let mut expected = "テスト".as_bytes().to_vec();
    expected.resize(10, 0x00);
    assert_eq!(landed, expected);

    sim.stop();
}
