//! OpenAPI 自動生成（`ApiDoc`・`GET /api/v1/openapi.json`・Swagger UI の `openapi_router`）。
//!
//! `rest.rs` から中身を変えずに移したもの（docs/hub/driver/banto-hub-driver-refactor-plan.md §8.1、
//! P0-1 の手順 8）。`ApiDoc` の `paths(...)`・`schemas(...)` が参照するハンドラ・応答型と、
//! utoipa が生成する `__path_<fn>` は親の `rest.rs` が `rest/{tag_space,admin_status,write}.rs`
//! から取り込んでおり、ここでは `use super::{...}` で名前解決する（derive の本文は無変更）。

use super::{
    __path_v1_events, __path_v1_status, __path_v1_tags, __path_v1_value_read_now,
    __path_v1_value_single, __path_v1_values, __path_v1_values_read_together,
    __path_v1_write_value, __path_v1_write_values_batch, __path_v1_write_values_sequence,
    __path_v1_write_values_together, get, BatchWriteEntryRequest, BatchWriteEntryResponse,
    BatchWriteValueRequest, BatchWriteValuesResponse, CatalogResponse, CatalogTagEntry, Config,
    ConnectionStatusEntry, EventEntry, EventsResponse, GrpcStatusEntry, Json, MqttStatusEntry,
    OpenApi, ReadNowResponse, ReadTogetherRequest, ReadTogetherResponse, ReadTogetherValue, Router,
    SequenceEntryResponse, SequenceTagValue, SingleValueResponse, State, StatusResponse, SwaggerUi,
    TagEntry, TogetherEntryResponse, ValueEntry, ValuesResponse, WriteSequenceRequest,
    WriteSequenceResponse, WriteTogetherRequest, WriteTogetherResponse, WriteValueRequest,
    WriteValueResponse,
};
use super::{
    config_bundle, datasets, db_commands, db_resources, opcua_certificates, opcua_connections,
    word_block_admin,
};
// #1253: 下のログのパネルの取得の口（GET /api/log-feed、画面のセッションだけ）。
use super::{
    __path_log_feed, ConnectionLogEntry, LogFeedEntry, LogFeedResponse, OperationLogEntry,
    WriteLogEntry,
};
// R2a-2c（docs/hub/banto-hub-ingest-design.md §6.2）: 取り込み口の REST の送信口。
use crate::ingest::rest::{__path_v1_ingest_values, IngestRejectedItem, IngestValuesResponse};
use crate::ingest::validate::IngestValuesMessage;
use crate::ingest::IngestItem;
// #1502 段 1b: 生存信号の状態の一覧（GET /api/heartbeats）。
use super::heartbeats::{__path_heartbeats_list, HeartbeatEntry};
use crate::heartbeat::{HeartbeatFailure, HeartbeatWriter};
// H2（tyaro/banto-industrial#1053）: PLC の時計合わせの管理系 REST（3 本）。
use super::clock_sync::{
    __path_clock_sync_get, __path_clock_sync_post, __path_clock_sync_put, __path_plc_clock_get,
};
// H3: PLC の時計の読取り（GET /api/plc-connections/{id}/clock）。
use crate::clock_read::{ClockReadResult, ClockReadView, ClockReading};
use crate::clock_sync::{
    ClockResult, ClockSchedule, ClockSyncHold, ClockSyncHoldTarget, ClockSyncRecord,
    ClockSyncSettings, ClockSyncUpdate, ClockSyncView, ClockTrigger,
};

// --- OpenAPI 自動生成（設計 §5.1・§10-6、2026-08-04 決定） ------------------
//
// catalog（`/api/v1/tags`）はクライアントとの互換性契約（設計 §4.1）なので、
// コードとスキーマを単一ソース化する目的で utoipa を採用した。
// `ApiDoc::openapi()` は上の各ハンドラの `#[utoipa::path]` とこのファイルの
// 各応答型の `ToSchema` から機械的に構築される - ハンドラのシグネチャや
// 応答型を変えれば `/api/v1/openapi.json` も自動で追従する。

