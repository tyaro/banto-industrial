//! OPC UA サーバーの証明書の API（`/api/opcua-certificates`、#1017、
//! docs/hub/opcua-security-design.md §3.2・§3.4）。操作の中身は
//! [`crate::opcua_certificates`]。
//!
//! 管理者のログインのセッションだけが使える（API キーと MCP には口が無い。つないでよい相手を
//! 決める操作なので、キーを持つ側に渡さない）。変更はどれも切り離したタスクで行い、クライアントが
//! 切れても、保存・切断・監査まで進める。秘密鍵と、ファイルの絶対パスは応答・監査に出さない。
//!
//! 変更は、呼び出し側が確かめた状態（`expectedState`・`expectedThumbprint`）を受け、違えば何も
//! 変えずに 409 `certificate_state_changed`。管理画面は必ず付ける。省略できるのは、API を直接使う
//! 復旧の手順のため。

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query};
use axum::http::{header, StatusCode};
use serde::Deserialize;

use super::{
    broadcast, get, json, post, record_as, shutting_down_response, Arc, AsyncMutex, AuditActor,
    AuditLogService, CollectorManager, Extension, IntoResponse, Json, Response, Router,
    ServerEvent, State,
};
use crate::hub_log::log_err_line;
use crate::opcua::OpcUaPublisher;
use crate::opcua_certificates::{
    normalize_thumbprint, ChangeError, OpcUaCertificateChange, OpcUaCertificateRegenerated,
    OpcUaCertificates, OpcUaCertificatesResponse, OpcUaPeerState, RegenerateFailure,
    MAX_CERTIFICATE_BYTES,
};

/// 監査と SSE のリソース名。
pub(super) const RESOURCE: &str = "opcua_certificates";

#[derive(Clone)]
struct CertificatesState {
    manager: Arc<CollectorManager>,
    certificates: OpcUaCertificates,
    audit: AuditLogService,
    events: broadcast::Sender<ServerEvent>,
}

/// `write_lock` は、OPC UA 設定の PUT と共有する書込みの鍵。認証のレイヤーは
/// `opcua_settings_router` が掛ける。
pub(super) fn routes(
    manager: Arc<CollectorManager>,
    publisher: Arc<OpcUaPublisher>,
    audit: AuditLogService,
    events: broadcast::Sender<ServerEvent>,
    write_lock: Arc<AsyncMutex<()>>,
) -> Router {
    Router::new()
        .route(
            "/api/opcua-certificates",
            get(list)
                .post(import)
                .layer(DefaultBodyLimit::max(MAX_CERTIFICATE_BYTES)),
        )
        .route("/api/opcua-certificates/own", get(own))
        .route(
            "/api/opcua-certificates/own/regenerate",
            post(regenerate_own),
        )
        .route(
            "/api/opcua-certificates/{thumbprint}",
            axum::routing::delete(remove),
        )
        .route("/api/opcua-certificates/{thumbprint}/trust", post(trust))
        .route("/api/opcua-certificates/{thumbprint}/reject", post(reject))
        .with_state(CertificatesState {
            manager,
            certificates: OpcUaCertificates::new(publisher, write_lock),
            audit,
            events,
        })
}

fn problem(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": code, "message": message }))).into_response()
}

fn invalid_thumbprint() -> Response {
    problem(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_thumbprint",
        "拇印は 40 桁の 16 進で指定してください",
    )
}

/// 確かめた状態の指定。名前の書き間違いを「指定なし」として通さない。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectedState {
    expected_state: Option<OpcUaPeerState>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectedThumbprint {
    expected_thumbprint: Option<String>,
}

fn invalid_expected_state() -> Response {
    problem(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_expected_state",
        "expectedState は pending・trusted・rejected のどれかで指定してください",
    )
}

/// `current` は、今の状態を示す項目の名前と値。
fn state_changed(current: (&str, serde_json::Value)) -> Response {
    let mut body = json!({
        "error": "certificate_state_changed",
        "message": "指定した状態から変わっているため、変更していません。一覧を見て、もう一度操作してください",
    });
    body[current.0] = current.1;
    (StatusCode::CONFLICT, Json(body)).into_response()
}

