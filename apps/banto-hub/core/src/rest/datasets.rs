//! #577・#1581: 一覧・レシピ照会の公開 API。HTTP 境界は登録と共通。
use super::db_access::{Input, MAX_RESULT};
use super::{
    get, post, Arc, CollectorManager, Extension, IntoResponse, Json, Path, Response, Router, State,
    StatusCode,
};
use crate::db_resources::{self as db, DatasetError};
use axum::extract::rejection::PathRejection;
use axum::http::header;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use utoipa::ToSchema;

pub(super) fn routes() -> Router<Arc<CollectorManager>> {
    Router::new()
        .route("/api/v1/datasets", get(list_datasets))
        .route("/api/v1/datasets/{name}/schema", get(dataset_schema))
        .route("/api/v1/datasets/{name}/rows", post(dataset_rows))
}

#[derive(Serialize, ToSchema)]
struct DatasetFailure {
    code: String,
}

fn failure(status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(DatasetFailure {
            code: code.to_string(),
        }),
    )
        .into_response()
}

fn error_response(err: DatasetError) -> Response {
    use DatasetError::*;
    let status = match err {
        Unauthorized => StatusCode::UNAUTHORIZED,
        Forbidden => StatusCode::FORBIDDEN,
        ContractChanged | MultipleRows | SchemaChanged => StatusCode::CONFLICT,
        CursorExpired => StatusCode::GONE,
        Invalid | InvalidValue | TooLarge => StatusCode::UNPROCESSABLE_ENTITY,
        Busy | Storage => StatusCode::SERVICE_UNAVAILABLE,
        Timeout => StatusCode::GATEWAY_TIMEOUT,
        Database => StatusCode::BAD_GATEWAY,
    };
    failure(status, err.code())
}