#[derive(OpenApi)]
#[openapi(
    info(
        title = "banto-hub タグ空間 API",
        version = "v1",
        description = "banto-hub の /api/v1/* API（docs/hub/tag-server-design.md §5.1）。catalog（/api/v1/tags）はクライアントとの互換性契約である（§4.1）: 外部名・安定 ID・revision を用いたバインディングを前提に、フィールド名や JSON 形はこのスキーマとコードが常に一致するよう utoipa で自動生成している。API キーには REST で公開されたグループだけが見える。新方式（published）は追加権限なしで公開タグを読め、Hub の書込み受付、タグの書込み可否、書込み先の照合などの共通条件を満たすと書き込める。旧方式（legacy）はさらに読取りに read または read:{対象}、書込みに write:{外部名} のスコープが必要。取り込み（POST /api/v1/ingest/{id}/values、docs/hub/banto-hub-ingest-design.md §6.2）は push 接続へ値を送る口で、ingest:#{id} スコープの API キー限定。PLC の時計合わせ（/api/plc-connections/{id}/clock-sync、H2）と時計の読取り（/api/plc-connections/{id}/clock、H3）は管理系の REST で、editor のセッションと X-Banto-Client ヘッダが要る。下のログのパネルの取得の口（GET /api/log-feed、#1253）は画面のセッションと X-Banto-Client ヘッダが要り、API キーでは使えない。管理者未満には接続の行だけを返す。生存信号の状態の一覧（GET /api/heartbeats、#1502）は admin のセッションか API キーで読め、API キーには REST で公開された生存信号のタグが見える。旧方式では write:{外部名} のスコープも必要。"
    ),
    paths(
        datasets::list_datasets,
        datasets::dataset_schema,
        datasets::dataset_rows,
        db_commands::list_commands,
        db_commands::command_schema,
        db_commands::command_execute,
        db_resources::command_status,
        db_resources::set_command_acceptance,
        db_resources::open_investigation,
        db_resources::close_investigation,
        db_resources::list,
        db_resources::get_resource,
        db_resources::create,
        db_resources::update,
        db_resources::validate,
        db_resources::activate,
        db_resources::disable,
        db_resources::delete,
        db_resources::keys,
        db_resources::issue,
        db_resources::revoke,
        config_bundle::preview,
        config_bundle::correction,
        word_block_admin::list,
        word_block_admin::create,
        word_block_admin::remove,
        opcua_certificates::list,
        opcua_certificates::own,
        opcua_certificates::import,
        opcua_certificates::trust,
        opcua_certificates::reject,
        opcua_certificates::remove,
        opcua_certificates::regenerate_own,
        opcua_connections::list,
        v1_tags,
        v1_values,
        v1_value_single,
        v1_value_read_now,
        v1_values_read_together,
        v1_write_value,
        v1_write_values_batch,
        v1_write_values_sequence,
        v1_write_values_together,
        v1_status,
        v1_events,
        v1_ingest_values,
        clock_sync_get,
        clock_sync_put,
        clock_sync_post,
        plc_clock_get,
        log_feed,
        heartbeats_list,
    ),
    modifiers(&DatasetSecurity),
    components(schemas(
        HeartbeatEntry,
        HeartbeatWriter,
        HeartbeatFailure,
        TagEntry,
        CatalogResponse,
        CatalogTagEntry,
        ValueEntry,
        SingleValueResponse,
        ReadNowResponse,
        ReadTogetherRequest,
        ReadTogetherResponse,
        ReadTogetherValue,
        ValuesResponse,
        ConnectionStatusEntry,
        MqttStatusEntry,
        GrpcStatusEntry,
        StatusResponse,
        EventEntry,
        EventsResponse,
        WriteValueRequest,
        WriteValueResponse,
        BatchWriteEntryRequest,
        BatchWriteValueRequest,
        BatchWriteEntryResponse,
        BatchWriteValuesResponse,
        WriteSequenceRequest,
        SequenceTagValue,
        WriteSequenceResponse,
        SequenceEntryResponse,
        WriteTogetherRequest,
        WriteTogetherResponse,
        TogetherEntryResponse,
        IngestValuesMessage,
        IngestItem,
        IngestValuesResponse,
        IngestRejectedItem,
        ClockSchedule,
        ClockSyncSettings,
        ClockSyncUpdate,
        ClockTrigger,
        ClockResult,
        ClockSyncRecord,
        ClockSyncHold,
        ClockSyncHoldTarget,
        ClockSyncView,
        ClockReadResult,
        ClockReading,
        ClockReadView,
        LogFeedResponse,
        LogFeedEntry,
        ConnectionLogEntry,
        WriteLogEntry,
        OperationLogEntry,
    ))
)]
pub(super) struct ApiDoc;