fn change_failure(err: &ChangeError) -> Response {
    match err {
        ChangeError::NotFound => problem(
            StatusCode::NOT_FOUND,
            "certificate_not_found",
            "指定の証明書は一覧にありません",
        ),
        ChangeError::NotStored => problem(
            StatusCode::CONFLICT,
            "certificate_not_stored",
            "証明書のファイルが一覧に残っていません。相手にもう一度つないでもらうか、証明書のファイルを取り込んでください",
        ),
        ChangeError::StateChanged(current) => state_changed(("currentState", json!(current))),
        ChangeError::Database(reason) => {
            log_err_line(&format!(
                "banto-hub: OPC UA の証明書の記録を読み書きできません: {reason}"
            ));
            problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_failed",
                "証明書の記録を読み書きできませんでした。何も変えていません",
            )
        }
        ChangeError::Files(reason) => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "certificate_files_failed",
            &format!(
                "証明書のファイルを読み書きできませんでした: {reason}。原因を直してから、一覧で状態を確かめてください"
            ),
        ),
        ChangeError::Incomplete {
            reason, restart, ..
        } => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "certificate_change_incomplete",
                "message": format!(
                    "途中で失敗しました: {reason}。この証明書は信頼していません。原因を直してから、もう一度操作してください"
                ),
                "restart": restart,
            })),
        )
            .into_response(),
    }
}

/// OPC UA サーバー自身の証明書と、相手の証明書の一覧。
#[utoipa::path(get, path = "/api/opcua-certificates", tag = "opcua-certificates",
    responses((status = 200, body = OpcUaCertificatesResponse, description = "自分の証明書と相手の証明書。管理者セッション・X-Banto-Client 必須"),
        (status = 500, description = "証明書のファイルか記録を読めない")))]
async fn list(State(state): State<CertificatesState>) -> Response {
    match state.certificates.list().await {
        Ok(listed) => Json(listed).into_response(),
        Err(err) => change_failure(&err),
    }
}

/// OPC UA サーバー自身の証明書のファイル（DER）。相手に前もって信頼してもらうために渡す。
#[utoipa::path(get, path = "/api/opcua-certificates/own", tag = "opcua-certificates",
    responses((status = 200, content_type = "application/pkix-cert", body = [u8], description = "証明書（DER）。秘密鍵は含まない"),
        (status = 404, description = "まだ証明書を作っていない")))]
async fn own(State(state): State<CertificatesState>) -> Response {
    match state.certificates.own_der().await {
        Ok(Some((thumbprint, der))) => (
            [
                (header::CONTENT_TYPE, "application/pkix-cert".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"banto-hub-opcua-{thumbprint}.der\""),
                ),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
            der,
        )
            .into_response(),
        Ok(None) => problem(
            StatusCode::NOT_FOUND,
            "own_certificate_missing",
            "Hub の証明書はまだありません。OPC UA を有効にして起動すると作られます",
        ),
        Err(err) => change_failure(&err),
    }
}

/// 証明書のファイルを取り込んで信頼する。
#[utoipa::path(post, path = "/api/opcua-certificates", tag = "opcua-certificates",
    request_body(content = [u8], content_type = "application/octet-stream", description = "証明書 1 枚（DER）。16 KiB まで"),
    responses((status = 200, body = OpcUaCertificateChange, description = "信頼した"),
        (status = 413, description = "大きすぎる"), (status = 422, description = "DER の証明書として読めない"),
        (status = 500, description = "失敗。`certificate_change_incomplete` なら信頼はしていない（確認待ちか、断った扱い）。`certificate_files_failed` なら一覧で状態を確かめる")))]
