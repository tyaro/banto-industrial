//! MCP（Model Context Protocol）サーバー(T19 S5、docs/hub/banto-hub-t19-design.md
//! §3.7・UX-41)。
//!
//! JSON-RPC の受け付け・`initialize`/`ping`/`tools/list`/`tools/call`・ツール表・
//! 結果の形（`tool_ok`/`tool_error` ほか）の骨組みは共有 crate `banto-mcp` に移した
//! （#1161 PR2、ChronoGazer と共有）。ここに残るのは認証（`require_mcp_auth`）・
//! HUB の状態 `McpState`・ツールの中身と、定義と処理を並べたツール表（`tool_registry`）。
//! 以下の「なぜ自前 JSON-RPC か」は骨組みの経緯として残してある。
//!
//! ## なぜ自前 JSON-RPC か（オーナー決定 2026-09-04）
//!
//! `rmcp` 等の MCP SDK は導入しない。この crate の他の外部 IF（REST/gRPC/
//! WebSocket/MQTT）と同じく、必要なのは「JSON-RPC 2.0 のごく一部（
//! `initialize`/`notifications/initialized`/`tools/list`/`tools/call`/
//! `ping`）を1本の HTTP エンドポイントへ載せる」ことだけであり、
//! `serde`/`serde_json` 以上の依存を増やす理由がない。トランスポートも
//! 新規プロセスを起こさず、既存の axum サーバーへ `POST /mcp`
//! （Streamable HTTP のうち非ストリーミング・`application/json`
//! サブセット）として統合する - この crate は通知ストリーム（SSE）を
//! 一切出さないので、それ以上の複雑さは不要。
//!
//! ## §3.7「書き込みは既存ゲートを迂回しない」をこのモジュールでどう守るか
//!
//! `write_tag_value` ツールは `crate::write_path::execute_write` を
//! **そのまま**呼ぶ - `crate::rest::v1_write_value`（REST）・
//! `crate::grpc`（gRPC）と全く同じ形で [`crate::write_path::WriteDeps`] を
//! 組み立てて委譲するだけで、catalog 解決・writable・実効 enabled・
//! シミュレーション・プロトコル対応・受付トグル・生存信号の上限・値変換・
//! log-before-write のどれ一つとしてこのファイルには存在しない
//! （`crate::write_path`のモジュール doc「二重実装は絶対に不可」を
//! そのまま踏襲）。`parse_requested_value`（REST の `{"v": ...}` 変換と
//! 同じ関数、`crate::rest`から`pub(crate)`で借りる）も共有する。
//!
//! `write_recipe` ツール（T20 機能③b、レシピ一括書き込み）も同じ規律 -
//! ゲート本体（重複タグ検出・事前ゲート all-or-nothing・
//! commit）を一切再実装せず、`crate::rest::v1_write_values_batch`（REST の
//! `/api/v1/values/batch`）と全く同じ形で
//! [`crate::write_path::execute_write_batch`] へ委譲するだけ（[`tool_write_recipe`]
//! 参照）。
//!
//! ## ロックダウン連動の安全ポリシー（オーナー決定 2026-09-04、最重要）
//!
//! `crate::local_admin::LocalAdminState::is_locked_down()` が唯一の
//! 分岐点:
//!
//! - **ロックダウン前**（ローカル管理モード、`false`）: MCP はフル機能。
//!   `write_tag_value`/`write_recipe` は書き込み対象タグそれぞれの
//!   `ctx.has_write_scope(tag)` を検査した後、通常どおり
//!   `execute_write`/`execute_write_batch` を実行する（REST と同じゲート・
//!   監査）。
//! - **ロックダウン後**（本番、`true`）: `write_tag_value`/`write_recipe` は
//!   **`execute_write`/`execute_write_batch` を一切呼ばない**。安全方向に
//!   のみ倒し、「何を書き込むべきか」を助言する `isError` の `tools/call`
//!   結果だけを返す - 実際の操作は人が管理 UI から行う前提（このモジュールの
//!   [`write_tag_value_advisory`]/[`write_recipe_advisory`] 参照）。この
//!   チェックは write スコープの有無より**先**に行う - 助言はロックダウン
//!   前から本人が渡した `tag`/`value` をそのまま読み上げるだけなので、
//!   スコープ不足の API キーに見せても新規の情報漏洩にはならない（この
//!   モジュールの doc comment よりも詳しい理由は [`write_tag_value`] 実装
//!   コメント参照）。読み取り系3ツールはロックダウンの前後を問わず同じ
//!   挙動 - `has_any_read`/`can_read_value` によるスコープ判定のみで決まる。
//!
//! ## 認証（設計 §3.7・実装指示 B）
//!
//! `POST /mcp` は有効な `bh_` API キー必須。`crate::rest::require_tag_space_auth`
//! と同じ経路（`ApiKeysService::lookup` + `CollectorManager::clock()`）を
//! 使うが、判定はこのモジュール専用に単純化してある:
//! セッション token・欠如・無効・revoked・tripped・expired は
//! **すべて 401**（REST のように revoked=401/tripped=403 と分けない -
//! MCP クライアントに「認証できたが権限が無い」と「そもそも認証できない」
//! を作り分ける実益が薄いため）。個々のツールのスコープ判定
//! （`has_any_read`/`can_read_value`/`has_write_scope`）は
//! `initialize`/`tools/list`/`ping` には無く、`tools/call` の各ツール実装が
//! 個別に行う。

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::response::Response;
use axum::routing::post;
use axum::{middleware, Router};
use serde_json::{json, Value};
use tokio::sync::broadcast;

use banto_core::ListParams;
use banto_mcp::{
    banto_error_tool_error, field_errors_tool_error, require_all_fields, tool_error, tool_ok,
    RpcError, ToolRegistry,
};
use banto_tags::{CollectionGroupService, PlcConnectionService, TagService, TagUpdateError};

use crate::api_keys::{
    api_key_verdict, parse_ingest_scope, ApiKeyContext, ApiKeysService, HubScopeChecks,
};
use crate::audit::{AuditEntry, AuditLogService};
use crate::controller::{CollectionController, RunMode};
use crate::db::Db;
use crate::hub::CollectorManager;
use crate::local_admin::{LocalAdminService, LocalAdminState};
use crate::mqtt::MqttPublisher;
use crate::pending_changes::PendingChangesService;
use crate::rest::{
    api_key_rejection_response, bearer_token, commit_catalog_and_notify,
    compute_pending_base_fingerprint, compute_status, parse_requested_value, preflight_transaction,
    queued_group_change, queued_tag_change, registry_before, run_plc_connection_test,
    unauthorized_response, validate_grpc_settings_body, validate_mqtt_settings_request,
    validate_store_settings_request, CollectionGroupPayload, CreateApiKeyRequest, GrpcSettingsBody,
    IssuedApiKeyResponse, MqttSettingsRequest, MqttSettingsResponse, PlcConnectionPayload,
    PlcConnectionTestPayload, StoreSettingsRequest, StoreSettingsResponse, TagPayload,
    TagSpaceState,
};
use crate::sink::{SinkGroupInput, SinkGroupService, SinkStatusStore};

// T21 S2-b: 設定 get/set ツール用（REST の各設定ハンドラと同じ型を再利用する
// - このモジュールの doc comment「§3.7」節と同じ「二重実装しない」規律）。
use crate::settings::{HubSettingsExt, MqttSettings, SettingsService, StoreSettings};
use crate::system_info::SystemInfoSampler;
use crate::write_audit::WriteAuditService;
use crate::write_control::{WriteControl, WriteControlChange};
use crate::write_path::{
    execute_write, execute_write_batch, ExternalChannel, WriteDeps, WritePrincipal,
};
use banto_server::routes::{record_write_as, AuditActor};
use banto_server::ServerEvent;

/// banto v8（ADR-0034 §3）: API キーで動いた操作の監査の `actor_kind`（経路の自分の語）。
/// セッションではないので `actor_id` は無い。記録のためだけの値で、認可には使わない。
pub(crate) const API_KEY_ACTOR_KIND: &str = "apikey";

// --- 状態 --------------------------------------------------------------

/// `/mcp` の認証ミドルウェア専用 state - `crate::rest::TagSpaceAuthState`と
/// 同じ役割だが、MCP は判定を単純化する（このモジュールの doc comment
/// 「認証」節参照）ので専用の型を持つ。
#[derive(Clone)]
struct McpAuthState {
    api_keys: ApiKeysService,
    manager: Arc<CollectorManager>,
}

/// `mcp_handler`・各ツール実装が必要とする状態一式。書き込み側
/// (`manager`〜`events`)は`crate::rest::WriteState`と同じ組み立て方 -
/// `write_tag_value`がここから[`WriteDeps`]を組み立てて
/// [`execute_write`]へそのまま渡す。`status`は`get_server_status`が
/// `crate::rest::compute_status`をそのまま再利用するための
/// [`TagSpaceState`]（`crate::stream`と同じ「他モジュールと状態型を共有する」
/// 借用パターン）。
#[derive(Clone)]
struct McpState {
    manager: Arc<CollectorManager>,
    /// `crate::rest::WriteState::collection_controller`と同じ意味
    /// （`enforce_collection_state`が`false`の互換モードでは`None`にして
    /// `CollectionNotRunning`ゲートを無効化する）。
    collection_controller: Option<Arc<CollectionController>>,
    api_keys: ApiKeysService,
    write_audit: WriteAuditService,
    write_control: Arc<WriteControl>,
    events: broadcast::Sender<ServerEvent>,
    local_admin: LocalAdminState,
    /// `get_server_status`専用 - `crate::rest::compute_status`をそのまま
    /// 呼ぶための借用一式（このモジュールの doc comment参照）。`status.controller`
    /// は構成ツール（[`tool_create_connection`]等）の収集状態判定にも使う -
    /// `collection_controller`と違い`enforce_collection_state`に関わらず
    /// 常に実体を持つ（このモジュールの doc comment「安全境界」節参照）。
    status: TagSpaceState,
    // --- T21 S1-b（docs/hub/banto-hub-t21-design.md §4・§5）: 構成補助ツール
    // （接続 CRUD）用の追加状態。REST の `plc_connections_create`/
    // `plc_connections_delete`（`crate::rest`）と全く同じ mutation フロー
    // （tx → preflight → commit → catalog commit・pending queue）を再利用
    // するための最小限のサービス一式 - 二重実装しない（モジュール doc
    // comment「§3.7」節と同じ規律）。
    /// `manager.plc_connections()`（R2b-1d: レジストリつきの
    /// `PlcConnectionService::with_registry`、設計 §4.2）で構築（REST の
    /// `tag_registry_router`と同じ生成方法）。
    plc_connections: PlcConnectionService,
    /// [`compute_pending_base_fingerprint`]が要求する2引数目 - 構成ツールは
    /// 今スライスでは接続のみ扱うが、この関数の署名（REST と共有）は
    /// group ソースの分岐も持つため必要。
    collection_groups: CollectionGroupService,
    /// T21 S1-d（docs/hub/banto-hub-t21-design.md §4・§5）: タグ CRUD 用。
    /// `TagService::new(manager.pool())`で構築（REST の
    /// `tag_registry_router`と同じ生成方法）。
    tags: TagService,
    /// `PendingChangesService::new(manager.pool())`で構築。
    pending_changes: PendingChangesService,
    /// 構成操作の監査（`origin:"mcp"`）用 - 呼び出し元
    /// （`crate::rest::api_router_with_controller_mode`）が REST と同じ
    /// `Arc`/`SqlitePool`ベースの `AuditLogService` をそのまま渡す。
    audit: AuditLogService,
    // T21 S2-b（docs/hub/banto-hub-t21-design.md、構成補助 MCP の設定
    // get/set）: `get_grpc_settings`/`get_mqtt_settings`/`get_retention`/
    // `set_grpc_settings`/`set_mqtt_settings`/`set_retention`用の追加状態。
    // 設定はレジストリ mutation ではなく key-value なので pending
    // queue/preflight/commit_catalog は通らない（このセクションの doc
    // comment参照）。
    /// `SettingsService::new(manager.pool())`で構築（`crate::rest`の各
    /// 設定ハンドラと同じ生成方法）。
    settings: SettingsService,
    /// `set_grpc_settings`が`GrpcServer::apply`を呼ぶための共有インスタンス。
    /// 呼び出し元（`mcp_router`引数）が REST の`grpc_settings_router`と
    /// **同じ** `Arc`を渡す。
    grpc_server: Arc<crate::grpc::GrpcServer>,
    // T21 S3（docs/hub/banto-hub-t21-design.md、構成補助 MCP の最終スライス）:
    // `lock_down`ツール用。`local_admin`（`LocalAdminState`、上記）は
    // write 系ツールの`is_locked_down()`判定専用のまま触らない - `lock_down`
    // 自体を呼ぶにはフルの`LocalAdminService`（`LocalAdminState`より
    // 広い、`settings`/`users`も内包する）が要るため、別フィールドとして
    // 追加する。
    /// 呼び出し元（`crate::rest::api_router_with_controller_mode`）が
    /// `local_admin_router`に渡すものと**同じ** `LocalAdminService`
    /// （`.clone()`）を渡す（このモジュールの doc comment「呼び出し元は
    /// ...同じインスタンスを渡すこと」と同じ規律）。
    local_admin_service: LocalAdminService,
    // 外部 DB 連携 S4（docs/hub/banto-hub-external-db-design.md §5.2）:
    // `list_sink_groups`等5ツール用。`SinkGroupService::new(manager.pool())`
    // で構築（REST の `crate::rest::sink_groups_router`と同じ生成方法）。
    // `get_server_status`の`sink`節は`status`（`TagSpaceState`、下）が既に
    // `sink_status`を持つので、ここに二重で持たない。
    sink_groups: SinkGroupService,
}

/// `POST /mcp`のルーターを組み立てる。呼び出し元
/// （`crate::rest::api_router_with_controller_mode`）は他の共有 `Arc`
/// （`manager`/`controller`/`write_control`/`write_audit`/
/// `events`/`mqtt`/`system_info`）と**同じインスタンス**を
/// 渡すこと - `current_values`/監査/`compute_status`が REST と
/// 一貫するために必須（`crate::rest::tag_space_router`の同種の引数と同じ
/// 共有規律）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn mcp_router(
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    api_keys: ApiKeysService,
    write_audit: WriteAuditService,
    write_control: Arc<WriteControl>,
    events: broadcast::Sender<ServerEvent>,
    local_admin: LocalAdminState,
    mqtt: Arc<MqttPublisher>,
    system_info: Arc<SystemInfoSampler>,
    // T14-4 由来: `crate::rest::tag_space_router`の`enforce_collection_state`
    // と同じ意味 - `!legacy_compat_router`を渡す（呼び出し元の責務）。
    enforce_collection_state: bool,
    // T21 S1-b（docs/hub/banto-hub-t21-design.md §5）: 構成補助ツール用に追加。
    // 呼び出し元（`crate::rest::api_router_with_controller_mode`）が REST の
    // 他ルーターと**同じ** `Arc`/値を渡すこと（このモジュールの doc comment
    // 「呼び出し元は...同じインスタンスを渡すこと」と同じ規律）。
    audit: AuditLogService,
    // T21 S2-b（docs/hub/banto-hub-t21-design.md、構成補助 MCP の設定
    // get/set）: `set_grpc_settings`が`GrpcServer::apply`を呼ぶために必要 -
    // 呼び出し元は`crate::rest::grpc_settings_router`へ渡すものと**同じ**
    // `Arc`を渡すこと（このモジュールの doc comment「呼び出し元は...同じ
    // インスタンスを渡すこと」と同じ規律）。MQTT publisher は既存の
    // `status.mqtt`（`TagSpaceState`）をそのまま使うので新規引数は追加しない。
    grpc_server: Arc<crate::grpc::GrpcServer>,
    // T21 S3: `lock_down`ツールが`LocalAdminService::lock_down`を呼ぶために
    // 必要 - 呼び出し元は`crate::rest::local_admin_router`へ渡すものと
    // **同じ** `LocalAdminService`を渡すこと（このモジュールの doc comment
    // 「呼び出し元は...同じインスタンスを渡すこと」と同じ規律）。既存の
    // `local_admin`引数（`LocalAdminState`）は write 系ツールの
    // `is_locked_down()`判定専用のまま残す。
    local_admin_service: LocalAdminService,
    // 外部 DB 連携 S4: `list_sink_groups`等5ツール用 - 呼び出し元
    // （`crate::rest::api_router_with_controller_mode`）が
    // `crate::rest::sink_groups_router`/`sink_admin_router`へ渡すものと
    // **同じ** `SqlitePool`ベースのサービス/`Arc`を渡すこと。
    sink_groups: SinkGroupService,
    sink_status: Arc<SinkStatusStore>,
) -> Router {
    let status = TagSpaceState {
        computed: manager.computed_engine(),
        manager: manager.clone(),
        controller: controller.clone(),
        write_control: write_control.clone(),
        mqtt,
        system_info,
        sink_status,
        audit: audit.clone(),
    };
    // T21 S1-b: REST の `tag_registry_router`と同じ生成方法
    // （`manager.plc_connections()`等。R2b-1d から接続はレジストリつき）- `SqlitePool`は
    // `Arc`-backed なので REST 側のサービスと同じ DB を指す別ハンドルに
    // なるだけで、状態は分裂しない。
    let plc_connections = manager.plc_connections();
    let collection_groups = manager.collection_groups();
    // T21 S1-d: REST の `tag_registry_router`と同じ生成方法。
    let tags = manager.tags();
    let pending_changes = PendingChangesService::new(manager.pool());
    // T21 S2-b: REST の各設定ハンドラ（`crate::rest::mqtt_settings_get`等）
    // と同じ生成方法（`SettingsService::new(manager.pool())`）。
    let settings = SettingsService::new(Db::Sqlite(manager.pool()));
    let state = McpState {
        manager: manager.clone(),
        collection_controller: enforce_collection_state.then_some(controller),
        api_keys: api_keys.clone(),
        write_audit,
        write_control,
        events,
        local_admin,
        status,
        plc_connections,
        collection_groups,
        tags,
        pending_changes,
        audit,
        settings,
        grpc_server,
        local_admin_service,
        sink_groups,
    };
    let auth_state = McpAuthState { api_keys, manager };

    Router::new()
        .route("/mcp", post(mcp_handler))
        .with_state(state)
        .layer(middleware::from_fn_with_state(auth_state, require_mcp_auth))
}

