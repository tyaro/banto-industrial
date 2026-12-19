//! #1581: レシピ照会専用の HTTP 境界。DB 操作の認証・認可・監査は
//! db_resources に統一し、セッションやタグ用キーへの切替を行わない。
use super::{
    bearer_token, get, middleware, post, Arc, CollectorManager, Extension, IntoResponse, Json,
    Path, Response, Router, State, StatusCode,
};
use crate::db_resources::{self as db, DatasetError};
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, MatchedPath, Request};
use axum::http::{header, HeaderValue, Method};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, net::SocketAddr, time::Duration};
use tokio::time::{timeout_at, Instant};
use utoipa::ToSchema;

const MAX_REQUEST: usize = 1024 * 1024;
const MAX_RESULT: usize = 4 * 1024 * 1024;

/// 実際の TLS 待受だけが付与する。Host と転送ヘッダーは使わない。
#[derive(Clone, Copy)]
pub(crate) struct DatasetTls;

#[derive(Clone)]
struct Input {
    secret: String,
    body: Bytes,
    deadline: Instant,
}

pub(super) fn router(manager: Arc<CollectorManager>) -> Router {
    Router::new()
        .route("/api/v1/datasets", get(list_datasets))
        .route("/api/v1/datasets/{name}/schema", get(dataset_schema))
        .route("/api/v1/datasets/{name}/rows", post(dataset_rows))
        .layer(middleware::from_fn_with_state(manager.pool(), boundary))
        .with_state(manager)
}

async fn boundary(
    State(pool): State<sqlx::SqlitePool>,
    request: Request,
    next: middleware::Next,
) -> Response {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut response = timeout_at(deadline, dispatch(&pool, request, next, deadline))
        .await
        .unwrap_or_else(|_| error_response(DatasetError::Timeout));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn dispatch(
    pool: &sqlx::SqlitePool,
    request: Request,
    next: middleware::Next,
    deadline: Instant,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let action = match parts
        .extensions
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
    {
        Some("/api/v1/datasets") => "list",
        Some("/api/v1/datasets/{name}/schema") => "schema",
        Some("/api/v1/datasets/{name}/rows") => "rows",
        _ => return failure(StatusCode::NOT_FOUND, "not_found"),
    };
    let loopback = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| banto_server::is_loopback_peer(peer.0));
    if !loopback && parts.extensions.get::<DatasetTls>().is_none() {
        return rejected(pool, action, StatusCode::FORBIDDEN, "https_required").await;
    }
    // axum の GET に付随する HEAD も契約外。
    let expected = if action == "rows" {
        Method::POST
    } else {
        Method::GET
    };
    if parts.method != expected {
        return rejected(
            pool,
            action,
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
        )
        .await;
    }
    let Some(secret) = bearer_token(&parts.headers)
        .filter(|s| {
            s.starts_with("bdb_")
                && s.len() == 68
                && parts.headers.get_all(header::AUTHORIZATION).iter().count() == 1
        })
        .map(str::to_owned)
    else {
        return rejected(pool, action, StatusCode::UNAUTHORIZED, "unauthorized").await;
    };
    // serde の Value へ変換すると重複キーが失われる。受信バイトをそのまま渡す。
    let Ok(body) = to_bytes(body, MAX_REQUEST).await else {
        return rejected(
            pool,
            action,
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
        )
        .await;
    };
    parts.extensions.insert(Input {
        secret,
        body,
        deadline,
    });
    next.run(Request::from_parts(parts, Body::empty())).await
}

async fn rejected(
    pool: &sqlx::SqlitePool,
    action: &str,
    status: StatusCode,
    code: &'static str,
) -> Response {
    // 監査障害でも認証拒否を維持する。
    let _ = db::dataset_rejected(pool, action, code).await;
    failure(status, code)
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
    operations: Vec<String>,
    args: Vec<DatasetField>,
    columns: Vec<DatasetField>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DatasetRequest {
    contract_version: String,
    #[schema(pattern = "^[A-Za-z0-9_-]{1,128}$")]
    correlation_id: String,
    /// schema の全引数を名前ごとに一度ずつ指定する。
    args: BTreeMap<String, Value>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DatasetResult {
    contract_version: String,
    #[schema(max_items = 1)]
    rows: Vec<BTreeMap<String, Value>>,
    /// zeroOrOne では常に null。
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

/// レシピの版、公開列と引数を返す。DB 専用キーの schema 権限が必要。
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

/// DB 専用キーの rows 権限でレシピを照会する。0 件は空配列、2 件以上はエラー。
#[utoipa::path(post,path="/api/v1/datasets/{name}/rows",tag="datasets",security(("dbKey"=[])),
    params(("name"=String,Path)),request_body=DatasetRequest,
    responses((status=200,body=DatasetResult,description="レシピの照会結果"),
        (status=401,body=DatasetFailure,description="DB 専用キーが必要"),
        (status=403,body=DatasetFailure,description="権限なし、または LAN で HTTPS なし"),
        (status=409,body=DatasetFailure,description="contract_changed / schema_changed / multiple_rows"),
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
    response(
        db::dataset_rows(
            &manager.pool(),
            &manager.plc_connections(),
            manager.detached(),
            &input.secret,
            &name,
            &input.body,
            input.deadline,
        )
        .await,
    )
}