async fn import(
    State(state): State<CertificatesState>,
    Extension(actor): Extension<AuditActor>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let der = match body {
        Ok(der) => der.to_vec(),
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return problem(
                StatusCode::PAYLOAD_TOO_LARGE,
                "certificate_too_large",
                "証明書のファイルは 16 KiB までです",
            )
        }
        Err(_) => {
            return problem(
                StatusCode::BAD_REQUEST,
                "body_unreadable",
                "証明書のファイルを受け取れませんでした",
            )
        }
    };
    let Ok(info) = banto_opcua_pki::certificate_info(&der) else {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_certificate",
            "証明書として読めません。DER 形式のファイル 1 枚を指定してください",
        );
    };
    let certificates = state.certificates.clone();
    let thumbprint = info.thumbprint.clone();
    change(state, actor, "import", info.thumbprint, async move {
        certificates.import(&thumbprint, der).await
    })
    .await
}

/// 一覧にある証明書を信頼する。次の接続から通る。
#[utoipa::path(post, path = "/api/opcua-certificates/{thumbprint}/trust", tag = "opcua-certificates",
    params(("thumbprint" = String, Path, description = "拇印（16 進 40 桁）"),
        ("expectedState" = Option<OpcUaPeerState>, Query, description = "確かめた今の状態。違えば何も変えずに 409。省略すると照合しない（API を直接使う復旧の手順のため。管理画面は必ず付ける）")),
    responses((status = 200, body = OpcUaCertificateChange, description = "信頼した"),
        (status = 404, description = "一覧に無い"), (status = 409, description = "`certificate_not_stored`: 断った記録だけがあり、証明書のファイルが無い。`certificate_state_changed`: `expectedState` と違う（今の状態は `currentState`。何も変えていない）"),
        (status = 422, description = "拇印か `expectedState` の形が違う"),
        (status = 500, description = "失敗。`certificate_change_incomplete` なら信頼はしていない（確認待ちか、断った扱い）。`certificate_files_failed` なら一覧で状態を確かめる")))]
async fn trust(
    State(state): State<CertificatesState>,
    Extension(actor): Extension<AuditActor>,
    Path(thumbprint): Path<String>,
    expected: Result<Query<ExpectedState>, QueryRejection>,
) -> Response {
    let Some(thumbprint) = normalize_thumbprint(&thumbprint) else {
        return invalid_thumbprint();
    };
    let Ok(Query(ExpectedState { expected_state })) = expected else {
        return invalid_expected_state();
    };
    let certificates = state.certificates.clone();
    let target = thumbprint.clone();
    change(state, actor, "trust", thumbprint, async move {
        certificates.trust(&target, expected_state).await
    })
    .await
}

/// 証明書を断る（信頼をやめる）。信頼していたなら、サーバーを起動し直して**全部の接続を切る**。
#[utoipa::path(post, path = "/api/opcua-certificates/{thumbprint}/reject", tag = "opcua-certificates",
    params(("thumbprint" = String, Path, description = "拇印（16 進 40 桁）"),
        ("expectedState" = Option<OpcUaPeerState>, Query, description = "確かめた今の状態。違えば何も変えずに 409。省略すると照合しない（API を直接使う復旧の手順のため。管理画面は必ず付ける）")),
    responses((status = 200, body = OpcUaCertificateChange, description = "断った。`restart.result` が `failed` なら、信頼は外したが OPC UA は止まったまま"),
        (status = 404, description = "一覧に無い"),
        (status = 409, description = "`certificate_state_changed`: `expectedState` と違う（今の状態は `currentState`。何も変えていない）"),
        (status = 422, description = "拇印か `expectedState` の形が違う"),
        (status = 500, description = "失敗。`certificate_change_incomplete` なら信頼はしていない")))]
async fn reject(
    State(state): State<CertificatesState>,
    Extension(actor): Extension<AuditActor>,
    Path(thumbprint): Path<String>,
    expected: Result<Query<ExpectedState>, QueryRejection>,
) -> Response {
    let Some(thumbprint) = normalize_thumbprint(&thumbprint) else {
        return invalid_thumbprint();
    };
    let Ok(Query(ExpectedState { expected_state })) = expected else {
        return invalid_expected_state();
    };
    let certificates = state.certificates.clone();
    let target = thumbprint.clone();
    change(state, actor, "reject", thumbprint, async move {
        certificates.reject(&target, expected_state).await
    })
    .await
}