/// `POST /mcp`専用の認証ミドルウェア - このモジュールの doc comment
/// 「認証」節参照。`crate::rest::require_tag_space_auth`と違い、拒否の監査
/// （denied）は残さない（個々のツールのスコープ拒否は `tools/call`の結果として
/// `isError`で返るので、HTTP 層は「認証できたか」だけを見ればよい）。応答は
/// REST と同じ変換（#435、`crate::rest::api_key_rejection_response`）:
/// 失効・期限切れ・存在しない・セッション token は 401、トリップは 403
/// `key_tripped`、照合できない（#434）は 500。
async fn require_mcp_auth(
    State(state): State<McpAuthState>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(token) = bearer_token(req.headers()).map(str::to_string) else {
        return unauthorized_response();
    };
    // オーナー決定4: セッション token（`bh_`で始まらない）は不可。
    if !token.starts_with("bh_") {
        return unauthorized_response();
    }
    let now_ms = state.manager.clock().now_ms();
    match api_key_verdict(state.api_keys.check(&token, now_ms).await) {
        Ok(ctx) => {
            if let Err(err) = state
                .api_keys
                .touch_last_used(ctx.id, now_ms, ctx.last_used_at_ms)
                .await
            {
                eprintln!("banto-hub: MCP API キーの last_used_at 更新に失敗しました: {err}");
            }
            state.manager.publication_activity.mcp.record(ctx.id);
            req.extensions_mut().insert(ctx);
            next.run(req).await
        }
        // #435: 使えないキーの応答は REST のタグ空間と同じ変換
        // （`crate::rest::api_key_rejection_response`）。JSON-RPC に入る前の
        // HTTP 層の失敗なので、本文も REST と同じ形: 失効・期限切れ・存在しない
        // は 401、トリップは 403 `key_tripped`（以前は 401）、照合できない
        // （#434）は 500。
        Err((rejection, _denied)) => api_key_rejection_response(rejection),
    }
}

// --- JSON-RPC envelope ---------------------------------------------------

/// `POST /mcp` ハンドラ。認証は [`require_mcp_auth`]（ミドルウェア）が済ませて
/// いて、ここでは JSON-RPC の受け付けを共有 crate `banto-mcp` に任せるだけ
/// （骨組みの設計意図は `banto_mcp` の crate doc）。
async fn mcp_handler(
    State(state): State<McpState>,
    Extension(ctx): Extension<ApiKeyContext>,
    body: Bytes,
) -> Response {
    banto_mcp::handle_request(&TOOLS, &state, &ctx, &body).await
}

/// ツール表。`tools/list`・`tools/call` の両方がここから作られる（1 回だけ
/// 作る）。
static TOOLS: LazyLock<ToolRegistry<McpState, ApiKeyContext>> = LazyLock::new(tool_registry);

// ツールの処理の形がツールごとに違う（同期/非同期、`arguments` の有無、
// `Value` か `Result<Value, RpcError>` か）ので、表に載せる形
// （`banto_mcp::ToolHandler`）へ揃える小さなマクロ。引数の型を書かない
// クロージャにして、期待される fn ポインタ型から高階の寿命を推論させる。
macro_rules! sync0 {
    ($f:path) => {
        |s, c, _args| Box::pin(std::future::ready(Ok($f(s, c))))
    };
}
macro_rules! async0 {
    ($f:path) => {
        |s, c, _args| Box::pin(async move { Ok($f(s, c).await) })
    };
}
macro_rules! sync1 {
    ($f:path) => {
        |s, c, args| Box::pin(std::future::ready($f(s, c, args)))
    };
}
macro_rules! async1 {
    ($f:path) => {
        |s, c, args| Box::pin($f(s, c, args))
    };
}

mod db_resources;

