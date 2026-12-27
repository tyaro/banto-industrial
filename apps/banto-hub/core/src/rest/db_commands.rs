//! #1580: 既設表へのバッチ登録。判定と監査は db_resources 側で行う。
use super::db_access::{Input, MAX_RESULT};
use super::{
    get, post, Arc, CollectorManager, Extension, IntoResponse, Json, Path, Response, Router, State,
    StatusCode,
};
use crate::db_resources as db;
use axum::{extract::rejection::PathRejection, http::header};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use utoipa::ToSchema;

pub(super) fn routes() -> Router<Arc<CollectorManager>> {
    Router::new()
        .route("/api/v1/db-commands", get(list_commands))
        .route("/api/v1/db-commands/{name}/schema", get(command_schema))
        .route("/api/v1/db-commands/{name}/execute", post(command_execute))
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandEntry {
    name: String,
    contract_version: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandField {
    name: Option<String>,
    #[serde(rename = "type")]
    data_type: String,
    nullable: bool,
    max_bytes: Option<u32>,
    precision: Option<u32>,
    scale: Option<u32>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandSchema {
    name: String,
    contract_version: String,
    record_name: String,
    batch_id: DbCommandField,
    values: Vec<DbCommandField>,
    operations: Vec<String>,
    /// manual / automatic。automatic の定義だけ、条件付きで送り直せる（#1710）。
    resend: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DbCommandRequest {
    contract_version: String,
    #[schema(pattern = "^[A-Za-z0-9_-]{1,128}$")]
    correlation_id: String,
    record_name: String,
    /// schema の型と一致する整数または空でない文字列。int64 は十進文字列。
    batch_id: Value,
    /// UTC の RFC 3339。末尾 Z、小数秒は最大 6 桁。
    triggered_at: String,
    /// 定義と同じ名前・型で全項目を一度ずつ渡す。
    values: BTreeMap<String, Value>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandResult {
    /// success / duplicate / failed / unknown
    outcome: String,
    contract_version: Option<String>,
    correlation_id: Option<String>,
    code: Option<String>,
    /// automatic の定義の duplicate だけに付く。match / mismatch / unverified。
    content: Option<String>,
    /// 相関 ID のない早期拒否では false。応答喪失時は登録結果を推定しない。
    started: Option<bool>,
}

#[derive(Serialize, ToSchema)]
struct DbCommandFailure {
    code: String,
}

fn metadata(result: Result<Value, db::CommandError>) -> Response {
    let value = match result {
        Ok(value) => value,
        Err(err) => {
            return (
                StatusCode::from_u16(err.status()).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                Json(json!({"code":err.code()})),
            )
                .into_response()
        }
    };
    match serde_json::to_vec(&value) {
        Ok(bytes) if bytes.len() <= MAX_RESULT => {
            ([(header::CONTENT_TYPE, "application/json")], bytes).into_response()
        }
        Ok(_) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"code":"result_too_large"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code":"database_error"})),
        )
            .into_response(),
    }
}

/// DB 専用キーで schema の参照が許可された登録先の一覧。LAN は HTTPS 必須。
#[utoipa::path(get,path="/api/v1/db-commands",tag="db-commands",security(("dbKey"=[])),
    responses((status=200,body=[DbCommandEntry],description="利用可能な登録先"),
        (status=401,body=DbCommandFailure,description="専用キーが必要"),
        (status=403,body=DbCommandFailure,description="LAN は HTTPS 必須"),
        (status=422,body=DbCommandFailure,description="応答が 4 MiB 超"),
        (status=503,body=DbCommandFailure,description="監査不可"),
        (status=504,body=DbCommandFailure,description="時間切れ")))]
async fn list_commands(
    State(manager): State<Arc<CollectorManager>>,
    Extension(input): Extension<Input>,
) -> Response {
    metadata(db::command_list(&manager.pool(), &input.secret).await)
}

/// 登録先の公開項目と版。DB 専用キーの schema 権限が必要。
#[utoipa::path(get,path="/api/v1/db-commands/{name}/schema",tag="db-commands",security(("dbKey"=[])),
    params(("name"=String,Path)),
    responses((status=200,body=DbCommandSchema,description="固定記録名・バッチ識別子・計測値の型"),
        (status=401,body=DbCommandFailure,description="専用キーが必要"),
        (status=403,body=DbCommandFailure,description="権限なし、または LAN で HTTPS なし"),
        (status=503,body=DbCommandFailure,description="監査不可"),
        (status=504,body=DbCommandFailure,description="時間切れ")))]
async fn command_schema(
    State(manager): State<Arc<CollectorManager>>,
    Extension(input): Extension<Input>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let name = path.map(|Path(name)| name).unwrap_or_default();
    metadata(db::command_schema(&manager.pool(), &input.secret, &name).await)
}

/// DB 専用キーの execute 権限で 1 バッチを登録。HTTP 番号だけで判定せず outcome と相関 ID を照合する。
/// 応答喪失・結果不明では自動再送せず、保存結果を照合する。
#[utoipa::path(post,path="/api/v1/db-commands/{name}/execute",tag="db-commands",security(("dbKey"=[])),
    params(("name"=String,Path)),request_body=DbCommandRequest,
    responses((status=200,body=DbCommandResult,description="success。確定を確認済み"),
        (status=401,body=DbCommandResult,description="専用キーが必要"),
        (status=403,body=DbCommandResult,description="権限なし、または LAN で HTTPS なし"),
        (status=409,body=DbCommandResult,description="duplicate は指定制約の重複。版の不一致・スキーマ変更時は failed"),
        (status=413,body=DbCommandResult,description="要求が 1 MiB 超"),
        (status=422,body=DbCommandResult,description="入力不正"),
        (status=503,body=DbCommandResult,description="受付停止・実行不可・DB 障害。設定の再反映待ちは failed（受付前は started=false）。通信断等で確定不明なら unknown"),
        (status=504,body=DbCommandResult,description="時間切れ。確定不明なら unknown")))]
async fn command_execute(
    State(manager): State<Arc<CollectorManager>>,
    Extension(input): Extension<Input>,
    path: Result<Path<String>, PathRejection>,
) -> Response {
    let name = path.map(|Path(name)| name).unwrap_or_default();
    let Some(mut disconnect) = input.disconnect else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code":"client_disconnected","outcome":"failed","started":false})),
        )
            .into_response();
    };
    // 切断時は呼出側だけを drop する。登録タスクは COMMIT 前なら中止し、
    // 送信済みなら結果を確かめ、どちらも監査の確定まで続行する。
    // I/O が切断を検知しても、このハンドラが直ちに再開するとは限らない。
    // 登録タスクにも同じ通知を渡して COMMIT 可否を直接判断させる。
    let transport = disconnect.clone();
    let (status, value) = tokio::select! {
        biased;
        _ = disconnect.changed() => return (StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code":"client_disconnected","outcome":"unknown"}))).into_response(),
        response = db::command_execute(&manager, &input.secret, &name, &input.body, input.deadline, transport) => response,
    };
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        Json(value),
    )
        .into_response()
}