fn response(result: Result<Value, DatasetError>) -> Response {
    let bytes = match result {
        Ok(value) => serde_json::to_vec(&value),
        Err(e) => return error_response(e),
    };
    match bytes {
        Ok(bytes) if bytes.len() <= MAX_RESULT => {
            ([(header::CONTENT_TYPE, "application/json")], bytes).into_response()
        }
        Ok(_) => error_response(DatasetError::TooLarge),
        Err(_) => error_response(DatasetError::Database),
    }
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DatasetEntry {
    name: String,
    contract_version: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DatasetField {
    name: String,
    #[serde(rename = "type")]
    data_type: String,
    nullable: bool,
    max_bytes: Option<u32>,
    precision: Option<u32>,
    scale: Option<u32>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DatasetSchema {
    name: String,
    contract_version: String,
    mode: String,
    max_rows: u32,
    /// 一覧で指定できる追加の絞り込み条件数。
    max_filters: Option<u32>,
    operations: Vec<String>,
    args: Vec<DatasetField>,
    columns: Vec<DatasetField>,
    /// page のみ。公開名による行キー、絞り込み、許可した並べ方（先頭が既定）と件数上限。
    page: Option<db::PageDefinition>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct DatasetFilter {
    column: String,
    #[schema(pattern = "^(eq|lt|lte|gt|gte|isNull|isNotNull)$")]
    op: String,
    /// isNull / isNotNull では省略、その他は公開型の非 NULL 値。
    #[schema(required = false)]
    value: Value,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DatasetRequest {
    contract_version: String,
    #[schema(pattern = "^[A-Za-z0-9_-]{1,128}$")]
    correlation_id: String,
    /// schema の全引数を名前ごとに一度ずつ指定する。
    args: BTreeMap<String, Value>,
    /// page のみ。登録済みの条件を AND で結ぶ。
    #[schema(required = false, max_items = 256)]
    filters: Vec<DatasetFilter>,
    /// page のみ。登録済みの並べ方の一つを指定。省略時は先頭。
    #[schema(required = false, min_items = 1)]
    sort: Vec<db::PageSort>,
    /// page のみ。定義の上限以下。
    #[schema(required = false, minimum = 1, maximum = 500)]
    page_size: u32,
    /// page の続きだけに指定。前ページと同じキー・版・引数・条件・並べ方・件数が必要。
    #[schema(required = false)]
    cursor: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DatasetResult {
    contract_version: String,
    #[schema(max_items = 500)]
    rows: Vec<BTreeMap<String, Value>>,
    /// 最終ページと zeroOrOne は null。続きの有効期間は最長 5 分。
    #[schema(required)]
    next_cursor: Option<String>,
}

/// DB 専用 Bearer キーの schema 権限で参照できる Dataset 一覧。LAN は HTTPS のみ。
#[utoipa::path(get,path="/api/v1/datasets",tag="datasets",security(("dbKey"=[])),
    responses((status=200,body=[DatasetEntry],description="許可された名前と版"),
        (status=401,body=DatasetFailure,description="DB 専用キーが必要"),
        (status=403,body=DatasetFailure,description="LAN は HTTPS 必須"),
        (status=503,body=DatasetFailure,description="監査不可"),
        (status=504,body=DatasetFailure,description="時間切れ")))]
async fn list_datasets(
    State(manager): State<Arc<CollectorManager>>,
    Extension(input): Extension<Input>,
) -> Response {
    response(db::dataset_list(&manager.pool(), &input.secret).await)
}

/// 一覧・レシピの版、公開列、引数と照会条件を返す。DB 専用キーの schema 権限が必要。
#[utoipa::path(get,path="/api/v1/datasets/{name}/schema",tag="datasets",security(("dbKey"=[])),
    params(("name"=String,Path)),
    responses((status=200,body=DatasetSchema,description="公開契約"),
        (status=401,body=DatasetFailure,description="DB 専用キーが必要"),
        (status=403,body=DatasetFailure,description="権限なし、または LAN で HTTPS なし"),
        (status=503,body=DatasetFailure,description="監査不可"),
        (status=504,body=DatasetFailure,description="時間切れ")))]
async fn dataset_schema(
    State(manager): State<Arc<CollectorManager>>,
    Extension(input): Extension<Input>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    // 解釈できない名前も未登録名と同じ認証・認可を通す。入力値はエラーに引用しない。
    let name = path.map(|Path(name)| name).unwrap_or_default();
    response(db::dataset_schema(&manager.pool(), &input.secret, &name).await)
}

/// DB 専用キーの rows 権限で照会。page はページごとに読み取るため途中の更新で重複や抜けが生じ得る。
/// zeroOrOne は追加条件・ページ指定不可。0 件は空配列、2 件以上はエラー。
#[utoipa::path(post,path="/api/v1/datasets/{name}/rows",tag="datasets",security(("dbKey"=[])),
    params(("name"=String,Path)),request_body=DatasetRequest,
    responses((status=200,body=DatasetResult,description="一覧の 1 ページまたはレシピの照会結果"),
        (status=401,body=DatasetFailure,description="DB 専用キーが必要"),
        (status=403,body=DatasetFailure,description="権限なし、または LAN で HTTPS なし"),
        (status=409,body=DatasetFailure,description="contract_changed / schema_changed / multiple_rows"),
        (status=410,body=DatasetFailure,description="cursor_expired。期限切れ、追い出しまたは再起動。先頭から再取得"),
        (status=413,body=DatasetFailure,description="要求が 1 MiB 超"),
        (status=422,body=DatasetFailure,description="入力不正、公開型で表せない取得値（invalid_value）、またはサイズ超過"),
        (status=502,body=DatasetFailure,description="DB エラー"),
        (status=503,body=DatasetFailure,description="処理枠不足、または監査不可"),
        (status=504,body=DatasetFailure,description="時間切れ")))]
async fn dataset_rows(
    State(manager): State<Arc<CollectorManager>>,
    Extension(input): Extension<Input>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let name = path.map(|Path(name)| name).unwrap_or_default();
    response(db::dataset_rows(&manager, &input.secret, &name, &input.body, input.deadline).await)
}