/// 証明書を一覧と断った記録から消す。次に来たら確認待ちになる。信頼していたなら、サーバーを
/// 起動し直して**全部の接続を切る**。
#[utoipa::path(delete, path = "/api/opcua-certificates/{thumbprint}", tag = "opcua-certificates",
    params(("thumbprint" = String, Path, description = "拇印（16 進 40 桁）"),
        ("expectedState" = Option<OpcUaPeerState>, Query, description = "確かめた今の状態。違えば何も変えずに 409。省略すると照合しない（API を直接使う復旧の手順のため。管理画面は必ず付ける）")),
    responses((status = 200, body = OpcUaCertificateChange, description = "消した"),
        (status = 404, description = "一覧に無い"),
        (status = 409, description = "`certificate_state_changed`: `expectedState` と違う（今の状態は `currentState`。何も変えていない）"),
        (status = 422, description = "拇印か `expectedState` の形が違う"),
        (status = 500, description = "失敗。`certificate_change_incomplete` なら信頼はしていない")))]
async fn remove(
    State(state): State<CertificatesState>,
    Extension(actor): Extension<AuditActor>,
    Path(thumbprint): Path<String>,
    expected: Result<Query<ExpectedState>, QueryRejection>,
) -> Response {
    let Some(thumbprint) = normalize_thumbprint(&thumbprint) else {
        return invalid_thumbprint();
    };
    let Ok(Query(ExpectedState { expected_state })) = expected else {
        return invalid_expected_state();
    };
    let certificates = state.certificates.clone();
    let target = thumbprint.clone();
    change(state, actor, "delete", thumbprint, async move {
        certificates.delete(&target, expected_state).await
    })
    .await
}

/// 自分の鍵と証明書を作り直し、サーバーを起動し直す。拇印が変わるので、相手はすべて信頼し直す。
#[utoipa::path(post, path = "/api/opcua-certificates/own/regenerate", tag = "opcua-certificates",
    params(("expectedThumbprint" = Option<String>, Query, description = "確かめた今の拇印（16 進 40 桁。証明書が無い・読めないときは `none`）。違えば何も変えずに 409。省略すると照合しない（API を直接使う復旧の手順のため。管理画面は必ず付ける）")),
    responses((status = 200, body = OpcUaCertificateRegenerated, description = "作り直した"),
        (status = 409, description = "`opcua_settings_invalid`: OPC UA の設定が不正。`certificate_state_changed`: `expectedThumbprint` と違う（今の拇印は `currentThumbprint`。何も変えていない）"),
        (status = 422, description = "`expectedThumbprint` の形が違う"), (status = 503, description = "Hub の起動・終了の途中"),
        (status = 500, description = "失敗。`regenerate_unchanged` なら前の証明書のまま。`regenerate_inconsistent` なら鍵と証明書の組の状態が分からず、OPC UA は止まったまま")))]
async fn regenerate_own(
    State(state): State<CertificatesState>,
    Extension(actor): Extension<AuditActor>,
    expected: Result<Query<ExpectedThumbprint>, QueryRejection>,
) -> Response {
    let expected = match expected {
        Ok(Query(ExpectedThumbprint {
            expected_thumbprint: None,
        })) => Some(None),
        Ok(Query(ExpectedThumbprint {
            expected_thumbprint: Some(value),
        })) if value == "none" => Some(Some(None)),
        Ok(Query(ExpectedThumbprint {
            expected_thumbprint: Some(value),
        })) => normalize_thumbprint(&value).map(|value| Some(Some(value))),
        Err(_) => None,
    };
    let Some(expected) = expected else {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_expected_thumbprint",
            "expectedThumbprint は 40 桁の 16 進か none で指定してください",
        );
    };
    detached(state, |state| async move {
        let outcome = state.certificates.regenerate(expected).await;
        let (detail, response) = match outcome {
            Ok(done) => (
                Some((json!(done), "ok")),
                Json(done).into_response(),
            ),
            Err(RegenerateFailure::NotReady) => (
                None,
                problem(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "opcua_not_ready",
                    "Hub の起動か終了の途中です。少し待ってからもう一度操作してください",
                ),
            ),
            Err(RegenerateFailure::InvalidSettings(reason)) => (
                None,
                problem(StatusCode::CONFLICT, "opcua_settings_invalid", &reason),
            ),
            Err(RegenerateFailure::ThumbprintChanged(current)) => (
                None,
                state_changed(("currentThumbprint", json!(current))),
            ),
            Err(RegenerateFailure::Unchanged { reason, restart }) => {
                let body = json!({
                    "error": "regenerate_unchanged",
                    "message": format!("証明書を作り直せませんでした。前の証明書のままです: {reason}"),
                    "restart": restart,
                });
                failed(body)
            }
            Err(RegenerateFailure::Inconsistent {
                reason,
                previous_thumbprint,
                current_thumbprint,
            }) => {
                let body = json!({
                    "error": "regenerate_inconsistent",
                    "message": format!("証明書の作り直しに失敗し、拇印が変わったかもしれません。OPC UA は起動し直していません: {reason}"),
                    "previousThumbprint": previous_thumbprint,
                    "currentThumbprint": current_thumbprint,
                });
                failed(body)
            }
        };
        if let Some((detail, result)) = detail {
            finish(&state, &actor, "regenerate", "own", detail, result).await;
        }
        response
    })
    .await
}