struct DatasetSecurity;

impl utoipa::Modify for DatasetSecurity {
    fn modify(&self, api: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
        api.components.get_or_insert_default().add_security_scheme(
            "dbKey",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
    }
}

/// `GET /api/v1/openapi.json` - **認証不要**（T0-2 実装指示: 「このエンド
/// ポイント自体は認証不要でよい」）。判断理由: OpenAPI スキーマはフィールド
/// 名・型・パスの一覧であって値そのものではなく、秘匿すべき情報を含まない。
/// 逆に、スキーマを見るために API キーを要求すると「まずキーを発行して
/// もらわないとどんな API か分からない」という鶏卵になり、外部連携の
/// 導入コストを不必要に上げる。
///
/// T16-2 第三スライス（docs/hub/banto-hub-t16-design.md §5 既知の gap）: 応答
/// している Hub インスタンス自身の profile-id を`info.x-banto-hub-profile-id`
/// 拡張フィールドとして埋め込む。`crate::http_hub_health::HttpHubHealthProbe`
/// が「lock ファイルの置き場所」だけでなく「ワイヤ応答そのもの」から
/// profile-id を確認できるようにするための唯一の情報源 - utoipa の
/// `#[openapi(info(...))]` は任意拡張フィールドを直接生成できないため、
/// `ApiDoc::openapi()`が生成した`serde_json::Value`へ後から差し込む
/// （実装指示どおり、utoipa の`Extensions` API とは戦わない最小実装）。
async fn openapi_json(State(state): State<OpenApiState>) -> Json<serde_json::Value> {
    let mut value = serde_json::to_value(ApiDoc::openapi()).expect("openapi serialize");
    value["info"]["x-banto-hub-profile-id"] = serde_json::json!(state.profile_id);
    Json(value)
}

/// [`openapi_json`]専用の状態 - この Hub インスタンスが実際に使っている
/// profile-id（`crate::profile_paths`参照）だけを持つ。`HubRuntime::start`
/// （`crate::runtime`）が`HubConfig::profile_id`をそのまま渡す。
#[derive(Clone)]
struct OpenApiState {
    profile_id: String,
}

/// `GET /api/v1/openapi.json` と `GET /api/v1/swagger-ui/*` 専用ルーター -
/// 認証層を一切通さない（`openapi_json`関数の doc comment 参照）。
/// `profile_id`はこの Hub インスタンスが実際に使っている profile-id
/// （呼び出し元 `api_router_with_controller_mode`が
/// `HubConfig::profile_id`をそのまま渡す）。
///
/// ux-plan.md §5 バックログ「OpenAPI の Swagger UI 同梱」（2026-08-12
/// オーナー決定）: `/api/v1/swagger-ui` に Swagger UI 本体（HTML/JS/CSS）を
/// 同梱・マウントする。`openapi.json` 同様**認証不要** - Swagger UI 自体は
/// 静的アセット＋上の `openapi_json` が返すスキーマの閲覧・試打 UI に
/// すぎず、秘匿情報を含まないため（`openapi_json` の doc comment と同じ
/// 判断）。`SwaggerUi::url(...)`は使わない - それだと utoipa-swagger-ui が
/// **別の** `ApiDoc::openapi()`静的スナップショットを新規ルートとして
/// 生成してしまい、上の`openapi_json`（`x-banto-hub-profile-id`埋め込み
/// 済み・状態を持つ）と二重管理になる。代わりに`Config::new([...])`で
/// Swagger UI のフロントエンド JS に「スキーマは`/api/v1/openapi.json`を
/// 見に行け」と教えるだけにし、ルートは1本のまま
/// （`utoipa_swagger_ui::Config::new`は fetch 先 URL の設定のみで、それ自体は
/// ルートを追加しない）。アセットは`vendored` feature
/// （`utoipa-swagger-ui-vendored`、workspace Cargo.toml 参照）でバイナリに
/// 同梱済み - ビルド時・実行時ともに外部ネットワーク（CDN 含む）へ
/// 一切アクセスしない。
pub(super) fn openapi_router(profile_id: String) -> Router {
    Router::new()
        .route("/api/v1/openapi.json", get(openapi_json))
        .merge(SwaggerUi::new("/api/v1/swagger-ui").config(Config::new(["/api/v1/openapi.json"])))
        .with_state(OpenApiState { profile_id })
}