/// ツール表を組み立てる。各ツールの定義（`tools/list` にそのまま載る JSON）の
/// 直後に処理を置く。並びが `tools/list` の順になる
/// （`tests/snapshots/mcp_tools_list.json` で固定）。
fn tool_registry() -> ToolRegistry<McpState, ApiKeyContext> {
    let registry = ToolRegistry::new("banto-hub", env!("CARGO_PKG_VERSION"))
        .tool(
            json!({
                "name": "list_tags",
                "description": "タグ catalog を返す。呼び出しキーが読み取り可能なタグのみを含む(read/read:{name}/read:{connection}.{group}.* スコープ)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            sync0!(tool_list_tags),
        )
        .tool(
            json!({
                "name": "read_tag_values",
                "description": "現在値を返す。tags を省略すると全タグ(呼び出しキーが読み取り可能なものに絞られる)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tags": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "外部名 {connection}.{group}.{tag} のリスト。省略時は全タグ。",
                        },
                    },
                    "additionalProperties": false,
                },
            }),
            sync1!(tool_read_tag_values),
        )
        .tool(
            json!({
                "name": "read_tag_now",
                "description": "指定した1タグを PLC からその場で直接読む(収集キャッシュ current_values/tstore を経由しない)。収集パイプラインから除外されている文字列タグを読める唯一の手段(T20 ①b)。数値タグは通常の読み取り値と同じスケール済みの工学値を返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tag": {
                            "type": "string",
                            "description": "外部名 {connection}.{group}.{tag}",
                        },
                    },
                    "required": ["tag"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_read_tag_now),
        )
        .tool(
            json!({
                "name": "get_server_status",
                "description": "サーバー状態(収集状態・接続一覧・書き込み受付・ロックダウン有無等)を返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_get_server_status),
        )
        .tool(
            json!({
                "name": "write_tag_value",
                "description": "タグへ書き込む。ロックダウン後(本番稼働中)は実際には書き込まず、何を書き込むべきかの助言のみを返す - 実行は管理 UI から人が行うこと。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tag": {
                            "type": "string",
                            "description": "外部名 {connection}.{group}.{tag}",
                        },
                        "value": {
                            "description": "書き込む工学値。数値タグには数値、bit タグには真偽値。",
                        },
                        "correlation_id": {
                            "type": "string",
                            "description": "任意。突き合わせ用の ID(1〜64 文字、英数字と . _ : - のみ)。監査の行に残り、結果に返る。",
                        },
                        "on_behalf_of": {
                            "type": "string",
                            "description": "任意。名乗る操作者(1〜128 文字、制御文字不可)。自己申告で、認証された事実ではない。監査に残る。",
                        },
                    },
                    "required": ["tag", "value"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_write_tag_value),
        )
        .tool(
            json!({
                "name": "write_recipe",
                "description": "複数タグへ設定値一式(レシピ)を一括書き込みする。ロックダウン後(本番稼働中)は実際には書き込まず、何を書き込むべきかの助言のみを返す - 実行は管理 UI から人が行うこと。1 回の writes は 1000 件まで。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "writes": {
                            "type": "array",
                            "maxItems": 1000,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "tag": {
                                        "type": "string",
                                        "description": "外部名 {connection}.{group}.{tag}",
                                    },
                                    "value": {
                                        "description": "書き込む工学値。数値タグには数値、bit タグには真偽値。",
                                    },
                                },
                                "required": ["tag", "value"],
                                "additionalProperties": false,
                            },
                            "description": "書き込むタグ/値の組のリスト。",
                        },
                    },
                    "required": ["writes"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_write_recipe),
        )
            // --- T21 S1-b（docs/hub/banto-hub-t21-design.md §4）: 構成補助ツール
            // （接続 CRUD の第一弾）。いずれも `admin` スコープ必須 - ロック
            // ダウンの前後を問わず常時可（設計 §3.2「有効化ガードは不採用」）。
        .tool(
            json!({
                "name": "list_connections",
                "description": "PLC 接続の一覧を返す(admin スコープ必須)。各接続は { id, name, protocol, enabled, simulation, settings }(REST の /api/plc-connections と同じ形)。秘密の値は返さず、秘密のキー(postgres の password)は {\"$secret\": \"set\" | \"unreadable\"}(unreadable: 参照はあるが Hub が読めない - 別の PC へ DB を移した等。update_connection で入れ直す)、値が無いキーは載らない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_list_connections),
        )
            // H2（tyaro/banto-industrial#1053）: PLC の時計合わせは見るだけ。実行と
            // 設定の変更は MCP に出さない（REST の editor の操作だけ）。
        .tool(
            json!({
                "name": "get_clock_sync",
                "description": "PLC 接続の時計合わせの設定と直近の結果を返す(admin スコープ必須。REST の GET /api/plc-connections/{id}/clock-sync と同じ形 { settings: { enabled, schedule }, last })。schedule は毎時 m 分 {kind:\"hourly\",minute} か毎日 hh:mm {kind:\"daily\",hour,minute}(Hub の PC の現地時刻。過ぎた回は追いつかない)。last は直近の結果(メモリだけ。result は ok・unsupported・rejected・device・verificationFailed・timeout・circuitError・unavailable・unknown・notOffered・busy)で、無ければ null。実行と設定の変更はこのツールでは出せない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "PLC 接続の id" },
                    },
                    "required": ["id"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_get_clock_sync),
        )
            // H3（同 #1053）: PLC の時計の読取り。PLC に何も書かない。REST の
            // GET /api/plc-connections/{id}/clock と同じサービス・使い回しを通る。
        .tool(
            json!({
                "name": "read_plc_clock",
                "description": "PLC 接続の今の PLC の時計を読む(admin スコープ必須。REST の GET /api/plc-connections/{id}/clock と同じ形 { at, result, code, message, plcTime, pcTime, offsetSeconds, cached })。plcTime は PLC の現地時刻、pcTime は Hub の PC の現地時刻(応答を受けた直後、秒に切り捨て)、offsetSeconds は plcTime − pcTime(PLC が進んでいれば正、±1 秒の誤差。どちらも ok のときだけ)。result は ok・unsupported・rejected・device・verificationFailed・unavailable・unknown・notOffered。PLC に何も書かない。PLC のプログラムで SM213 を ON にしておく必要がある(OFF なら rejected)。iQ-R 系と標準 Q・L だけ(他は unsupported)。直近の結果を接続ごとに 5 秒使い回す(cached: true)。時計合わせの設定(enabled)は問わない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "PLC 接続の id" },
                    },
                    "required": ["id"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_read_plc_clock),
        )
        .tool(
            json!({
                "name": "list_drivers",
                "description": "機器のドライバの一覧を返す(admin スコープ必須。REST の GET /api/drivers と同じ中身)。各ドライバの id(create_connection の protocol)、settingsSchema(settings のキー・型・既定値・選択肢)、supportedKinds、addressHelp など。postgres・push・virtual のホストの接続は載らない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            sync0!(tool_list_drivers),
        )
        .tool(
            json!({
                "name": "create_connection",
                "description": "PLC 接続を新規作成する(admin スコープ必須)。入力は { name, protocol, enabled, simulation, settings }(REST の POST /api/plc-connections と同じ形。平らな host・port・unitId などは受けない)。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "接続名(一意)。" },
                        "protocol": {
                            "type": "string",
                            "description": "list_drivers で得られる機器のドライバの id(modbus-tcp・slmp など)、または postgres / push。",
                        },
                        "enabled": { "type": "boolean", "description": "接続を有効にするか。省略は true。" },
                        "simulation": {
                            "type": "boolean",
                            "description": "true でシミュレータ接続にする。省略は false。",
                        },
                        "settings": {
                            "type": "object",
                            "description": "接続の設定(REST の /api/plc-connections と同じ形)。機器のドライバ(modbus-tcp・slmp など)は list_drivers の settingsSchema のキー(snake_case。host・port・unit_id・cpu_type など。省いたキーはスキーマの既定値)。postgres は host・port・database・username・password。push は stale_timeout_ms と bridge(DB ブリッジ。未知のキーはどの階層でも拒否)。virtual は空。秘密のキー(postgres の password)は平文で入れると Hub が封印して保存する(Windows は DPAPI(machine スコープ)、Windows 以外は plain-v1。未適用キューにも封印した値だけを置く)。応答には値を返さず {\"$secret\": \"set\" | \"unreadable\"} だけを返す。",
                        },
                    },
                    "required": ["name", "protocol", "settings"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_create_connection),
        )
        .tool(
            json!({
                "name": "delete_connection",
                "description": "PLC 接続を削除する(admin スコープ必須)。配下のグループ・タグも一括削除するが、収集済み履歴データは残る。不可逆操作のため confirm:true が必須。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "削除する接続の id。" },
                        "confirm": {
                            "type": "boolean",
                            "description": "true を明示しないと拒否される(不可逆操作の確認)。",
                        },
                    },
                    "required": ["id", "confirm"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_delete_connection),
        )
            // --- T21 S1-c（docs/hub/banto-hub-t21-design.md §4・§5）: 構成補助ツール
            // 第二弾(接続 update/test・グループ CRUD)。S1-b と同じゲート
            // (admin スコープ必須・有効化ガードなし)。
        .tool(
            json!({
                "name": "update_connection",
                "description": "既存の PLC 接続を更新する(admin スコープ必須)。入力は { id, name, protocol, enabled, simulation, settings }(REST の PUT /api/plc-connections/{id} と同じ形)で全項目指定が必須(PUT 置換)。settings は丸ごと置き換え(省いたキーはスキーマの既定値)で、省略が「保つ」になるのは秘密のキーだけ。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "更新する接続の id。" },
                        "name": { "type": "string", "description": "接続名(一意)。" },
                        "protocol": {
                            "type": "string",
                            "description": "list_drivers で得られる機器のドライバの id(modbus-tcp・slmp など)、または postgres / push。",
                        },
                        "enabled": { "type": "boolean", "description": "接続を有効にするか。省略は true。" },
                        "simulation": {
                            "type": "boolean",
                            "description": "true でシミュレータ接続にする。省略は false。",
                        },
                        "settings": {
                            "type": "object",
                            "description": "接続の設定(REST の /api/plc-connections と同じ形)。丸ごと置き換え: 省いたキーはスキーマの既定値に戻る(list_connections で今の settings を読んでから全体を送る)。キーの意味は create_connection と同じ。秘密のキー(postgres の password)だけは、省略 = 保存済みを保つ、null または空文字列 = 消す、文字列 = 置き換え。保存済みパスワードのある postgres で host / port / database / username を変える場合は、password を明示して置き換えるか消去する必要があり、省略での保持はできません。応答では {\"$secret\": \"set\" | \"unreadable\"}(unreadable は参照はあるがこの PC で読めない - 入れ直すと直る)。",
                        },
                    },
                    "required": ["id", "name", "protocol", "enabled", "simulation", "settings"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_update_connection),
        )
        .tool(
            json!({
                "name": "test_connection",
                "description": "保存前に PLC/PostgreSQL 接続の疎通を確認する(admin スコープ必須)。入力は { protocol, simulation, settings, connectionId? }(REST の POST /api/plc-connections/test と同じ形)。機器は実プロトコルで軽い読み出しを1回試み、postgres は SELECT version() を5秒以内で試す。レジストリへの保存は行わない副作用の無い操作。virtual/シミュレーション接続はテスト対象外(即座に ok:false)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "protocol": {
                            "type": "string",
                            "description": "list_drivers で得られる機器のドライバの id(modbus-tcp・slmp など)、または postgres。virtual は常に ok:false(テスト対象外)。",
                        },
                        "simulation": {
                            "type": "boolean",
                            "description": "true の場合は常に ok:false(内蔵シミュレータは常に成功するためテスト不要)。既定値 false。",
                        },
                        "settings": {
                            "type": "object",
                            "description": "接続の設定(create_connection と同じ形。省いたキーはスキーマの既定値)。秘密のキーは明示した文字列だけを直接接続に使う(保存しない)。保存済み秘密値は開かない。必須の秘密値の欠け、または保存済み秘密値の省略は直接接続前に断る。任意の秘密値を値無しで試す場合は null・空文字列を明示する。postgres は connectionId 指定時に password の文字列が必須。id 無しの省略/null・空文字列はパスワード無し。",
                        },
                        "connectionId": {
                            "type": "integer",
                            "description": "保存済み接続を編集中にテストする場合のみ指定。機器の収集中の broker セッションがあればそれを再利用し、2本目をダイヤルしない。settings がそのセッションの設定と違えば試さず「保存してからテスト」と返す。保存済み設定の指紋照合用にだけ使い、秘密値の読み出しには使わない。postgres では保存済み接続を参照しない。保存済み PostgreSQL は test_saved_connection を使う。",
                        },
                    },
                    "required": ["protocol", "settings"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_test_connection),
        )
            // S1a（docs/hub/banto-hub-external-db-design.md §4.6）: 保存済み接続の
            // 接続テスト - 上の`test_connection`（保存前のフォーム値）
            // とは別ツール。
        .tool(
            json!({
                "name": "test_saved_connection",
                "description": "保存済みの PLC/DB 接続 id に対して接続テストを行う(admin スコープ必須)。S1a では protocol: postgres のみ対応(SELECT version() を1回実行)。レジストリへの保存は行わない副作用の無い操作。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "テストする接続の id。" },
                    },
                    "required": ["id"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_test_saved_connection),
        )
        .tool(
            json!({
                "name": "list_groups",
                "description": "収集グループの一覧を返す(admin スコープ必須)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_list_groups),
        )
        .tool(
            json!({
                "name": "create_group",
                "description": "収集グループを新規作成する(admin スコープ必須)。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "グループ名(接続内で一意)。" },
                        "plcConnectionId": { "type": "integer", "description": "所属する接続の id。" },
                        "periodMs": { "type": "integer", "description": "収集周期(ミリ秒)。" },
                        "enabled": { "type": "boolean", "description": "既定値 true。" },
                        "writable": {
                            "type": "boolean",
                            "description": "グループの書込みの許可。false ならこのグループのタグはどれも書けない。既定値 true。作成した後はこのツールでは変えられない(管理画面で変える)。",
                        },
                        "querySql": {
                            "type": ["string", "null"],
                            "description": "postgres 接続配下のグループが1周期ごとに実行する SELECT 文(1グループ = 1 SELECT = N タグ)。先頭が SELECT または WITH の単文のみ。PLC 接続配下のグループでは指定できない(null)。",
                        },
                    },
                    "required": ["name", "plcConnectionId", "periodMs"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_create_group),
        )
        .tool(
            json!({
                "name": "update_group",
                "description": "既存の収集グループを更新する(admin スコープ必須)。書込みの許可(writable)は変えられず、指定すると断る(今の値を保つ)。更新は全項目指定が必須(PUT 置換。省略項目は既定値で上書きされるため許可しない)。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "更新するグループの id。" },
                        "name": { "type": "string", "description": "グループ名(接続内で一意)。" },
                        "plcConnectionId": { "type": "integer", "description": "所属する接続の id。" },
                        "periodMs": { "type": "integer", "description": "収集周期(ミリ秒)。" },
                        "enabled": { "type": "boolean", "description": "グループを有効にするか。" },
                        "querySql": {
                            "type": ["string", "null"],
                            "description": "postgres 接続配下のグループが1周期ごとに実行する SELECT 文(1グループ = 1 SELECT = N タグ)。先頭が SELECT または WITH の単文のみ。PLC 接続配下のグループでは指定できない(null)。",
                        },
                    },
                    "required": [
                        "id",
                        "name",
                        "plcConnectionId",
                        "periodMs",
                        "enabled",
                        "querySql",
                    ],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_update_group),
        )
        .tool(
            json!({
                "name": "delete_group",
                "description": "収集グループを削除する(admin スコープ必須)。配下のタグも一括削除するが、収集済み履歴データは残る。不可逆操作のため confirm:true が必須。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "削除するグループの id。" },
                        "confirm": {
                            "type": "boolean",
                            "description": "true を明示しないと拒否される(不可逆操作の確認)。",
                        },
                    },
                    "required": ["id", "confirm"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_delete_group),
        )
            // --- T21 S1-d（docs/hub/banto-hub-t21-design.md §4・§5）: 構成補助ツール
            // 第三弾（タグ CRUD）。S1-b/S1-c と同じゲート(admin スコープ必須・
            // 有効化ガードなし)。`create_tag`/`update_tag`/`delete_tag`の
            // properties は REST の `TagPayload`（`crate::rest`）と同じ wire
            // フィールド一式。
        .tool(
            json!({
                "name": "get_tag",
                "description": "指定した1タグの全フィールド(revision 含む)を返す(admin スコープ必須)。writable は実効の書込み可否(グループの許可・番地の種類・印で決まる)、readOnlyMark は「以前の設定で読み取り専用」の印、notWritableReason は書けない理由(kind=計算・DB・push のタグ、address=読み取り専用の番地、driver=書込みに未対応のドライバ、unknown=ドライバが無いか番地を解釈できない、group=グループが許可していない、readOnlyMark=印。書けるなら null)。update_tag は全項目指定の PUT 置換のため、事前にこれで現在値を読んでから必要な項目だけ変更して送り返す read-modify-write に使う(writable・readOnlyMark・notWritableReason は結果だけの欄なので送り返さない)。副作用なし・監査対象外。list_tags(read スコープの一覧・サブセット)とは別物。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "取得するタグの id。" },
                    },
                    "required": ["id"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_get_tag),
        )
        .tool(
            json!({
                "name": "create_tag",
                "description": "タグを新規作成する(admin スコープ必須)。しきい値(H/HH/L/LL)は Hub では持たない(記録計・SCADA の側の設定) - thresholdH などを値付きで送ると入力エラーになる。書込みの可否は指定できない(グループの書込みの許可と番地の種類で決まる。writable を送ると入力エラー。結果の writable が実効の可否)。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "タグ名(グループ内で一意)。" },
                        "collectionGroupId": { "type": "integer", "description": "所属する収集グループの id。" },
                        "address": { "type": "string", "description": "PLC アドレス(tagKind=db では結果列名)。保存時にドライバで解析して正規形にする(Modbus は 6 桁の 400001、SLMP は大文字の D100)。応答は正規形。" },
                        "dataType": { "type": "string", "description": "データ型。" },
                        "comment": { "type": "string", "maxLength": 500, "description": "任意のタグコメント。省略すると既存値を保持し、空文字でクリア。" },
                        "stringLength": {
                            "type": ["integer", "null"],
                            "description": "dataType が string のとき必須(1-128、16bit ワード数)。未使用時は null。",
                        },
                        "stringEncoding": {
                            "type": "string",
                            "description": "string タグの文字コード。既定値 utf8。",
                        },
                        "rawLo": { "type": ["number", "null"], "description": "スケーリング入力下限。未使用時は null。" },
                        "rawHi": { "type": ["number", "null"], "description": "スケーリング入力上限。未使用時は null。" },
                        "engLo": { "type": ["number", "null"], "description": "スケーリング後工学値下限。未使用時は null。" },
                        "engHi": { "type": ["number", "null"], "description": "スケーリング後工学値上限。未使用時は null。" },
                        "unit": { "type": ["string", "null"], "description": "工学単位。未使用時は null。" },
                        "decimals": { "type": "integer", "description": "表示小数桁数。既定値 0。" },
                        "enabled": { "type": "boolean", "description": "既定値 false。" },
                        "tagKind": {
                            "type": "string",
                            "description": "plc/computed/internal/db のいずれか。既定値 plc。db は postgres 接続配下専用で、address には結果列名を入れる(読み取り専用・数値/bool/timestamp のみ)。",
                        },
                        "expression": { "type": ["string", "null"], "description": "computed タグの計算式。未使用時は null。" },
                        "retain": { "type": "boolean", "description": "internal タグの再起動時復元。既定値 false。" },
                    },
                    "required": ["name", "collectionGroupId", "address", "dataType"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_create_tag),
        )
        .tool(
            json!({
                "name": "update_tag",
                "description": "既存のタグを更新する(admin スコープ必須)。しきい値(H/HH/L/LL)は Hub では持たない(記録計・SCADA の側の設定)。更新は全項目指定が必須(PUT 置換。省略項目は既定値で上書きされるため許可しない) - get_tag で現在値を取得してから項目を送り返すこと。get_tag の応答の writable・readOnlyMark・notWritableReason は結果だけの欄で、送り返さない(書込みの可否は指定できず、writable を送ると入力エラー)。expectedRevision を付けると楽観ロックになり、他者が先に更新していた場合は revision_conflict エラーで拒否される(get_tag で最新の revision を取り直して再試行)。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "更新するタグの id。" },
                        "name": { "type": "string", "description": "タグ名(グループ内で一意)。" },
                        "collectionGroupId": { "type": "integer", "description": "所属する収集グループの id。" },
                        "address": { "type": "string", "description": "PLC アドレス。保存時にドライバで解析して正規形にする(Modbus は 6 桁の 400001、SLMP は大文字の D100)。応答は正規形。" },
                        "dataType": { "type": "string", "description": "データ型。" },
                        "comment": { "type": "string", "maxLength": 500, "description": "任意のタグコメント。省略すると既存値を保持し、空文字でクリア。" },
                        "stringLength": {
                            "type": ["integer", "null"],
                            "description": "dataType が string のとき必須(1-128、16bit ワード数)。未使用時は null。",
                        },
                        "stringEncoding": { "type": "string", "description": "string タグの文字コード。" },
                        "rawLo": { "type": ["number", "null"], "description": "スケーリング入力下限。未使用時は null。" },
                        "rawHi": { "type": ["number", "null"], "description": "スケーリング入力上限。未使用時は null。" },
                        "engLo": { "type": ["number", "null"], "description": "スケーリング後工学値下限。未使用時は null。" },
                        "engHi": { "type": ["number", "null"], "description": "スケーリング後工学値上限。未使用時は null。" },
                        "unit": { "type": ["string", "null"], "description": "工学単位。未使用時は null。" },
                        "decimals": { "type": "integer", "description": "表示小数桁数。" },
                        "enabled": { "type": "boolean", "description": "タグを有効にするか。" },
                        "tagKind": { "type": "string", "description": "plc/computed/internal/db のいずれか。" },
                        "expression": { "type": ["string", "null"], "description": "computed タグの計算式。未使用時は null。" },
                        "retain": { "type": "boolean", "description": "internal タグの再起動時復元。" },
                        "expectedRevision": {
                            "type": ["integer", "null"],
                            "description": "楽観ロック用(get_tag で取得した現在の revision)。省略するか null にするとロック無しで上書きする。",
                        },
                    },
                    "required": [
                        "id",
                        "name",
                        "collectionGroupId",
                        "address",
                        "dataType",
                        "stringLength",
                        "stringEncoding",
                        "rawLo",
                        "rawHi",
                        "engLo",
                        "engHi",
                        "unit",
                        "decimals",
                        "enabled",
                        "tagKind",
                        "expression",
                        "retain",
                    ],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_update_tag),
        )
            // #342 段階A（オーナー決定 2026-09-15）: MCP 管理面にも REST
            // `POST /api/tags/expression/check` と同じ検証を追加する。保存は
            // しない - 演算タグを作る前にこれで式を確かめられる。ロジックは
            // `crate::rest::evaluate_expression_check` を呼ぶだけで REST と
            // 共有する（二重実装しない）。
        .tool(
            json!({
                "name": "check_expression",
                "description": "演算タグの式を保存せず検証する(admin スコープ必須)。構文・型検査、参照タグの存在確認と型解決、循環参照判定(externalName 指定時)、現在値による試算を行い常に成功で返す(式が不正でも ok:false でエラー内容を返すだけで、ツール呼び出し自体は失敗にしない)。create_tag/update_tag で expression 付きの演算タグを作る前にこれで確かめられる。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "expression": { "type": "string", "description": "検証する式のソース。" },
                        "externalName": {
                            "type": ["string", "null"],
                            "description": "この式を保存する予定のタグの完全名(省略可)。循環参照の判定にのみ使う - 既存の演算タグの依存グラフの中で、このノードだけ今回の式の参照先に置き換えて検査する。",
                        },
                    },
                    "required": ["expression"],
                    "additionalProperties": false,
                },
            }),
            sync1!(tool_check_expression),
        )
        .tool(
            json!({
                "name": "delete_tag",
                "description": "タグを削除する(admin スコープ必須)。タグは末端リソースのため配下は無い(cascade ではない)が、収集済み履歴データは残る。不可逆操作のため confirm:true が必須。ロックダウン済みで収集中のときだけ直接反映せず、未適用キュー(pending queue)に保存する(ローカル管理中は収集中でも即時・無停止で反映する)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "削除するタグの id。" },
                        "confirm": {
                            "type": "boolean",
                            "description": "true を明示しないと拒否される(不可逆操作の確認)。",
                        },
                    },
                    "required": ["id", "confirm"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_delete_tag),
        )
            // --- T21 S2-a（docs/hub/tag-server-design.md §8想定の可逆ランタイム
            // 制御。ここまでの構成 CRUD 系ツールと違い、レジストリ mutation
            // ではなく collection controller / write_control を直接叩く
            // ランタイム制御 - pending queue も preflight も通らない
            // （[`tool_set_collection`]/[`tool_set_write_control`]のdoc comment
            // 参照）。可逆操作のため confirm は不要（設計の confirm 必須は
            // delete 系の不可逆操作限定）。
        .tool(
            json!({
                "name": "set_collection",
                "description": "収集を開始/停止する(admin スコープ必須)。start は実機収集(configured モード)を開始する。書き込み受付(write_enabled)は既定で有効で、収集の開始/停止では変わらない(#340)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["start", "stop"],
                            "description": "start で収集開始(configured モード)、stop で収集停止。",
                        },
                    },
                    "required": ["action"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_set_collection),
        )
        .tool(
            json!({
                "name": "set_write_control",
                "description": "書き込み受付の有効/無効を切り替える(admin スコープ必須)。write_enabled は既定で有効で、プロセス再起動や収集の開始/停止では変わらない(#340)。無効化は運用者が書き込みを止めるための非常停止用で、無効なら enabled:true で再度有効化する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "enabled": {
                            "type": "boolean",
                            "description": "true で書き込み受付を有効化、false で無効化。",
                        },
                    },
                    "required": ["enabled"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_set_write_control),
        )
            // --- T21 S2-b（docs/hub/tag-server-design.md §5.3/§5.4、docs/hub/banto-hub-t19-design.md
            // §5.1想定の設定 get/set）: gRPC/MQTT/データストア保持の構成補助
            // ツール。ここまでの接続/グループ/タグ系ツールと違い、設定は
            // レジストリ mutation ではなく key-value（`crate::settings::SettingsService`）
            // なので pending queue も preflight/commit_catalog も通らない
            // （[`tool_set_grpc_settings`]/[`tool_set_mqtt_settings`]/
            // [`tool_set_retention`]のdoc comment参照）。可逆操作のため confirm
            // は不要（設計の confirm 必須は delete 系の不可逆操作限定、
            // [`tool_set_collection`]のdoc comment と同じ規律）。
        .tool(
            json!({
                "name": "get_grpc_settings",
                "description": "gRPC サーバー設定(enabled/bind/port)を返す(admin スコープ必須)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_get_grpc_settings),
        )
        .tool(
            json!({
                "name": "get_mqtt_settings",
                "description": "MQTT publish 設定を返す(admin スコープ必須)。password は含まれない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_get_mqtt_settings),
        )
        .tool(
            json!({
                "name": "get_retention",
                "description": "データストア(tstore)の保持期間設定を返す(admin スコープ必須)。retentionDays が null の場合は無制限。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_get_retention),
        )
        .tool(
            json!({
                "name": "set_grpc_settings",
                "description": "gRPC サーバー設定を更新し即時適用する(admin スコープ必須)。bind を省略すると現在値を維持する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "enabled": {
                            "type": "boolean",
                            "description": "gRPC サーバーを有効にするか。",
                        },
                        "bind": {
                            "type": "string",
                            "description": "bind する IP アドレス(例: 127.0.0.1、0.0.0.0)。省略すると現在値を維持する。",
                        },
                        "port": {
                            "type": "integer",
                            "description": "1〜65535。",
                        },
                    },
                    "required": ["enabled", "port"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_set_grpc_settings),
        )
        .tool(
            json!({
                "name": "set_mqtt_settings",
                "description": "MQTT publish 設定を更新し即時適用する(admin スコープ必須)。password は空文字または省略で現在値を維持する。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "enabled": { "type": "boolean" },
                        "host": { "type": "string" },
                        "port": { "type": "integer" },
                        "clientId": { "type": "string" },
                        "username": { "type": "string", "description": "省略可。" },
                        "password": {
                            "type": "string",
                            "description": "空文字または省略で現在値を維持。",
                        },
                        "prefix": { "type": "string" },
                        "qos": { "type": "integer", "description": "0 または 1。" },
                        "minIntervalMs": { "type": "integer", "description": "0 以上。" },
                    },
                    "required": [
                        "enabled",
                        "host",
                        "port",
                        "clientId",
                        "prefix",
                        "qos",
                        "minIntervalMs",
                    ],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_set_mqtt_settings),
        )
        .tool(
            json!({
                "name": "set_retention",
                "description": "データストア(tstore)の保持期間設定を更新する(admin スコープ必須)。永続化のみで即時剪定は行わない。retentionDays を省略/null にすると無制限。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "retentionDays": {
                            "type": ["integer", "null"],
                            "description": "1〜3650、または無制限は null。",
                        },
                    },
                    "additionalProperties": false,
                },
            }),
            async1!(tool_set_retention),
        )
            // --- T21 S3（docs/hub/banto-hub-t21-design.md、構成補助 MCP の最終
            // スライス）: API キー発行/一覧/失効・ロックダウン。ここまでの
            // ツールと同じ admin スコープ必須。`revoke_api_key`/`lock_down`は
            // 不可逆操作のため confirm:true が必須(delete 系ツールと同じ規律)。
        .tool(
            json!({
                "name": "create_api_key",
                "description": "API キーを新規発行する(admin スコープ必須)。admin を含む任意のスコープを制限なく発行できる(発行できるスコープに上限は無い)。平文 key はこの応答限りでしか取得できないため必ず控えておくこと。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "キー名(一意)。" },
                        "scopes": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "通常は空配列。全キーで公開タグを読み、書込可のタグに書けます。追加できるのは admin と ingest:#{接続 id}（例 ingest:#12）です。read・write の指定は拒否します。",
                        },
                        "expiresAt": {
                            "type": "integer",
                            "description": "任意の有効期限(epoch ミリ秒)。省略/null で無期限。指定する場合は現在時刻より後である必要がある。",
                        },
                    },
                    "required": ["name", "scopes"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_create_api_key),
        )
        .tool(
            json!({
                "name": "list_api_keys",
                "description": "発行済み API キーの一覧を返す(admin スコープ必須)。平文 key・key_hash は含まれない。各キーの ingestTargets に、ingest:#{id} のスコープが指す接続の今の名前(改名に追従)を出す。接続が無ければ state=deleted・label「取り込み: （削除済み #12）」(そのキーは送れない)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_list_api_keys),
        )
        .tool(
            json!({
                "name": "revoke_api_key",
                "description": "API キーを失効させる(admin スコープ必須)。失効は取消不可のため confirm:true が必須 - 自分自身が使用中のキーを失効すると締め出されうる点に注意。OPC UA で使われていたキーなら、OPC UA を起動し直して全部の接続を切り、結果を opcuaRestart に返す(使われていなければ null)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "失効させる API キーの id。" },
                        "confirm": {
                            "type": "boolean",
                            "description": "true を明示しないと拒否される(不可逆操作の確認)。",
                        },
                    },
                    "required": ["id", "confirm"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_revoke_api_key),
        )
        .tool(
            json!({
                "name": "lock_down",
                "description": "ローカル管理モードから本番(ロックダウン済み)へ切り替える(admin スコープ必須・不可逆)。confirm:true が必須。ロックダウン後は write_tag_value/write_recipe が実際の書き込みを行わずアドバイザリのみを返すようになる - 構成補助ツール自体は admin スコープさえあれば引き続き利用できる。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "confirm": {
                            "type": "boolean",
                            "description": "true を明示しないと拒否される(不可逆操作の確認)。",
                        },
                    },
                    "required": ["confirm"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_lock_down),
        )
            // --- 外部 DB 連携 S4（docs/hub/banto-hub-external-db-design.md §5.2）:
            // DB Sink の Hub 側構成補助ツール。他の構成 CRUD ツールと同じゲート
            // (admin スコープ必須)・同じ監査だが、pending queue には載らない
            // （`crate::rest::sink_groups_router`のdoc comment参照 - sink group
            // は PLC 収集パイプラインに一切関わらないため常に即時適用）。
        .tool(
            json!({
                "name": "list_sink_groups",
                "description": "DB Sink（外部 DB への記録）の sink group 一覧を返す(admin スコープ必須)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                },
            }),
            async0!(tool_list_sink_groups),
        )
        .tool(
            json!({
                "name": "get_sink_group",
                "description": "DB Sink の sink group を1件取得する(admin スコープ必須)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "取得する sink group の id。" },
                    },
                    "required": ["id"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_get_sink_group),
        )
        .tool(
            json!({
                "name": "create_sink_group",
                "description": "DB Sink の sink group を新規作成する(admin スコープ必須)。即時適用(pending queue には載らない)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "sink group 名(一意、64文字以内)。" },
                        "dbConnectionId": {
                            "type": "integer",
                            "description": "保存先 DB を指す plc_connections の id(protocol: postgres のみ許可)。",
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["interval", "on_change"],
                            "description": "interval は定周期記録、on_change は変化時記録(intervalMs は最短発行間隔)。",
                        },
                        "intervalMs": {
                            "type": "integer",
                            "description": "interval モードの周期、または on_change モードの最短発行間隔(ミリ秒、100〜3600000)。",
                        },
                        "tableName": {
                            "type": "string",
                            "description": "保存先テーブル名。schema.table のスキーマ修飾を1回まで許可。引用符付き識別子は不可。",
                        },
                        "storeBad": {
                            "type": "boolean",
                            "description": "Bad/Stale の行も保存するか。既定値 false(Good のみ)。",
                        },
                        "enabled": { "type": "boolean", "description": "既定値 true。" },
                        "tagIds": {
                            "type": "array",
                            "items": { "type": "integer" },
                            "description": "対象タグの id 一覧(1件以上、重複不可、いずれも実在するタグであること)。",
                        },
                    },
                    "required": ["name", "dbConnectionId", "mode", "intervalMs", "tableName", "tagIds"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_create_sink_group),
        )
        .tool(
            json!({
                "name": "update_sink_group",
                "description": "既存の sink group を更新する(admin スコープ必須)。更新は全項目指定が必須(PUT 置換。省略項目は既定値で上書きされるため許可しない)。即時適用(pending queue には載らない)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "更新する sink group の id。" },
                        "name": { "type": "string", "description": "sink group 名(一意、64文字以内)。" },
                        "dbConnectionId": {
                            "type": "integer",
                            "description": "保存先 DB を指す plc_connections の id(protocol: postgres のみ許可)。",
                        },
                        "mode": {
                            "type": "string",
                            "enum": ["interval", "on_change"],
                            "description": "interval は定周期記録、on_change は変化時記録。",
                        },
                        "intervalMs": {
                            "type": "integer",
                            "description": "周期または最短発行間隔(ミリ秒、100〜3600000)。",
                        },
                        "tableName": {
                            "type": "string",
                            "description": "保存先テーブル名。schema.table のスキーマ修飾を1回まで許可。",
                        },
                        "storeBad": { "type": "boolean", "description": "Bad/Stale の行も保存するか。" },
                        "enabled": { "type": "boolean", "description": "sink group を有効にするか。" },
                        "tagIds": {
                            "type": "array",
                            "items": { "type": "integer" },
                            "description": "対象タグの id 一覧(1件以上、重複不可)。既存の集合を丸ごと置き換える。",
                        },
                    },
                    "required": [
                        "id",
                        "name",
                        "dbConnectionId",
                        "mode",
                        "intervalMs",
                        "tableName",
                        "storeBad",
                        "enabled",
                        "tagIds",
                    ],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_update_sink_group),
        )
        .tool(
            json!({
                "name": "delete_sink_group",
                "description": "sink group を削除する(admin スコープ必須)。不可逆操作のため confirm:true が必須。即時適用(pending queue には載らない)。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "削除する sink group の id。" },
                        "confirm": {
                            "type": "boolean",
                            "description": "true を明示しないと拒否される(不可逆操作の確認)。",
                        },
                    },
                    "required": ["id", "confirm"],
                    "additionalProperties": false,
                },
            }),
            async1!(tool_delete_sink_group),
        );
    db_resources::register(registry)
}

// --- tools/call 結果の組み立て ---------------------------------------------

const MISSING_READ_SCOPE: &str =
    "read スコープを持つ API キーが必要です(read または read:{name}/read:{connection}.{group}.*)。";

// --- 1. list_tags ----------------------------------------------------------

fn tool_list_tags(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if !ctx.has_any_read() {
        return tool_error(MISSING_READ_SCOPE);
    }
    let map = state.manager.published(crate::hub::Route::Mcp);
    let tags: Vec<Value> = map
        .iter()
        .filter(|entry| ctx.can_read_value(&entry.external_name))
        .map(|entry| {
            json!({
                "name": entry.external_name,
                "connection": entry.connection,
                "group": entry.group,
                "dataType": entry.data_type,
                "unit": entry.unit,
                "writable": entry.writable,
                "enabled": entry.enabled,
                "tagKind": entry.tag_kind,
            })
        })
        .collect();
    tool_ok(json!({ "tags": tags }))
}

// --- 2. read_tag_values ------------------------------------------------

fn tool_read_tag_values(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if !ctx.has_any_read() {
        return Ok(tool_error(MISSING_READ_SCOPE));
    }

    let requested_tags = match arguments.as_ref().and_then(|args| args.get("tags")) {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(name) => names.push(name.to_string()),
                    None => {
                        return Err(RpcError::invalid_params(
                            "arguments.tags must be an array of strings",
                        ));
                    }
                }
            }
            Some(names)
        }
        Some(_) => {
            return Err(RpcError::invalid_params(
                "arguments.tags must be an array of strings",
            ));
        }
    };

    let map = state.manager.published(crate::hub::Route::Mcp);
    let names: Vec<String> = match requested_tags {
        Some(names) => names,
        None => map
            .iter()
            .map(|entry| entry.external_name.clone())
            .collect(),
    };
    // H10 ③と同じ規律(`crate::rest::v1_values`参照): per-tag read スコープ外
    // は黙って除く(聞いてもいないのに拒否しない)。
    let names: Vec<String> = names
        .into_iter()
        .filter(|name| ctx.can_read_value(name))
        .collect();

    let now_ms = state.manager.clock().now_ms();
    let current = state.manager.current_values();
    let server_store = state.manager.server_store();

    let values: Vec<Value> = names
        .iter()
        .filter_map(|name| map.get(name).map(|entry| (name, entry)))
        .map(|(name, entry)| {
            let (v, q, t) =
                crate::hub::read_current(entry, current.as_ref(), &server_store, now_ms);
            json!({
                "tag": name,
                "value": v,
                "quality": crate::hub::quality_str(q),
                "timestamp": t,
            })
        })
        .collect();

    Ok(tool_ok(json!({ "values": values })))
}

// --- 3. read_tag_now (T20 ①b、docs/hub/banto-hub-t20-design.md §3.1) ---------

/// `read_tag_now` - MCP の公開範囲を `crate::read_path::execute_read_now_in` に渡す
/// (`crate::rest::v1_value_read_now`と全く同じ形で委譲する - ①a の
/// `write_tag_value`が`execute_write`へ委譲するのと同じ規律、二重実装
/// しない)。ロックダウンの前後を問わず同じ挙動(このモジュールの doc
/// comment「ロックダウン連動の安全ポリシー」の最後の一文参照 - 読み取り系
/// ツールはロックダウンに関係しない)。
async fn tool_read_tag_now(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if !ctx.has_any_read() {
        return Ok(tool_error(MISSING_READ_SCOPE));
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let tag = arguments
        .get("tag")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("arguments.tag (string) is required"))?
        .to_string();

    // H10 ③と同じ規律(`tool_read_tag_values`参照): per-tag read スコープ外
    // は読ませない。
    if !ctx.can_read_value(&tag) {
        return Ok(tool_error(format!(
            "missing_read_scope: タグ '{tag}' を読む read:{{name}}/read:{{connection}}.{{group}}.* スコープを持つ API キーが必要です。"
        )));
    }

    let view = state.manager.published(crate::hub::Route::Mcp);
    match crate::read_path::execute_read_now_in(state.manager.as_ref(), &tag, view.as_map()).await {
        Ok(value) => Ok(tool_ok(json!({
            "tag": value.tag,
            "value": crate::read_path::plc_value_to_json(&value.value),
        }))),
        Err(rejection) => Ok(tool_error(rejection.to_json().to_string())),
    }
}

// --- 4. get_server_status ------------------------------------------------

async fn tool_get_server_status(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if !ctx.has_any_read() {
        return tool_error(MISSING_READ_SCOPE);
    }
    match compute_status(&state.status).await {
        Ok(mut status) => {
            let view = state.manager.published(crate::hub::Route::Mcp);
            status.apply_publication(view.as_map());
            let mut value = serde_json::to_value(status).unwrap_or_else(|_| json!({}));
            if let Value::Object(map) = &mut value {
                // UX-41 実装指示: モデルが「今は本番なので助言に留める」と
                // 判断できるよう、コンパクトな状態にも必ず含める。
                map.insert(
                    "lockedDown".to_string(),
                    json!(state.local_admin.is_locked_down()),
                );
            }
            tool_ok(value)
        }
        Err(err) => tool_error(format!("サーバー状態の取得に失敗しました: {}", err.0)),
    }
}

// --- 5. write_tag_value ----------------------------------------------------

/// #1280: MCP の書き込みの呼び手(監査の `channel = 'mcp'`)。
fn mcp_principal(ctx: &ApiKeyContext) -> WritePrincipal<'_> {
    WritePrincipal::ApiKey {
        ctx,
        channel: ExternalChannel::Mcp,
    }
}

async fn tool_write_tag_value(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let tag = arguments
        .get("tag")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("arguments.tag (string) is required"))?
        .to_string();
    let value = arguments
        .get("value")
        .cloned()
        .ok_or_else(|| RpcError::invalid_params("arguments.value is required"))?;

    // ロックダウン連動の安全ポリシー(このモジュールの doc comment参照、
    // オーナー決定 2026-09-04・最重要): このチェックはスコープ検査より
    // **先**に行う - `execute_write`を一切呼ばないという安全側の性質は
    // 呼び出し元のスコープに関わらず成立させる(read 専用キーであっても
    // 「本番なので書けない、代わりにこう伝えてください」という助言自体は
    // 見せてよい - 助言は呼び出し元が渡した`tag`/`value`をそのまま読み
    // 上げるだけで、新たな情報を漏らさない)。
    if state.local_admin.is_locked_down() {
        return Ok(tool_error(write_tag_value_advisory(&tag, &value)));
    }

    // #1201: 自己申告の 2 つの形を入口で検証する(不正なら本文付きのエラー、監査に残さない)。
    // 文字列でも null でもない値は、形が合わないものとして同じく断る。
    let meta = match write_meta_from_arguments(&arguments) {
        Ok(meta) => meta,
        Err(rejection) => return Ok(tool_error(rejection.to_json().to_string())),
    };

    // ロックダウン前: REST の `v1_write_value` と同一の事前段
    // (`write:{tag}`の完全一致)。
    if !ctx.has_write_scope(&tag) {
        // #711: スコープ外の拒否も書込み監査に残す。
        crate::write_path::record_missing_write_scope(
            state.manager.as_ref(),
            &state.write_audit,
            ctx,
            ExternalChannel::Mcp,
            &tag,
            &meta,
        );
        let mut message = format!(
            "missing_write_scope: タグ '{tag}' への write:{{tag}} スコープを持つ API キーが必要です。"
        );
        // #1201: 検証済みの `correlation_id` は拒否にも返す(本文は文章のまま、末尾に足す)。
        if let Some(id) = meta.correlation_id() {
            message.push_str(&format!(" correlation_id: {id}"));
        }
        return Ok(tool_error(message));
    }

    let requested = parse_requested_value(&value);
    let deps = WriteDeps {
        manager: state.manager.as_ref(),
        collection_controller: state.collection_controller.as_deref(),
        write_audit: &state.write_audit,
        write_control: state.write_control.as_ref(),
    };

    // §3.7・実装指示 「絶対」: ゲート(catalog/writable/enabled/simulation/
    // protocol/write_enabled/rate limit/値変換)は一切再実装せず、REST/gRPC
    // と同じこの1関数へそのまま委譲する。
    let outcome = execute_write(&deps, mcp_principal(ctx), &tag, requested, &meta).await;
    match outcome.result {
        Ok(ok) => {
            let mut result = json!({
                "tag": ok.tag,
                "result": "ok",
            });
            if let Some(map) = result.as_object_mut() {
                // 通常の成功は必ず log-before-write の行を作っている。生存信号の 2 回目以降の
                // 成功は行が無いので欄を付けない(REST と同じ、#1502 段 1b)。
                if let Some(id) = outcome.audit_id {
                    map.insert("audit_id".to_string(), json!(id));
                }
                if let Some(id) = meta.correlation_id() {
                    map.insert("correlation_id".to_string(), json!(id));
                }
            }
            Ok(tool_ok(result))
        }
        Err(rejection) => {
            // #1201: 監査の行を作った後の失敗は `audit_id` を、受けていれば
            // `correlation_id` を本文へ足す(REST のエラー本文と同じ形)。
            let mut body = rejection.to_json();
            if let Some(map) = body.as_object_mut() {
                if let Some(id) = outcome.audit_id {
                    map.insert("audit_id".to_string(), json!(id));
                }
                if let Some(id) = meta.correlation_id() {
                    map.insert("correlation_id".to_string(), json!(id));
                }
            }
            Ok(tool_error(body.to_string()))
        }
    }
}

/// `write_tag_value` の `arguments` から #1201 の 2 つを取り出して検証する。
/// 欄が無い・`null` は「無し」、文字列以外は形が合わないものとして断る。
fn write_meta_from_arguments(
    arguments: &Value,
) -> Result<crate::write_path::WriteMeta, crate::write_path::WriteRejection> {
    use crate::write_path::{WriteMeta, WriteRejection};
    let field = |name: &str, bad: WriteRejection| -> Result<Option<String>, WriteRejection> {
        match arguments.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(bad),
        }
    };
    let correlation_id = field("correlation_id", WriteRejection::InvalidCorrelationId)?;
    let on_behalf_of = field("on_behalf_of", WriteRejection::InvalidOnBehalfOf)?;
    WriteMeta::parse(correlation_id, on_behalf_of)
}

/// ロックダウン後の`write_tag_value`が返す助言文言(実装指示の文言の趣旨を
/// そのまま踏襲)。`value`は呼び出し元がそのまま渡した `serde_json::Value`
/// を素直に表示する(文字列なら引用符付きの JSON 表現になるが、モデルへの
/// 助言としては読み取れれば十分 - 数値/真偽値はそのまま読める)。
fn write_tag_value_advisory(tag: &str, value: &Value) -> String {
    format!(
        "本番（ロックダウン済み）では MCP から直接書き込みできません。推奨: タグ `{tag}` に `{value}` を書き込む。実行は管理 UI から人が行ってください。"
    )
}

// --- 6. write_recipe (T20 機能③b、レシピ一括書き込み) -----------------------

/// `write_recipe` の1エントリぶんの引数(`{tag, value}`)。`tag`/`value`
/// のどちらかが欠けている・型が違う要素は個別に`invalid_params`で拒否する -
/// バッチ全体を「JSON-RPC としては壊れている」ことにはしない([`tool_write_tag_value`]
/// の単票引数検証と同じ厳格さを配列の各要素へ適用するだけ)。
async fn tool_write_recipe(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let writes = arguments
        .get("writes")
        .and_then(Value::as_array)
        .ok_or_else(|| RpcError::invalid_params("arguments.writes (array) is required"))?;
    if writes.is_empty() {
        return Err(RpcError::invalid_params(
            "arguments.writes must not be empty",
        ));
    }

    // #954: 件数上限。ロックダウン助言・スコープ検査より前に断る
    // (仕事量が件数に比例する)。監査は残さない。
    let max = crate::write_path::MAX_BATCH_WRITE_ENTRIES;
    if writes.len() > max {
        return Ok(tool_error(format!(
            "writes は {max} 件以下にしてください(受け取った件数: {})。何も書き込んでいません",
            writes.len()
        )));
    }

    let mut parsed: Vec<(String, Value)> = Vec::with_capacity(writes.len());
    for entry in writes {
        let tag = entry
            .get("tag")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("arguments.writes[].tag (string) is required"))?
            .to_string();
        let value = entry
            .get("value")
            .cloned()
            .ok_or_else(|| RpcError::invalid_params("arguments.writes[].value is required"))?;
        parsed.push((tag, value));
    }

    // ロックダウン連動の安全ポリシー(このモジュールの doc comment・
    // [`tool_write_tag_value`]と同型・最重要): このチェックはスコープ検査
    // より**先**に行う - `execute_write_batch`を一切呼ばないという安全側の
    // 性質は呼び出し元のスコープに関わらず成立させる。助言は呼び出し元が
    // 渡した`tag`/`value`をそのまま読み上げるだけで、新たな情報を漏らさない。
    if state.local_admin.is_locked_down() {
        return Ok(tool_error(write_recipe_advisory(&parsed)));
    }

    // ロックダウン前: REST の `v1_write_values_batch` と同一の事前段
    // (`write:{tag}`の完全一致を全エントリぶん検査)。事前ゲート
    // all-or-nothing の思想を認証にも適用する - 1件でもスコープ不足なら
    // `execute_write_batch`へは一切進まず、全体を拒否する。
    let missing_scope: Vec<&str> = parsed
        .iter()
        .filter(|(tag, _)| !ctx.has_write_scope(tag))
        .map(|(tag, _)| tag.as_str())
        .collect();
    if !missing_scope.is_empty() {
        // #711: スコープが無かったエントリごとに書込み監査へ残す。
        crate::write_path::record_missing_write_scopes(
            state.manager.as_ref(),
            &state.write_audit,
            ctx,
            ExternalChannel::Mcp,
            &missing_scope,
        );
        return Ok(tool_error(format!(
            "missing_write_scope: 次のタグへの write:{{tag}} スコープを持つ API キーが必要です: {}",
            missing_scope.join(", ")
        )));
    }

    let entries: Vec<(String, Option<crate::write_path::RequestedValue>)> = parsed
        .iter()
        .map(|(tag, value)| (tag.clone(), parse_requested_value(value)))
        .collect();
    let deps = WriteDeps {
        manager: state.manager.as_ref(),
        collection_controller: state.collection_controller.as_deref(),
        write_audit: &state.write_audit,
        write_control: state.write_control.as_ref(),
    };

    // §3.7・実装指示「絶対」: ゲート本体(重複タグ検出・事前ゲート
    // all-or-nothing・write_control・レート限・commit)は一切再実装せず、
    // REST の `/api/v1/values/batch` と同じこの1関数へそのまま委譲する。
    let outcomes = execute_write_batch(&deps, ctx, ExternalChannel::Mcp, entries).await;
    // モデルが「バッチ全体として1件も書けなかったのか、一部成功か」を
    // 一目で判断できるよう、per-entry の配列に加えて成功件数も返す
    // (REST の `BatchWriteValuesResponse` にはこのフィールドは無いが、MCP
    // はモデルへの応答なので明示した方が誤読を避けられる)。
    let applied = outcomes.iter().filter(|o| o.result.is_ok()).count();
    let writes: Vec<Value> = outcomes
        .into_iter()
        .map(|outcome| match outcome.result {
            Ok(()) => json!({ "tag": outcome.tag, "ok": true }),
            Err(rejection) => {
                let mut entry = json!({
                    "tag": outcome.tag,
                    "ok": false,
                    "error": rejection.rest_error_code(),
                });
                if let Some(detail) = rejection.detail() {
                    entry["detail"] = json!(detail);
                }
                entry
            }
        })
        .collect();

    Ok(tool_ok(json!({ "writes": writes, "applied": applied })))
}

/// ロックダウン後の`write_recipe`が返す助言文言 - [`write_tag_value_advisory`]
/// のバッチ版。呼び出し元が渡した`tag`/`value`をそのまま読み上げるだけで、
/// 新たな情報は漏らさない(このモジュールの doc comment参照)。
fn write_recipe_advisory(entries: &[(String, Value)]) -> String {
    let items: Vec<String> = entries
        .iter()
        .map(|(tag, value)| format!("タグ `{tag}` に `{value}` を書き込む"))
        .collect();
    format!(
        "本番（ロックダウン済み）では MCP から直接書き込みできません。推奨レシピ: {}。実行は管理 UI から人が行ってください。",
        items.join("、")
    )
}

// ---------------------------------------------------------------------------
// T21 S1-b（docs/hub/banto-hub-t21-design.md §3・§4）: 構成補助ツール（接続
// CRUD の第一弾）。すべて `admin` スコープを要求する - 有効化ガードは無く
// （設計 §3.2「不採用」オーナー決定）、`admin` スコープ＋監査＋（delete 系は）
// confirm が唯一のガード。mutation 本体（tx・preflight・catalog commit・
// pending queue）は `crate::rest` の `plc_connections_create`/
// `plc_connections_delete`（admin REST）が使うヘルパー
// （[`preflight_transaction`]/[`commit_catalog_and_notify`]/
// [`compute_pending_base_fingerprint`]）をそのまま呼ぶ - 二重実装しない
// （このモジュール doc comment「§3.7」節と同じ規律）。監査だけは MCP 固有
// （`origin:"mcp"`・actor は API キー名）- REST の `record_write`
// （`crate::rest`）と同じ形の `AuditEntry` を [`audit_config_action`] が
// 組み立てる。
// ---------------------------------------------------------------------------

const MISSING_ADMIN_SCOPE: &str = "missing_admin_scope: admin スコープを持つ API キーが必要です。";

/// 構成ツール共通の admin ゲート - [`MISSING_READ_SCOPE`]/`missing_write_scope`
/// と同じ流儀（JSON-RPC エラーにせず `isError` の `tools/call` 結果で返す、
/// [`tool_error`]参照）。ゲート拒否は監査しない（成功した mutation だけを
/// audit_log に残す - REST の `record_write`が成功後にしか呼ばれないのと
/// 同じ規律、[`audit_config_action`]のdoc comment参照）。
fn require_admin_scope(ctx: &ApiKeyContext) -> Result<(), Value> {
    if ctx.has_admin_scope() {
        Ok(())
    } else {
        Err(tool_error(MISSING_ADMIN_SCOPE))
    }
}

/// ロックダウン済み + 収集中に pending queue へ保存できたときの応答文言 - REST の
/// `QueuedPendingChangeResponse.message`（`crate::rest`）と同じ文言にして
/// REST/MCP で表現を揃える。
const QUEUED_MESSAGE: &str = "ロックダウン済みで収集中のため、変更を未適用キューに保存しました。";

/// 構成操作の監査（設計 §3.3「全構成操作を audit_log に記録する」）- REST の
/// `record_write`（`crate::rest`）と同じ組み立て方（banto の `record_write_as` に
/// 寄せた、banto#647）だが、actor は bearer セッションの identity ではなく **API キーの
/// 表記 `"{name}（{prefix}）"`**（[`ApiKeyContext::actor_label`]）。#713 で失効
/// キーを削除すると同じ名前で再発行できるため、名前だけでは旧いキーと新しい
/// キーの操作を区別できない。プレフィックスを付けて見分ける。`actor_role` は固定文字列 `"api_key"`、`origin` は
/// `"mcp"`（REST は `"rest"`）。呼び出し元は実際に mutation が確定した後
/// （直接コミット・pending queue 投入のいずれかの成功後）にのみ呼ぶこと -
/// pending queue 投入も監査する点は意図的に REST と異なる（REST の
/// `queue_pending_registry_change`は audit_log を書かない - pending_changes
/// テーブル自身が記録になるため - が、設計 §3.3 は MCP に「全構成操作」の
/// audit_log 記録を求めているため、queued 成功もここで監査する）。
///
/// `resource`は REST の各ハンドラの`record_write`呼び出しに渡す
/// resource 文字列と同じ値を呼び出し元が渡す（接続系ツールは
/// `"plc_connections"`、グループ系ツールは`"collection_groups"` - T21
/// S1-c で S1-b 当時の接続専用固定値から一般化した）。
async fn audit_config_action(
    state: &McpState,
    ctx: &ApiKeyContext,
    action: &str,
    resource: &'static str,
    entity_id: Option<&str>,
    detail: Option<Value>,
) {
    let label = ctx.actor_label();
    record_write_as(
        &state.audit,
        Some(&AuditActor {
            username: label,
            id: None,
            uid: None,
            role: "api_key".to_string(),
            kind: API_KEY_ACTOR_KIND.to_string(),
        }),
        "mcp",
        action,
        resource,
        entity_id,
        detail,
    )
    .await;
}

// --- 7. list_connections -----------------------------------------------------

async fn tool_list_connections(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    // S1（docs/hub/banto-hub-external-db-design.md §2.2）: 生の`PlcConnection`
    // を返さない - `PlcConnectionResponse`（秘密のキーは `{"$secret": ...}`）へ変換して
    // から返す（`crate::rest::PlcConnectionResponse`の doc comment参照、REST の
    // `plc_connections_list`と同じ変換）。
    // PR #777 review P2: the rows and their sealed rows in one read transaction.
    match crate::rest::connection_responses(&state.plc_connections).await {
        Ok(connections) => tool_ok(json!({ "connections": connections })),
        Err(err) => tool_error(format!("接続一覧の取得に失敗しました: {err}")),
    }
}

// --- 7b. list_drivers (R2b-7a) -----------------------------------------------

/// `GET /api/drivers`（`crate::rest::driver_list`）と同じ中身。副作用が無いので監査もしない。
fn tool_list_drivers(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    tool_ok(json!({ "drivers": crate::rest::driver_list(state.manager.registry()) }))
}

// --- 7c. get_clock_sync (H2) -------------------------------------------------

/// `GET /api/plc-connections/{id}/clock-sync`（`crate::rest`）と同じ形。読むだけで
/// 副作用が無いので監査もしない（[`tool_list_connections`] と同じ規律）。保存済みの
/// 接続に無い id は `isError`。
async fn tool_get_clock_sync(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    if let Err(err) = state.plc_connections.get(id).await {
        return Ok(tool_error(format!("接続の取得に失敗しました: {err}")));
    }
    match state.manager.clock_sync().view(id).await {
        Ok(view) => Ok(tool_ok(json!(view))),
        Err(err) => Ok(tool_error(format!(
            "時計合わせの設定の取得に失敗しました: {err}"
        ))),
    }
}

// --- 7d. read_plc_clock (H3) -------------------------------------------------

/// `GET /api/plc-connections/{id}/clock`（`crate::rest`）と同じサービス
/// （`ClockSync::read_plc_clock`、5 秒の使い回し）と同じ形。PLC に何も書かず、
/// REST と同じく監査もしない。保存済みの接続に無い id は `isError`。
async fn tool_read_plc_clock(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    if let Err(err) = state.plc_connections.get(id).await {
        return Ok(tool_error(format!("接続の取得に失敗しました: {err}")));
    }
    let view = state
        .manager
        .clock_sync()
        .read_plc_clock(state.manager.sessions(), id)
        .await;
    Ok(tool_ok(json!(view)))
}

// --- 8. create_connection ----------------------------------------------------

/// `crate::rest::plc_connections_create`（admin REST）と全く同じ mutation
/// フロー - ロックダウン済みで収集中なら [`compute_pending_base_fingerprint`] →
/// `state.pending_changes.create_pending` で pending queue に保存し、それ以外は
/// `state.plc_connections.create_tx` → [`preflight_transaction`] →
/// `tx.commit` → [`commit_catalog_and_notify`] を1トランザクションで実行する
/// （順序も REST と同一）。REST との違いは監査の宛先だけ
/// （[`audit_config_action`]のdoc comment参照）。
async fn tool_create_connection(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    // R2b-7a: REST と同じ `settings` の形（平らな欄は `deny_unknown_fields` で断る）。
    let input: PlcConnectionPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("接続の入力が不正です: {err}")))?;
    let secret_keys = state.plc_connections.secret_keys(&input.protocol);

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        if let Err(err) = input.check_before_queue(&state.plc_connections, &secret_keys) {
            return Ok(banto_error_tool_error(&err));
        }
        let form = match input.clone().queue_form(&secret_keys) {
            Ok(form) => form,
            Err(err) => return Ok(banto_error_tool_error(&err)),
        };
        let payload = json!({ "input": form });
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "plc_connections.create",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "plc_connections.create",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "create",
            "plc_connections",
            None,
            Some(json!({ "queued": true, "pendingId": pending.id, "name": input.name })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    // R2b-1d / R2b-6b: secret values are sealed here (`PlcConnectionPayload::into_input`).
    let input = match input.into_input(&secret_keys) {
        Ok(input) => input,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let created = match state
        .plc_connections
        .create_settings_tx(&mut tx, input)
        .await
    {
        Ok(created) => created,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(
        state,
        ctx,
        "create",
        "plc_connections",
        Some(&created.id.to_string()),
        Some(json!({ "name": created.name, "enabled": created.enabled })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "plc_connections").await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    // S1: 生の`PlcConnection`を返さない - `tool_list_connections`と同じ変換。
    match crate::rest::connection_response(&state.plc_connections, created).await {
        Ok(created) => Ok(tool_ok(json!({ "created": created }))),
        Err(err) => Ok(tool_error(format!(
            "変更は保存しましたが、応答の組み立てに失敗しました: {err}"
        ))),
    }
}

// --- 9. delete_connection ----------------------------------------------------

/// `crate::rest::plc_connections_delete`（admin REST）と全く同じ mutation
/// フロー（`cascade_delete_tx` - T19 S2-b・UX-38: タグ・グループが
/// あっても削除でき、履歴は残す）。不可逆操作のため
/// `arguments.confirm == true` を要求する（設計 §8「delete 系は confirm
/// 必須」）- 拒否した場合は mutation に一切触れない（監査もしない、
/// [`require_admin_scope`]と同じ「ゲート拒否は監査しない」規律）。
async fn tool_delete_connection(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let confirmed = arguments.get("confirm").and_then(Value::as_bool) == Some(true);
    if !confirmed {
        return Ok(tool_error(
            "confirm_required: 削除は不可逆操作です。arguments.confirm:true を指定してください。",
        ));
    }

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = json!({ "id": id });
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "plc_connections.delete",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "plc_connections.delete",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "delete",
            "plc_connections",
            Some(&id.to_string()),
            Some(json!({ "queued": true, "pendingId": pending.id })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let cascade = match state.plc_connections.cascade_delete_tx(&mut tx, id).await {
        Ok(cascade) => cascade,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    let cascade_detail = json!({
        "deletedGroups": cascade.deleted_groups,
        "deletedTags": cascade.deleted_tags,
    });
    audit_config_action(
        state,
        ctx,
        "delete",
        "plc_connections",
        Some(&id.to_string()),
        Some(json!({ "cascade": cascade_detail.clone() })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "plc_connections").await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    Ok(tool_ok(
        json!({ "deleted": true, "id": id, "cascade": cascade_detail }),
    ))
}

// ---------------------------------------------------------------------------
// T21 S1-c（docs/hub/banto-hub-t21-design.md §3・§4）: 構成補助ツール第二弾
// （接続 update/test・グループ CRUD）。S1-b（[`tool_create_connection`]/
// [`tool_delete_connection`]）と全く同じ書き方をそのまま踏襲する - ゲート
// （admin スコープ・監査・delete 系 confirm）・mutation フロー（tx →
// preflight → commit → catalog commit、ロックダウン済み + 収集中は pending
// queue）のどちらも
// 二重実装しない。
// ---------------------------------------------------------------------------

/// [`tool_update_connection`]の必須キー一覧 - `PlcConnectionPayload`の wire フィールド
/// （camelCase）全部 + `id`。inputSchema の `update_connection.required` と同期させること。
/// R2b-7a: REST と同じ丸ごと置き換え（`settings` も必須。省略が「保つ」になるのは `settings`
/// の中の秘密のキーだけ）。
const UPDATE_CONNECTION_REQUIRED_FIELDS: [&str; 6] = [
    "id",
    "name",
    "protocol",
    "enabled",
    "simulation",
    "settings",
];

/// [`tool_update_group`]の必須キー一覧 - `CollectionGroupPayload`の
/// wire フィールド（camelCase）全部 + `id`。inputSchema の
/// `update_group.required`と同期させること。
const UPDATE_GROUP_REQUIRED_FIELDS: [&str; 6] = [
    "id",
    "name",
    "plcConnectionId",
    "periodMs",
    "enabled",
    // 外部 DB 連携 S2: PUT 置換の規約どおり「全項目必須 + null 許容」-
    // PLC グループでは `null` が正しい値、postgres グループでは `null` は
    // `banto_tags` 側の検証で「必須です」として弾かれる。
    "querySql",
];

/// [`tool_update_tag`]の必須キー一覧 - `TagPayload`の wire フィールド
/// （camelCase）全部 + `id`。`expectedRevision`は楽観ロック用の任意項目、
/// `writable`は省略で今の値を保つので含めない（設計 §4 実装指示 T21-S1d 参照）。inputSchema の
/// `update_tag.required`と同期させること。
const UPDATE_TAG_REQUIRED_FIELDS: [&str; 17] = [
    "id",
    "name",
    "collectionGroupId",
    "address",
    "dataType",
    "stringLength",
    "stringEncoding",
    "rawLo",
    "rawHi",
    "engLo",
    "engHi",
    "unit",
    "decimals",
    "enabled",
    "tagKind",
    "expression",
    "retain",
];

// --- 10. update_connection ----------------------------------------------------

/// `crate::rest::plc_connections_update`（admin REST）と全く同じ mutation
/// フロー - [`tool_create_connection`]と同型（`update_tx`を使う点と`id`引数
/// を取る点だけが違う）。`arguments`には`id`と`PlcConnectionPayload`の各
/// フィールドを同じオブジェクトに混在させる（`PlcConnectionPayload`は
/// `deny_unknown_fields`なので、`id`はデシリアライズの前に外す）。
async fn tool_update_connection(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    if let Some(err) = require_all_fields(&arguments, &UPDATE_CONNECTION_REQUIRED_FIELDS) {
        return Ok(err);
    }
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    // R2b-7a: REST と同じ `settings` の形。`id` は `PlcConnectionPayload`
    // （`deny_unknown_fields`）に渡す前に外す。`settings` は丸ごと置き換え。
    let mut arguments = arguments;
    if let Some(object) = arguments.as_object_mut() {
        object.remove("id");
    }
    let input: PlcConnectionPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("接続の入力が不正です: {err}")))?;
    let secret_keys = state.plc_connections.secret_keys(&input.protocol);

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        if let Err(err) = input
            .check_update_before_queue(&state.plc_connections, id, &secret_keys)
            .await
        {
            return Ok(banto_error_tool_error(&err));
        }
        let form = match input.clone().queue_form(&secret_keys) {
            Ok(form) => form,
            Err(err) => return Ok(banto_error_tool_error(&err)),
        };
        let payload = json!({ "id": id, "input": form });
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "plc_connections.update",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "plc_connections.update",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "update",
            "plc_connections",
            Some(&id.to_string()),
            Some(json!({ "queued": true, "pendingId": pending.id })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    // R2b-1d / R2b-6b: secret values are sealed here (`PlcConnectionPayload::into_input`).
    let input = match input.into_input(&secret_keys) {
        Ok(input) => input,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let updated = match state
        .plc_connections
        .update_settings_tx(&mut tx, id, input)
        .await
    {
        Ok(updated) => updated,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(
        state,
        ctx,
        "update",
        "plc_connections",
        Some(&id.to_string()),
        Some(json!({ "name": updated.name, "enabled": updated.enabled })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "plc_connections").await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    // S1: 生の`PlcConnection`を返さない - `tool_list_connections`と同じ変換。
    match crate::rest::connection_response(&state.plc_connections, updated).await {
        Ok(updated) => Ok(tool_ok(json!({ "updated": updated }))),
        Err(err) => Ok(tool_error(format!(
            "変更は保存しましたが、応答の組み立てに失敗しました: {err}"
        ))),
    }
}

// --- 11. test_connection ----------------------------------------------------

/// `crate::rest::plc_connections_test`（admin REST）をそのまま呼ぶだけ -
/// 疎通確認本体（virtual/simulation の即時拒否・プロトコル別ダイヤル・
/// broker セッション再利用・エラー分類・所要時間計測）は一切再実装せず
/// [`run_plc_connection_test`]（REST ハンドラと共有、`crate::rest`）へ
/// 委譲する。レジストリへの書き込みが一切発生しない読み取り専用の疎通確認
/// なので、REST 同様 pending queue・commit・監査のいずれも行わない。
async fn tool_test_connection(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    // R2b-7a: REST と同じ `settings` の形（フォームが送る値がそのまま）。
    let payload: PlcConnectionTestPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("接続テストの入力が不正です: {err}")))?;

    let result = run_plc_connection_test(&state.manager, &payload).await;
    Ok(tool_ok(
        serde_json::to_value(result).unwrap_or_else(|_| json!({})),
    ))
}

// --- 11b. test_saved_connection (S1a) ---------------------------------------

/// `crate::rest::plc_connections_test_saved`（そちらの doc comment参照）と
/// 全く同じ本体を呼ぶだけ - `crate::db_source::test_connection`（S1a の
/// PostgreSQL 接続テスト、二重実装しない）。[`tool_test_connection`]
/// （保存前のフォーム値を直接受け取る、PLC 専用）とは別物 - こちらは
/// **保存済み**の接続 `id` を対象にし、S1a では `protocol == "postgres"`
/// のみ対応する。レジストリへの書き込みが一切発生しない読み取り専用の
/// 疎通確認なので、[`tool_test_connection`]・[`tool_list_connections`]と
/// 同じく監査は行わない（読み取り系 admin ツールの既存規律）。
async fn tool_test_saved_connection(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;

    // One read transaction for the row and its sealed rows (PR #777 review P2).
    let (conn, secret_rows) = match state.plc_connections.get_with_secret_rows(id).await {
        Ok(pair) => pair,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };
    if !conn.is_db_source() {
        return Ok(tool_error(
            "unsupported: S1ではpostgres接続のみ接続テストに対応しています。",
        ));
    }

    let outcome = crate::db_source::test_connection(&conn, &secret_rows).await;
    Ok(tool_ok(
        serde_json::to_value(outcome).unwrap_or_else(|_| json!({})),
    ))
}

// --- 12. list_groups ----------------------------------------------------

async fn tool_list_groups(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    match state.collection_groups.list(ListParams::default()).await {
        Ok(result) => tool_ok(json!({ "groups": result.rows })),
        Err(err) => tool_error(format!("グループ一覧の取得に失敗しました: {err}")),
    }
}

// --- 13. create_group ----------------------------------------------------

/// `crate::rest::collection_groups_create`（admin REST）と全く同じ
/// mutation フロー - [`tool_create_connection`]と同型（対象サービスが
/// `state.collection_groups`、source/resource が`"collection_groups"`
/// になる点だけが違う）。
async fn tool_create_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let input: CollectionGroupPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("グループの入力が不正です: {err}")))?;
    let input = match input.for_create() {
        Ok(input) => input,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = queued_group_change(None, &input);
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "collection_groups.create",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "collection_groups.create",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "create",
            "collection_groups",
            None,
            Some(json!({ "queued": true, "pendingId": pending.id, "name": input.name })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let created = match state
        .collection_groups
        .create_tx(&mut tx, input.into())
        .await
    {
        Ok(created) => created,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(
        state,
        ctx,
        "create",
        "collection_groups",
        Some(&created.id.to_string()),
        Some(json!({ "name": created.name, "enabled": created.enabled })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "collection_groups")
            .await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    Ok(tool_ok(json!({ "created": created })))
}

// --- 14. update_group ----------------------------------------------------

/// `crate::rest::collection_groups_update`（admin REST）と全く同じ
/// mutation フロー - [`tool_update_connection`]と同型。
async fn tool_update_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    if let Some(err) = require_all_fields(&arguments, &UPDATE_GROUP_REQUIRED_FIELDS) {
        return Ok(err);
    }
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let input: CollectionGroupPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("グループの入力が不正です: {err}")))?;
    let input = match input.for_update() {
        Ok(input) => input,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = queued_group_change(Some(id), &input);
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "collection_groups.update",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "collection_groups.update",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "update",
            "collection_groups",
            Some(&id.to_string()),
            Some(json!({ "queued": true, "pendingId": pending.id })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let updated = match state
        .collection_groups
        .update_tx(&mut tx, id, input.into())
        .await
    {
        Ok(updated) => updated,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(
        state,
        ctx,
        "update",
        "collection_groups",
        Some(&id.to_string()),
        Some(json!({ "name": updated.name, "enabled": updated.enabled })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "collection_groups")
            .await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    Ok(tool_ok(json!({ "updated": updated })))
}

// --- 15. delete_group ----------------------------------------------------

/// `crate::rest::collection_groups_delete`（admin REST）と全く同じ
/// mutation フロー（`cascade_delete_tx` - 配下のタグごと削除・履歴は残す）。
/// [`tool_delete_connection`]と同型。不可逆操作のため
/// `arguments.confirm == true` を要求する。
async fn tool_delete_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let confirmed = arguments.get("confirm").and_then(Value::as_bool) == Some(true);
    if !confirmed {
        return Ok(tool_error(
            "confirm_required: 削除は不可逆操作です。arguments.confirm:true を指定してください。",
        ));
    }

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = json!({ "id": id });
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "collection_groups.delete",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "collection_groups.delete",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "delete",
            "collection_groups",
            Some(&id.to_string()),
            Some(json!({ "queued": true, "pendingId": pending.id })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let cascade = match state.collection_groups.cascade_delete_tx(&mut tx, id).await {
        Ok(cascade) => cascade,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    let cascade_detail = json!({ "deletedTags": cascade.deleted_tags });
    audit_config_action(
        state,
        ctx,
        "delete",
        "collection_groups",
        Some(&id.to_string()),
        Some(json!({ "cascade": cascade_detail.clone() })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "collection_groups")
            .await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    Ok(tool_ok(
        json!({ "deleted": true, "id": id, "cascade": cascade_detail }),
    ))
}

// ---------------------------------------------------------------------------
// T21 S1-d（docs/hub/banto-hub-t21-design.md §3・§4）: 構成補助ツール第三弾
// （タグ CRUD）。S1-b/S1-c（[`tool_create_connection`]/[`tool_update_connection`]/
// [`tool_delete_connection`]）と全く同じ書き方をそのまま踏襲する - ゲート
// （admin スコープ・監査・delete 系 confirm・update 系 全項目必須）・
// mutation フロー（tx → preflight → commit → catalog commit、ロックダウン済み +
// 収集中は
// pending queue）のどちらも二重実装しない。タグは末端リソースなので
// delete は非 cascade（`TagService::delete_tx`、[`crate::rest::tags_delete`]
// と同じ）。`update_tag`だけは他の update 系と異なり
// `TagService::update_tx`が`TagUpdateError`（`Banto`/`RevisionConflict`の
// 2バリアント）を返す - REST の `tags_update`（`crate::rest`）の match を
// そのままミラーする。
// ---------------------------------------------------------------------------

// --- 16. get_tag ----------------------------------------------------------

/// RMW（read-modify-write）用の読み取り専用ツール - `update_tag`が全項目
/// 指定の PUT 置換を要求するため、クライアントはまずこれで現在の全
/// フィールド（`revision`含む）を取得してから必要な項目だけ変更して
/// 送り返す。副作用が無いので監査もしない（[`tool_list_connections`]と
/// 同じ「読み取り系は監査しない」規律）。read スコープの一覧ツール
/// [`tool_list_tags`]とは別物（admin・単一・全フィールド）。
async fn tool_get_tag(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;

    let manager = &state.manager;
    match crate::write_permission::read_tag_response(&manager.pool(), manager.registry(), id).await
    {
        Ok(tag) => Ok(tool_ok(json!({ "tag": tag }))),
        Err(err) => Ok(tool_error(format!("タグの取得に失敗しました: {err}"))),
    }
}

// --- 17. create_tag ----------------------------------------------------

/// `crate::rest::tags_create`（admin REST）と全く同じ mutation フロー -
/// [`tool_create_connection`]と同型（対象サービスが`state.tags`、
/// source/resource が`"tags"`になる点だけが違う）。
async fn tool_create_tag(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let input: TagPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("タグの入力が不正です: {err}")))?;
    // #533: しきい値（値付き）や `writable` は、キューに積む前に断る（REST と同じ）。
    if let Err(err) = input.reject_unaccepted_fields() {
        return Ok(banto_error_tool_error(&err));
    }

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = queued_tag_change(json!({ "input": input }));
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "tags.create",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "tags.create",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "create",
            "tags",
            None,
            Some(json!({ "queued": true, "pendingId": pending.id, "name": input.name })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let created = match state.tags.create_tx(&mut tx, input.into()).await {
        Ok(created) => created,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: catalog の反映には使わない（REST 側の同型コメント参照）。
    let snapshot = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(
        state,
        ctx,
        "create",
        "tags",
        Some(&created.id.to_string()),
        Some(json!({ "name": created.name, "enabled": created.enabled })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "tags").await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    let created =
        crate::write_permission::tag_response(state.manager.registry(), &snapshot, created);
    Ok(tool_ok(json!({ "created": created })))
}

// --- 18. update_tag ----------------------------------------------------

/// `crate::rest::tags_update`（admin REST）と全く同じ mutation フロー -
/// [`tool_update_connection`]と同型だが、`TagService::update_tx`が
/// `TagUpdateError`（`Banto`/`RevisionConflict`の2バリアント）を返す点が
/// 違う - REST の `tags_update` の match をそのままミラーする
/// （[`TagUpdateError`]のdoc comment参照）。
async fn tool_update_tag(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    if let Some(err) = require_all_fields(&arguments, &UPDATE_TAG_REQUIRED_FIELDS) {
        return Ok(err);
    }
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let input: TagPayload = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("タグの入力が不正です: {err}")))?;
    // #533: しきい値（値付き）や `writable` は、キューに積む前に断る（REST と同じ）。
    if let Err(err) = input.reject_unaccepted_fields() {
        return Ok(banto_error_tool_error(&err));
    }

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = queued_tag_change(json!({ "id": id, "input": input }));
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "tags.update",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "tags.update",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "update",
            "tags",
            Some(&id.to_string()),
            Some(json!({ "queued": true, "pendingId": pending.id })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    let updated = match state.tags.update_tx(&mut tx, id, input.into()).await {
        Ok(updated) => updated,
        // T18-1と同じ楽観ロック競合 - REST の `tags_update` の match と
        // 同じ2分岐（[`TagUpdateError`]のdoc comment参照）。
        Err(TagUpdateError::RevisionConflict(current)) => {
            let _ = tx.rollback().await;
            return Ok(tool_error(format!(
                "revision_conflict: タグが他で更新されています。get_tag で最新の revision を取得して再試行してください(現在の revision: {})。",
                current.revision
            )));
        }
        Err(TagUpdateError::Banto(err)) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err));
        }
    };
    // #341 レビュー対応: catalog の反映には使わない（REST 側の同型コメント参照）。
    let snapshot = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(
        state,
        ctx,
        "update",
        "tags",
        Some(&id.to_string()),
        Some(json!({ "name": updated.name, "enabled": updated.enabled })),
    )
    .await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "tags").await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    let updated =
        crate::write_permission::tag_response(state.manager.registry(), &snapshot, updated);
    Ok(tool_ok(json!({ "updated": updated })))
}

// --- 18b. check_expression（#342 段階A、2026-09-15 オーナー決定） --------
//
// 保存を伴わない検証専用ツール - `create_tag`/`update_tag` と違い
// pending queue にも catalog commit にも触れない。REST
// `POST /api/tags/expression/check`（`crate::rest::tags_expression_check`）
// と検証ロジックを共有する: どちらも純粋関数
// `crate::rest::evaluate_expression_check` を呼ぶだけで、式のコンパイル・
// 参照タグ解決・循環判定・プレビュー試算はそこ1箇所にしかない
// （実装指示「検証ロジックは REST と共有する」）。

/// `crate::rest::evaluate_expression_check` を呼ぶだけの薄いラッパー。
/// 常に成功で返す（式が不正でも `ok: false` の payload を返すだけ - REST
/// 版と同じ「プレビュー用 API はエラーにしない」方針、`ExpressionCheckResponse`
/// の doc comment参照）。DB I/O も await も無いため非同期にしていない
/// （`crate::rest::evaluate_expression_check` 自身の doc comment と同じ判断）。
fn tool_check_expression(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let expression = arguments
        .get("expression")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("arguments.expression (string) is required"))?;
    let external_name = arguments.get("externalName").and_then(Value::as_str);

    let response =
        crate::rest::evaluate_expression_check(&state.manager, expression, external_name);
    let payload = serde_json::to_value(&response)
        .expect("ExpressionCheckResponse only carries JSON-safe fields (String/f64/bool/Option)");
    Ok(tool_ok(payload))
}

// --- 19. delete_tag ----------------------------------------------------

/// `crate::rest::tags_delete`（admin REST）と全く同じ mutation フロー -
/// [`tool_delete_connection`]と同型だが、タグは末端リソースのため
/// `TagService::delete_tx`は cascade を持たない（[`banto_tags::TagService`]
/// のdoc comment「No delete guard is needed here」参照）。不可逆操作のため
/// `arguments.confirm == true` を要求する。
async fn tool_delete_tag(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let confirmed = arguments.get("confirm").and_then(Value::as_bool) == Some(true);
    if !confirmed {
        return Ok(tool_error(
            "confirm_required: 削除は不可逆操作です。arguments.confirm:true を指定してください。",
        ));
    }

    if crate::rest::registry_change_should_queue(&state.status.controller, &state.local_admin)
        .is_some()
    {
        let payload = json!({ "id": id });
        let base_fingerprint = compute_pending_base_fingerprint(
            &state.plc_connections,
            &state.collection_groups,
            "tags.delete",
            &payload,
        )
        .await;
        let pending = match state
            .pending_changes
            .create_pending(
                "tags.delete",
                &payload,
                state.manager.configured_revision() as i64,
                base_fingerprint.as_deref(),
                Some(ctx.actor_label().as_str()),
                Some("api_key"),
            )
            .await
        {
            Ok(pending) => pending,
            Err(err) => {
                return Ok(tool_error(format!(
                    "未適用キューへの保存に失敗しました: {err}"
                )));
            }
        };
        audit_config_action(
            state,
            ctx,
            "delete",
            "tags",
            Some(&id.to_string()),
            Some(json!({ "queued": true, "pendingId": pending.id })),
        )
        .await;
        return Ok(tool_ok(json!({
            "queued": true,
            "pendingId": pending.id,
            "message": QUEUED_MESSAGE,
        })));
    }

    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = match state.manager.pool().begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(err) => {
            return Ok(tool_error(format!(
                "トランザクションの開始に失敗しました: {err}"
            )));
        }
    };
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = state.tags.delete_tx(&mut tx, id).await {
        let _ = tx.rollback().await;
        return Ok(banto_error_tool_error(&err));
    }
    // #341 レビュー対応: preflight 専用（REST 側の同型コメント参照）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Ok(banto_error_tool_error(&err.0));
        }
    };
    if let Err(err) = tx.commit().await {
        return Ok(tool_error(format!("コミットに失敗しました: {err}")));
    }
    audit_config_action(state, ctx, "delete", "tags", Some(&id.to_string()), None).await;
    if let Err(err) =
        commit_catalog_and_notify(&state.status.controller, &state.events, "tags").await
    {
        return Ok(tool_error(format!(
            "変更は保存しましたが、実行構成への反映に失敗しました: {err}"
        )));
    }
    Ok(tool_ok(json!({ "deleted": true, "id": id })))
}

// --- T21 S2-a: ランタイム制御ツール（構成 CRUD とは別系統） ---------------
//
// `set_collection`/`set_write_control`はレジストリ mutation ではなく
// `CollectionController`/`WriteControl`というライブ状態を直接切り替える
// ランタイム制御 - ここまでの接続/グループ/タグ系ツールと違い、
// pending queue（`compute_pending_base_fingerprint`/`create_pending`）も
// `preflight_transaction`/`commit_catalog_and_notify`も一切通らない（それらは
// レジストリの内容が変わる mutation 専用の経路）。REST の
// `crate::rest::collection_start`/`collection_stop`/`write_control_set`と
// 全く同じ呼び出し（`state.status.controller.start/stop`・
// `state.write_control.set_enabled_detached`）を行い、
// 監査の宛先だけが違う（[`audit_config_action`]のdoc comment参照）。
// 可逆操作なので他の構成ツールと違い confirm は要求しない（設計の
// confirm 必須は delete 系の不可逆操作限定）。

/// `crate::rest::CollectionStatusResponse`と同じ形に整形する
/// （camelCase・フィールド構成を REST と揃えて MCP/REST 間で表現を一致
/// させる）。
fn collection_status_json(status: &crate::controller::CollectionStatus) -> Value {
    json!({
        "state": status.state.as_str(),
        "mode": status.mode.as_str(),
        "runId": status.run_id,
        "configuredRevision": status.configured_revision,
        "runningRevision": status.running_revision,
        "lastError": status.last_error,
    })
}

// --- 20. set_collection -----------------------------------------------------

async fn tool_set_collection(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let action = arguments
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("arguments.action (string) is required"))?;

    // `crate::rest::collection_start`/`collection_stop`と同じ呼び分け
    // （このモジュールの doc comment「§3.7」節と同じ「REST と全く同じ
    // 呼び出し」規律）。
    let status = match action {
        // #392 A2 レビュー: 終了の受付中の開始は REST（409）と
        // 同じ文言のツールエラーで断る（`crate::controller` の doc「終了の受付」）。
        // 実行されていないので監査には載せない。
        "start" => match state.status.controller.start(RunMode::Configured).await {
            Ok(status) => status,
            Err(refused) => return Ok(tool_error(refused.to_string())),
        },
        "stop" => state.status.controller.stop().await,
        other => {
            return Ok(tool_error(format!(
                "arguments.action は start または stop を指定してください(受け取った値: {other})"
            )));
        }
    };
    audit_config_action(
        state,
        ctx,
        action,
        "collection",
        None,
        Some(collection_status_json(&status)),
    )
    .await;
    Ok(tool_ok(collection_status_json(&status)))
}

// --- 21. set_write_control ---------------------------------------------------

async fn tool_set_write_control(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let enabled = arguments
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| RpcError::invalid_params("arguments.enabled (boolean) is required"))?;

    // `crate::rest::write_control_set`と同じ扱い（#340・#433）: 停止・再開の
    // 本体は `WriteControl::set_enabled_detached`（DB と状態ファイルの 2 か所に保存。
    // `crate::write_control` のモジュール doc 参照）。停止はライブフラグを
    // 必ず即座に落とし、どちらか一方に保存できれば成功（片方の失敗は
    // `persistenceWarning` に出す）。再開は両方に保存できたときだけ有効にする。
    // REST と同じく別タスクで最後まで走らせ、監査もその中で行う（接続が
    // 切れてこの future が捨てられても、停止・再開と監査を途中で止めない。
    // `crate::write_control` のモジュール doc「呼び出し側が future を捨てても」）。
    let action = if enabled { "enable" } else { "disable" };
    let follow_up = {
        let audit = state.audit.clone();
        let key_name = ctx.actor_label();
        move |change: WriteControlChange| async move {
            audit_write_control_outcome(&audit, &key_name, action, &change).await;
        }
    };
    let change = state
        .write_control
        .set_enabled_detached(
            state.manager.detached(),
            &state.manager.pool(),
            enabled,
            Some(ctx.actor_label().as_str()),
            follow_up,
        )
        .await;

    if !change.succeeded() {
        return Ok(tool_error(change.warning().unwrap_or_default()));
    }

    Ok(tool_ok(json!({
        "writeEnabled": state.write_control.is_enabled(),
        "persistenceWarning": change.warning(),
    })))
}

/// [`tool_set_write_control`] の監査行。[`WriteControl::set_enabled_detached`]
/// の `follow_up` として、停止・再開と同じ別タスクの中で呼ぶ。成功は
/// [`audit_config_action`] と同じ形（`result: "ok"`）、失敗は `result:
/// "failed"`（`crate::rest::record_write_control_failure` と同じ形）。actor は
/// API キーの表記（`name（prefix）`）、`actor_role` は `"api_key"`、`origin` は `"mcp"`。
async fn audit_write_control_outcome(
    audit: &AuditLogService,
    key_name: &str,
    action: &str,
    change: &WriteControlChange,
) {
    let detail = crate::rest::write_control_audit_detail(change);
    audit
        .record(AuditEntry {
            actor_username: Some(key_name),
            actor_role: Some("api_key"),
            actor_id: None,
            actor_uid: None,
            actor_kind: Some(API_KEY_ACTOR_KIND),
            action,
            resource: "write_control",
            entity_id: Some("1"),
            detail: Some(detail),
            origin: "mcp",
            result: if change.succeeded() { "ok" } else { "failed" },
        })
        .await;
}

// --- T21 S2-b: 構成補助ツール（設定 get/set） ------------------------------
//
// `get_grpc_settings`/`get_mqtt_settings`/`get_retention`/
// `set_grpc_settings`/`set_mqtt_settings`/`set_retention`は
// `crate::settings::SettingsService`のキーバリュー設定を直接読み書きする -
// 接続/グループ/タグ系ツールと違いレジストリ mutation ではないため、
// pending queue（`compute_pending_base_fingerprint`/`create_pending`）も
// `preflight_transaction`/`commit_catalog_and_notify`も一切通らない
// （[`tool_set_collection`]のdoc comment「T21 S2-a」節と同じ理由）。
// REST の `crate::rest::grpc_settings_put`/`mqtt_settings_put`/
// `store_settings_put`と全く同じ request/response 型・入力検証を再利用し
// （二重実装しない、このモジュールの doc comment「§3.7」節と同じ規律）、
// gRPC/MQTT は対応する `apply`（`GrpcServer::apply`/`MqttPublisher::apply`）
// を呼んで即時適用する（retention はデータストアの保持方針を**保存する
// だけ** - `crate::rest::store_settings_put`のdoc comment参照、実際の
// 剪定は次回の周期タスク/起動時に自然に効く）。get 系は監査しない
// （[`require_admin_scope`]のdoc comment「ゲート拒否は監査しない」と同じ
// 「読み取り専用ルートは監査しない」規律、`crate::audit`のモジュール doc
// comment参照）。可逆操作のため confirm は不要。

// --- 22. get_grpc_settings ---------------------------------------------------

async fn tool_get_grpc_settings(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    match state.settings.grpc_config().await {
        Ok(config) => tool_ok(json!(GrpcSettingsBody::from(config))),
        Err(err) => tool_error(format!("gRPC 設定の取得に失敗しました: {err}")),
    }
}

// --- 23. get_mqtt_settings ---------------------------------------------------

async fn tool_get_mqtt_settings(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    match state.settings.mqtt_config().await {
        Ok(config) => tool_ok(json!(MqttSettingsResponse::from(config))),
        Err(err) => tool_error(format!("MQTT 設定の取得に失敗しました: {err}")),
    }
}

// --- 24. get_retention --------------------------------------------------------

async fn tool_get_retention(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    match state.settings.store_config().await {
        Ok(config) => tool_ok(json!(StoreSettingsResponse::from(config))),
        Err(err) => tool_error(format!("データストア保持設定の取得に失敗しました: {err}")),
    }
}

// --- 25. set_grpc_settings ----------------------------------------------------

/// `crate::rest::grpc_settings_put`（admin REST）と同じ検証・保存・即時適用
/// フロー。`bind`省略時は現在値を維持する（`GrpcSettingsBody::bind`の
/// doc comment参照 - REST と同じ「既存値を読んでフォールバック」）。
async fn tool_set_grpc_settings(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let body: GrpcSettingsBody = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("gRPC 設定の入力が不正です: {err}")))?;

    let field_errors = validate_grpc_settings_body(&body);
    if !field_errors.is_empty() {
        return Ok(field_errors_tool_error(field_errors));
    }

    let existing = match state.settings.grpc_config().await {
        Ok(existing) => existing,
        Err(err) => {
            return Ok(tool_error(format!(
                "既存の gRPC 設定の取得に失敗しました: {err}"
            )))
        }
    };
    let bind = body.bind.clone().unwrap_or(existing.bind);
    let config = crate::settings::GrpcSettings {
        enabled: body.enabled,
        bind,
        port: body.port,
    };
    if let Err(err) = state.settings.set_grpc_config(&config).await {
        return Ok(tool_error(format!("gRPC 設定の保存に失敗しました: {err}")));
    }
    // 実装指示「保存で即時適用」- REST の `grpc_settings_put`と同じ
    // `GrpcServer::apply`呼び出し。
    state.grpc_server.apply(&config).await;

    audit_config_action(
        state,
        ctx,
        "update",
        "grpc_settings",
        None,
        Some(json!({ "enabled": config.enabled, "bind": config.bind, "port": config.port })),
    )
    .await;
    Ok(tool_ok(json!(GrpcSettingsBody::from(config))))
}

// --- 26. set_mqtt_settings ----------------------------------------------------

/// `crate::rest::mqtt_settings_put`（admin REST）と同じ検証・保存・即時適用
/// フロー。`password`は空文字/省略で現在値を維持する
/// （`MqttSettingsRequest::password`のdoc comment参照 - REST と同じ
/// 「既存値を読んでフォールバック」）。応答は`MqttSettingsResponse`を
/// 再利用するため`password`は返らない（[`tool_get_mqtt_settings`]と同じ
/// マスキング）。
async fn tool_set_mqtt_settings(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let body: MqttSettingsRequest = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("MQTT 設定の入力が不正です: {err}")))?;

    let field_errors = validate_mqtt_settings_request(&body);
    if !field_errors.is_empty() {
        return Ok(field_errors_tool_error(field_errors));
    }

    let existing = match state.settings.mqtt_config().await {
        Ok(existing) => existing,
        Err(err) => {
            return Ok(tool_error(format!(
                "既存の MQTT 設定の取得に失敗しました: {err}"
            )))
        }
    };
    let password = match body.password.as_deref() {
        Some(value) if !value.is_empty() => Some(value.to_string()),
        _ => existing.password,
    };
    let config = MqttSettings {
        enabled: body.enabled,
        host: body.host,
        port: body.port,
        client_id: body.client_id,
        username: body.username.filter(|value| !value.is_empty()),
        password,
        prefix: body.prefix,
        qos: body.qos,
        min_interval_ms: body.min_interval_ms,
    };
    if let Err(err) = state.settings.set_mqtt_config(&config).await {
        return Ok(tool_error(format!("MQTT 設定の保存に失敗しました: {err}")));
    }
    // 実装指示「保存で即時適用」- REST の `mqtt_settings_put`と同じ
    // `MqttPublisher::apply`呼び出し（既存の`status.mqtt`を共有インスタンス
    // として使う - このモジュールの doc comment「呼び出し元は...同じ
    // インスタンスを渡すこと」と同じ規律）。
    state.status.mqtt.apply(&config).await;

    audit_config_action(
        state,
        ctx,
        "update",
        "mqtt_settings",
        None,
        Some(json!({ "enabled": config.enabled })),
    )
    .await;
    Ok(tool_ok(json!(MqttSettingsResponse::from(config))))
}

// --- 27. set_retention ---------------------------------------------------------

/// `crate::rest::store_settings_put`（admin REST）と同じ検証・保存フロー。
/// `retentionDays`を省略/`null`にすると無制限になる（REST と同じ規約 -
/// `StoreSettingsRequest`は「既存値へフォールバック」しない唯一の設定
/// リクエストで、省略はそのまま無制限を意味する）。REST と同じく保存する
/// だけで、`banto_tstore::prune_files`/`plan_prune`は一切呼ばない
/// （`crate::rest::store_settings_put`のdoc comment「2026-09-03 オーナー
/// 決定1」参照 - 次回の24h周期タスク/起動時に自然に効く）。
async fn tool_set_retention(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let body: StoreSettingsRequest = serde_json::from_value(arguments).map_err(|err| {
        RpcError::invalid_params(format!("データストア保持設定の入力が不正です: {err}"))
    })?;

    let field_errors = validate_store_settings_request(&body);
    if !field_errors.is_empty() {
        return Ok(field_errors_tool_error(field_errors));
    }

    let existing = match state.settings.store_config().await {
        Ok(existing) => existing,
        Err(err) => {
            return Ok(tool_error(format!(
                "既存のデータストア保持設定の取得に失敗しました: {err}"
            )))
        }
    };
    let config = StoreSettings {
        data_dir: existing.data_dir,
        retention_days: body.retention_days,
    };
    if let Err(err) = state.settings.set_store_config(&config).await {
        return Ok(tool_error(format!(
            "データストア保持設定の保存に失敗しました: {err}"
        )));
    }

    audit_config_action(
        state,
        ctx,
        "update",
        "store_settings",
        None,
        Some(json!({ "retentionDays": config.retention_days })),
    )
    .await;
    Ok(tool_ok(json!(StoreSettingsResponse::from(config))))
}

// ---------------------------------------------------------------------------
// T21 S3（docs/hub/banto-hub-t21-design.md、構成補助 MCP の最終スライス）:
// API キー発行/一覧/失効・ロックダウン。ここまでの構成 CRUD/設定ツールと
// 同じ `admin` スコープ必須＋監査規律（[`audit_config_action`]）だが、
// mutation 本体は `crate::api_keys::ApiKeysService`/
// `crate::local_admin::LocalAdminService` を直接叩くランタイム制御
// （[`tool_set_collection`]/[`tool_set_grpc_settings`]等と同じ「レジストリ
// mutation ではないので pending queue/preflight/commit_catalog は通らない」
// 性質）。`create_api_key`は無制限 - admin を含む任意スコープの発行を
// 制限しない（オーナー決定: 発行できるキーの権限に上限を設けない）。
// `revoke_api_key`/`lock_down`は不可逆操作のため confirm 必須（delete 系
// ツールと同じ規律、[`tool_delete_connection`]参照）。
// ---------------------------------------------------------------------------

// --- 28. create_api_key -------------------------------------------------------

/// `crate::rest::api_keys_create`（admin REST）と同じ検証・発行フロー -
/// `expiresAt`の「現在時刻より未来」検証も REST と同じ場所（呼び出し側）で
/// 行う（`ApiKeysService::issue`自体は再検証しない、`crate::rest`の
/// `api_keys_create`のdoc comment参照）。スコープの検証（構文・空配列）は
/// `issue`内部の`validate_scopes`が行う - `admin`を含め、どのスコープも
/// 制限なく発行できる（オーナー決定: 発行できるキーの権限に上限を設けない）。
async fn tool_create_api_key(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let body: CreateApiKeyRequest = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("API キーの入力が不正です: {err}")))?;

    if let Some(expires_at) = body.expires_at {
        let now_ms = state.manager.clock().now_ms();
        if expires_at <= now_ms {
            return Ok(tool_error(
                "expiresAt: 有効期限は現在時刻より後の日時を指定してください。",
            ));
        }
    }

    let issued = match state
        .api_keys
        .issue(&body.name, body.scopes, body.expires_at)
        .await
    {
        Ok(issued) => issued,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };

    // §3.7と同じ規律: 監査 detail にキー平文・ハッシュを含めない
    // （`crate::rest::api_keys_create`のdoc comment参照）。
    audit_config_action(
        state,
        ctx,
        "create",
        "api_keys",
        Some(&issued.id.to_string()),
        Some(json!({
            "name": issued.name,
            "scopes": issued.scopes,
                "mode":crate::api_keys::ApiKeyMode::Published,
            "expiresAt": body.expires_at,
        })),
    )
    .await;
    Ok(tool_ok(json!(IssuedApiKeyResponse::from(issued))))
}

// --- 29. list_api_keys --------------------------------------------------------

/// `crate::rest::api_keys_list`（admin REST）と同じ一覧 - `ApiKeySummary`が
/// 既に`key_hash`/平文キーを含まない（読み取り専用のため監査しない、
/// [`require_admin_scope`]のdoc comment「ゲート拒否は監査しない」と同じ
/// 「読み取り専用ルートは監査しない」規律）。
///
/// R2a-2b（docs/hub/banto-hub-ingest-design.md §5「キーの一覧」）: REST の一覧と
/// 同じ各行に `ingestTargets`（[`ingest_targets`]）を足す。`scopes` の文字列は
/// そのまま返す（変えない）。`ingest:` のスコープを持つキーがあるときだけ
/// 接続の一覧を 1 回読み、読めなければキーの一覧は返したまま各行を
/// `state: "unknown"` にする（「削除済み」と取り違えない）。
async fn tool_list_api_keys(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    let keys = match state.api_keys.list().await {
        Ok(keys) => keys,
        Err(err) => return tool_error(format!("API キー一覧の取得に失敗しました: {err}")),
    };
    let needs_connections = keys
        .iter()
        .any(|key| key.scopes.iter().any(|s| parse_ingest_scope(s).is_some()));
    let connections: Option<HashMap<i64, (String, String)>> = if needs_connections {
        state
            .plc_connections
            .list(ListParams::default())
            .await
            .ok()
            .map(|result| {
                result
                    .rows
                    .into_iter()
                    .map(|c| (c.id, (c.name, c.protocol)))
                    .collect()
            })
    } else {
        Some(HashMap::new())
    };
    let rows: Vec<Value> = keys
        .into_iter()
        .map(|key| {
            let targets = ingest_targets(&key.scopes, connections.as_ref());
            let mut row = json!(key);
            if let Value::Object(map) = &mut row {
                map.insert("ingestTargets".to_string(), Value::Array(targets));
            }
            row
        })
        .collect();
    tool_ok(json!({ "apiKeys": rows }))
}

/// R2a-2b: キーの `ingest:#{id}` のスコープを、接続の一覧（id → (名前,
/// プロトコル)）から引いた表示に直す（docs/hub/banto-hub-ingest-design.md §5
/// 「キーの一覧」）。画面の `apiKeyScopes.ts` の `describeApiKeyScope` と同じ
/// 文言・同じ場合分け:
///
/// - `present`: 「取り込み: Bridge1（#12）」（今の名前。改名に追従する）。
/// - `notPush`: 接続はあるがプロトコルが `push` でない。そのキーは送れない。
/// - `deleted`: 接続が無い。「取り込み: （削除済み #12）」。id は再利用されない
///   （設計 §5.1）ので、そのキーは二度と送れない（fail-closed）。
/// - `unknown`: 接続の一覧を読めなかった（`connections` が `None`）。削除済みと
///   は言わない。
///
/// `ingest:` 以外のスコープは含めない（空の配列もありうる）。
fn ingest_targets(
    scopes: &[String],
    connections: Option<&HashMap<i64, (String, String)>>,
) -> Vec<Value> {
    scopes
        .iter()
        .filter_map(|scope| parse_ingest_scope(scope).map(|id| (scope, id)))
        .map(|(scope, id)| {
            let (state, name, label) = match connections {
                None => (
                    "unknown",
                    None,
                    format!("取り込み: #{id}（接続の一覧を読めませんでした）"),
                ),
                Some(map) => match map.get(&id) {
                    None => ("deleted", None, format!("取り込み: （削除済み #{id}）")),
                    Some((name, protocol)) if protocol == banto_tags::PUSH_PROTOCOL => (
                        "present",
                        Some(name.clone()),
                        format!("取り込み: {name}（#{id}）"),
                    ),
                    Some((name, _)) => (
                        "notPush",
                        Some(name.clone()),
                        format!("取り込み: {name}（#{id}、push 接続ではありません）"),
                    ),
                },
            };
            json!({
                "scope": scope,
                "connectionId": id,
                "connectionName": name,
                "state": state,
                "label": label,
            })
        })
        .collect()
}

// --- 30. revoke_api_key -------------------------------------------------------

/// `crate::rest::api_keys_revoke`（admin REST）と同じ失効フロー。不可逆
/// 操作のため`arguments.confirm == true`を要求する（設計「delete 系は
/// confirm 必須」と同じ規律 - 失効は取消不可で、呼び出しに使っている
/// キー自身を失効すると締め出されうる）。拒否した場合は mutation に
/// 一切触れない（監査もしない、[`tool_delete_connection`]と同じ規律）。
async fn tool_revoke_api_key(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let confirmed = arguments.get("confirm").and_then(Value::as_bool) == Some(true);
    if !confirmed {
        return Ok(tool_error(
            "confirm_required: 失効は不可逆操作です。arguments.confirm:true を指定してください。",
        ));
    }

    // 接続が切れても、失効の後の OPC UA の切断と監査まで進める（REST と同じ）。
    let (task_state, task_ctx) = (state.clone(), ctx.clone());
    let Some(task) = state.manager.detached().spawn(async move {
        let (state, ctx) = (&task_state, &task_ctx);
        crate::rest::revoke_and_cut(&state.api_keys, &state.manager, id, |detail| async move {
            audit_config_action(
                state,
                ctx,
                "revoke",
                "api_keys",
                Some(&id.to_string()),
                detail,
            )
            .await;
        })
        .await
    }) else {
        return Ok(tool_error("Hub を終了しているため、失効していません"));
    };
    match task.await {
        Ok(Ok(revoked)) => Ok(tool_ok(json!(revoked))),
        Ok(Err(err)) => Ok(banto_error_tool_error(&err)),
        Err(err) => Ok(tool_error(format!(
            "失効の処理が異常終了しました。キーの一覧で確かめてください: {err}"
        ))),
    }
}

// --- 31. lock_down -------------------------------------------------------------

/// `crate::rest::local_admin_lock_down`（admin REST）と同じ遷移
/// （`LocalAdminService::lock_down`、既にロックダウン済みなら何もせず
/// 成功する冪等な操作）。不可逆操作のため`arguments.confirm == true`を
/// 要求する（設計「delete 系は confirm 必須」と同じ規律、
/// [`tool_delete_connection`]参照）。ロックダウン後は`write_tag_value`/
/// `write_recipe`がアドバイザリのみになる - このモジュールの doc comment
/// 「ロックダウン連動の安全ポリシー」参照。構成補助ツール自体はロック
/// ダウンの前後を問わず admin スコープがあれば引き続き使える（有効化
/// ガードは元々不採用、[`require_admin_scope`]周辺のdoc comment参照）。
async fn tool_lock_down(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let confirmed = arguments.get("confirm").and_then(Value::as_bool) == Some(true);
    if !confirmed {
        return Ok(tool_error(
            "confirm_required: ロックダウンは不可逆操作です。arguments.confirm:true を指定してください。",
        ));
    }

    // ADR-0017 §5: `lock_down` は保存の直後にローカル管理 grant のトークンを失効させる。
    // 件数は REST（`local_admin_lock_down`）と同じく監査の detail に残す。
    let revoked = match state.local_admin_service.lock_down().await {
        Ok(revoked) => revoked,
        Err(err) => return Ok(banto_error_tool_error(&err)),
    };
    audit_config_action(
        state,
        ctx,
        "lock_down",
        "local_admin",
        Some("1"),
        Some(json!({ "revokedGrants": revoked })),
    )
    .await;
    Ok(tool_ok(json!({ "lockedDown": true })))
}

// ---------------------------------------------------------------------------
// 外部 DB 連携 S4（docs/hub/banto-hub-external-db-design.md §5.2）: DB Sink の
// Hub 側構成補助ツール。他の構成 CRUD ツール（[`tool_create_connection`]等）
// と同じゲート（admin スコープ必須）・同じ監査（[`audit_config_action`]、
// resource は`"sink_groups"`）だが、**pending queue には載らない**
// （`crate::rest::sink_groups_router`のdoc comment参照 - sink group は PLC
// 収集パイプラインに一切関わらないため常に即時適用。`compute_pending_base_fingerprint`
// も`commit_catalog_and_notify`も呼ばない - 変更後は
// `state.events.send(ServerEvent::ResourceChanged { resource: "sink_groups"
// })`を送るだけで、REST の`sink_groups_router`と全く同じ伝搬経路を使う）。
// ---------------------------------------------------------------------------

/// [`tool_update_sink_group`]の必須キー一覧 - `SinkGroupInput`のwireフィールド
/// （camelCase）全部 + `id`。inputSchema の`update_sink_group.required`と
/// 同期させること（[`UPDATE_CONNECTION_REQUIRED_FIELDS`]と同じ規約）。
const UPDATE_SINK_GROUP_REQUIRED_FIELDS: [&str; 9] = [
    "id",
    "name",
    "dbConnectionId",
    "mode",
    "intervalMs",
    "tableName",
    "storeBad",
    "enabled",
    "tagIds",
];

async fn tool_list_sink_groups(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    match state.sink_groups.list().await {
        Ok(groups) => tool_ok(json!({ "groups": groups })),
        Err(err) => tool_error(format!("sink group 一覧の取得に失敗しました: {err}")),
    }
}

async fn tool_get_sink_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;

    match state.sink_groups.get(id).await {
        Ok(group) => Ok(tool_ok(json!({ "group": group }))),
        Err(err) => Ok(tool_error(format!(
            "sink group の取得に失敗しました: {err}"
        ))),
    }
}

/// `crate::rest::sink_groups_create`（admin REST）と全く同じ mutation
/// フロー - [`tool_create_connection`]と違い pending queue 分岐が無い
/// （このセクション冒頭のdoc comment参照）。
async fn tool_create_sink_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let input: SinkGroupInput = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("sink group の入力が不正です: {err}")))?;

    match state.sink_groups.create(input).await {
        Ok(created) => {
            audit_config_action(
                state,
                ctx,
                "create",
                "sink_groups",
                Some(&created.id.to_string()),
                Some(json!({ "name": created.name, "enabled": created.enabled })),
            )
            .await;
            let _ = state.events.send(ServerEvent::ResourceChanged {
                resource: "sink_groups".to_string(),
            });
            Ok(tool_ok(json!({ "created": created })))
        }
        Err(err) => Ok(banto_error_tool_error(&err)),
    }
}

/// `crate::rest::sink_groups_update`（admin REST）と全く同じ mutation
/// フロー - [`tool_update_connection`]と同型（`require_all_fields`で全項目
/// 必須を強制する点も同じ）。
async fn tool_update_sink_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    if let Some(err) = require_all_fields(&arguments, &UPDATE_SINK_GROUP_REQUIRED_FIELDS) {
        return Ok(err);
    }
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let input: SinkGroupInput = serde_json::from_value(arguments)
        .map_err(|err| RpcError::invalid_params(format!("sink group の入力が不正です: {err}")))?;

    match state.sink_groups.update(id, input).await {
        Ok(updated) => {
            audit_config_action(
                state,
                ctx,
                "update",
                "sink_groups",
                Some(&id.to_string()),
                Some(json!({ "name": updated.name, "enabled": updated.enabled })),
            )
            .await;
            let _ = state.events.send(ServerEvent::ResourceChanged {
                resource: "sink_groups".to_string(),
            });
            Ok(tool_ok(json!({ "updated": updated })))
        }
        Err(err) => Ok(banto_error_tool_error(&err)),
    }
}

/// `crate::rest::sink_groups_delete`（admin REST）と全く同じ mutation
/// フロー - [`tool_delete_group`]と同型。不可逆操作のため
/// `arguments.confirm == true`を要求する。
async fn tool_delete_sink_group(
    state: &McpState,
    ctx: &ApiKeyContext,
    arguments: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let arguments = arguments.ok_or_else(|| RpcError::invalid_params("arguments is required"))?;
    let id = arguments
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| RpcError::invalid_params("arguments.id (integer) is required"))?;
    let confirmed = arguments.get("confirm").and_then(Value::as_bool) == Some(true);
    if !confirmed {
        return Ok(tool_error(
            "confirm_required: 削除は不可逆操作です。arguments.confirm:true を指定してください。",
        ));
    }

    match state.sink_groups.delete(id).await {
        Ok(()) => {
            audit_config_action(
                state,
                ctx,
                "delete",
                "sink_groups",
                Some(&id.to_string()),
                None,
            )
            .await;
            let _ = state.events.send(ServerEvent::ResourceChanged {
                resource: "sink_groups".to_string(),
            });
            Ok(tool_ok(json!({ "deleted": true })))
        }
        Err(err) => Ok(banto_error_tool_error(&err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn connections() -> HashMap<i64, (String, String)> {
        HashMap::from([
            (12, ("Bridge1".to_string(), "push".to_string())),
            (3, ("line1".to_string(), "slmp".to_string())),
        ])
    }

    /// R2a-2b: `ingest:#{id}` の一覧の表示（今の名前・削除済み・push でない・
    /// 一覧を読めなかった）。他のスコープは出さない。
    #[test]
    fn ingest_targets_resolve_names_and_mark_deleted_connections() {
        let map = connections();
        let targets = ingest_targets(
            &scopes(&["read", "ingest:#12", "ingest:#99", "ingest:#3", "admin"]),
            Some(&map),
        );
        assert_eq!(
            targets,
            vec![
                json!({ "scope": "ingest:#12", "connectionId": 12, "connectionName": "Bridge1",
                        "state": "present", "label": "取り込み: Bridge1（#12）" }),
                json!({ "scope": "ingest:#99", "connectionId": 99, "connectionName": null,
                        "state": "deleted", "label": "取り込み: （削除済み #99）" }),
                json!({ "scope": "ingest:#3", "connectionId": 3, "connectionName": "line1",
                        "state": "notPush",
                        "label": "取り込み: line1（#3、push 接続ではありません）" }),
            ]
        );
    }

    #[test]
    fn ingest_targets_do_not_claim_deleted_when_connections_could_not_be_read() {
        let targets = ingest_targets(&scopes(&["ingest:#12"]), None);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0]["state"], "unknown");
        assert_eq!(targets[0]["connectionName"], Value::Null);
        assert_eq!(
            targets[0]["label"],
            "取り込み: #12（接続の一覧を読めませんでした）"
        );
    }

    #[test]
    fn ingest_targets_are_empty_for_keys_without_ingest_scopes() {
        let map = connections();
        assert!(ingest_targets(&scopes(&["read", "write:a.b.c", "admin"]), Some(&map)).is_empty());
        assert!(ingest_targets(&[], None).is_empty());
    }
}
