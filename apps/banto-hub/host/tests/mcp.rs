//! T19 S5 の統合テスト（docs/hub/banto-hub-t19-design.md §3.7・UX-41）:
//! `POST /mcp`（自前の最小 JSON-RPC 2.0）の E2E。
//!
//! `tests/write.rs`と同じ`TestApp`パターン（`api_router`で完全な
//! router を組み立て、`tower::ServiceExt::oneshot`で HTTP レベルから叩く）
//! を使う - これにより「`crate::mcp::mcp_router`が`crate::write_path::execute_write`
//! をそのまま呼んでいる（ゲートを再実装していない）」ことを、実際に
//! シミュレータへ値が届くかどうかで直接検証できる（`write.rs`の
//! E2E ハッピーパスと同じ考え方）。
//!
//! `write.rs`と違い、この`test_app`は**ロックダウンしない**（ローカル管理モードの
//! まま）で返す - ロックダウン前後の両方の挙動を1ファイルでテストしたい
//! ため、各テストが必要なときだけ`app.local_admin.lock_down()`を呼ぶ。

use banto_hub_core::db::Db;
use banto_hub_core::rest::user_session_lookup;
use banto_server::SessionValidation;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use axum::Router;
use banto_collect::{BackoffConfig, CollectorOptions};
use banto_core::ListParams;
use banto_hub_core::api_keys::ApiKeysService;
use banto_hub_core::audit::AuditLogService;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_hub_core::computed::{ComputedEngine, ServerTagStore};
use banto_hub_core::controller::{CollectionController, CollectionState, RunMode};
use banto_hub_core::db::init_db;
use banto_hub_core::grpc::{GrpcServer, GrpcService};
use banto_hub_core::hub::CollectorManager;
use banto_hub_core::local_admin::LocalAdminService;
use banto_hub_core::rest::api_router_with_controller;
use banto_hub_core::settings::{HubSettingsExt, SettingsService};
use banto_hub_core::users::UsersService;
use banto_hub_core::write_audit::WriteAuditService;
use banto_hub_core::write_control::WriteControl;
use banto_plc::modbus::simulator::Simulator as ModbusSimulator;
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
use common::TempEnv;

/// Temp-dir prefix passed to `TempEnv::new` (see `tests/common/mod.rs`).
const TEMP_ENV_PREFIX: &str = "banto-hub-mcp-it";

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
    router: Router,
    admin_token: String,
    pool: SqlitePool,
    manager: Arc<CollectorManager>,
    write_control: Arc<WriteControl>,
    write_audit: WriteAuditService,
    /// テストごとに任意のタイミングでロックダウンできるよう、router 構築に
    /// 使った `LocalAdminService` と同じインスタンスのハンドルを持つ
    /// （`LocalAdminService::state()`が返す`LocalAdminState`は
    /// `Arc<AtomicBool>`共有なので、ここから`lock_down()`すれば router 側の
    /// `crate::mcp`が見る状態も即座に変わる）。
    local_admin: LocalAdminService,
    /// 製品と同じ入口で収集を起こす（router には渡さない）。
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

/// `locked_down = false`（ローカル管理モードのまま）で返す - `write.rs`の
/// `test_app`と違い、ここでは呼び出し元が必要なときだけ
/// `app.local_admin.lock_down().await`する。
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
    let mqtt = Arc::new(banto_hub_core::mqtt::MqttPublisher::new(manager.clone()));
    let api_keys = ApiKeysService::new(pool.clone());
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

    // REST の `/api/collection/start`・`stop` と試験の `commit_and_start` が同じ
    // controller を使う。
    let controller = Arc::new(CollectionController::new(manager.clone()));
    let router = api_router_with_controller(
        users,
        audit,
        manager.plc_connections(),
        CollectionGroupService::new(pool.clone()),
        TagService::new(pool.clone()),
        api_keys,
        manager.clone(),
        controller.clone(),
        auth,
        local_admin.clone(),
        events_tx,
        write_control.clone(),
        write_audit.clone(),
        mqtt,
        grpc_server,
        banto_hub_core::profile_paths::DEFAULT_PROFILE_ID.to_string(),
    );

    TestApp {
        router,
        admin_token,
        pool,
        manager,
        write_control,
        write_audit,
        local_admin,
        controller,
        _env: env,
    }
}

/// MCP の監査・保留中の変更に残る API キーの主体表記 `"{name}（{prefix}）"`
/// （`ApiKeyContext::actor_label`）。平文キーは `bh_{prefix 8文字}_{secret}`。
/// #713: 失効キーの削除で名前を再利用できるため、名前だけでは区別できない。
fn actor_label(plaintext_key: &str, name: &str) -> String {
    format!("{name}（{}）", &plaintext_key[3..11])
}

/// タグ・グループ・接続を1本作って 収集開始まで済ませ、`(tag_id,
/// external_name)` を返す共通フィクスチャ (`write.rs::make_tag`と同型)。
#[allow(clippy::too_many_arguments)]
async fn make_tag(
    app: &TestApp,
    conn_name: &str,
    port: u16,
    tag_name: &str,
    address: &str,
    data_type: &str,
    writable: bool,
    enabled: bool,
) -> (i64, String) {
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input(conn_name, port))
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

/// [`make_tag`]の string タグ版(T20 ①a、docs/hub/banto-hub-t20-design.md
/// §3.1)。`writable`/`enabled`は常に true。
async fn make_string_tag(
    app: &TestApp,
    conn_name: &str,
    port: u16,
    tag_name: &str,
    address: &str,
    string_length: i64,
) -> (i64, String) {
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input(conn_name, port))
        .await
        .unwrap();
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn.id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(TagInput {
            string_length: Some(string_length),
            string_encoding: "utf8".to_string(),
            ..tag_input(tag_name, group.id, address, "string", true, true)
        })
        .await
        .unwrap();
    app.commit_and_start().await;
    (tag.id, format!("{conn_name}.fast.{tag_name}"))
}