fn failed(body: serde_json::Value) -> (Option<(serde_json::Value, &'static str)>, Response) {
    let response = (StatusCode::INTERNAL_SERVER_ERROR, Json(body.clone())).into_response();
    (Some((body, "failed")), response)
}

/// 相手の証明書の変更を、切り離して最後まで行い、監査に残す。何も変えていない失敗（一覧に無い
/// など）は残さない。
async fn change(
    state: CertificatesState,
    actor: AuditActor,
    action: &'static str,
    thumbprint: String,
    work: impl std::future::Future<Output = Result<OpcUaCertificateChange, ChangeError>>
        + Send
        + 'static,
) -> Response {
    detached(state, move |state| async move {
        match work.await {
            Ok(changed) => {
                let detail = json!({
                    "subject": changed.subject,
                    "previousState": changed.previous_state,
                    "restart": changed.restart,
                });
                finish(&state, &actor, action, &thumbprint, detail, "ok").await;
                Json(changed).into_response()
            }
            Err(err) => {
                let detail = match &err {
                    ChangeError::Incomplete {
                        reason,
                        previous_state,
                        subject,
                        restart,
                    } => Some(json!({
                        "subject": subject,
                        "previousState": previous_state,
                        "restart": restart,
                        "reason": reason,
                    })),
                    ChangeError::Files(reason) => Some(json!({ "reason": reason })),
                    ChangeError::NotFound
                    | ChangeError::NotStored
                    | ChangeError::StateChanged(_)
                    | ChangeError::Database(_) => None,
                };
                if let Some(detail) = detail {
                    finish(&state, &actor, action, &thumbprint, detail, "failed").await;
                }
                change_failure(&err)
            }
        }
    })
    .await
}

async fn finish(
    state: &CertificatesState,
    actor: &AuditActor,
    action: &str,
    entity: &str,
    detail: serde_json::Value,
    result: &str,
) {
    record_as(
        &state.audit,
        Some(actor),
        "rest",
        action,
        RESOURCE,
        Some(entity),
        Some(detail),
        result,
    )
    .await;
    let _ = state.events.send(ServerEvent::ResourceChanged {
        resource: RESOURCE.to_owned(),
    });
}

/// クライアントが切れても最後まで進むように切り離す（`crate::detached`。終了中は何もせず 503）。
async fn detached<F>(
    state: CertificatesState,
    work: impl FnOnce(CertificatesState) -> F,
) -> Response
where
    F: std::future::Future<Output = Response> + Send + 'static,
{
    let tasks = state.manager.detached().clone();
    let Some(task) = tasks.spawn(work(state)) else {
        return shutting_down_response();
    };
    task.await.unwrap_or_else(|err| {
        log_err_line(&format!(
            "banto-hub: OPC UA の証明書の操作が異常終了しました: {err}"
        ));
        problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "操作が異常終了しました。一覧と OPC UA の状態を確かめてください",
        )
    })
}