/// `POST /mcp` を叩く - `bearer` が `None` なら `Authorization` ヘッダ自体を
/// 付けない。JSON-RPC の応答本体を返す(通知の 202 は body が空になりうる
/// ので `Value::Null` にフォールバックする)。
async fn mcp_post(router: &Router, bearer: Option<&str>, body: Value) -> (StatusCode, Value) {
    let mut request = HttpRequest::post("/mcp").header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = router
        .clone()
        .oneshot(
            request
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

fn rpc(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

fn tools_call(name: &str, arguments: Value) -> Value {
    rpc(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

async fn write_audit_row_count(app: &TestApp) -> u64 {
    // 拒否の監査は周期の書き手が書く(#945 の総点検)。読む前に今すぐ 1 周期ぶん書く。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    app.write_audit
        .list(ListParams::default())
        .await
        .expect("write_audit.list")
        .total_count
}

/// 最新の書込み監査 1 行の (外部名, result, detail)。
async fn last_audit_row(app: &TestApp) -> (String, String, String) {
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    sqlx::query_as(
        "SELECT external_name_snapshot, result, COALESCE(detail, '')          FROM hub_write_audit ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.pool)
    .await
    .expect("a write audit row")
}

// ---------------------------------------------------------------------------
// 1. initialize / tools/list
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initialize_returns_tool_capabilities() {
    let app = test_app("initialize").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        rpc("initialize", json!({ "protocolVersion": "2025-06-18" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
    assert!(body["result"]["capabilities"]["tools"].is_object());
    assert_eq!(body["result"]["serverInfo"]["name"], "banto-hub");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_list_returns_only_the_expected_tools() {
    let app = test_app("tools-list").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("tools/list", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let tools = body["result"]["tools"].as_array().expect("tools array");
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "check_expression",
            "create_api_key",
            "create_connection",
            "create_db_resource",
            "create_group",
            "create_sink_group",
            "create_tag",
            "delete_connection",
            "delete_group",
            "delete_sink_group",
            "delete_tag",
            "get_clock_sync",
            "get_db_resource",
            "get_grpc_settings",
            "get_mqtt_settings",
            "get_retention",
            "get_server_status",
            "get_sink_group",
            "get_tag",
            "list_api_keys",
            "list_connections",
            "list_db_resources",
            "list_drivers",
            "list_groups",
            "list_sink_groups",
            "list_tags",
            "lock_down",
            "read_plc_clock",
            "read_tag_now",
            "read_tag_values",
            "revoke_api_key",
            "set_collection",
            "set_grpc_settings",
            "set_mqtt_settings",
            "set_retention",
            "set_write_control",
            "test_connection",
            "test_saved_connection",
            "update_connection",
            "update_db_resource",
            "update_group",
            "update_sink_group",
            "update_tag",
            "validate_db_resource",
            "write_recipe",
            "write_tag_value",
        ]
    );
}

/// #533（2026-10-08 オーナー決定「Hub はしきい値を持たない」）: タグのツール
/// （`create_tag`/`update_tag`）の入力スキーマはしきい値を載せず、
/// `update_tag` の必須項目にも無い。説明文は「Hub では持たない」と案内する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_tool_schemas_do_not_advertise_thresholds() {
    let app = test_app("tools-list-no-thresholds").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("tools/list", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let tools = body["result"]["tools"].as_array().expect("tools array");
    for name in ["create_tag", "update_tag"] {
        let tool = tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} is listed"));
        let schema = &tool["inputSchema"];
        let properties = schema["properties"].as_object().expect("properties");
        assert!(
            properties.keys().all(|key| !key.starts_with("threshold")),
            "{name}: {:?}",
            properties.keys().collect::<Vec<_>>()
        );
        let required = schema["required"].as_array().expect("required");
        assert!(
            required
                .iter()
                .all(|key| !key.as_str().unwrap().starts_with("threshold")),
            "{name}: {required:?}"
        );
        assert!(
            tool["description"]
                .as_str()
                .unwrap()
                .contains("しきい値(H/HH/L/LL)は Hub では持たない"),
            "{name}: {}",
            tool["description"]
        );
    }
}

/// #533: `create_tag`/`update_tag` にしきい値を**値付きで**送ると、黙って捨てずに
/// 入力エラー（どの項目かが分かる）で断り、何も作らない・変えない。`null` は
/// 通る（#533 より前のクライアントは空欄を `null` で送っていた）。
///
/// 反証（2026-10-09 実施）: `TagPayload::unaccepted_field_errors`（`reject_unaccepted_fields`
/// の中身）が常に空を返すようにすると、作成が通って `isError` が `false` になり
/// 落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_tools_reject_thresholds_with_values() {
    let app = test_app("s1d-tag-thresholds").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15023).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let before_rows = tags_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp01",
                "collectionGroupId": group.id,
                "address": "D100",
                "dataType": "u16",
                "thresholdH": 80,
                "thresholdLl": null,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("thresholdH"), "{text}");
    assert!(!text.contains("thresholdLl"), "{text}");
    assert!(text.contains("banto-hub はしきい値を持ちません"), "{text}");
    assert_eq!(tags_row_count(&app).await, before_rows);

    // `null` は通る。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp01",
                "collectionGroupId": group.id,
                "address": "D100",
                "dataType": "u16",
                "thresholdH": null,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let id = serde_json::from_str::<Value>(text).unwrap()["created"]["id"]
        .as_i64()
        .unwrap();

    let mut args = full_tag_update_args(id, group.id, "temp01", "D100", None);
    args["thresholdHh"] = json!(90);
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_tag", args),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("thresholdHh"), "{text}");
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM tags WHERE id = ?")
        .bind(id)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(revision, 1, "the rejected update must not change the tag");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_method_is_a_json_rpc_error() {
    let app = test_app("unknown-method").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("bogus/method", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["error"]["code"], -32601);
}

// ---------------------------------------------------------------------------
// 1b. 骨組みの固定（#1161 PR2: 骨組みを crates/banto-mcp に移す前後で応答が
//     1 バイトも変わらないことを確かめる）
// ---------------------------------------------------------------------------

/// `POST /mcp` を生のバイト列で叩く（不正な JSON を送るため）。応答は
/// 本文を JSON に読めなければ `Value::Null`。
async fn mcp_post_raw(router: &Router, bearer: &str, body: &'static [u8]) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post("/mcp")
                .header("content-type", "application/json")
                .header("Authorization", format!("Bearer {bearer}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// `tools/list` の `result` 全体（ツールの名前・順・説明・inputSchema）を
/// `tests/snapshots/mcp_tools_list.json` と完全一致で比べる。再生成は
/// `UPDATE_MCP_TOOLS_SNAPSHOT=1 cargo test -p banto-hub-host --test mcp tools_list_snapshot`。
/// 比較は `serde_json::Value`（オブジェクトのキー順は問わないが、配列の
/// ツールの順は問う）、ファイルは整形した JSON。
/// `get_tag`・`create_tag`・`update_tag` の結果の `writable` は実効の可否、`readOnlyMark` は印、
/// `notWritableReason` は書けない理由
/// （更新は印を保つ）。入力の `writable` は `null` を含めて断り、何も保存せず積まない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_tools_return_the_effective_writable_and_refuse_it_as_input() {
    let app = test_app("tag-writable-effective").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    // 番地は Modbus の形。
    let conn_id = PlcConnectionService::new(app.pool.clone())
        .create(PlcConnectionInput {
            protocol: "modbus-tcp".to_string(),
            word_order: "high_low".to_string(),
            ..slmp_conn_input("line1", 15024)
        })
        .await
        .unwrap()
        .id;
    let groups = CollectionGroupService::new(app.pool.clone());
    let group = groups
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let off = groups
        .create(CollectionGroupInput {
            writable: false,
            ..group_input("off", conn_id, 100)
        })
        .await
        .unwrap();
    let call = async |name: &str, args: Value| {
        let (status, body) = mcp_post(&app.router, Some(&admin_key), tools_call(name, args)).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let failed = body["result"]["isError"] == true;
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        (failed, text.to_string())
    };
    let ok = async |name: &str, args: Value| -> Value {
        let (failed, text) = call(name, args).await;
        assert!(!failed, "{name}: {text}");
        serde_json::from_str(&text).unwrap()
    };
    let shown = |tag: &Value| {
        ["writable", "readOnlyMark", "notWritableReason"].map(|field| tag[field].clone())
    };

    let mut ids = Vec::new();
    // (名前, 番地, グループ, 印, 書けない理由)。Modbus の 3xxxx は読み取り専用。
    let cases = [
        ("off", "400001", off.id, false, Some("group")),
        ("marked", "400002", group.id, true, Some("readOnlyMark")),
        ("input", "300001", group.id, false, Some("address")),
        ("ok", "400003", group.id, false, None),
    ];
    for (name, address, group_id, mark, reason) in cases {
        let args = json!({"name": name, "collectionGroupId": group_id, "address": address,
            "dataType": "u16"});
        let created = ok("create_tag", args).await;
        // 作成の時点では、どのタグにも印が無い。
        let reason = reason.filter(|_| !mark);
        assert_eq!(
            shown(&created["created"]),
            [json!(reason.is_none()), json!(false), json!(reason)],
            "{name}"
        );
        ids.push(created["created"]["id"].as_i64().unwrap());
    }
    sqlx::query("UPDATE tags SET writable = 0 WHERE name = 'marked'")
        .execute(&app.pool)
        .await
        .unwrap();
    for (id, (name, address, group_id, mark, reason)) in ids.iter().zip(cases) {
        let expected = [json!(reason.is_none()), json!(mark), json!(reason)];
        let got = ok("get_tag", json!({ "id": id })).await;
        assert_eq!(shown(&got["tag"]), expected, "get_tag {name}");
        let args = full_tag_update_args(*id, group_id, name, address, None);
        let updated = ok("update_tag", args).await;
        assert_eq!(shown(&updated["updated"]), expected, "update_tag {name}");
    }

    let rows = "SELECT name, writable, revision FROM tags ORDER BY id";
    let before: Vec<(String, bool, i64)> = sqlx::query_as(rows).fetch_all(&app.pool).await.unwrap();
    for value in [json!(true), json!(false), Value::Null] {
        let create = json!({"name": "new", "collectionGroupId": group.id, "address": "400010",
            "dataType": "u16", "writable": value});
        let mut update = full_tag_update_args(ids[3], group.id, "renamed", "400003", None);
        update["writable"] = value.clone();
        for (tool, args) in [("create_tag", create), ("update_tag", update)] {
            let (failed, text) = call(tool, args).await;
            assert!(
                failed && text.contains("writable"),
                "{tool} {value}: {text}"
            );
        }
    }
    let after: Vec<(String, bool, i64)> = sqlx::query_as(rows).fetch_all(&app.pool).await.unwrap();
    assert_eq!(after, before);
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_list_snapshot_matches() {
    let app = test_app("tools-list-snapshot").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("tools/list", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let actual = body["result"].clone();
    assert!(actual["tools"].is_array(), "{body:?}");

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
        .join("mcp_tools_list.json");
    if matches!(
        std::env::var("UPDATE_MCP_TOOLS_SNAPSHOT").as_deref(),
        Ok("1")
    ) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut text = serde_json::to_string_pretty(&actual).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
        return;
    }
    let expected: Value = serde_json::from_str(
        &std::fs::read_to_string(&path)
            .expect("snapshot missing; run with UPDATE_MCP_TOOLS_SNAPSHOT=1"),
    )
    .expect("snapshot parse");
    assert!(
        actual == expected,
        "tools/list differs from tests/snapshots/mcp_tools_list.json; review the diff and regenerate with UPDATE_MCP_TOOLS_SNAPSHOT=1"
    );
}

/// `initialize` は `protocolVersion` を送れば echo し、送らなければ既定
/// （`2025-06-18`）を返す。`serverInfo` は `banto-hub` と HUB の版。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn initialize_without_protocol_version_uses_the_default() {
    let app = test_app("initialize-default").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("initialize", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(body["result"]["capabilities"], json!({ "tools": {} }));
    assert_eq!(body["result"]["serverInfo"]["name"], "banto-hub");
    assert_eq!(
        body["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );

    // params 自体が無い initialize も既定になる。
    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        json!({ "jsonrpc": "2.0", "id": 7, "method": "initialize" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["id"], 7);
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");

    // 別の版を送ればそのまま echo する。
    let (_, body) = mcp_post(
        &app.router,
        Some(&key),
        rpc("initialize", json!({ "protocolVersion": "2024-11-05" })),
    )
    .await;
    assert_eq!(body["result"]["protocolVersion"], "2024-11-05");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ping_returns_an_empty_object() {
    let app = test_app("ping-result").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("ping", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_method_message_names_the_method() {
    let app = test_app("unknown-method-msg").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (_, body) = mcp_post(&app.router, Some(&key), rpc("bogus/method", json!({}))).await;
    assert_eq!(
        body,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32601, "message": "unknown method: bogus/method" },
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tools_call_envelope_errors_are_invalid_params() {
    let app = test_app("tools-call-envelope").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    // 未知のツール。
    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("no_such_tool", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32602, "message": "unknown tool: no_such_tool" },
        })
    );

    // params 無し。
    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32602, "message": "params is required" },
        })
    );

    // params.name 無し。
    let (_, body) = mcp_post(&app.router, Some(&key), rpc("tools/call", json!({}))).await;
    assert_eq!(
        body,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32602, "message": "params.name (string) is required" },
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_json_is_a_parse_error_with_http_200() {
    let app = test_app("parse-error").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post_raw(&app.router, &key, b"{ not json").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": { "code": -32700, "message": "Parse error" },
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_envelopes_are_invalid_request_with_http_200() {
    let app = test_app("invalid-request").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    // jsonrpc が "2.0" でない（id は応答に引き継ぐ）。
    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        json!({ "jsonrpc": "1.0", "id": 5, "method": "ping" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "error": { "code": -32600, "message": "Invalid Request" },
        })
    );

    // method が無い。
    let (_, body) = mcp_post(
        &app.router,
        Some(&key),
        json!({ "jsonrpc": "2.0", "id": 6 }),
    )
    .await;
    assert_eq!(body["id"], 6);
    assert_eq!(body["error"]["code"], -32600);

    // method が文字列でない。
    let (_, body) = mcp_post(
        &app.router,
        Some(&key),
        json!({ "jsonrpc": "2.0", "id": 8, "method": 3 }),
    )
    .await;
    assert_eq!(body["id"], 8);
    assert_eq!(body["error"]["code"], -32600);

    // 不正な封筒で id も無ければ id は null。
    let (_, body) = mcp_post(&app.router, Some(&key), json!({ "jsonrpc": "2.0" })).await;
    assert_eq!(body["id"], Value::Null);
    assert_eq!(body["error"]["code"], -32600);

    // 配列（バッチ）は受けない。
    let (_, body) = mcp_post(&app.router, Some(&key), json!([rpc("ping", json!({}))])).await;
    assert_eq!(body["error"]["code"], -32600);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notifications_without_id_are_accepted_with_an_empty_body() {
    let app = test_app("notification").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let response = app
        .router
        .clone()
        .oneshot(
            HttpRequest::post("/mcp")
                .header("content-type", "application/json")
                .header("Authorization", format!("Bearer {key}"))
                .body(Body::from(
                    serde_json::to_vec(
                        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                    )
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(bytes.is_empty());
}

// ---------------------------------------------------------------------------
// 2. 認証: キー無し/不正/セッション token はいずれも 401
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_authorization_header_is_401() {
    let app = test_app("auth-missing").await;
    let (status, _) = mcp_post(&app.router, None, rpc("ping", json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_api_key_is_401() {
    let app = test_app("auth-invalid").await;
    let (status, _) = mcp_post(
        &app.router,
        Some("bh_this_is_not_a_real_key"),
        rpc("ping", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// #434: 各状態のキー（有効・失効・トリップ・期限切れ・存在しない）を DB に作る。
async fn keys_in_each_state(pool: &SqlitePool) -> Vec<(&'static str, String)> {
    let service = ApiKeysService::new(pool.clone());
    let scopes = || vec!["admin".to_string()];
    let valid = service.issue("state-valid", scopes(), None).await.unwrap();
    let revoked = service
        .issue("state-revoked", scopes(), None)
        .await
        .unwrap();
    service.revoke(revoked.id).await.unwrap();
    let tripped = service
        .issue("state-tripped", scopes(), None)
        .await
        .unwrap();
    service.trip(tripped.id).await.unwrap();
    let expired = service
        .issue("state-expired", scopes(), Some(1))
        .await
        .unwrap();
    vec![
        ("valid", valid.key),
        ("revoked", revoked.key),
        ("tripped", tripped.key),
        ("expired", expired.key),
        (
            "unknown",
            "bh_ZZZZZZZZ_well-formed-but-unregistered".to_string(),
        ),
    ]
}

/// #434: 無効なキー（失効・トリップ・期限切れ・存在しない）は、DB が答えて
/// いれば 401 のまま。照合そのものができない（DB エラー）ときは、有効な
/// キーでも 401 ではなく 500 を返す（キーが無効だと分かったわけではない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_check_failure_is_500_while_invalid_keys_stay_401() {
    let app = test_app("auth-check-failure").await;
    let keys = keys_in_each_state(&app.pool).await;
    for (label, key) in &keys {
        let (status, body) = mcp_post(&app.router, Some(key), rpc("ping", json!({}))).await;
        // #435: トリップは「認証はできたが今は使えない」ので 403 `key_tripped`
        // （REST のタグ空間と同じ。以前の MCP は 401）。
        let expected = match *label {
            "valid" => StatusCode::OK,
            "tripped" => StatusCode::FORBIDDEN,
            _ => StatusCode::UNAUTHORIZED,
        };
        assert_eq!(status, expected, "{label}: {body:?}");
        if *label == "tripped" {
            assert_eq!(body["error"], "key_tripped", "{body:?}");
        }
    }

    sqlx::query("ALTER TABLE api_keys RENAME TO api_keys_away")
        .execute(&app.pool)
        .await
        .expect("move api_keys away");
    for (label, key) in &keys {
        let (status, body) = mcp_post(&app.router, Some(key), rpc("ping", json!({}))).await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{label}: the key could not be checked, so it is not a 401: {body:?}"
        );
        assert_eq!(body["kind"], "storage", "{label}: {body:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_token_is_401_not_accepted_for_mcp() {
    let app = test_app("auth-session-token").await;
    // オーナー決定4: セッション token(`bh_`で始まらない)は不可。
    let (status, _) = mcp_post(&app.router, Some(&app.admin_token), rpc("ping", json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// 3. read-only キー: list_tags/read_tag_values は使えるが write は
//    missing_write_scope の isError。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_key_can_list_and_read_but_not_write() {
    let app = test_app("read-only").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) =
        mcp_post(&app.router, Some(&key), tools_call("list_tags", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false);
    let tags = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(tags.contains(&external_name), "{tags}");

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("read_tag_values", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false);

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 1 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_write_scope"), "{text}");
    // #711: スコープ外の拒否も監査に残る（タグは実在するので tag_id が入る）。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let row: (String, String, String) = sqlx::query_as(
        "SELECT external_name_snapshot, result, detail FROM hub_write_audit WHERE tag_id > 0",
    )
    .fetch_one(&app.pool)
    .await
    .expect("one rejected row");
    assert_eq!(
        row,
        (
            external_name.clone(),
            "rejected".into(),
            "missing_write_scope".into()
        )
    );

    sim.stop();
}

// ---------------------------------------------------------------------------
// 4. per-tag read フィルタ: can_read_value が false のタグは list_tags/
//    read_tag_values に出ない。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_publication_filters_mcp_value_tools_but_not_admin_configuration() {
    let app = test_app("mcp-publication").await;
    let sim = Simulator::start().await;
    let (id, hidden) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp",
        "D100",
        "u16",
        false,
        true,
    )
    .await;
    let (_, shown) = make_tag(
        &app,
        "line2",
        sim.addr.port(),
        "press",
        "D200",
        "u16",
        false,
        true,
    )
    .await;
    let group = app.manager.tag_map().get(&hidden).unwrap().ids.1;
    let key = common::published_key(&app.pool, "reader-admin", &["admin"])
        .await
        .0;
    let scoped = common::legacy_key(&app.pool, "scoped", &[&format!("read:{hidden}")])
        .await
        .0;
    let publish = async |mcp: bool| {
        let request = HttpRequest::put(format!("/api/collection-groups/{group}/publication"))
            .header("Authorization", format!("Bearer {}", app.admin_token))
            .header("X-Banto-Client", "banto")
            .header("Content-Type", "application/json")
            .body(Body::from(
                json!({"rest":true,"grpc":false,"mcp":mcp,"mqtt":true,"opcua":true}).to_string(),
            ))
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["activity"]["restRecentKeys"]["count"], 0);
        body["activity"]["mcpRecentKeys"]["count"].as_u64().unwrap()
    };
    let call = async |token: &str, name: &str, args: Value| {
        let (status, body) = mcp_post(&app.router, Some(token), tools_call(name, args)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let result = &body["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (
            result["isError"].as_bool().unwrap(),
            serde_json::from_str::<Value>(text).unwrap(),
        )
    };
    assert_eq!(publish(false).await, 0);
    for (name, args, field) in [
        ("list_tags", json!({}), "tags"),
        ("read_tag_values", json!({}), "values"),
        (
            "read_tag_values",
            json!({"tags":[hidden,shown,"unknown.tag.name"]}),
            "values",
        ),
    ] {
        let (error, payload) = call(&key, name, args.clone()).await;
        assert!(!error, "{payload}");
        assert_eq!(payload[field].as_array().unwrap().len(), 1);
        assert!(payload.to_string().contains(&shown));
        assert!(!payload.to_string().contains(&hidden));
        let (error, payload) = call(&scoped, name, args).await;
        assert!(!error, "{payload}");
        assert_eq!(payload[field], json!([]));
    }
    for name in [&hidden[..], "unknown.tag.name"] {
        assert_eq!(
            call(&key, "read_tag_now", json!({"tag":name})).await,
            (true, json!({"error":"not_found"}))
        );
    }
    let (error, config) = call(&key, "get_tag", json!({"id":id})).await;
    assert!(!error);
    assert_eq!(config["tag"]["id"], id);
    assert_eq!(publish(true).await, 2);
    let (_, listed) = call(&scoped, "list_tags", json!({})).await;
    assert_eq!(listed["tags"][0]["name"], hidden);
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_tag_read_scope_filters_both_list_tags_and_read_tag_values() {
    let app = test_app("per-tag-read").await;
    let sim = Simulator::start().await;
    let (_t1, visible) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    // 同じグループの2本目のタグ(別アドレス) - read スコープを1本目にしか
    // 与えないので、こちらは見えないはず。
    let hidden_tag = TagService::new(app.pool.clone())
        .create(tag_input(
            "temp02",
            CollectionGroupService::new(app.pool.clone())
                .list(ListParams::default())
                .await
                .unwrap()
                .rows[0]
                .id,
            "D200",
            "u16",
            true,
            true,
        ))
        .await
        .unwrap();
    app.commit_and_start().await;
    let hidden = format!("line1.fast.{}", hidden_tag.name);

    let key = common::legacy_key(&app.pool, "scoped", &[&format!("read:{visible}")])
        .await
        .0;

    let (_status, body) =
        mcp_post(&app.router, Some(&key), tools_call("list_tags", json!({}))).await;
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(&visible), "{text}");
    assert!(!text.contains(&hidden), "{text}");

    let (_status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("read_tag_values", json!({})),
    )
    .await;
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(&visible), "{text}");
    assert!(!text.contains(&hidden), "{text}");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 5. write スコープ付きキー・ロックダウン前: ゲートに到達していることを
//    not-found / not-writable の拒否と、成功系(シミュレータへの着弾)の
//    両方で確認する。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_before_lockdown_unknown_tag_reaches_the_gate_as_not_found() {
    let app = test_app("write-not-found").await;
    // 製品の router（`api_router_with_controller`）は書込み前に収集が
    // Running であることを要求する（`CollectionNotRunning` ゲート）。
    app.commit_and_start().await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "writer", &["write:nope.nope.nope"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": "nope.nope.nope", "value": 1 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("not_found"), "{text}");
    // #711: catalog に無いタグの拒否も監査に残る（tag_id は 0）。
    app.write_audit
        .write_pending()
        .await
        .expect("write pending rejections");
    let row: (i64, String, String, String) = sqlx::query_as(
        "SELECT tag_id, external_name_snapshot, result, detail FROM hub_write_audit",
    )
    .fetch_one(&app.pool)
    .await
    .expect("one rejected row");
    assert_eq!(
        row,
        (
            0,
            "nope.nope.nope".into(),
            "rejected".into(),
            "not_found".into()
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_before_lockdown_not_writable_tag_reaches_the_gate() {
    let app = test_app("write-not-writable").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        false,
        true,
    )
    .await;
    app.write_control.enable();
    let key = common::published_key(&app.pool, "writer", &[]).await.0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 1 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("not_writable"), "{text}");
    assert_eq!(
        last_audit_row(&app).await,
        (
            external_name.clone(),
            "rejected".into(),
            "not_writable".into()
        )
    );
    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_before_lockdown_success_lands_on_the_wire_through_execute_write() {
    let app = test_app("write-success").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 4321 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("\"result\":\"ok\""), "{text}");

    assert_eq!(
        sim.get_word(SlmpDevice::D, 100),
        4321,
        "MCP write must go through the same execute_write gate as REST and land on the wire"
    );

    let tag_key = format!("tag:{tag_id}");
    assert!(
        wait_until(Duration::from_secs(10), || async {
            app.manager
                .current_values()
                .and_then(|c| c.get(&tag_key))
                .map(|s| s.value)
                == Some(Some(4321.0))
        })
        .await,
        "collection should read back the value MCP just wrote"
    );

    sim.stop();
}

/// #1201: `write_tag_value` の結果に監査の行の `audit_id` と受けた `correlation_id` が付き、
/// 形が不正な申告は監査に残さず・書かずに断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_tag_value_returns_audit_id_and_rejects_a_bad_correlation_id() {
    let app = test_app("write-correlation").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({
                "tag": external_name,
                "value": 11,
                "correlation_id": "mcp-1",
                "on_behalf_of": "山田",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let result: Value = serde_json::from_str(text).unwrap();
    assert_eq!(result["correlation_id"], "mcp-1");
    let audit_id = result["audit_id"].as_i64().expect("audit_id");
    let claims: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT correlation_id, operator_claim FROM hub_write_audit WHERE id = ?")
            .bind(audit_id)
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert_eq!(
        claims,
        (Some("mcp-1".to_string()), Some("山田".to_string()))
    );

    let rows_before = write_audit_row_count(&app).await;
    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 12, "correlation_id": "bad id" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("invalid_correlation_id"), "{text}");
    assert_eq!(write_audit_row_count(&app).await, rows_before);
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 11, "nothing was sent");

    sim.stop();
}

/// T20 ①a (docs/hub/banto-hub-t20-design.md §3.1): `write_tag_value` は文字列
/// タグへの書き込みでも(数値と同様に)`execute_write`をそのまま通り、
/// シミュレータのワイヤへ UTF-8 バイト列が届く。MCP がゲートを独自実装
/// していない証拠(既存の数値テストと対になる)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_before_lockdown_string_tag_success_lands_utf8_bytes_on_the_wire() {
    let app = test_app("write-success-string").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) =
        make_string_tag(&app, "line1", sim.addr.port(), "recipe", "D3000", 5).await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "writer", &["write:line1.fast.recipe"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": "テスト" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("\"result\":\"ok\""), "{text}");

    let landed: Vec<u8> = (0..5)
        .flat_map(|i| sim.get_word(SlmpDevice::D, 3000 + i).to_le_bytes())
        .collect();
    let mut expected = "テスト".as_bytes().to_vec();
    expected.resize(10, 0x00);
    assert_eq!(
        landed, expected,
        "MCP string write must go through the same execute_write gate as REST and land on the wire"
    );

    sim.stop();
}

// ---------------------------------------------------------------------------
// 6. ロックダウン後(最重要): execute_write を一切呼ばずアドバイザリのみを
//    返し、実際に値が書き込まれないことを固定する。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_after_lockdown_is_advisory_only_and_never_calls_execute_write() {
    let app = test_app("write-lockdown").await;
    let sim = Simulator::start().await;
    let (tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"])
        .await
        .0;

    app.local_admin
        .lock_down()
        .await
        .expect("lock_down (an admin account already exists)");
    assert!(app.local_admin.is_locked_down());

    let audit_rows_before = write_audit_row_count(&app).await;
    let wire_value_before = sim.get_word(SlmpDevice::D, 100);

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 9999 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(
        body["result"]["isError"], true,
        "locked-down write must be an advisory (isError), never a real write: {body:?}"
    );
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("ロックダウン"), "{text}");
    assert!(text.contains(&external_name), "{text}");
    assert!(text.contains("9999"), "{text}");

    // 決定的な証拠: `execute_write`(gate 8)を呼んでいれば必ず
    // write_audit 行が増える(log-before-write)。増えていない = 呼んでいない。
    assert_eq!(
        write_audit_row_count(&app).await,
        audit_rows_before,
        "execute_write must not run once locked down (no new write_audit row)"
    );
    // 決定的な証拠その2: 実機(シミュレータ)の値も変化しない。
    assert_eq!(
        sim.get_word(SlmpDevice::D, 100),
        wire_value_before,
        "the simulated PLC register must be untouched once locked down"
    );

    let _ = tag_id;
    sim.stop();
}

// ---------------------------------------------------------------------------
// 7. get_server_status: lockedDown を必ず含む。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_server_status_reports_locked_down() {
    let app = test_app("status-locked-down").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (_status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("get_server_status", json!({})),
    )
    .await;
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let status: Value = serde_json::from_str(text).unwrap();
    assert_eq!(status["lockedDown"], false);
    // #1295: `compute_status` をそのまま使うので `hub_id` も載る。
    assert!(status["hub_id"].as_str().is_some_and(|id| id.len() == 36));

    app.local_admin.lock_down().await.expect("lock_down");

    let (_status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("get_server_status", json!({})),
    )
    .await;
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let status: Value = serde_json::from_str(text).unwrap();
    assert_eq!(status["lockedDown"], true);
}

// ---------------------------------------------------------------------------
// 8. write_recipe (T20 機能③b、レシピ一括書き込み): `write_tag_value`と同じ
//    安全ポリシー(ロックダウン連動・per-tag write スコープ)を
//    `crate::write_path::execute_write_batch`への委譲だけで満たすことを
//    確認する。
// ---------------------------------------------------------------------------

/// `write.rs`/`t20_batch_write.rs`と同じ `make_tag` は接続ごと新規に作るため、
/// レシピテストで「同じグループにもう1本タグが要る」場合はこのヘルパーで
/// 直接 `TagService` から足す(`per_tag_read_scope_filters_...`と同型)。
async fn add_tag_to_first_group(
    app: &TestApp,
    conn_name: &str,
    tag_name: &str,
    address: &str,
    data_type: &str,
    writable: bool,
) -> String {
    let group_id = CollectionGroupService::new(app.pool.clone())
        .list(ListParams::default())
        .await
        .unwrap()
        .rows[0]
        .id;
    let tag = TagService::new(app.pool.clone())
        .create(tag_input(
            tag_name, group_id, address, data_type, writable, true,
        ))
        .await
        .unwrap();
    app.commit_and_start().await;
    format!("{conn_name}.fast.{}", tag.name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_recipe_before_lockdown_writes_multiple_tags_through_execute_write_batch() {
    let app = test_app("recipe-success").await;
    let sim = Simulator::start().await;
    let (_tag_a, name_a) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let name_b = add_tag_to_first_group(&app, "line1", "b", "D101", "u16", true).await;

    app.write_control.enable();
    let key = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_a}"), &format!("write:{name_b}")],
    )
    .await
    .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_recipe",
            json!({ "writes": [
                { "tag": name_a, "value": 111 },
                { "tag": name_b, "value": 222 },
            ] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["applied"], 2, "{payload:?}");
    let writes = payload["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0]["tag"], name_a);
    assert_eq!(writes[0]["ok"], true);
    assert_eq!(writes[1]["tag"], name_b);
    assert_eq!(writes[1]["ok"], true);

    assert_eq!(
        sim.get_word(SlmpDevice::D, 100),
        111,
        "MCP write_recipe must go through execute_write_batch and land on the wire"
    );
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 222);

    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_recipe_after_lockdown_is_advisory_only_and_never_calls_execute_write_batch() {
    let app = test_app("recipe-lockdown").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"])
        .await
        .0;

    app.local_admin
        .lock_down()
        .await
        .expect("lock_down (an admin account already exists)");
    assert!(app.local_admin.is_locked_down());

    let audit_rows_before = write_audit_row_count(&app).await;
    let wire_value_before = sim.get_word(SlmpDevice::D, 100);

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_recipe",
            json!({ "writes": [ { "tag": external_name, "value": 9999 } ] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(
        body["result"]["isError"], true,
        "locked-down write_recipe must be an advisory (isError), never a real write: {body:?}"
    );
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("ロックダウン"), "{text}");
    assert!(text.contains(&external_name), "{text}");
    assert!(text.contains("9999"), "{text}");

    // 決定的な証拠: `execute_write_batch`(gate 8)を呼んでいれば必ず
    // write_audit 行が増える(log-before-write)。増えていない = 呼んでいない。
    assert_eq!(
        write_audit_row_count(&app).await,
        audit_rows_before,
        "execute_write_batch must not run once locked down (no new write_audit row)"
    );
    // 決定的な証拠その2: 実機(シミュレータ)の値も変化しない。
    assert_eq!(
        sim.get_word(SlmpDevice::D, 100),
        wire_value_before,
        "the simulated PLC register must be untouched once locked down"
    );

    sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_recipe_missing_scope_on_one_entry_rejects_the_whole_batch() {
    let app = test_app("recipe-missing-scope").await;
    let sim = Simulator::start().await;
    let (_tag_a, name_a) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    let name_b = add_tag_to_first_group(&app, "line1", "b", "D101", "u16", true).await;

    app.write_control.enable();
    // キーは a にしか write スコープを持たない - b が事前段で足切りされる
    // ことを確認する。
    let key = common::legacy_key(&app.pool, "writer", &[&format!("write:{name_a}")])
        .await
        .0;

    let audit_before = write_audit_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_recipe",
            json!({ "writes": [
                { "tag": name_a, "value": 1 },
                { "tag": name_b, "value": 2 },
            ] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_write_scope"), "{text}");
    assert!(text.contains(&name_b), "{text}");

    // #711: 書込みは走らず、スコープが無かった b だけが `rejected` で 1 行残る。
    assert_eq!(
        write_audit_row_count(&app).await,
        audit_before + 1,
        "execute_write_batch must not run; only the missing-scope entry is audited"
    );
    let rejected = last_audit_row(&app).await;
    assert_eq!(
        rejected,
        (
            name_b.clone(),
            "rejected".to_string(),
            "missing_write_scope".to_string()
        )
    );
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0, "tag a must not land");
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 0, "tag b must not land");

    sim.stop();
}

/// #954: 上限+1 件の `write_recipe` は件数エラーで、書込み監査の総数を増やさない
/// (スコープ検査より前に断るので、拒否の集計表・行予算にも入らない)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_recipe_over_the_max_entries_is_a_tool_error_without_audit() {
    let app = test_app("recipe-over-max").await;
    let key = common::legacy_key(&app.pool, "noscope", &["write:other.g.t"])
        .await
        .0;
    let max = banto_hub_core::write_path::MAX_BATCH_WRITE_ENTRIES;
    let audit_before = write_audit_row_count(&app).await;
    let writes: Vec<Value> = (0..=max)
        .map(|i| json!({ "tag": format!("x.y.t{i}"), "value": 1 }))
        .collect();
    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("write_recipe", json!({ "writes": writes })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains(&max.to_string()), "{text}");
    assert_eq!(write_audit_row_count(&app).await, audit_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_recipe_one_bad_entry_aborts_the_whole_batch_with_no_audit_rows_and_no_wire_writes() {
    let app = test_app("recipe-all-or-nothing").await;
    let sim = Simulator::start().await;
    let (_tag_a, name_a) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "a",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    // not-writable タグ - gate 2 で NG。
    let name_bad = add_tag_to_first_group(&app, "line1", "bad", "D101", "u16", false).await;

    app.write_control.enable();
    let key = common::legacy_key(
        &app.pool,
        "writer",
        &[&format!("write:{name_a}"), &format!("write:{name_bad}")],
    )
    .await
    .0;

    let audit_before = write_audit_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_recipe",
            json!({ "writes": [
                { "tag": name_a, "value": 111 },
                { "tag": name_bad, "value": 1 },
            ] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        payload["applied"], 0,
        "the pre-gate all-or-nothing abort must apply to zero entries: {payload:?}"
    );
    let writes = payload["writes"].as_array().unwrap();
    assert_eq!(writes[0]["tag"], name_a);
    assert_eq!(writes[0]["ok"], false);
    assert_eq!(writes[0]["error"], "batch_aborted");
    assert_eq!(writes[1]["tag"], name_bad);
    assert_eq!(writes[1]["ok"], false);
    assert_eq!(writes[1]["error"], "not_writable");

    // 決定的固定: 事前ゲート all-or-nothing により書込みの監査行は 1 件も
    // 入らず(suppressed 系すら発生しない)、シミュレータのレジスタも初期値の
    // まま。#711: NG だった bad だけが `rejected` で 1 行残る。
    assert_eq!(
        write_audit_row_count(&app).await,
        audit_before + 1,
        "only the rejected entry is audited when the batch is aborted pre-gate"
    );
    assert_eq!(
        last_audit_row(&app).await,
        (
            name_bad.clone(),
            "rejected".to_string(),
            "not_writable".to_string()
        )
    );
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0, "tag a must not land");

    sim.stop();
}

// ---------------------------------------------------------------------------
// 9. T21 S1-b（docs/hub/banto-hub-t21-design.md §3・§4）: 構成補助ツール（接続
//    CRUD）。`admin` スコープ必須・不可逆操作(delete)は confirm 必須・
//    全操作を origin="mcp" で監査する、の3点を固定する。
// ---------------------------------------------------------------------------

async fn plc_connections_row_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM plc_connections")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

/// 最新の audit_log 1行の1列を返す(`id DESC LIMIT 1`) - `AUTOINCREMENT`の`id`は
/// 挿入順と一致する(`AuditLogService::prune`のdoc commentと同じ前提)。
/// `column`は固定文字列(呼び出し元はこのファイル内のみ)なので SQL 文字列
/// 補間で問題ない。
async fn latest_audit_column(app: &TestApp, column: &str) -> Option<String> {
    // AssertSqlSafe: `column` is always a fixed literal passed by call sites
    // in this file (never external input) - same pattern as
    // `banto_tags::plc_connection`'s `COLUMNS`-interpolating queries.
    // `fetch_optional`: audit_log が空(行が無い)場合に `RowNotFound` で
    // panic しないよう `None` を返す - 列自体が NULL 許容なので
    // `Option<Option<String>>` になるが `flatten` して意味を一致させる。
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {column} FROM audit_log ORDER BY id DESC LIMIT 1"
    )))
    .fetch_optional(&app.pool)
    .await
    .unwrap()
    .flatten()
}

/// `POST /api/collection/start` を叩いて controller を `Running` にする -
/// `crate::rest`の`plc_connections_create_while_running_is_accepted_and_queued`
/// (REST 側の同種テスト)と同じやり方。
async fn start_collection(router: &Router, admin_token: &str) {
    let response = router
        .clone()
        .oneshot(
            HttpRequest::post("/api/collection/start")
                .header("Authorization", format!("Bearer {admin_token}"))
                .header("X-Banto-Client", "banto")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("config-no-admin").await;
    // read/write は持つが admin は持たないキー。
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;
    let before = plc_connections_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "create_connection",
            json!({ "name": "line1", "protocol": "modbus-tcp",
                    "settings": { "host": "127.0.0.1", "port": 15022 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
    assert_eq!(
        plc_connections_row_count(&app).await,
        before,
        "create_connection without admin scope must not touch the DB"
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("delete_connection", json!({ "id": 1, "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
    assert_eq!(
        plc_connections_row_count(&app).await,
        before,
        "delete_connection without admin scope must not touch the DB"
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("list_connections", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_connections_returns_created_connections() {
    let app = test_app("config-list").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", 15022))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_connections", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let connections = payload["connections"].as_array().unwrap();
    assert_eq!(connections.len(), 1, "{payload:?}");
    assert_eq!(connections[0]["name"], "line1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_with_admin_scope_while_stopped_creates_and_audits() {
    let app = test_app("config-create").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let before_rows = plc_connections_row_count(&app).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line1", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 15022 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["created"]["name"], "line1");

    assert_eq!(plc_connections_row_count(&app).await, before_rows + 1);

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after,
        audit_count_before + 1,
        "create_connection via MCP must add exactly one audit_log row"
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );
    assert_eq!(
        latest_audit_column(&app, "actor_role").await.as_deref(),
        Some("api_key")
    );
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("create")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("plc_connections")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// #713 のレビュー: 失効したキーを削除して同じ名前で再発行しても、MCP の構成
/// 操作の監査の actor（名前＋プレフィックス）で旧いキーと新しいキーを区別できる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_audit_actor_distinguishes_a_reissued_key_with_the_same_name() {
    let app = test_app("audit-actor-reissue").await;
    let old_key = common::published_key(&app.pool, "dup", &["admin"]).await.0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&old_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-old", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 15022 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let old_actor = latest_audit_column(&app, "actor_username").await.unwrap();

    // 失効して削除（REST、管理者セッション）。
    let old_prefix = &old_key[3..11];
    let id: i64 = sqlx::query_scalar("SELECT id FROM api_keys WHERE prefix = ?")
        .bind(old_prefix)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    for (method, uri) in [
        ("POST", format!("/api/api-keys/{id}/revoke")),
        ("DELETE", format!("/api/api-keys/{id}")),
    ] {
        let response = app
            .router
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method(method)
                    .uri(uri)
                    .header("Authorization", format!("Bearer {}", app.admin_token))
                    .header("X-Banto-Client", "banto")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{method}: {}",
            response.status()
        );
    }

    let new_key = common::published_key(&app.pool, "dup", &["admin"]).await.0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&new_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-new", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 15023 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let new_actor = latest_audit_column(&app, "actor_username").await.unwrap();

    assert_eq!(old_actor, actor_label(&old_key, "dup"));
    assert_eq!(new_actor, actor_label(&new_key, "dup"));
    assert_ne!(old_actor, new_actor, "same name, different keys");
}

/// T21 小改善（実機検証 2026-09-06）: `PlcConnectionService::create_tx`が
/// `BantoError::Validation { field_errors }`を返したとき、`tool_error`の
/// 文言が`Display`（"validation failed"）だけに潰れず、field 名/メッセージ
/// （`crates/banto-tags/src/plc_connection.rs`の`create_rejects_out_of_range_port`
/// と同じ「port が範囲外」検証）が出ることを確認する
/// - `crate::mcp::banto_error_tool_error`の固定テスト。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_validation_error_includes_field_detail() {
    let app = test_app("config-create-validation").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let before_rows = plc_connections_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line1", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 70000 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("port"), "{text}");
    assert!(!text.contains("validation failed"), "{text}");

    assert_eq!(
        plc_connections_row_count(&app).await,
        before_rows,
        "validation エラーは何も作成してはいけない"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_connection_without_confirm_is_rejected_and_connection_remains() {
    let app = test_app("config-delete-no-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", 15022))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("delete_connection", json!({ "id": conn.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("confirm_required"), "{text}");

    assert_eq!(
        plc_connections_row_count(&app).await,
        1,
        "delete_connection without confirm must not delete the row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_connection_with_confirm_deletes_and_audits() {
    let app = test_app("config-delete-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", 15022))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "delete_connection",
            json!({ "id": conn.id, "confirm": true }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["deleted"], true);

    assert_eq!(
        plc_connections_row_count(&app).await,
        0,
        "delete_connection with confirm:true must delete the row"
    );

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(audit_count_after, audit_count_before + 1);
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );
    assert_eq!(
        latest_audit_column(&app, "actor_role").await.as_deref(),
        Some("api_key")
    );
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("delete")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("plc_connections")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// #341（オーナー決定 2026-09-09、docs/hub/tag-server-design.md §4.3）:
/// **ロックダウン済み**のときだけ pending queue を経由する - `test_app` は
/// ローカル管理モード（未ロックダウン）が既定なので、このテストは明示的に
/// `lock_down()` してからでないと queue の挙動を検証できない（ローカル管理中の
/// 即時反映版は下の `*_while_running_and_local_admin_is_applied_immediately`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_while_collection_running_is_queued_not_applied() {
    let app = test_app("config-create-running").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = plc_connections_row_count(&app).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-running", "protocol": "modbus-tcp",
                    "settings": { "host": "127.0.0.1", "port": 15022 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["queued"], true, "{payload:?}");
    assert!(payload["pendingId"].is_number(), "{payload:?}");

    assert_eq!(
        plc_connections_row_count(&app).await,
        before_rows,
        "a queued create must not touch plc_connections directly"
    );
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending_count, 1);

    // 設計 §3.3: 構成操作は queued の場合も含めて全て監査する（回帰防止 -
    // `create_connection_with_admin_scope_while_stopped_creates_and_audits`
    // と同じ確認方法）。
    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after,
        audit_count_before + 1,
        "queued create_connection via MCP must add exactly one audit_log row"
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );
}

// ---------------------------------------------------------------------------
// 10. T21 S1-c（docs/hub/banto-hub-t21-design.md §3・§4）: 構成補助ツール第二弾
//    （接続 update/test・グループ CRUD）。9節（S1-b・接続 create/delete）と
//    同じ3点を確認する - `admin` スコープ必須・不可逆操作(delete)は confirm
//    必須・全操作を origin="mcp" で監査する。
// ---------------------------------------------------------------------------

async fn collection_groups_row_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM collection_groups")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

/// テスト用に接続を1本作る(グループ系ツールの`plcConnectionId`用)。
async fn create_test_connection(app: &TestApp, name: &str, port: u16) -> i64 {
    PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input(name, port))
        .await
        .unwrap()
        .id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_and_update_connection_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("s1c-no-admin").await;
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let before_groups = collection_groups_row_count(&app).await;
    let before_conn_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM plc_connections")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    for (name, arguments) in [
        (
            "update_connection",
            json!({ "id": conn_id, "name": "renamed", "protocol": "slmp", "enabled": true,
                    "simulation": false,
                    "settings": { "host": "127.0.0.1", "port": 15022 } }),
        ),
        (
            "create_group",
            json!({ "name": "new-group", "plcConnectionId": conn_id, "periodMs": 100 }),
        ),
        (
            "update_group",
            json!({ "id": group.id, "name": "renamed", "plcConnectionId": conn_id, "periodMs": 200 }),
        ),
        ("delete_group", json!({ "id": group.id, "confirm": true })),
        ("list_groups", json!({})),
    ] {
        let (status, body) = mcp_post(&app.router, Some(&key), tools_call(name, arguments)).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body:?}");
        assert_eq!(body["result"]["isError"], true, "{name}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("missing_admin_scope"), "{name}: {text}");
    }

    assert_eq!(
        collection_groups_row_count(&app).await,
        before_groups,
        "none of the rejected tools may touch collection_groups"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM plc_connections")
            .fetch_one(&app.pool)
            .await
            .unwrap(),
        before_conn_count,
        "update_connection without admin scope must not touch plc_connections"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_groups_returns_created_groups() {
    let app = test_app("s1c-list-groups").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_groups", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let groups = payload["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{payload:?}");
    assert_eq!(groups[0]["name"], "fast");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_group_with_admin_scope_while_stopped_creates_and_audits() {
    let app = test_app("s1c-create-group").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let before_rows = collection_groups_row_count(&app).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_group",
            json!({ "name": "fast", "plcConnectionId": conn_id, "periodMs": 100 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["created"]["name"], "fast");

    assert_eq!(collection_groups_row_count(&app).await, before_rows + 1);

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after,
        audit_count_before + 1,
        "create_group via MCP must add exactly one audit_log row"
    );
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("create")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("collection_groups")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_group_with_admin_scope_updates_and_audits() {
    let app = test_app("s1c-update-group").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_group",
            json!({
                "id": group.id,
                "name": "fast-renamed",
                "plcConnectionId": conn_id,
                "periodMs": 200,
                "enabled": true,
                // 外部 DB 連携 S2: PUT 置換なので全項目必須 - PLC 配下の
                // グループでは `null` が正しい値。
                "querySql": null,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["updated"]["name"], "fast-renamed");
    assert_eq!(payload["updated"]["periodMs"], 200);

    let stored = CollectionGroupService::new(app.pool.clone())
        .get(group.id)
        .await
        .unwrap();
    assert_eq!(stored.name, "fast-renamed");
    assert_eq!(stored.period_ms, 200);

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(audit_count_after, audit_count_before + 1);
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("update")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("collection_groups")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_connection_with_admin_scope_updates_and_audits() {
    let app = test_app("s1c-update-conn").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({
                "id": conn_id,
                "name": "line1-renamed",
                "protocol": "slmp",
                "enabled": true,
                "simulation": false,
                "settings": { "host": "127.0.0.1", "port": 15099 },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["updated"]["name"], "line1-renamed");
    assert_eq!(payload["updated"]["settings"]["port"], 15099);
    assert!(
        payload["updated"].get("passwordSet").is_none()
            && payload["updated"].get("passwordState").is_none()
            && payload["updated"].get("port").is_none(),
        "the response is REST's settings shape, not the old flat one: {payload:?}"
    );

    let stored = PlcConnectionService::new(app.pool.clone())
        .get(conn_id)
        .await
        .unwrap();
    assert_eq!(stored.name, "line1-renamed");
    assert_eq!(stored.setting_i64("port"), Some(15099));

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(audit_count_after, audit_count_before + 1);
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("update")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("plc_connections")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// Copilot 指摘（PR #268）の回帰防止:`update_connection`は全項目指定の
/// PUT 置換だが、`PlcConnectionPayload`は`#[serde(default = ...)]`を
/// 持つため、省略フィールドをサーバーが拒否しないと黙って既定値で
/// 上書きされてしまう（例: `enabled`省略で既定 true に戻る）。ここでは
/// `enabled`を省いた入力が`missing_fields`で拒否され、対象行が一切
/// 変化しないことを確認する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_connection_missing_field_is_rejected_and_row_unchanged() {
    let app = test_app("s1c-update-conn-missing-field").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let before = PlcConnectionService::new(app.pool.clone())
        .get(conn_id)
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({
                "id": conn_id,
                "name": "line1-renamed",
                "protocol": "slmp",
                // "enabled" を意図的に省略。
                "simulation": false,
                "settings": { "host": "127.0.0.1", "port": 15099 },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_fields"), "{text}");
    assert!(text.contains("enabled"), "{text}");

    let after = PlcConnectionService::new(app.pool.clone())
        .get(conn_id)
        .await
        .unwrap();
    assert_eq!(after.name, before.name, "row must not change");
    assert_eq!(
        after.setting_i64("port"),
        before.setting_i64("port"),
        "row must not change"
    );
    assert_eq!(after.enabled, before.enabled, "row must not change");

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after, audit_count_before,
        "rejected update must not add an audit_log row"
    );
}

// --- S1 (docs/hub/banto-hub-external-db-design.md §4.1・§4.6・§6): PostgreSQL
// 接続エンティティ・接続テスト API の MCP 面 -------------------------------

/// `create_connection`で`protocol: "postgres"`を作成すると、応答に
/// `passwordSet: true`が入り、生の`password`は返らない
/// (`crate::rest::PlcConnectionResponse`への変換の MCP 面の確認)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_postgres_returns_password_set_without_password_field() {
    let app = test_app("s1-mcp-create-pg").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({
                "name": "erp-db",
                "protocol": "postgres",
                "settings": {
                    "host": "10.0.0.50",
                    "port": 5432,
                    "database": "erp",
                    "username": "reader",
                    "password": "s3cret",
                },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        payload["created"]["settings"]["password"],
        json!({ "$secret": "set" }),
        "{payload:?}"
    );
    assert!(
        !text.contains("s3cret"),
        "the response must never contain the raw password: {payload:?}"
    );
    assert_eq!(payload["created"]["settings"]["database"], "erp");
}

/// S1a レビュー対応（`banto_tags::PlcConnection::password`の doc comment
/// 「外部呼び出し元へ決してシリアライズしない」）: `create_connection`を
/// パスワード付きで呼んでも、audit_log のどの列にも平文パスワードが残らない
/// ことを確認する回帰テスト - `crate::mcp::audit_config_action`が組み立てる
/// `detail`は`name`/`enabled`のような限られたフィールドだけを含み、呼び出し
/// 元の生の`arguments`(`password`を含む)をまるごと書き込まないことを、
/// `detail`だけでなく全列を対象に検証する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_postgres_audit_log_never_stores_the_password() {
    const SECRET: &str = "audit-must-not-see-me";
    let app = test_app("s1-mcp-create-pg-audit").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({
                "name": "erp-db-audit",
                "protocol": "postgres",
                "settings": {
                    "host": "10.0.0.51",
                    "port": 5432,
                    "database": "erp",
                    "username": "reader",
                    "password": SECRET,
                },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");

    // Every column of every audit_log row, concatenated into one string per
    // row - not just `detail`, in case a future change starts logging raw
    // arguments into some other column.
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT COALESCE(actor_username,'') || '|' || COALESCE(actor_role,'') || '|' || action \
         || '|' || resource || '|' || COALESCE(entity_id,'') || '|' || COALESCE(detail,'') || \
         '|' || origin || '|' || result \
         FROM audit_log",
    )
    .fetch_all(&app.pool)
    .await
    .unwrap();
    assert!(!rows.is_empty(), "expected at least one audit_log row");
    for row in rows {
        assert!(
            !row.contains(SECRET),
            "audit_log row must never contain the plaintext password: {row}"
        );
    }
}

/// `update_connection`で`settings.password`を省略すると既存のパスワードが保持され、
/// `""`を送ると消去される(REST と同じ秘密のキーの tri-state。R2b-7a)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_connection_password_tri_state_semantics() {
    let app = test_app("s1-mcp-update-pg-password").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let created = PlcConnectionService::new(app.pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "erp-db".to_string(),
            protocol: "postgres".to_string(),
            host: "10.0.0.50".to_string(),
            port: 5432,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: Some("erp".to_string()),
            username: Some("reader".to_string()),
            secrets: banto_hub_core::secrets::password_changes(
                &banto_hub_core::secrets::ConnectionSecrets::platform_default(),
                Some("original-secret"),
            )
            .expect("seal the test password"),
            settings: None,
        })
        .await
        .unwrap();

    // password: null -> 既存のパスワードを維持する。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({
                "id": created.id,
                "name": "erp-db-renamed",
                "protocol": "postgres",
                "enabled": true,
                "simulation": false,
                "settings": {
                    "host": "10.0.0.50",
                    "port": 5432,
                    "database": "erp",
                    "username": "reader",
                },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        payload["updated"]["settings"]["password"],
        json!({ "$secret": "set" }),
        "{payload:?}"
    );
    assert_eq!(
        stored_password(&app.pool, created.id).await.as_deref(),
        Some("original-secret")
    );

    // password: "" -> 消去する。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({
                "id": created.id,
                "name": "erp-db-renamed",
                "protocol": "postgres",
                "enabled": true,
                "simulation": false,
                "settings": {
                    "host": "10.0.0.50",
                    "port": 5432,
                    "database": "erp",
                    "username": "reader",
                    "password": "",
                },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert!(
        payload["updated"]["settings"].get("password").is_none(),
        "{payload:?}"
    );
    assert_eq!(stored_password(&app.pool, created.id).await, None);
}

/// `test_saved_connection`: 非 postgres 接続に対しては`unsupported`エラーで
/// 拒否する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_saved_connection_rejects_non_postgres() {
    let app = test_app("s1-mcp-test-non-pg").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("test_saved_connection", json!({ "id": conn_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("unsupported"), "{text}");
}

/// `test_saved_connection`の実 PostgreSQL 経路。`BANTO_TEST_PG_URL`が
/// 未設定ならスキップする(`crate::db_source`と同じ慣習)。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_saved_connection_against_a_real_postgresql_returns_the_server_version() {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        eprintln!("skipped: BANTO_TEST_PG_URL unset");
        return;
    };
    let options: sqlx::postgres::PgConnectOptions = url
        .parse()
        .expect("BANTO_TEST_PG_URL should be a valid postgres:// URL");
    let password = url
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('@'))
        .and_then(|(userinfo, _)| userinfo.split_once(':'))
        .map(|(_, password)| password.to_string());

    let app = test_app("s1-mcp-test-real-pg").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let created = PlcConnectionService::new(app.pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "real-pg".to_string(),
            protocol: "postgres".to_string(),
            host: options.get_host().to_string(),
            port: options.get_port() as i64,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: options.get_database().map(|s| s.to_string()),
            username: Some(options.get_username().to_string()),
            secrets: banto_hub_core::secrets::password_changes(
                &banto_hub_core::secrets::ConnectionSecrets::platform_default(),
                password.as_deref(),
            )
            .expect("seal the test password"),
            settings: None,
        })
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("test_saved_connection", json!({ "id": created.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["ok"], true, "{payload:?}");
    let server_version = payload["serverVersion"].as_str().expect("serverVersion");
    eprintln!("test_saved_connection -> {server_version}");
}

/// 外部 DB 連携 S2（docs/hub/banto-hub-external-db-design.md §4.1・§4.2）:
/// `update_group` の必須キー一覧に `querySql` が入った（PUT 置換の既存規約
/// 「全項目必須 + null 許容」どおり）ことの回帰テスト -
/// [`update_group_missing_field_is_rejected_and_row_unchanged`] の
/// `querySql` 版。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_group_without_query_sql_is_rejected_as_a_missing_field() {
    let app = test_app("s2-update-group-missing-query-sql").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_group",
            json!({
                "id": group.id,
                "name": "fast-renamed",
                "plcConnectionId": conn_id,
                "periodMs": 200,
                "enabled": true,
                // "querySql" を意図的に省略。
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_fields"), "{text}");
    assert!(text.contains("querySql"), "{text}");
}

/// 外部 DB 連携 S2: `create_group` は `postgres` 接続配下では `querySql` を
/// 要求し、与えれば作成できる（`banto_tags` の `validate_query_sql` が両方向
/// を強制していることを MCP 面から確認する）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_group_under_a_postgres_connection_requires_query_sql() {
    let app = test_app("s2-create-group-query-sql").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let pg_conn = PlcConnectionService::new(app.pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "erp".to_string(),
            protocol: banto_tags::POSTGRES_PROTOCOL.to_string(),
            host: "10.0.0.50".to_string(),
            port: 5432,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: Some("erp".to_string()),
            username: Some("reader".to_string()),
            secrets: Default::default(),
            settings: None,
        })
        .await
        .expect("postgres connection");

    // querySql 無し -> 検証エラー。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_group",
            json!({ "name": "q1", "plcConnectionId": pg_conn.id, "periodMs": 1000 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("querySql"), "{text}");

    // querySql 付き -> 作成できる。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_group",
            json!({
                "name": "q1",
                "plcConnectionId": pg_conn.id,
                "periodMs": 1000,
                "querySql": "SELECT a FROM v1",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["created"]["querySql"], json!("SELECT a FROM v1"));
}

/// 2026-10-19 オーナー決定（migration 0022）: グループ名は接続内で一意。
/// MCP の `create_group` で別の接続の下に同じ名前を作れ、同じ接続の下では
/// `name` の項目エラーとして返る（`isError: true`、文言にスコープが出る）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_group_name_is_unique_per_connection() {
    let app = test_app("group-name-per-connection").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_a = create_test_connection(&app, "line-a", 15111).await;
    let conn_b = create_test_connection(&app, "line-b", 15112).await;

    for conn_id in [conn_a, conn_b] {
        let (status, body) = mcp_post(
            &app.router,
            Some(&admin_key),
            tools_call(
                "create_group",
                json!({ "name": "fast", "plcConnectionId": conn_id, "periodMs": 1000 }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["result"]["isError"], false, "{body:?}");
    }

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_group",
            json!({ "name": "fast", "plcConnectionId": conn_a, "periodMs": 1000 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("name") && text.contains("この接続内では既に使用されています"),
        "{text}"
    );
}

/// Copilot 指摘（PR #268）の回帰防止:`update_group`版。`enabled`を省いた
/// 入力が`missing_fields`で拒否され、対象行が一切変化しないことを確認
/// する（[`update_connection_missing_field_is_rejected_and_row_unchanged`]
/// と同型）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_group_missing_field_is_rejected_and_row_unchanged() {
    let app = test_app("s1c-update-group-missing-field").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_group",
            json!({
                "id": group.id,
                "name": "fast-renamed",
                "plcConnectionId": conn_id,
                "periodMs": 200,
                // "enabled" を意図的に省略。
                "querySql": null,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_fields"), "{text}");
    assert!(text.contains("enabled"), "{text}");

    let stored = CollectionGroupService::new(app.pool.clone())
        .get(group.id)
        .await
        .unwrap();
    assert_eq!(stored.name, "fast", "row must not change");
    assert_eq!(stored.period_ms, 100, "row must not change");

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after, audit_count_before,
        "rejected update must not add an audit_log row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_group_without_confirm_is_rejected_and_group_remains() {
    let app = test_app("s1c-delete-group-no-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("delete_group", json!({ "id": group.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("confirm_required"), "{text}");

    assert_eq!(
        collection_groups_row_count(&app).await,
        1,
        "delete_group without confirm must not delete the row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_group_with_confirm_cascades_and_audits() {
    let app = test_app("s1c-delete-group-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("t1", group.id, "D100", "u16", false, true))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("delete_group", json!({ "id": group.id, "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["deleted"], true);
    assert_eq!(payload["cascade"]["deletedTags"], 1);

    assert_eq!(
        collection_groups_row_count(&app).await,
        0,
        "delete_group with confirm:true must delete the row"
    );
    let tag_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tags")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        tag_count, 0,
        "cascade delete must also remove the group's tags"
    );

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(audit_count_after, audit_count_before + 1);
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("delete")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("collection_groups")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// #341（オーナー決定 2026-09-09、docs/hub/tag-server-design.md §4.3）:
/// **ロックダウン済み**のときだけ pending queue を経由する - `test_app` は
/// ローカル管理モード（未ロックダウン）が既定なので、このテストは明示的に
/// `lock_down()` してからでないと queue の挙動を検証できない（ローカル管理中の
/// 即時反映版は下の `*_while_running_and_local_admin_is_applied_immediately`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_group_while_collection_running_is_queued_not_applied() {
    let app = test_app("s1c-create-group-running").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = collection_groups_row_count(&app).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_group",
            json!({ "name": "fast-running", "plcConnectionId": conn_id, "periodMs": 100 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["queued"], true, "{payload:?}");
    assert!(payload["pendingId"].is_number(), "{payload:?}");

    assert_eq!(
        collection_groups_row_count(&app).await,
        before_rows,
        "a queued create_group must not touch collection_groups directly"
    );
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending_count, 1);

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after,
        audit_count_before + 1,
        "queued create_group via MCP must add exactly one audit_log row"
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("collection_groups")
    );
}

// ---------------------------------------------------------------------------
// 11. test_connection（T12 の疎通確認を MCP から呼べるようにしたもの） -
//    `tests/t12_connection_test.rs`の Modbus 成功/失敗ケースと同じ検証方法を
//    流用する(疎通確認本体は`crate::rest::run_plc_connection_test`を共有する
//    だけなので、ここでは「MCP 経由でも同じ結果が返ること」だけを見ればよい)。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_connection_reports_ok_for_a_reachable_modbus_simulator() {
    let app = test_app("s1c-test-conn-ok").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let sim = ModbusSimulator::start().await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "test_connection",
            json!({
                "protocol": "modbus-tcp",
                "settings": { "host": "127.0.0.1", "port": sim.addr.port() },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["ok"], true, "{payload:?}");
    assert!(payload["error"].is_null(), "{payload:?}");
}

/// R2b-7a: MCP の `test_connection` は REST と同じ `settings` の形。`simulation: true` は
/// ダイヤルの前に断る（シミュレータは 1 本も受けない）。旧い平らなキー（直下の `host`）は
/// 断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_connection_takes_the_settings_shape_and_refuses_simulation_without_dialing() {
    let app = test_app("r2b6b-mcp-test-sim").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let sim = ModbusSimulator::start().await;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "test_connection",
            json!({
                "protocol": "modbus-tcp",
                "simulation": true,
                "settings": { "host": "127.0.0.1", "port": sim.addr.port(), "unit_id": 1 },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["ok"], false, "{payload:?}");
    assert_eq!(payload["error"]["kind"], "unsupported", "{payload:?}");
    assert_eq!(sim.connection_count(), 0, "no dial");

    // The old flat keys are refused (the input has no `host` at the top level any more).
    let (_, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "test_connection",
            json!({ "protocol": "modbus-tcp", "host": "127.0.0.1", "port": sim.addr.port() }),
        ),
    )
    .await;
    assert!(body.get("error").is_some(), "{body:?}");
    assert_eq!(sim.connection_count(), 0, "no dial");
}

/// R2b-7a: MCP の `update_connection` は REST と同じ丸ごと置き換え。`settings` で省いた
/// `cpu_type` は保たれず、スキーマの既定値（`R`）に戻る。応答・一覧は REST と同じ
/// `settings` の形。直下に旧い平らなキー（`unitId` など）を置いた入力は断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_connection_replaces_settings_wholesale_and_refuses_the_flat_keys() {
    let app = test_app("r2b7a-mcp-replace").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-q", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 5007, "cpu_type": "Q" } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let created: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        created["created"]["settings"]["cpu_type"], "Q",
        "{created:?}"
    );
    assert_eq!(created["created"]["enabled"], true, "{created:?}");
    let id = created["created"]["id"].as_i64().unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({ "id": id, "name": "line-q2", "protocol": "slmp", "enabled": true,
                    "simulation": false,
                    "settings": { "host": "127.0.0.1", "port": 5008 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let updated: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        updated["updated"]["settings"]["cpu_type"], "R",
        "{updated:?}"
    );
    assert_eq!(updated["updated"]["settings"]["port"], 5008, "{updated:?}");

    // The old flat keys at the top level are refused, create and update alike.
    for (tool, args) in [
        (
            "create_connection",
            json!({ "name": "bad", "protocol": "modbus-tcp", "host": "127.0.0.1",
                    "port": 502, "unitId": 1 }),
        ),
        (
            "update_connection",
            json!({ "id": id, "name": "bad", "protocol": "slmp", "enabled": true,
                    "simulation": false, "settings": { "host": "127.0.0.1", "port": 5008 },
                    "host": "127.0.0.1", "port": 5008, "unitId": 1 }),
        ),
    ] {
        let (_, body) = mcp_post(&app.router, Some(&admin_key), tools_call(tool, args)).await;
        assert!(body.get("error").is_some(), "{tool}: {body:?}");
    }
    // A field error names the `settings` key with its path.
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "bad", "protocol": "modbus-tcp",
                    "settings": { "host": "127.0.0.1", "port": 502, "unit_id": 300 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("settings.unit_id"), "{text}");
    assert!(!text.contains("unitId"), "{text}");
}

/// R2b-7b: MCP の作成・更新・接続テストは同じ `settings.<key>` を返し、
/// 平らな旧い欄名を返さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_tools_report_only_settings_field_paths() {
    let app = test_app("r2b7b-mcp-fields").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "valid", "protocol": "modbus-tcp",
                    "settings": { "host": "127.0.0.1", "port": 502, "unit_id": 1 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let created: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let id = created["created"]["id"].as_i64().unwrap();

    for (tool, args) in [
        (
            "create_connection",
            json!({ "name": "bad", "protocol": "modbus-tcp",
            "settings": { "host": "127.0.0.1", "port": "502", "unit_id": 1 } }),
        ),
        (
            "update_connection",
            json!({ "id": id, "name": "valid", "protocol": "modbus-tcp",
            "enabled": true, "simulation": false,
            "settings": { "host": "127.0.0.1", "port": 70000, "unit_id": 1 } }),
        ),
        (
            "test_connection",
            json!({ "protocol": "modbus-tcp", "simulation": false,
            "settings": { "host": "127.0.0.1", "port": 502, "unit_id": 300 } }),
        ),
    ] {
        let (status, body) = mcp_post(&app.router, Some(&admin_key), tools_call(tool, args)).await;
        assert_eq!(status, StatusCode::OK, "{tool}: {body:?}");
        assert_eq!(
            body["result"]["isError"],
            tool != "test_connection",
            "{tool}: {body:?}"
        );
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        if tool == "test_connection" {
            let payload: Value = serde_json::from_str(text).unwrap();
            assert_eq!(payload["ok"], false, "{tool}: {payload:?}");
        }
        let field = if tool == "test_connection" {
            "settings.unit_id"
        } else {
            "settings.port"
        };
        assert!(text.contains(field), "{tool}: {text}");
        for old in ["unitId", "wordOrder", "cpuType"] {
            assert!(!text.contains(old), "{tool}: {text}");
        }
    }
}

/// R2b-7a: `list_drivers` は `GET /api/drivers` と同じ中身（SLMP が先頭）。admin スコープ必須。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_drivers_matches_the_rest_drivers_endpoint() {
    let app = test_app("r2b7a-mcp-list-drivers").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_drivers", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let mcp: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();

    let response = app
        .router
        .clone()
        .oneshot(
            HttpRequest::get("/api/drivers")
                .header("Authorization", format!("Bearer {}", app.admin_token))
                .header("X-Banto-Client", "banto")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let rest: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(mcp["drivers"], rest, "{mcp:?}");
    assert_eq!(rest[0]["id"], "slmp", "{rest:?}");

    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;
    let (_, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("list_drivers", json!({})),
    )
    .await;
    assert_eq!(body["result"]["isError"], true, "{body:?}");
}

/// H2: `get_clock_sync` は admin スコープで、REST の GET と同じ形
/// `{ settings, last, hold }` を返すだけ（read スコープ・保存済みに無い接続は `isError`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_clock_sync_returns_the_settings_and_the_last_result() {
    use banto_hub_core::clock_sync::{ClockSchedule, ClockSyncSettings};

    let app = test_app("h2-mcp-get-clock-sync").await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("clock-line", 15401))
        .await
        .unwrap();
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let call = |id: i64| tools_call("get_clock_sync", json!({ "id": id }));
    let (status, body) = mcp_post(&app.router, Some(&admin_key), call(conn.id)).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let got: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        got,
        json!({ "settings": { "enabled": false, "schedule": { "kind": "hourly", "minute": 5 } }, "last": null, "hold": null })
    );
    app.manager
        .clock_sync()
        .save_settings(
            conn.id,
            &ClockSyncSettings {
                enabled: true,
                schedule: ClockSchedule::Daily { hour: 3, minute: 7 },
            },
            None,
        )
        .await
        .unwrap();
    let (_, body) = mcp_post(&app.router, Some(&admin_key), call(conn.id)).await;
    let got: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        got["settings"],
        json!({ "enabled": true, "schedule": { "kind": "daily", "hour": 3, "minute": 7 } })
    );

    let (_, body) = mcp_post(&app.router, Some(&admin_key), call(9999)).await;
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let reader = common::legacy_key(&app.pool, "reader", &["read"]).await.0;
    let (_, body) = mcp_post(&app.router, Some(&reader), call(conn.id)).await;
    assert_eq!(body["result"]["isError"], true, "{body:?}");
}

/// H3: `read_plc_clock` は admin スコープで、REST の `GET /api/plc-connections/{id}/clock`
/// と同じ形を返す。収集していない接続は broker のセッションが無いので `unavailable`
/// （何も送らない。使い回さないので 2 回目も `cached: false`）。read スコープ・保存済みに
/// 無い接続は `isError`。PLC に届く経路は t12 の `t12_slmp_wasm_clock` が見る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_plc_clock_returns_the_rest_shape() {
    let app = test_app("h3-mcp-read-plc-clock").await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("clock-read-line", 15402))
        .await
        .unwrap();
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let call = |id: i64| tools_call("read_plc_clock", json!({ "id": id }));
    for _ in 0..2 {
        let (status, body) = mcp_post(&app.router, Some(&admin_key), call(conn.id)).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["result"]["isError"], false, "{body:?}");
        let got: Value =
            serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(got["result"], "unavailable", "{got:?}");
        assert_eq!(got["cached"], false, "{got:?}");
        assert_eq!(got["plcTime"], Value::Null);
        assert_eq!(got["offsetSeconds"], Value::Null);
        assert!(got["pcTime"].is_string(), "{got:?}");
        assert!(got["at"].is_string(), "{got:?}");
    }

    let (_, body) = mcp_post(&app.router, Some(&admin_key), call(9999)).await;
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let reader = common::legacy_key(&app.pool, "reader", &["read"]).await.0;
    let (_, body) = mcp_post(&app.router, Some(&reader), call(conn.id)).await;
    assert_eq!(body["result"]["isError"], true, "{body:?}");
}

/// #1507 レビュー（2026-12-10 オーナー）: 接続の向け先（host・port など）を変える更新は、
/// 時計の設定（`clock_method` が `none` 以外）が残る接続の時計合わせを保留にする。拾うのは
/// 接続の書き込みがすべて通る `rest::preflight_transaction` の 1 か所で、ここでは MCP の
/// 直の更新と、保留キュー（MCP の更新を積んで適用）の両方で立つことを見る。名前だけ・
/// 時計の設定を足すだけ（向け先は同じ）では立たない。REST の時計合わせの設定の保存で
/// 解け、監査に解いた印が残る。B に何も届かないことは `tests/broker_glue.rs` の
/// `a_target_change_holds_the_clock_sync_and_nothing_reaches_the_new_plc`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_change_holds_the_clock_sync_until_its_settings_are_saved() {
    let app = test_app("1507-clock-hold").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("clock-line", 15411))
        .await
        .unwrap();
    let id = conn.id;
    let update = |name: &str, port: u16| {
        tools_call(
            "update_connection",
            json!({ "id": id, "name": name, "protocol": "slmp", "enabled": true,
                    "simulation": false,
                    "settings": { "host": "127.0.0.1", "port": port,
                                  "clock_method": "handshake", "clock_set_words": "D3000",
                                  "clock_request_bit": "M1000", "clock_done_bit": "M1001",
                                  "clock_read_words": "D3010" } }),
        )
    };
    let hold = |app: &TestApp| {
        let call = tools_call("get_clock_sync", json!({ "id": id }));
        let router = app.router.clone();
        let key = admin_key.clone();
        async move {
            let (status, body) = mcp_post(&router, Some(&key), call).await;
            assert_eq!(status, StatusCode::OK, "{body:?}");
            let got: Value =
                serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            got["hold"].clone()
        }
    };
    let mcp_ok = |call: Value| {
        let router = app.router.clone();
        let key = admin_key.clone();
        async move {
            let (status, body) = mcp_post(&router, Some(&key), call).await;
            assert_eq!(status, StatusCode::OK, "{body:?}");
            assert_eq!(body["result"]["isError"], false, "{body:?}");
            serde_json::from_str::<Value>(body["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()
        }
    };

    // 時計の設定を足すだけ（向け先は同じ）・名前だけ: 立たない。
    mcp_ok(update("clock-line", 15411)).await;
    assert_eq!(hold(&app).await, Value::Null);
    mcp_ok(update("clock-line-renamed", 15411)).await;
    assert_eq!(hold(&app).await, Value::Null);

    // 向け先（port）を変える MCP の直の更新: 立つ。
    mcp_ok(update("clock-line-renamed", 15412)).await;
    let held = hold(&app).await;
    assert!(
        held["reason"].as_str().unwrap().contains("port"),
        "{held:?}"
    );
    assert!(held["since"].is_string(), "{held:?}");

    // REST の時計合わせの設定の保存で解ける（監査に解いた印）。
    let put = |body: Value| {
        app.router.clone().oneshot(
            HttpRequest::put(format!("/api/plc-connections/{id}/clock-sync"))
                .header("Authorization", format!("Bearer {}", app.admin_token))
                .header("X-Banto-Client", "banto")
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let hourly = json!({ "enabled": false, "schedule": { "kind": "hourly", "minute": 5 } });
    // #1507 再レビュー: 保留中は確かめた版（GET の hold.version）を添えないと 409 で
    // 何も保存しない。
    let response = put(hourly.clone()).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(hold(&app).await, held);
    // 確かめた画面を開いたまま別の操作で向け先がまた変わる（版が進む）と、古い版の
    // 保存は 409 で、後の切り替えの印は残る。
    mcp_ok(update("clock-line-renamed", 15414)).await;
    let held_again = hold(&app).await;
    assert!(
        held_again["version"].as_i64().unwrap() > held["version"].as_i64().unwrap(),
        "{held:?} {held_again:?}"
    );
    let mut stale = hourly.clone();
    stale["holdVersion"] = held["version"].clone();
    let response = put(stale).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(hold(&app).await, held_again);
    let held = held_again;
    let mut confirmed = hourly.clone();
    confirmed["holdVersion"] = held["version"].clone();
    let response = put(confirmed).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(hold(&app).await, Value::Null);
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE resource = 'plc_connection_clock_sync' \
         AND action = 'update' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    // 監査には保留の印だけを残す（GET の `target` は確認の表示用で、監査には写さない）。
    let mut held_mark = held.clone();
    held_mark.as_object_mut().unwrap().remove("target");
    assert_eq!(detail["releasedHold"], held_mark, "{detail:?}");

    // 保留キュー: 収集中に積んだ向け先の変更を、止めてから適用すると立つ。
    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let queued = mcp_ok(update("clock-line-renamed", 15413)).await;
    assert_eq!(queued["queued"], true, "{queued:?}");
    assert_eq!(hold(&app).await, Value::Null, "積んだだけでは立たない");
    let pending_id = queued["pendingId"].as_i64().unwrap();
    assert_eq!(
        admin_post_empty(&app.router, &app.admin_token, "/api/collection/stop").await,
        StatusCode::OK
    );
    assert_eq!(
        admin_post_empty(
            &app.router,
            &app.admin_token,
            &format!("/api/pending-changes/{pending_id}/apply"),
        )
        .await,
        StatusCode::OK
    );
    let held = hold(&app).await;
    assert!(
        held["reason"].as_str().unwrap().contains("port"),
        "{held:?}"
    );
    let mut confirmed = hourly;
    confirmed["holdVersion"] = held["version"].clone();
    let response = put(confirmed).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(hold(&app).await, Value::Null);
}

/// `POST` with an empty body as the admin session (collection start/stop, pending apply).
async fn admin_post_empty(router: &Router, admin_token: &str, path: &str) -> StatusCode {
    router
        .clone()
        .oneshot(
            HttpRequest::post(path)
                .header("Authorization", format!("Bearer {admin_token}"))
                .header("X-Banto-Client", "banto")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

/// R2b-7a: a queued MCP `update_connection` carries the `settings` as given (no keep mark;
/// REST's queue form), and the apply replaces the row's settings wholesale.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_update_connection_carries_the_settings_and_replaces_on_apply() {
    let app = test_app("r2b7a-mcp-queued-update").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-q", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 5007, "cpu_type": "Q" } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let created: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let id = created["created"]["id"].as_i64().unwrap();

    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({ "id": id, "name": "line-q2", "protocol": "slmp", "enabled": true,
                    "simulation": false,
                    "settings": { "host": "127.0.0.1", "port": 5008, "cpu_type": "Q" } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let queued: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(queued["queued"], true, "{queued:?}");
    let pending_id = queued["pendingId"].as_i64().unwrap();
    let payload: String = sqlx::query_scalar("SELECT payload FROM pending_changes WHERE id = ?")
        .bind(pending_id)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert!(payload["input"].get("keepStored").is_none(), "{payload}");
    assert_eq!(
        payload["input"]["settings"],
        json!({ "host": "127.0.0.1", "port": 5008, "cpu_type": "Q" }),
        "{payload}"
    );

    assert_eq!(
        admin_post_empty(&app.router, &app.admin_token, "/api/collection/stop").await,
        StatusCode::OK
    );
    assert_eq!(
        admin_post_empty(
            &app.router,
            &app.admin_token,
            &format!("/api/pending-changes/{pending_id}/apply"),
        )
        .await,
        StatusCode::OK
    );
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_connections", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let listed: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let row = listed["connections"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .unwrap_or_else(|| panic!("{listed:?}"));
    assert_eq!(row["name"], "line-q2", "{row:?}");
    assert_eq!(row["settings"]["port"], 5008, "{row:?}");
    assert_eq!(row["settings"]["cpu_type"], "Q", "{row:?}");
}

/// #827 review P2: a queued MCP create/update validates `protocol` and the `settings` keys
/// before queueing, so a stray plaintext `password` never reaches the queue table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_connection_tools_reject_bad_protocol_and_stray_secrets_without_queueing() {
    let app = test_app("r2b7a-mcp-queue-precheck").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-p2", "protocol": "slmp",
                    "settings": { "host": "127.0.0.1", "port": 5009, "cpu_type": "Q" } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let created: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let id = created["created"]["id"].as_i64().unwrap();

    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;

    let bad_inputs = [
        json!({ "name": "typo", "protocol": "postgresql", "enabled": true, "simulation": false,
                "settings": { "host": "h", "password": "s3cret-typo" } }),
        json!({ "name": "stray", "protocol": "slmp", "enabled": true, "simulation": false,
                "settings": { "host": "127.0.0.1", "port": 5010, "cpu_type": "Q",
                              "password": "s3cret-typo" } }),
        // host route: the flat (push) validation must also run before queueing.
        json!({ "name": "pushy", "protocol": "push", "enabled": true, "simulation": false,
                "settings": { "password": "dummy-secret" } }),
    ];
    for input in &bad_inputs {
        let mut update = input.clone();
        update["id"] = json!(id);
        for (tool, args) in [
            ("create_connection", input.clone()),
            ("update_connection", update),
        ] {
            let (status, body) =
                mcp_post(&app.router, Some(&admin_key), tools_call(tool, args)).await;
            assert_eq!(status, StatusCode::OK, "{body:?}");
            assert_eq!(body["result"]["isError"], true, "{tool}: {body:?}");
        }
    }
    let payloads: Vec<String> = sqlx::query_scalar("SELECT payload FROM pending_changes")
        .fetch_all(&app.pool)
        .await
        .unwrap();
    assert!(payloads.is_empty(), "nothing may be queued: {payloads:?}");
    let all_rows: Vec<String> = sqlx::query_scalar("SELECT payload FROM pending_changes")
        .fetch_all(&app.pool)
        .await
        .unwrap();
    assert!(
        !format!("{all_rows:?}").contains("dummy-secret"),
        "no plaintext secret may stay queued"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_connection_reports_failure_for_an_unreachable_port() {
    let app = test_app("s1c-test-conn-fail").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("local_addr").port()
    };

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "test_connection",
            json!({
                "protocol": "modbus-tcp",
                "settings": { "host": "127.0.0.1", "port": closed_port },
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["ok"], false, "{payload:?}");
    let kind = payload["error"]["kind"].as_str().expect("error.kind");
    assert!(
        kind == "tcp" || kind == "timeout",
        "expected tcp or timeout, got {kind} ({payload:?})"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_connection_without_admin_scope_is_rejected() {
    let app = test_app("s1c-test-conn-no-admin").await;
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "test_connection",
            json!({ "protocol": "modbus-tcp", "settings": { "host": "127.0.0.1", "port": 1 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
}

// ---------------------------------------------------------------------------
// 12. T21 S1-d（docs/hub/banto-hub-t21-design.md §3・§4）: 構成補助ツール第三弾
//    （タグ CRUD）。9節・10節（S1-b/S1-c）と同じ3点を確認する - `admin`
//    スコープ必須・不可逆操作(delete)は confirm 必須・全操作を
//    origin="mcp" で監査する。加えて `update_tag`固有の2点
//    （全項目必須の回帰防止・楽観ロックの revision_conflict）も確認する。
// ---------------------------------------------------------------------------

async fn tags_row_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM tags")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

/// [`tool_update_tag`]の`arguments`を組み立てる - `TagPayload`の wire
/// フィールド全部(`update_tag`が要求する全項目指定)を埋めた上で、
/// `expected_revision`が`Some`なら`expectedRevision`も足す。
fn full_tag_update_args(
    id: i64,
    group_id: i64,
    name: &str,
    address: &str,
    expected_revision: Option<i64>,
) -> Value {
    let mut args = json!({
        "id": id,
        "name": name,
        "collectionGroupId": group_id,
        "address": address,
        "dataType": "u16",
        "stringLength": null,
        "stringEncoding": "utf8",
        "rawLo": null,
        "rawHi": null,
        "engLo": null,
        "engHi": null,
        "unit": null,
        "decimals": 0,
        "enabled": true,
        "tagKind": "plc",
        "expression": null,
        "retain": false,
    });
    if let Some(revision) = expected_revision {
        args["expectedRevision"] = json!(revision);
    }
    args
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("s1d-no-admin").await;
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", false, true))
        .await
        .unwrap();
    let before_rows = tags_row_count(&app).await;

    for (name, arguments) in [
        ("get_tag", json!({ "id": tag.id })),
        (
            "create_tag",
            json!({
                "name": "temp02",
                "collectionGroupId": group.id,
                "address": "D200",
                "dataType": "u16",
            }),
        ),
        (
            "update_tag",
            full_tag_update_args(tag.id, group.id, "renamed", "D300", None),
        ),
        ("delete_tag", json!({ "id": tag.id, "confirm": true })),
    ] {
        let (status, body) = mcp_post(&app.router, Some(&key), tools_call(name, arguments)).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body:?}");
        assert_eq!(body["result"]["isError"], true, "{name}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("missing_admin_scope"), "{name}: {text}");
    }

    assert_eq!(
        tags_row_count(&app).await,
        before_rows,
        "none of the rejected tools may touch tags"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_tag_returns_all_fields_including_revision() {
    let app = test_app("s1d-get-tag").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", true, true))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("get_tag", json!({ "id": tag.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["tag"]["id"], tag.id);
    assert_eq!(payload["tag"]["name"], "temp01");
    assert_eq!(payload["tag"]["address"], "D100");
    assert_eq!(payload["tag"]["writable"], true);
    assert_eq!(payload["tag"]["revision"], 1, "{payload:?}");
}

/// R2b-2b（アドレス設計 §3）: MCP の `create_tag` / `update_tag` もドライバで解析した
/// 正規形を保存し（SLMP の `d0200` は `D200`）、文法違反は行を増やさずに断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_and_update_tag_save_the_canonical_address_and_refuse_a_bad_one() {
    let app = test_app("r2b2b-canonical").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp01",
                "collectionGroupId": group.id,
                "address": " d0200 ",
                "dataType": "u16",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["created"]["address"], "D200", "{payload:?}");
    let id = payload["created"]["id"].as_i64().unwrap();

    let rows_before = tags_row_count(&app).await;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp02",
                "collectionGroupId": group.id,
                "address": "40001",
                "dataType": "u16",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    assert_eq!(tags_row_count(&app).await, rows_before);

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_tag",
            full_tag_update_args(id, group.id, "temp01", "w0a", None),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let stored: String = sqlx::query_scalar("SELECT address FROM tags WHERE id = ?")
        .bind(id)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(stored, "WA");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_tag_with_admin_scope_while_stopped_creates_and_audits() {
    let app = test_app("s1d-create-tag").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let before_rows = tags_row_count(&app).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp01",
                "collectionGroupId": group.id,
                "address": "D100",
                "dataType": "u16",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["created"]["name"], "temp01");

    assert_eq!(tags_row_count(&app).await, before_rows + 1);

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after,
        audit_count_before + 1,
        "create_tag via MCP must add exactly one audit_log row"
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );
    assert_eq!(
        latest_audit_column(&app, "actor_role").await.as_deref(),
        Some("api_key")
    );
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("create")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("tags")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// T21 小改善（実機検証 2026-09-06）: `TagService::create_tx`が
/// `TagUpdateError`とは別に`BantoError::Validation`（表示小数桁の範囲外。
/// #533 まではしきい値の大小関係違反で確かめていた）を返した
/// とき、field 詳細（どの項目がなぜ不正か）が`tool_error`に出ることを
/// 確認する - `create_connection_validation_error_includes_field_detail`
/// と同じ`crate::mcp::banto_error_tool_error`の固定テストだが、こちらは
/// `banto_tags::tag`側の Validation を通す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_tag_validation_error_includes_field_detail() {
    let app = test_app("s1d-create-tag-validation").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let before_rows = tags_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp01",
                "collectionGroupId": group.id,
                "address": "D100",
                "dataType": "u16",
                "decimals": 7,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("decimals"), "{text}");
    assert!(!text.contains("validation failed"), "{text}");

    assert_eq!(
        tags_row_count(&app).await,
        before_rows,
        "validation エラーは何も作成してはいけない"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_tag_with_admin_scope_updates_and_audits() {
    let app = test_app("s1d-update-tag").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", false, true))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_tag",
            full_tag_update_args(tag.id, group.id, "temp01-renamed", "D200", None),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["updated"]["name"], "temp01-renamed");
    assert_eq!(payload["updated"]["address"], "D200");

    let stored = TagService::new(app.pool.clone()).get(tag.id).await.unwrap();
    assert_eq!(stored.name, "temp01-renamed");
    assert_eq!(stored.address, "D200");
    assert!(!stored.stored_writable, "the stored mark is kept");

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(audit_count_after, audit_count_before + 1);
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("update")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("tags")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// [`update_connection_missing_field_is_rejected_and_row_unchanged`]の
/// タグ版 - `update_tag`は全項目指定の PUT 置換だが、`TagPayload`は
/// `#[serde(default)]`を多数持つため、省略フィールドをサーバーが拒否
/// しないと黙って既定値で上書きされてしまう(回帰防止)。ここでは
/// `enabled`を省いた入力が`missing_fields`で拒否され、対象行が一切
/// 変化しないことを確認する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_tag_missing_field_is_rejected_and_row_unchanged() {
    let app = test_app("s1d-update-tag-missing-field").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", false, true))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let mut arguments = full_tag_update_args(tag.id, group.id, "temp01-renamed", "D200", None);
    arguments
        .as_object_mut()
        .unwrap()
        .remove("enabled")
        .expect("test fixture must include enabled before removal");

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_tag", arguments),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_fields"), "{text}");
    assert!(text.contains("enabled"), "{text}");

    let stored = TagService::new(app.pool.clone()).get(tag.id).await.unwrap();
    assert_eq!(stored.name, "temp01", "row must not change");
    assert_eq!(stored.address, "D100", "row must not change");

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after, audit_count_before,
        "rejected update must not add an audit_log row"
    );
}

/// T18-1 の楽観ロック(`expectedRevision`)を MCP 経由でも確認する:
/// revision が一致していれば成功して +1 され、その後の呼び出しが
/// (先の呼び出しで既に進んでしまった)古い revision を指定すると
/// `revision_conflict`で拒否され、行は変化しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_tag_optimistic_lock_matching_revision_succeeds_then_stale_revision_conflicts() {
    let app = test_app("s1d-update-tag-revision").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", false, true))
        .await
        .unwrap();
    assert_eq!(tag.revision, 1);

    // revision が一致する呼び出しは成功して revision が2へ進む。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_tag",
            full_tag_update_args(tag.id, group.id, "temp01-v2", "D100", Some(1)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["updated"]["revision"], 2, "{payload:?}");

    // 同じ(今や古い) revision=1 を指定した2本目の呼び出しは競合として拒否
    // される - 行は1本目の更新結果のまま変化しない。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_tag",
            full_tag_update_args(tag.id, group.id, "temp01-v3", "D100", Some(1)),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("revision_conflict"), "{text}");

    let stored = TagService::new(app.pool.clone()).get(tag.id).await.unwrap();
    assert_eq!(
        stored.name, "temp01-v2",
        "the rejected (stale) update must not overwrite the row"
    );
    assert_eq!(stored.revision, 2, "revision must not advance on conflict");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_tag_without_confirm_is_rejected_and_tag_remains() {
    let app = test_app("s1d-delete-tag-no-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", false, true))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("delete_tag", json!({ "id": tag.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("confirm_required"), "{text}");

    assert_eq!(
        tags_row_count(&app).await,
        1,
        "delete_tag without confirm must not delete the row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_tag_with_confirm_deletes_and_audits() {
    let app = test_app("s1d-delete-tag-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("temp01", group.id, "D100", "u16", false, true))
        .await
        .unwrap();
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("delete_tag", json!({ "id": tag.id, "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["deleted"], true);

    assert_eq!(
        tags_row_count(&app).await,
        0,
        "delete_tag with confirm:true must delete the row"
    );

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(audit_count_after, audit_count_before + 1);
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );
    assert_eq!(
        latest_audit_column(&app, "actor_role").await.as_deref(),
        Some("api_key")
    );
    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("delete")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("tags")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

/// #341（オーナー決定 2026-09-09、docs/hub/tag-server-design.md §4.3）:
/// **ロックダウン済み**のときだけ pending queue を経由する - `test_app` は
/// ローカル管理モード（未ロックダウン）が既定なので、このテストは明示的に
/// `lock_down()` してからでないと queue の挙動を検証できない（ローカル管理中の
/// 即時反映版は下の `*_while_running_and_local_admin_is_applied_immediately`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_tag_while_collection_running_is_queued_not_applied() {
    let app = test_app("s1d-create-tag-running").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = tags_row_count(&app).await;
    let audit_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp-running",
                "collectionGroupId": group.id,
                "address": "D100",
                "dataType": "u16",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["queued"], true, "{payload:?}");
    assert!(payload["pendingId"].is_number(), "{payload:?}");

    assert_eq!(
        tags_row_count(&app).await,
        before_rows,
        "a queued create_tag must not touch tags directly"
    );
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending_count, 1);

    let audit_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        audit_count_after,
        audit_count_before + 1,
        "queued create_tag via MCP must add exactly one audit_log row"
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("tags")
    );
}

/// #341: 上の queue 版の**ローカル管理中の兄弟** - `test_app` の既定（未ロック
/// ダウン）のまま収集中に `create_connection` を呼ぶと、queue を経由せず
/// その場で作成される。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_while_running_and_local_admin_is_applied_immediately() {
    let app = test_app("config-create-running-local-admin").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = plc_connections_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "line-local-admin", "protocol": "modbus-tcp",
                    "settings": { "host": "127.0.0.1", "port": 15022 } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert!(payload["queued"].is_null(), "{payload:?}");
    assert_eq!(
        payload["created"]["name"], "line-local-admin",
        "{payload:?}"
    );

    assert_eq!(plc_connections_row_count(&app).await, before_rows + 1);
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(
        pending_count, 0,
        "ローカル管理中は pending queue を経由しない"
    );
}

/// #341: グループ版（[`create_connection_while_running_and_local_admin_is_applied_immediately`]
/// と同じ契約）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_group_while_running_and_local_admin_is_applied_immediately() {
    let app = test_app("s1c-create-group-running-local-admin").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = collection_groups_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_group",
            json!({ "name": "fast-local-admin", "plcConnectionId": conn_id, "periodMs": 100 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert!(payload["queued"].is_null(), "{payload:?}");

    assert_eq!(collection_groups_row_count(&app).await, before_rows + 1);
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending_count, 0);
}

/// #341: タグ版（同上）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_tag_while_running_and_local_admin_is_applied_immediately() {
    let app = test_app("s1d-create-tag-running-local-admin").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(group_input("fast", conn_id, 100))
        .await
        .unwrap();
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = tags_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "temp-local-admin",
                "collectionGroupId": group.id,
                "address": "D100",
                "dataType": "u16",
                "enabled": true,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert!(payload["queued"].is_null(), "{payload:?}");

    assert_eq!(tags_row_count(&app).await, before_rows + 1);
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending_count, 0);
}

// ---------------------------------------------------------------------------
// 13. T21 S2-a（`set_collection`/`set_write_control`）: レジストリ mutation
//    ではなくランタイム制御（`CollectionController`/`WriteControl`を直接
//    切り替える）。9〜12節の構成 CRUD ツールと同じく `admin` スコープ必須・
//    全操作を origin="mcp" で監査するが、可逆操作のため confirm は無い。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_control_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("runtime-no-admin").await;
    // read/write は持つが admin は持たないキー。
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("set_collection", json!({ "action": "start" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("set_write_control", json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
    assert!(
        !app.write_control.is_enabled(),
        "a rejected set_write_control must not flip the live flag"
    );

    // 収集状態も変化していないことを`get_server_status`(admin+read)で確認する。
    let admin_read_key = common::legacy_key(&app.pool, "admin-reader", &["admin", "read"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_read_key),
        tools_call("get_server_status", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        payload["collection_state"], "stopped",
        "a rejected set_collection must not change collection state: {payload:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_collection_start_and_stop_transition_state_and_audit() {
    let app = test_app("runtime-collection-start-stop").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_collection", json!({ "action": "start" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["state"], "running", "{payload:?}");
    assert_eq!(payload["mode"], "configured", "{payload:?}");

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("start")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("collection")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_collection", json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["state"], "stopped", "{payload:?}");

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("stop")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("collection")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_collection_rejects_an_invalid_action() {
    let app = test_app("runtime-collection-invalid-action").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_collection", json!({ "action": "pause" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("start"), "{text}");
    assert!(text.contains("stop"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_write_control_enable_and_disable_persist_and_audit() {
    let app = test_app("runtime-write-control").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["writeEnabled"], true, "{payload:?}");
    assert!(app.write_control.is_enabled());

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("enable")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("write_control")
    );
    assert_eq!(
        latest_audit_column(&app, "entity_id").await.as_deref(),
        Some("1")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["writeEnabled"], false, "{payload:?}");
    assert!(!app.write_control.is_enabled());

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("disable")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("write_control")
    );
}

/// 2026-10-10 監査: `set_write_control` の停止の途中（ライブフラグを落とし、
/// DB の保存を待っている間）で接続が切れても、停止は最後まで行われ、監査の
/// 行（`origin: "mcp"`、actor は API キー名）は**ちょうど 1 件**残る（監査は
/// 停止と同じ別タスクの中で書く）。DB の書き込みロックを別の接続で握って
/// 停止の DB 保存を待たせる（API キーの `last_used_at` の更新は 60 秒に
/// 1 回なので、先に 1 回呼んでおけば認証は書き込まない）。
///
/// 反証（コミットメッセージ）: 監査を `follow_up` からツール（`await` の後）
/// に戻すと、監査の行が 0 件のままで落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_write_control_stop_is_audited_once_even_if_the_client_disconnects() {
    let app = test_app("runtime-write-control-disconnect").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(app.write_control.is_enabled());

    let stop_rows = |pool: SqlitePool| async move {
        sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT result, origin, actor_username, detail FROM audit_log              WHERE action = 'disable' AND resource = 'write_control'",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    assert!(stop_rows(app.pool.clone()).await.is_empty());

    let mut blocker = app.pool.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let caller = {
        let router = app.router.clone();
        let key = admin_key.clone();
        tokio::spawn(async move {
            mcp_post(
                &router,
                Some(&key),
                tools_call("set_write_control", json!({ "enabled": false })),
            )
            .await
        })
    };
    let control = app.write_control.clone();
    assert!(
        wait_until(Duration::from_secs(5), || {
            let control = control.clone();
            async move { !control.is_enabled() }
        })
        .await,
        "the stop dropped the live flag and is waiting for the DB"
    );
    assert!(!caller.is_finished());
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    sqlx::query("COMMIT").execute(&mut *blocker).await.unwrap();
    drop(blocker);

    let pool = app.pool.clone();
    assert!(
        wait_until(Duration::from_secs(10), || {
            let pool = pool.clone();
            async move { !stop_rows(pool).await.is_empty() }
        })
        .await,
        "the disconnected stop must still be audited"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let rows = stop_rows(app.pool.clone()).await;
    assert_eq!(rows.len(), 1, "exactly one stop row: {rows:?}");
    let (result, origin, actor, detail) = &rows[0];
    assert_eq!(result, "ok");
    assert_eq!(origin, "mcp");
    assert_eq!(actor, &actor_label(&admin_key, "admin-key"));
    let detail: Value = serde_json::from_str(detail).unwrap();
    assert_eq!(detail["persistedDb"], true, "{detail}");
    assert!(!app.write_control.is_enabled());
}

/// #340 レビュー対応（2026-09-14）: `enabled_persisted` が次回起動時の
/// ライブ値そのものになったため、enable は永続化に成功したときだけ
/// ライブフラグを立てる。`persist_enabled` を強制失敗させ、`isError: true`
/// を返しつつライブフラグは disabled のままであることを確認する
/// （ハンドラが panic しないことも同時に確認する）。
///
/// REST 版（`tests/write.rs`）は `app.pool.close()` で丸ごと止めているが、
/// MCP の API キー認証はセッション bearer と違い**リクエスト毎に DB へ
/// 問い合わせる**（`crate::api_keys`）ため、pool を閉じると
/// `set_write_control` 呼び出し自体が認証エラー（401）になってしまい
/// `persist_enabled` の失敗を検証できない。そこで `write_control_state`
/// テーブルだけを drop し、`api_keys`（→認証）と `audit_log`（→監査）は
/// 生かしたまま `persist_enabled` の UPDATE だけを失敗させる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_write_control_enable_returns_tool_error_and_stays_disabled_when_persistence_fails() {
    let app = test_app("write-control-persist-fail-enable").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    assert!(!app.write_control.is_enabled());

    sqlx::query("DROP TABLE write_control_state")
        .execute(&app.pool)
        .await
        .expect("drop write_control_state");

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    assert!(
        !app.write_control.is_enabled(),
        "enable must not flip the live flag when persistence fails"
    );
}

/// #340 レビュー対応（2026-09-14）: disable（非常停止）はライブフラグを
/// 先に落とすため、永続化が失敗しても書き込みは止まったままになる -
/// `isError: true` を返しつつライブフラグは disabled（止まっている）こと
/// を確認する。上のテストと同じ理由で `app.pool.close()` ではなく
/// `write_control_state` テーブルの drop で永続化だけを失敗させる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_write_control_disable_returns_tool_error_but_stays_disabled_when_persistence_fails() {
    let app = test_app("write-control-persist-fail-disable").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    app.write_control.enable();
    assert!(app.write_control.is_enabled());

    sqlx::query("DROP TABLE write_control_state")
        .execute(&app.pool)
        .await
        .expect("drop write_control_state");

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    assert!(
        !app.write_control.is_enabled(),
        "disable must fail closed (live flag stays off) even when persistence fails"
    );
}

/// 2026-09-09 オーナー決定（#340、`docs/mcp-real-machine-2026-09-04`メモリの
/// 旧記録を撤回）: `CollectionController::start`/`stop`/`set_mode` はもはや
/// `WriteControl::disable`を呼ばない。`set_collection{action:start}`の前後
/// で`write_enabled`が変わらないこと、明示的に`set_write_control`で無効化
/// した場合はその値が維持されることを固定する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_collection_does_not_change_write_enabled() {
    let app = test_app("runtime-start-does-not-reset-write-control").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert!(app.write_control.is_enabled());

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_collection", json!({ "action": "start" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert!(
        app.write_control.is_enabled(),
        "collection start must not change write_enabled (#340)"
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_write_control", json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert!(!app.write_control.is_enabled());

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_collection", json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert!(
        !app.write_control.is_enabled(),
        "collection stop must not change write_enabled either (#340)"
    );
}

// ---------------------------------------------------------------------------
// T21 S2-b: 構成補助ツール（設定 get/set） - gRPC/MQTT/データストア保持。
// `crate::rest`の各設定ハンドラ(`grpc_settings_put`/`mqtt_settings_put`/
// `store_settings_put`)と同じ request/response 型・入力検証を再利用して
// いるので、ここでは「set→get で往復する・監査行が残る・validation は
// tool_error で拒否され状態は変わらない」ことだけを確認する（apply
// 副作用そのものの検証は REST 側テストのスコープ、
// `docs/hub/banto-hub-t21-design.md`実装指示参照）。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("settings-no-admin").await;
    // read/write は持つが admin は持たないキー。
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;

    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    let grpc_before = settings.grpc_config().await.unwrap();
    let mqtt_before = settings.mqtt_config().await.unwrap();
    let store_before = settings.store_config().await.unwrap();

    for (name, args) in [
        ("get_grpc_settings", json!({})),
        ("get_mqtt_settings", json!({})),
        ("get_retention", json!({})),
        (
            "set_grpc_settings",
            json!({ "enabled": true, "bind": "0.0.0.0", "port": 51000 }),
        ),
        (
            "set_mqtt_settings",
            json!({
                "enabled": true,
                "host": "127.0.0.1",
                "port": 1884,
                "clientId": "attacker",
                "prefix": "x",
                "qos": 1,
                "minIntervalMs": 500,
            }),
        ),
        ("set_retention", json!({ "retentionDays": 30 })),
    ] {
        let (status, body) = mcp_post(&app.router, Some(&key), tools_call(name, args)).await;
        assert_eq!(status, StatusCode::OK, "{name}: {body:?}");
        assert_eq!(body["result"]["isError"], true, "{name}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("missing_admin_scope"), "{name}: {text}");
    }

    assert_eq!(settings.grpc_config().await.unwrap(), grpc_before);
    assert_eq!(settings.mqtt_config().await.unwrap(), mqtt_before);
    assert_eq!(settings.store_config().await.unwrap(), store_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_grpc_settings_returns_current_settings() {
    let app = test_app("settings-get-grpc").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("get_grpc_settings", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["enabled"], false, "{payload:?}");
    assert_eq!(payload["bind"], "127.0.0.1", "{payload:?}");
    assert_eq!(payload["port"], 50051, "{payload:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_mqtt_settings_returns_current_settings_without_password() {
    let app = test_app("settings-get-mqtt").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("get_mqtt_settings", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["enabled"], false, "{payload:?}");
    assert_eq!(payload["clientId"], "banto-hub", "{payload:?}");
    assert_eq!(payload["prefix"], "banto", "{payload:?}");
    assert_eq!(payload["qos"], 1, "{payload:?}");
    assert!(
        payload.get("password").is_none(),
        "get_mqtt_settings must never return the password: {payload:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_retention_returns_current_settings() {
    let app = test_app("settings-get-retention").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("get_retention", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["retentionDays"], 7, "{payload:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_retention_persists_and_audits_then_round_trips_through_get() {
    let app = test_app("settings-set-retention").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_retention", json!({ "retentionDays": 30 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["retentionDays"], 30, "{payload:?}");

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("update")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("store_settings")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );

    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    assert_eq!(
        settings.store_config().await.unwrap().retention_days,
        Some(30)
    );

    // null(省略)は無制限 - REST の`store_settings_put`と同じ規約。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("set_retention", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["retentionDays"], Value::Null, "{payload:?}");
    assert_eq!(settings.store_config().await.unwrap().retention_days, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_retention_out_of_range_is_rejected_and_unchanged() {
    let app = test_app("settings-retention-range").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    let before = settings.store_config().await.unwrap();

    for bad in [0, -1, 3651] {
        let (status, body) = mcp_post(
            &app.router,
            Some(&admin_key),
            tools_call("set_retention", json!({ "retentionDays": bad })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{bad}: {body:?}");
        assert_eq!(body["result"]["isError"], true, "{bad}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("retentionDays"), "{bad}: {text}");
    }
    assert_eq!(settings.store_config().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_mqtt_settings_persists_and_audits_then_round_trips_through_get() {
    let app = test_app("settings-set-mqtt").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "set_mqtt_settings",
            json!({
                "enabled": true,
                "host": "mqtt.example.local",
                "port": 1884,
                "clientId": "banto-hub-test",
                "username": "operator",
                "password": "s3cret",
                "prefix": "line1",
                "qos": 1,
                "minIntervalMs": 500,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["host"], "mqtt.example.local", "{payload:?}");
    assert_eq!(payload["username"], "operator", "{payload:?}");
    assert!(
        payload.get("password").is_none(),
        "set_mqtt_settings response must never echo the password: {payload:?}"
    );

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("update")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("mqtt_settings")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );

    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    let persisted = settings.mqtt_config().await.unwrap();
    assert_eq!(persisted.host, "mqtt.example.local");
    assert_eq!(persisted.password.as_deref(), Some("s3cret"));

    // 空文字パスワードは「変更なし」- REST の`mqtt_settings_put`と同じ規約。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "set_mqtt_settings",
            json!({
                "enabled": true,
                "host": "mqtt.example.local",
                "port": 1884,
                "clientId": "banto-hub-test",
                "prefix": "line1",
                "qos": 1,
                "minIntervalMs": 500,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert_eq!(
        settings.mqtt_config().await.unwrap().password.as_deref(),
        Some("s3cret"),
        "omitting password must keep the existing one"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_mqtt_settings_rejects_invalid_qos_and_leaves_settings_unchanged() {
    let app = test_app("settings-mqtt-invalid").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    let before = settings.mqtt_config().await.unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "set_mqtt_settings",
            json!({
                "enabled": true,
                "host": "mqtt.example.local",
                "port": 1884,
                "clientId": "banto-hub-test",
                "prefix": "line1",
                "qos": 2,
                "minIntervalMs": 500,
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("qos"), "{text}");
    assert_eq!(settings.mqtt_config().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_grpc_settings_persists_and_audits_then_round_trips_through_get() {
    let app = test_app("settings-set-grpc").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "set_grpc_settings",
            json!({ "enabled": true, "bind": "0.0.0.0", "port": 51000 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["enabled"], true, "{payload:?}");
    assert_eq!(payload["bind"], "0.0.0.0", "{payload:?}");
    assert_eq!(payload["port"], 51000, "{payload:?}");

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("update")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("grpc_settings")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );

    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    let persisted = settings.grpc_config().await.unwrap();
    assert_eq!(persisted.bind, "0.0.0.0");
    assert_eq!(persisted.port, 51000);

    // bind 省略時は現在値を維持する - REST の`grpc_settings_put`と同じ規約。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "set_grpc_settings",
            json!({ "enabled": false, "port": 51001 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        payload["bind"], "0.0.0.0",
        "omitted bind must keep the existing value: {payload:?}"
    );
    assert_eq!(payload["port"], 51001, "{payload:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_grpc_settings_rejects_invalid_bind_and_leaves_settings_unchanged() {
    let app = test_app("settings-grpc-invalid").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let settings = SettingsService::new(Db::Sqlite(app.pool.clone()));
    let before = settings.grpc_config().await.unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "set_grpc_settings",
            json!({ "enabled": true, "bind": "not-an-ip", "port": 51000 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("bind"), "{text}");
    assert_eq!(settings.grpc_config().await.unwrap(), before);
}

// ---------------------------------------------------------------------------
// T21 S3（docs/hub/banto-hub-t21-design.md、構成補助 MCP の最終スライス）:
// API キー発行/一覧/失効・ロックダウン。ここまでの構成補助ツールと同じく
// `admin` スコープ必須・不可逆操作(revoke/lock_down)は confirm 必須・
// 全操作を origin="mcp" で監査する。`create_api_key`は admin を含む任意の
// スコープを制限なく発行できることも固定する。
// ---------------------------------------------------------------------------

async fn api_keys_row_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM api_keys")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_key_and_lockdown_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("keys-lockdown-no-admin").await;
    // read/write は持つが admin は持たないキー。
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;
    let before_rows = api_keys_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "create_api_key",
            json!({ "name": "should-not-exist", "scopes": [] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
    assert_eq!(
        api_keys_row_count(&app).await,
        before_rows,
        "create_api_key without admin scope must not touch the DB"
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("list_api_keys", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("revoke_api_key", json!({ "id": 1, "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("lock_down", json!({ "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
    assert!(
        !app.local_admin.is_locked_down(),
        "a rejected lock_down must not lock the server down"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_api_key_issues_a_usable_key_and_audits() {
    let app = test_app("keys-create").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "line1-writer", "scopes": [] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["name"], "line1-writer");
    assert_eq!(payload["scopes"], json!([]));
    let plaintext_key = payload["key"]
        .as_str()
        .expect("plaintext key must be in the create_api_key response")
        .to_string();
    assert!(plaintext_key.starts_with("bh_"), "{payload:?}");
    assert!(
        !payload["prefix"].as_str().unwrap().is_empty(),
        "{payload:?}"
    );

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("create")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("api_keys")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );
    assert_eq!(
        latest_audit_column(&app, "actor_username").await.as_deref(),
        Some(actor_label(&admin_key, "admin-key").as_str())
    );

    // 決定的な証拠: 発行された平文キーで実際に MCP 認証が通る。
    let (status, body) = mcp_post(
        &app.router,
        Some(&plaintext_key),
        tools_call("read_tag_values", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_api_key_allows_issuing_an_admin_scoped_key_without_limit() {
    let app = test_app("keys-create-admin-scope").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "second-admin", "scopes": ["admin"] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(
        body["result"]["isError"], false,
        "create_api_key must allow issuing a key with the admin scope itself: {body:?}"
    );
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["scopes"], json!(["admin"]));

    // 発行された admin キー自身で構成ツールが使えることまで確認する。
    let new_admin_key = payload["key"].as_str().unwrap();
    let (status, body) = mcp_post(
        &app.router,
        Some(new_admin_key),
        tools_call("list_connections", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_api_key_rejects_an_invalid_scope_and_creates_nothing() {
    let app = test_app("keys-create-invalid-scope").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let before = api_keys_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "bogus-scope", "scopes": ["bogus"] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");

    assert_eq!(
        api_keys_row_count(&app).await,
        before,
        "an invalid scope must not create a row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_api_keys_returns_issued_keys_without_plaintext_or_hash() {
    let app = test_app("keys-list").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "line1-writer", "scopes": [] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_api_keys", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let keys = payload["apiKeys"].as_array().expect("apiKeys array");
    assert!(keys.iter().any(|k| k["name"] == "admin-key"), "{keys:?}");
    assert!(keys.iter().any(|k| k["name"] == "line1-writer"), "{keys:?}");
    let text_lower = text.to_lowercase();
    assert!(
        !text_lower.contains("bh_"),
        "list_api_keys must never include a plaintext key: {text}"
    );
    for key_row in keys {
        assert!(
            key_row.get("key").is_none(),
            "list_api_keys row must not include the plaintext key: {key_row:?}"
        );
        assert!(
            key_row.get("keyHash").is_none() && key_row.get("key_hash").is_none(),
            "list_api_keys row must not include key_hash: {key_row:?}"
        );
    }
}

/// R2a-2b（docs/hub/banto-hub-ingest-design.md §5「キーの作成」「キーの一覧」）:
/// MCP で `ingest:#{id}` のキーを発行でき（接続名では断る）、`list_api_keys`
/// の `ingestTargets` が今の名前（改名に追従）と「（削除済み #id）」を出す。
/// `ingest:` だけのキーは MCP でも値を読めず、構成も触れない（直交性）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ingest_keys_are_issued_and_listed_with_the_current_connection_name() {
    let app = test_app("keys-ingest").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let connections = PlcConnectionService::new(app.pool.clone());
    let push_input = |name: &str| -> PlcConnectionInput {
        serde_json::from_value(json!({
            "name": name, "protocol": "push", "host": "", "port": 0,
        }))
        .unwrap()
    };
    let kept = connections.create(push_input("Bridge1")).await.unwrap().id;
    let removed = connections.create(push_input("Bridge2")).await.unwrap().id;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "by-name", "scopes": ["ingest:Bridge1"] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");

    let scopes = [format!("ingest:#{kept}"), format!("ingest:#{removed}")];
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "bridge", "scopes": scopes }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["scopes"], json!(scopes));
    let ingest_key = payload["key"].as_str().unwrap().to_string();

    // 改名と削除の後の一覧。
    connections
        .update(kept, push_input("Bridge1-renamed"))
        .await
        .unwrap();
    connections.delete(removed).await.unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_api_keys", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let keys = payload["apiKeys"].as_array().expect("apiKeys array");
    let row = keys
        .iter()
        .find(|k| k["name"] == "bridge")
        .expect("bridge row");
    assert_eq!(row["scopes"], json!(scopes), "scopes stay verbatim");
    assert_eq!(
        row["ingestTargets"],
        json!([
            {
                "scope": format!("ingest:#{kept}"),
                "connectionId": kept,
                "connectionName": "Bridge1-renamed",
                "state": "present",
                "label": format!("取り込み: Bridge1-renamed（#{kept}）"),
            },
            {
                "scope": format!("ingest:#{removed}"),
                "connectionId": removed,
                "connectionName": null,
                "state": "deleted",
                "label": format!("取り込み: （削除済み #{removed}）"),
            },
        ])
    );
    let admin_row = keys
        .iter()
        .find(|k| k["name"] == "admin-key")
        .expect("admin row");
    assert_eq!(admin_row["ingestTargets"], json!([]));

    // 新規発行の取り込みキーは公開タグを読める。管理権限は引き続き独立。
    for tool in [
        "list_tags",
        "get_server_status",
        "list_connections",
        "list_api_keys",
    ] {
        let (status, body) =
            mcp_post(&app.router, Some(&ingest_key), tools_call(tool, json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["result"]["isError"],
            matches!(tool, "list_connections" | "list_api_keys"),
            "{tool}: {body}"
        );
    }
    // 既存キーでは読み書き・構成とも従来の制限を保つ。
    let ingest_key = common::legacy_key(&app.pool, "old-bridge", &[&scopes[0]])
        .await
        .0;
    for (tool, arguments, code) in [
        (
            "list_tags",
            json!({}),
            "read スコープを持つ API キーが必要です",
        ),
        (
            "read_tag_values",
            json!({}),
            "read スコープを持つ API キーが必要です",
        ),
        (
            "get_server_status",
            json!({}),
            "read スコープを持つ API キーが必要です",
        ),
        ("list_connections", json!({}), "missing_admin_scope"),
        ("list_api_keys", json!({}), "missing_admin_scope"),
    ] {
        let (status, body) =
            mcp_post(&app.router, Some(&ingest_key), tools_call(tool, arguments)).await;
        assert_eq!(status, StatusCode::OK, "{tool}: {body:?}");
        assert_eq!(body["result"]["isError"], true, "{tool}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(code), "{tool}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_api_key_without_confirm_is_rejected_and_key_remains_valid() {
    let app = test_app("keys-revoke-no-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "line1-writer", "scopes": [] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let target_id = payload["id"].as_i64().unwrap();
    let target_key = payload["key"].as_str().unwrap().to_string();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("revoke_api_key", json!({ "id": target_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("confirm_required"), "{text}");

    // 決定的な証拠: キーはまだ有効(MCP 認証が通る)。
    let (status, body) = mcp_post(
        &app.router,
        Some(&target_key),
        tools_call("read_tag_values", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(
        body["result"]["isError"], false,
        "a rejected revoke_api_key must leave the key usable: {body:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoke_api_key_with_confirm_revokes_the_key_and_audits() {
    let app = test_app("keys-revoke-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_api_key",
            json!({ "name": "line1-writer", "scopes": [] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    let target_id = payload["id"].as_i64().unwrap();
    let target_key = payload["key"].as_str().unwrap().to_string();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "revoke_api_key",
            json!({ "id": target_id, "confirm": true }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert!(payload["revokedAt"].is_string(), "{payload:?}");

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("revoke")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("api_keys")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );

    // 決定的な証拠その2: 失効済みキーではもう MCP 認証が通らない(401)。
    let (status, _body) = mcp_post(
        &app.router,
        Some(&target_key),
        tools_call("read_tag_values", json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a revoked key must fail MCP auth"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lock_down_without_confirm_is_rejected_and_stays_in_local_admin_mode() {
    let app = test_app("lockdown-no-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("lock_down", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("confirm_required"), "{text}");
    assert!(!app.local_admin.is_locked_down());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lock_down_with_confirm_locks_the_server_down_and_audits() {
    let app = test_app("lockdown-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("lock_down", json!({ "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(payload["lockedDown"], true, "{payload:?}");
    assert!(app.local_admin.is_locked_down());

    assert_eq!(
        latest_audit_column(&app, "action").await.as_deref(),
        Some("lock_down")
    );
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("local_admin")
    );
    assert_eq!(
        latest_audit_column(&app, "origin").await.as_deref(),
        Some("mcp")
    );

    // `get_server_status`は`read`スコープも要求する
    // （[`tool_get_server_status`]参照）ため、`admin`のみの`admin_key`とは
    // 別に`admin`+`read`のキーを使う
    // （`runtime_control_tools_without_admin_scope_are_rejected_and_change_nothing`
    // と同じやり方）。
    let admin_read_key = common::legacy_key(&app.pool, "admin-reader", &["admin", "read"])
        .await
        .0;
    let (_status, body) = mcp_post(
        &app.router,
        Some(&admin_read_key),
        tools_call("get_server_status", json!({})),
    )
    .await;
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let status_payload: Value = serde_json::from_str(text).unwrap();
    assert_eq!(status_payload["lockedDown"], true, "{status_payload:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_lock_down_config_tools_still_work_but_writes_become_advisory() {
    let app = test_app("lockdown-config-vs-write").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let writer_key = common::legacy_key(&app.pool, "writer", &["write:line1.fast.temp01"])
        .await
        .0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("lock_down", json!({ "confirm": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert!(app.local_admin.is_locked_down());

    // ロックダウン後も admin 構成ツールは引き続き使える(有効化ガードは
    // 元々不採用 - このモジュールの[`require_admin_scope`]周辺のdoc comment
    // と同じ規律)。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_connections", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(
        body["result"]["isError"], false,
        "admin config tools must keep working after lock_down: {body:?}"
    );

    // だが write_tag_value はもうアドバイザリのみ(実書き込みしない) -
    // `write_after_lockdown_is_advisory_only_and_never_calls_execute_write`
    // (このファイル上部)と同じ確認方法。
    let audit_rows_before = write_audit_row_count(&app).await;
    let (status, body) = mcp_post(
        &app.router,
        Some(&writer_key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 4242 }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(
        body["result"]["isError"], true,
        "write_tag_value must become advisory-only once locked down: {body:?}"
    );
    assert_eq!(
        write_audit_row_count(&app).await,
        audit_rows_before,
        "execute_write must not run once locked down via the lock_down tool"
    );

    sim.stop();
}

// ---------------------------------------------------------------------------
// 外部 DB 連携 S4（docs/hub/banto-hub-external-db-design.md §5.2）: DB Sink の
// Hub 側構成補助ツール5本。他の構成 CRUD ツールと同じ2点(admin スコープ
// 必須・全操作を origin="mcp" で監査する)を固定する - pending queue は
// 関与しないため、稼働中/停止中の分岐は無い(§6-13)。
// ---------------------------------------------------------------------------

/// R2b-1d: the stored password of connection `id`, opened from its sealed row the way
/// banto-hub's readers do. `None` = no password; panics when one is set but unreadable.
async fn stored_password(pool: &sqlx::SqlitePool, id: i64) -> Option<String> {
    let service = PlcConnectionService::new(pool.clone());
    let conn = service.get(id).await.unwrap();
    let rows = service.secret_rows(id).await.unwrap();
    banto_hub_core::secrets::open_connection_secret(
        &banto_hub_core::secrets::ConnectionSecrets::platform_default(),
        &conn,
        banto_tags::PASSWORD_KEY,
        &rows,
    )
    .expect("a stored password must be readable")
    .map(|plain| plain.as_str().to_owned())
}

fn postgres_conn_input(name: &str) -> PlcConnectionInput {
    PlcConnectionInput {
        name: name.to_string(),
        protocol: "postgres".to_string(),
        host: "10.0.0.50".to_string(),
        port: 5432,
        unit_id: 1,
        enabled: true,
        simulation: false,
        word_order: "low_high".to_string(),
        cpu_type: None,
        database: Some("erp".to_string()),
        username: Some("reader".to_string()),
        secrets: banto_hub_core::secrets::password_changes(
            &banto_hub_core::secrets::ConnectionSecrets::platform_default(),
            Some("s3cret"),
        )
        .expect("seal the test password"),
        settings: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_resource_tools_only_manage_drafts_with_admin_scope() {
    use banto_hub_core::db_resources as db;

    let app = test_app("db-resource-draft").await;
    let reader = common::published_key(&app.pool, "reader", &[]).await.0;
    for name in [
        "list_db_resources",
        "get_db_resource",
        "create_db_resource",
        "update_db_resource",
        "validate_db_resource",
    ] {
        let (status, body) =
            mcp_post(&app.router, Some(&reader), tools_call(name, json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["isError"], true, "{name}: {body}");
        assert!(body["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("admin"));
    }
    let admin = common::published_key(&app.pool, "db-admin", &["admin"])
        .await
        .0;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(postgres_conn_input("recipes-db"))
        .await
        .unwrap();
    let mut definition = json!({"connectionId":conn.id,"schema":"public","table":"recipes",
        "columns":[{"name":"rpm","column":"rpm","role":"output","dataType":"int32","nullable":false}]});
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin),
        tools_call(
            "create_db_resource",
            json!({
                "name":"recipes","kind":"dataset","definition":definition
            }),
        ),
    )
    .await;
    let created = tool_ok_payload(status, &body);
    let id = created["resource"]["id"].as_i64().unwrap();
    let generation = created["resource"]["generation"].as_i64().unwrap();
    definition["table"] = json!("recipes_new");
    definition["mode"] = json!("page");
    definition["page"] = json!({
        "key":["rpm"],"filters":[{"column":"rpm","ops":["gte"]}],
        "sorts":[[{"column":"rpm","direction":"desc"}]],"maxPageSize":100
    });
    let args = json!({"id":id,"generation":generation,"definition":definition});
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin),
        tools_call("update_db_resource", args.clone()),
    )
    .await;
    let updated = tool_ok_payload(status, &body);
    assert_eq!(updated["resource"]["draft"]["table"], "recipes_new");
    assert_eq!(updated["resource"]["draft"]["mode"], "page");
    assert_eq!(updated["resource"]["draft"]["page"], definition["page"]);
    assert!(updated["resource"]["contractVersion"].is_null());
    assert_eq!(updated["resource"]["validated"], false);
    // 古い世代は検証時も外部 DB に接続する前に拒否される。
    for (name, arguments) in [
        ("update_db_resource", args),
        (
            "validate_db_resource",
            json!({"id":id,"generation":generation}),
        ),
    ] {
        let (_, body) = mcp_post(&app.router, Some(&admin), tools_call(name, arguments)).await;
        assert_eq!(body["result"]["isError"], true, "{body}");
        assert!(body["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("更新世代"));
    }
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin),
        tools_call("get_db_resource", json!({"id":id})),
    )
    .await;
    assert_eq!(tool_ok_payload(status, &body), updated);
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin),
        tools_call("list_db_resources", json!({})),
    )
    .await;
    assert!(!body.to_string().contains("s3cret"));
    assert_eq!(
        tool_ok_payload(status, &body)["resources"],
        json!([updated["resource"]])
    );
    // MCP 外で有効化・発行した DB 専用キーでも MCP の認証は通らない。
    // 実 PostgreSQL への通信は行わず、テスト用 DB の検証結果だけを用意する。
    sqlx::query(
        "UPDATE hub_db_resource_versions SET validated=1 WHERE resource_id=? AND version=?",
    )
    .bind(id)
    .bind(updated["resource"]["draftVersion"].as_i64().unwrap())
    .execute(&app.pool)
    .await
    .unwrap();
    let active = db::activate(
        &app.pool,
        "admin",
        id,
        updated["resource"]["generation"].as_i64().unwrap(),
    )
    .await
    .unwrap();
    let issued = db::issue(
        &app.pool,
        "admin",
        db::IssueKey {
            name: "recipes-reader".into(),
            expires_at: "2099-01-01T00:00:00Z".into(),
            grants: vec![db::Grant {
                resource_id: id,
                contract_version: active.contract_version.unwrap(),
                operations: vec!["schema".into()],
            }],
        },
    )
    .await
    .unwrap();
    let (status, _) = mcp_post(
        &app.router,
        Some(&issued.secret),
        tools_call("list_db_resources", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

fn sink_group_arguments(db_connection_id: i64, tag_id: i64) -> Value {
    json!({
        "name": "line1-log",
        "dbConnectionId": db_connection_id,
        "mode": "interval",
        "intervalMs": 1000,
        "tableName": "public.tag_history",
        "storeBad": false,
        "enabled": true,
        "tagIds": [tag_id],
    })
}

async fn sink_groups_row_count(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM hub_sink_groups")
        .fetch_one(&app.pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sink_group_tools_without_admin_scope_are_rejected_and_change_nothing() {
    let app = test_app("sink-no-admin").await;
    let (tag_id, _external_name) =
        make_tag(&app, "line1", 15301, "temp01", "D100", "u16", true, true).await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(postgres_conn_input("erp-db"))
        .await
        .unwrap();
    let key = common::published_key(&app.pool, "reader-writer", &[])
        .await
        .0;
    let before = sink_groups_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("create_sink_group", sink_group_arguments(conn.id, tag_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
    assert_eq!(sink_groups_row_count(&app).await, before);

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call("list_sink_groups", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_admin_scope"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sink_group_tools_crud_round_trip_and_are_audited_without_a_password() {
    let app = test_app("sink-crud").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (tag_id, external_name) =
        make_tag(&app, "line1", 15302, "temp01", "D100", "u16", true, true).await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(postgres_conn_input("erp-db"))
        .await
        .unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("create_sink_group", sink_group_arguments(conn.id, tag_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let created: Value = serde_json::from_str(text).unwrap();
    assert_eq!(created["created"]["name"], "line1-log");
    let group_id = created["created"]["id"].as_i64().unwrap();
    assert_eq!(sink_groups_row_count(&app).await, 1);

    // 監査は audit_log に残るが、値そのもの(postgres 接続のパスワード
    // "s3cret")は一切含まない - `SinkGroupInput`自体がパスワードを持たない
    // ため当然ではあるが、実装指示のとおり明示的に確認する。
    let detail = latest_audit_column(&app, "detail").await.unwrap();
    assert!(!detail.contains("s3cret"), "{detail}");
    assert_eq!(
        latest_audit_column(&app, "resource").await.as_deref(),
        Some("sink_groups")
    );

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("get_sink_group", json!({ "id": group_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let fetched: Value = serde_json::from_str(text).unwrap();
    assert_eq!(fetched["group"]["tagIds"], json!([tag_id]));

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("list_sink_groups", json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let listed: Value = serde_json::from_str(text).unwrap();
    assert_eq!(listed["groups"].as_array().unwrap().len(), 1);

    let mut update_args = sink_group_arguments(conn.id, tag_id);
    update_args["id"] = json!(group_id);
    update_args["intervalMs"] = json!(5000);
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_sink_group", update_args),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let updated: Value = serde_json::from_str(text).unwrap();
    assert_eq!(updated["updated"]["intervalMs"], 5000);
    let detail = latest_audit_column(&app, "detail").await.unwrap();
    assert!(!detail.contains("s3cret"), "{detail}");

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "delete_sink_group",
            json!({ "id": group_id, "confirm": true }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    assert_eq!(sink_groups_row_count(&app).await, 0);

    let _ = external_name;
}

/// `update_sink_group` は全項目必須(PUT 置換) - 1項目でも欠けると
/// `missing_fields`で拒否され、DB は変更されない
/// （[`UPDATE_SINK_GROUP_REQUIRED_FIELDS`]の実装指示どおり）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_sink_group_requires_every_field() {
    let app = test_app("sink-update-partial").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (tag_id, _) = make_tag(&app, "line1", 15303, "temp01", "D100", "u16", true, true).await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(postgres_conn_input("erp-db"))
        .await
        .unwrap();
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("create_sink_group", sink_group_arguments(conn.id, tag_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let created: Value = serde_json::from_str(text).unwrap();
    let group_id = created["created"]["id"].as_i64().unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_sink_group",
            json!({ "id": group_id, "name": "line1-log-renamed" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_fields"), "{text}");
}

/// `delete_sink_group` は不可逆操作のため`confirm:true`が無いと拒否される
/// （他の`delete_*`ツールと同じ規約）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_sink_group_requires_confirm() {
    let app = test_app("sink-delete-confirm").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let (tag_id, _) = make_tag(&app, "line1", 15304, "temp01", "D100", "u16", true, true).await;
    let conn = PlcConnectionService::new(app.pool.clone())
        .create(postgres_conn_input("erp-db"))
        .await
        .unwrap();
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("create_sink_group", sink_group_arguments(conn.id, tag_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let created: Value = serde_json::from_str(text).unwrap();
    let group_id = created["created"]["id"].as_i64().unwrap();

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("delete_sink_group", json!({ "id": group_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true);
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("confirm_required"), "{text}");
    assert_eq!(sink_groups_row_count(&app).await, 1);
}

/// #1324 段 5: 接続の種別 `hub`（#383 段階3 の Hub 経由の接続）は消えた。知らない
/// プロトコルとして、MCP の `create_connection`/`update_connection` も REST と同じく
/// `protocol` の項目エラーで拒否する（レジストリに `hub` のドライバが無い）。ロックダウン済み + 収集中（= 通常なら
/// 未適用キューへ積まれる状態）でも、**キューへ積む前に**拒否することを
/// 確かめる（積んでから適用時に落ちるのでは、どの変更が悪いかが遅れて分かる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_and_update_connection_reject_the_removed_hub_protocol_before_queueing() {
    let app = test_app("config-hub-protocol").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let existing = PlcConnectionService::new(app.pool.clone())
        .create(slmp_conn_input("line1", 15023))
        .await
        .unwrap();

    // 停止中（即時反映の経路）。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "hub", "protocol": "hub", "settings": {} }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("protocol"), "{text}");

    // ロックダウン済み + 収集中（キューへ積まれる経路）。
    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let before_rows = plc_connections_row_count(&app).await;
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({ "name": "hub", "protocol": "hub", "settings": {} }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("protocol"), "{text}");
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "update_connection",
            json!({
                "id": existing.id,
                "name": "line1",
                "protocol": "hub",
                "enabled": true,
                "simulation": false,
                "settings": {},
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("protocol"), "{text}");

    assert_eq!(plc_connections_row_count(&app).await, before_rows);
    let pending_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(pending_count, 0, "a hub connection must never be queued");
    let protocol: String = sqlx::query_scalar("SELECT protocol FROM plc_connections WHERE id = ?")
        .bind(existing.id)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(protocol, "slmp");
}

/// #635（2026-10-17 オーナー決定 案 A）: MCP の `create_tag` も、ドットを含む
/// 名前をつないだ外部名が既存のタグと重なるなら断り（REST と同じ
/// `preflight_transaction`）、どの既存のタグと重なるかを示す。何も作らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_tag_rejects_a_dotted_external_name_collision() {
    let app = test_app("635-mcp-collision").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    // 新しい名前の「.」は断られる。旧版の DB に残る名前として SQL で入れる。
    let ab = create_test_connection(&app, "ab", 15091).await;
    sqlx::query("UPDATE plc_connections SET name = 'a.b' WHERE id = ?")
        .bind(ab)
        .execute(&app.pool)
        .await
        .unwrap();
    let c = CollectionGroupService::new(app.pool.clone())
        .create(group_input("c", ab, 100))
        .await
        .unwrap();
    TagService::new(app.pool.clone())
        .create(tag_input("d", c.id, "D100", "u16", false, true))
        .await
        .unwrap();
    let a = create_test_connection(&app, "a", 15092).await;
    let bc = CollectionGroupService::new(app.pool.clone())
        .create(group_input("bc", a, 100))
        .await
        .unwrap();
    sqlx::query("UPDATE collection_groups SET name = 'b.c' WHERE id = ?")
        .bind(bc.id)
        .execute(&app.pool)
        .await
        .unwrap();
    let before_rows = tags_row_count(&app).await;

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_tag",
            json!({
                "name": "d",
                "collectionGroupId": bc.id,
                "address": "D101",
                "dataType": "u16",
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("a.b.c.d") && text.contains("接続「a.b」/ グループ「c」/ タグ「d」"),
        "{text}"
    );
    assert_eq!(tags_row_count(&app).await, before_rows);
}

// --- push 接続の settings（docs/hub/banto-hub-ingest-design.md §3.1・§3.2） -----------

/// 読み先の postgres 接続を 1 つ作り、その id を返す（ブリッジの `db_connection_id`）。
async fn create_bridge_source_postgres(app: &TestApp, name: &str) -> i64 {
    PlcConnectionService::new(app.pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: name.to_string(),
            protocol: "postgres".to_string(),
            host: "10.0.0.50".to_string(),
            port: 5432,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: Some("erp".to_string()),
            username: Some("reader".to_string()),
            secrets: Default::default(),
            settings: None,
        })
        .await
        .unwrap()
        .id
}

/// DB ブリッジ付きの push の `settings`（最小の正しい形）。
fn push_bridge_settings(db_connection_id: i64, stale_timeout_ms: u64) -> Value {
    json!({
        "stale_timeout_ms": stale_timeout_ms,
        "bridge": {
            "kind": "db",
            "db_connection_id": db_connection_id,
            "queries": [{
                "name": "line1",
                "period_ms": 1000,
                "sql": "SELECT temp FROM line1",
                "columns": [{ "column": "temp", "key": "line1.temp" }],
            }],
        },
    })
}

/// `update_connection` の push 用の全項目指定（`settings` は呼び出し側が足す）。
fn push_update_args(id: i64, name: &str) -> Value {
    json!({
        "id": id,
        "name": name,
        "protocol": "push",
        "enabled": true,
        "simulation": false,
    })
}

/// 成功した tool 呼び出しの本文（JSON）を取り出す。
fn tool_ok_payload(status: StatusCode, body: &Value) -> Value {
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

/// `list_connections` から `id` の接続の `settings` を返す。
async fn listed_settings(app: &TestApp, key: &str, id: i64) -> Value {
    let (status, body) = mcp_post(
        &app.router,
        Some(key),
        tools_call("list_connections", json!({})),
    )
    .await;
    let payload = tool_ok_payload(status, &body);
    payload["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("connection {id} listed: {payload:?}"))["settings"]
        .clone()
}

/// push 接続を `settings`（stale_timeout_ms + DB ブリッジ）付きで作ると、応答にも
/// `list_connections` にも同じ `settings` が出る。
///
/// 反証（2026-10-21 実施）: `PlcConnectionPayload` → `PlcConnectionInput` の
/// `settings: payload.settings` を `settings: None` にすると、応答の `settings` が
/// null になり落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_connection_push_with_settings_round_trips_through_list() {
    let app = test_app("mcp-push-create").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let db_id = create_bridge_source_postgres(&app, "erp-db").await;
    let settings = push_bridge_settings(db_id, 30_000);

    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({
                "name": "sender",
                "protocol": "push",
                "settings": settings,
            }),
        ),
    )
    .await;
    let payload = tool_ok_payload(status, &body);
    assert_eq!(payload["created"]["protocol"], "push", "{payload:?}");
    assert!(payload["created"].get("host").is_none(), "{payload:?}");
    assert_eq!(payload["created"]["settings"], settings, "{payload:?}");
    let id = payload["created"]["id"].as_i64().unwrap();

    assert_eq!(listed_settings(&app, &admin_key, id).await, settings);
}

/// `update_connection` の `settings`（R2b-7a）: REST と同じ丸ごと置き換え。省略は
/// `missing_fields`、`null` は入力不正で断り（保存済みを保つ意味は無い）、オブジェクトは
/// 置き換え、`{}` でブリッジが外れる（既定に戻る）。
///
/// 反証（2026-10-21 実施）: 同じく `settings: payload.settings` を `settings: None`
/// にすると、置き換え・`{}` の段階で変更が反映されず落ちる（create も落ちる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn update_connection_push_settings_omitted_null_object_and_empty() {
    let app = test_app("mcp-push-update").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let db_id = create_bridge_source_postgres(&app, "erp-db").await;
    let original = push_bridge_settings(db_id, 30_000);
    let created = PlcConnectionService::new(app.pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "sender".to_string(),
            protocol: "push".to_string(),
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
            settings: Some(original.clone()),
        })
        .await
        .unwrap();
    let id = created.id;

    // 省略 -> missing_fields（何も変わらない）。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_connection", push_update_args(id, "sender-2")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("missing_fields") && text.contains("settings"),
        "{text}"
    );
    assert_eq!(listed_settings(&app, &admin_key, id).await, original);

    // null -> 入力不正（JSON-RPC のエラー。何も変わらない）。
    let mut args = push_update_args(id, "sender-2");
    args["settings"] = Value::Null;
    let (_, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_connection", args),
    )
    .await;
    assert!(body.get("error").is_some(), "{body:?}");
    assert_eq!(listed_settings(&app, &admin_key, id).await, original);

    // 別のオブジェクト -> 置き換え。
    let replaced = json!({ "stale_timeout_ms": 5_000 });
    let mut args = push_update_args(id, "sender-2");
    args["settings"] = replaced.clone();
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_connection", args),
    )
    .await;
    let payload = tool_ok_payload(status, &body);
    assert_eq!(payload["updated"]["settings"], replaced, "{payload:?}");
    assert_eq!(listed_settings(&app, &admin_key, id).await, replaced);

    // いったんブリッジを戻し、`{}` で外れる。
    let mut args = push_update_args(id, "sender-2");
    args["settings"] = original.clone();
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_connection", args),
    )
    .await;
    tool_ok_payload(status, &body);
    let mut args = push_update_args(id, "sender-2");
    args["settings"] = json!({});
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_connection", args),
    )
    .await;
    let payload = tool_ok_payload(status, &body);
    // A push row on its defaults reads back as `{}` (REST's shape).
    assert_eq!(payload["updated"]["settings"], json!({}), "{payload:?}");
    let listed = listed_settings(&app, &admin_key, id).await;
    assert_eq!(listed, json!({}));
}

/// 不正な `settings` は tool error（項目名つき）で断り、レジストリは変わらない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_connection_invalid_settings_are_rejected_and_registry_unchanged() {
    let app = test_app("mcp-push-invalid").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let pg_id = create_bridge_source_postgres(&app, "erp-db").await;
    let slmp_id = create_test_connection(&app, "plc1", 15093).await;
    let missing_id = 99_999;
    let rows_before = plc_connections_row_count(&app).await;

    // (protocol, settings, エラーに含まれるべき項目名)
    let cases: Vec<(&str, Value, &str)> = vec![
        ("push", json!({ "bogus": 1 }), "settings"),
        (
            "push",
            json!({ "stale_timeout_ms": 10 }),
            "settings.stale_timeout_ms",
        ),
        (
            "push",
            json!({ "stale_timeout_ms": 3_600_001 }),
            "settings.stale_timeout_ms",
        ),
        (
            "modbus-tcp",
            json!({ "host": "127.0.0.1", "stale_timeout_ms": 5_000 }),
            "stale_timeout_ms",
        ),
        (
            "push",
            push_bridge_settings(missing_id, 10_000),
            "settings.bridge.db_connection_id",
        ),
        (
            "push",
            push_bridge_settings(slmp_id, 10_000),
            "settings.bridge.db_connection_id",
        ),
    ];
    for (protocol, settings, field) in cases {
        let (status, body) = mcp_post(
            &app.router,
            Some(&admin_key),
            tools_call(
                "create_connection",
                json!({
                    "name": "bad",
                    "protocol": protocol,
                    "settings": settings.clone(),
                }),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["result"]["isError"], true, "{settings:?}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(field), "{settings:?}: {text}");
        assert!(!text.contains("validation failed"), "{text}");
        assert_eq!(
            plc_connections_row_count(&app).await,
            rows_before,
            "不正な settings は何も作ってはいけない: {settings:?}"
        );
    }
    // 対照: postgres 接続を指す正しいブリッジは通る（上の拒否は指し先だけで決まる）。
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call(
            "create_connection",
            json!({
                "name": "ok-bridge",
                "protocol": "push",
                "settings": push_bridge_settings(pg_id, 10_000),
            }),
        ),
    )
    .await;
    tool_ok_payload(status, &body);

    // update も同じ: 既存の push 接続は不正な settings で変わらない。
    let good = json!({ "stale_timeout_ms": 20_000 });
    let created = PlcConnectionService::new(app.pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "sender".to_string(),
            protocol: "push".to_string(),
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
            settings: Some(good.clone()),
        })
        .await
        .unwrap();
    for (settings, field) in [
        (
            json!({ "stale_timeout_ms": 10 }),
            "settings.stale_timeout_ms",
        ),
        (json!({ "bogus": true }), "settings"),
        (
            push_bridge_settings(missing_id, 10_000),
            "settings.bridge.db_connection_id",
        ),
        (
            push_bridge_settings(slmp_id, 10_000),
            "settings.bridge.db_connection_id",
        ),
    ] {
        let mut args = push_update_args(created.id, "sender-renamed");
        args["settings"] = settings.clone();
        let (status, body) = mcp_post(
            &app.router,
            Some(&admin_key),
            tools_call("update_connection", args),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["result"]["isError"], true, "{settings:?}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(field), "{settings:?}: {text}");
        let stored = PlcConnectionService::new(app.pool.clone())
            .get(created.id)
            .await
            .unwrap();
        assert_eq!(stored.name, "sender", "{settings:?}");
        assert_eq!(Value::Object(stored.settings), good, "{settings:?}");
        assert_eq!(listed_settings(&app, &admin_key, created.id).await, good);
    }
}

/// tools/list（R2b-7a）: `create_connection`/`update_connection`/`test_connection` の
/// inputSchema は REST と同じ `settings` の形で、`protocol` の `enum` は固定せず
/// （`list_drivers` で得る）、平らなキーは無い。`update_connection.required` は
/// `id`・`name`・`protocol`・`enabled`・`simulation`・`settings`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_tool_schemas_advertise_the_settings_shape() {
    let app = test_app("tools-list-push-settings").await;
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(&app.router, Some(&key), rpc("tools/list", json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let tools = body["result"]["tools"].as_array().expect("tools array");
    let find = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
    };
    for name in ["create_connection", "update_connection", "test_connection"] {
        let schema = &find(name)["inputSchema"];
        let properties = schema["properties"].as_object().unwrap();
        assert!(properties["protocol"].get("enum").is_none(), "{name}");
        assert!(properties["protocol"]["description"]
            .as_str()
            .unwrap()
            .contains("list_drivers"));
        assert_eq!(properties["settings"]["type"], "object", "{name}");
        for flat in ["host", "port", "unitId", "wordOrder", "cpuType", "password"] {
            assert!(!properties.contains_key(flat), "{name}: {flat}");
        }
    }
    let required = |name: &str| -> Vec<String> {
        find(name)["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        required("create_connection"),
        ["name", "protocol", "settings"]
    );
    assert_eq!(
        required("update_connection"),
        [
            "id",
            "name",
            "protocol",
            "enabled",
            "simulation",
            "settings"
        ]
    );
    assert_eq!(required("test_connection"), ["protocol", "settings"]);
}

// ---------------------------------------------------------------------------
// R2b-1e（docs/hub/banto-hub-connection-settings-design.md §5.3・§6.5・§8 の 1・§9）: MCP の
// 入口（即時の作成・キューに積む作成と更新）から送ったパスワードは、キューに平文で載らず
// （積む時点で封印した `sealedPassword` だけ）、Windows では起動時の後処理と VACUUM の後に
// DB・WAL のバイト列に残らない（本物の DPAPI。偽の protector で全 OS の同じ確かめは core の
// `rest::tests::r2b1e_secrets`）。
// ---------------------------------------------------------------------------

const MCP_P_CREATE: &str = "TOPSECRET-mcp-create-71aa";
const MCP_P_QUEUED_CREATE: &str = "TOPSECRET-mcp-qcreate-72bb";
const MCP_P_QUEUED_UPDATE: &str = "TOPSECRET-mcp-qupdate-73cc";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_connection_passwords_leave_no_plaintext_after_the_upkeep() {
    let app = test_app("r2b1e-mcp-secrets").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let pg_args = |name: &str, password: &str| {
        json!({
            "name": name, "protocol": "postgres",
            "settings": {
                "host": "127.0.0.1", "port": 5432,
                "database": "erp", "username": "reader", "password": password
            }
        })
    };

    // Direct create (collection stopped): sealed at the entrance.
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("create_connection", pg_args("pg-mcp", MCP_P_CREATE)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], false, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains(MCP_P_CREATE), "{text}");
    let created: Value = serde_json::from_str(text).unwrap();
    let id = created["created"]["id"].as_i64().unwrap();
    assert_eq!(
        stored_password(&app.pool, id).await.as_deref(),
        Some(MCP_P_CREATE)
    );

    // Queued (locked down + running): a create and an update.
    app.local_admin.lock_down().await.expect("lock_down");
    start_collection(&app.router, &app.admin_token).await;
    let mut update = pg_args("pg-mcp", MCP_P_QUEUED_UPDATE);
    for (key, value) in [
        ("id", json!(id)),
        ("enabled", json!(true)),
        ("simulation", json!(false)),
    ] {
        update[key] = value;
    }
    update["settings"]["host"] = json!("127.0.0.2");
    let mut keep_password = update.clone();
    keep_password["settings"]
        .as_object_mut()
        .unwrap()
        .remove("password");
    let (status, body) = mcp_post(
        &app.router,
        Some(&admin_key),
        tools_call("update_connection", keep_password),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    assert!(body.to_string().contains("settings.password"), "{body:?}");
    assert!(!body.to_string().contains(MCP_P_CREATE));

    for (tool, arguments, secret) in [
        (
            "create_connection",
            pg_args("pg-mcp-2", MCP_P_QUEUED_CREATE),
            MCP_P_QUEUED_CREATE,
        ),
        ("update_connection", update, MCP_P_QUEUED_UPDATE),
    ] {
        let (status, body) =
            mcp_post(&app.router, Some(&admin_key), tools_call(tool, arguments)).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert_eq!(body["result"]["isError"], false, "{tool}: {body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains(secret), "{text}");
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["queued"], true, "{payload:?}");
    }
    let payloads: Vec<String> =
        sqlx::query_scalar("SELECT payload FROM pending_changes ORDER BY id")
            .fetch_all(&app.pool)
            .await
            .unwrap();
    assert_eq!(payloads.len(), 2);
    for text in &payloads {
        let payload: Value = serde_json::from_str(text).unwrap();
        assert!(
            payload["input"]["settings"].get("password").is_none(),
            "{payload}"
        );
        assert!(
            payload["input"]["sealedSecrets"].get("password").is_some(),
            "{payload}"
        );
        assert!(!text.contains(MCP_P_QUEUED_CREATE) && !text.contains(MCP_P_QUEUED_UPDATE));
    }

    #[cfg(windows)]
    {
        let secrets = banto_hub_core::secrets::ConnectionSecrets::platform_default();
        let report = banto_hub_core::upgrade::secrets_upkeep(&app.pool, &secrets).await;
        assert!(report.failures.is_empty(), "{report:?}");
        assert_eq!(report.vacuum_error, None, "{report:?}");
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&app.pool)
            .await
            .unwrap();
        let path = app._env.registry_path();
        for file in [
            path.clone(),
            std::path::PathBuf::from(format!("{}-wal", path.display())),
        ] {
            let Ok(bytes) = std::fs::read(&file) else {
                continue;
            };
            for secret in [MCP_P_CREATE, MCP_P_QUEUED_CREATE, MCP_P_QUEUED_UPDATE] {
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "{secret} left in {}",
                    file.display()
                );
            }
        }
    }
}

/// #1201: write スコープの無い鍵の拒否にも、検証済みの `correlation_id` が付く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn write_tag_value_missing_scope_rejection_carries_the_correlation_id() {
    let app = test_app("write-scope-correlation").await;
    let sim = Simulator::start().await;
    let (_tag_id, external_name) = make_tag(
        &app,
        "line1",
        sim.addr.port(),
        "temp01",
        "D100",
        "u16",
        true,
        true,
    )
    .await;
    app.write_control.enable();
    let key = common::legacy_key(&app.pool, "reader", &["read"]).await.0;

    let (status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 1, "correlation_id": "mcp-403" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body["result"]["isError"], true, "{body:?}");
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("missing_write_scope"), "{text}");
    assert!(text.contains("correlation_id: mcp-403"), "{text}");

    let (_status, body) = mcp_post(
        &app.router,
        Some(&key),
        tools_call(
            "write_tag_value",
            json!({ "tag": external_name, "value": 1 }),
        ),
    )
    .await;
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains("correlation_id"), "{text}");

    sim.stop();
}

/// グループの書込みの許可は、MCP では作成のときだけ指定できる
/// （docs/simple-tag-setup-design.md §4.2）。更新の `writable` と、前の版の `defaultWritable` は、
/// 直し方を示して断り、何も変えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_write_permission_is_accepted_only_when_creating_a_group() {
    let app = test_app("group-write-permission").await;
    let key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15022).await;
    let call = async |tool: &str, extra: Value| {
        let mut input = json!({"name": "fast", "plcConnectionId": conn_id, "periodMs": 200});
        let fields = input.as_object_mut().unwrap();
        fields.extend(extra.as_object().unwrap().clone());
        let (status, body) = mcp_post(&app.router, Some(&key), tools_call(tool, input)).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        (body["result"]["isError"] == true, text.to_string())
    };
    let (failed, text) = call("create_group", json!({"defaultWritable": true})).await;
    assert!(failed && text.contains("write-permission"), "{text}");
    assert_eq!(collection_groups_row_count(&app).await, 0);

    let (failed, text) = call("create_group", json!({"writable": false})).await;
    assert!(!failed, "{text}");
    let created: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(created["created"]["writable"], false);
    let id = created["created"]["id"].as_i64().unwrap();

    for old in [json!({"writable": true}), json!({"defaultWritable": true})] {
        let mut extra = json!({"id": id, "enabled": true, "querySql": null});
        let fields = extra.as_object_mut().unwrap();
        fields.extend(old.as_object().unwrap().clone());
        fields.insert("periodMs".into(), json!(500));
        let (failed, text) = call("update_group", extra).await;
        assert!(failed && text.contains("write-permission"), "{text}");
    }
    let service = CollectionGroupService::new(app.pool.clone());
    let row = service.get(id).await.unwrap();
    assert_eq!((row.writable, row.period_ms), (false, 200));
    let (failed, text) = call(
        "update_group",
        json!({"id": id, "enabled": true, "querySql": null, "periodMs": 500}),
    )
    .await;
    assert!(!failed, "{text}");
    let row = service.get(id).await.unwrap();
    assert_eq!((row.writable, row.period_ms), (false, 500));
}

/// 受入 14: MCP の `create_tag`/`update_tag` も、許可していないグループへ生存信号を置けない。
/// 反映待ちに積む状態でも、積まずに断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_14_mcp_cannot_put_a_heartbeat_into_a_group_that_is_off() {
    let app = test_app("s1d-heartbeat-group-off").await;
    let admin_key = common::published_key(&app.pool, "admin-key", &["admin"])
        .await
        .0;
    let conn_id = create_test_connection(&app, "line1", 15024).await;
    let group = CollectionGroupService::new(app.pool.clone())
        .create(CollectionGroupInput {
            writable: false,
            ..group_input("off", conn_id, 100)
        })
        .await
        .unwrap();
    let tag = TagService::new(app.pool.clone())
        .create(tag_input("alive", group.id, "D100", "u16", true, true))
        .await
        .unwrap();
    let rows = "SELECT name, write_kind, revision FROM tags ORDER BY id";
    let before: Vec<(String, String, i64)> =
        sqlx::query_as(rows).fetch_all(&app.pool).await.unwrap();

    let create = json!({
        "name": "hb", "collectionGroupId": group.id, "address": "D101", "dataType": "u16",
        "writeKind": "heartbeat",
    });
    let mut update = full_tag_update_args(tag.id, group.id, "alive", "D100", None);
    update["writeKind"] = json!("heartbeat");
    let calls = [
        ("create_tag", create, "line1.off.hb"),
        ("update_tag", update, "line1.off.alive"),
    ];
    let left = "SELECT (SELECT count(*) FROM pending_changes), (SELECT count(*) FROM audit_log)";
    // 即時の保存と、反映待ちに積む前（ロックダウン済みで収集中）で同じ答え。
    let mut answers = Vec::new();
    for queueing in [false, true] {
        if queueing {
            app.local_admin.lock_down().await.expect("lock_down");
            start_collection(&app.router, &app.admin_token).await;
        }
        let left_before: (i64, i64) = sqlx::query_as(left).fetch_one(&app.pool).await.unwrap();
        for (tool, args, name) in calls.clone() {
            let (status, body) =
                mcp_post(&app.router, Some(&admin_key), tools_call(tool, args)).await;
            assert_eq!(status, StatusCode::OK, "{body:?}");
            assert_eq!(body["result"]["isError"], true, "{body:?}");
            let text = body["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(name), "{text}");
            answers.push(body["result"].clone());
            let after: Vec<(String, String, i64)> =
                sqlx::query_as(rows).fetch_all(&app.pool).await.unwrap();
            assert_eq!(after, before);
        }
        let left_after: (i64, i64) = sqlx::query_as(left).fetch_one(&app.pool).await.unwrap();
        assert_eq!(left_after, left_before, "nothing queued, nothing audited");
        assert_eq!(left_after.0, 0);
    }
    assert_eq!(answers[..2], answers[2..]);
}
