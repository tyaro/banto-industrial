//! #1280（docs/hub/hub-manual-write-design.md §4.1・§4.3）: 管理画面からの手動書き込みの口。
//!
//! - `GET /api/tags/{id}/write-target`: 確認のモーダルに見せる書き込み先と、その識別子
//!   （`target`）、書けるか（書けなければ `reason`）。何も書かない。
//! - `POST /api/tags/{id}/write`: 本文 `{ "v", "expectedTarget", "correlationId"? }`。
//!   `crate::write_path::execute_write` を `WritePrincipal::AdminUi` で呼ぶ（関門は外部の口と
//!   同じ。違うのはレート制限と監査の列、それに書き込み先の照合だけ。`crate::write_path` の
//!   モジュール doc）。`on_behalf_of` は受けない（操作者は認証されたセッションそのもの）。
//!
//! 認可: セッションだけ（`require_session`）で、Editor 以上（`require_session_role`）。
//! API キー（`bh_`）で呼ばれたら、セッションの照合より前に 403 で断る（外部の口と混ぜない）。
//! 管理系のルーターと同じく CSRF のヘッダの確認（`require_banto_client_header`）の内側に置く。
//!
//! 応答とエラーコード・HTTP の状態は `POST /api/v1/values/{tag}` と同じ表
//! （`super::write::write_rejection_status`）に、`write_target_changed`（409）を足したもの。
//! 本文の欄は管理 API に合わせて camelCase（`tagId`・`auditId`・`correlationId`）。監査の行が
//! できた後の失敗には `auditId` を付ける。

use super::write::{write_rejection_status, WriteState};
use super::{
    bearer_token, middleware, require_session, require_session_role, ApiError, AuditActor,
    AuditLogService, AuthGate, AuthState, BantoError, Deserialize, Extension, IntoResponse, Json,
    OperationKind, Path, Response, Role, Router, SessionRoleGuard, State, StatusCode,
};
use crate::write_path::{
    admin_write_target, catalog_entry_by_id, execute_write, WriteMeta, WritePrincipal,
    WriteRejection,
};
use axum::routing::{get, post};
use serde_json::json;

/// `POST /api/tags/{id}/write` の本文。知らない欄（`on_behalf_of` を含む）は 422 で断る。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdminWriteRequest {
    /// 書く工学値（`POST /api/v1/values/{tag}` の `v` と同じ形）。
    v: serde_json::Value,
    /// 確認のモーダルで見せた書き込み先の識別子（`GET .../write-target` の `target`）。
    expected_target: String,
    /// 突き合わせ用の ID（`POST /api/v1/values/{tag}` の `correlation_id` と同じ規則）。
    #[serde(default)]
    correlation_id: Option<String>,
}

/// API キー（`bh_`）の bearer を、セッションの照合より前に断る（この口はセッション専用）。
async fn reject_api_key(req: axum::extract::Request, next: middleware::Next) -> Response {
    if bearer_token(req.headers()).is_some_and(|token| token.starts_with("bh_")) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "api_key_cannot_use_admin_write" })),
        )
            .into_response();
    }
    next.run(req).await
}

fn deps(state: &WriteState) -> crate::write_path::WriteDeps<'_> {
    crate::write_path::WriteDeps {
        manager: state.manager.as_ref(),
        collection_controller: state.collection_controller.as_deref(),
        api_keys: &state.api_keys,
        write_audit: &state.write_audit,
        write_control: state.write_control.as_ref(),
        rate_limiter: state.rate_limiter.as_ref(),
        events: &state.events,
    }
}

fn tag_not_found(tag_id: i64) -> Response {
    ApiError(BantoError::NotFound {
        resource: "tags".to_string(),
        id: tag_id.to_string(),
    })
    .into_response()
}

/// 拒否の応答（`{ "error", "detail"?, "tagId", "auditId"?, "correlationId"? }`）。
fn rejection_response(
    tag_id: i64,
    rejection: WriteRejection,
    audit_id: Option<i64>,
    correlation_id: Option<&str>,
) -> Response {
    let status = write_rejection_status(&rejection);
    let mut body = json!({ "error": rejection.rest_error_code(), "tagId": tag_id });
    if let Some(detail) = rejection.detail() {
        body["detail"] = json!(detail);
    }
    if let Some(id) = audit_id {
        body["auditId"] = json!(id);
    }
    if let Some(id) = correlation_id {
        body["correlationId"] = json!(id);
    }
    (status, Json(body)).into_response()
}

/// `GET /api/tags/{id}/write-target`（§4.3）。
async fn get_write_target(State(state): State<WriteState>, Path(tag_id): Path<i64>) -> Response {
    match admin_write_target(&deps(&state), tag_id).await {
        Ok(view) => Json(view).into_response(),
        Err(WriteRejection::NotFound) => tag_not_found(tag_id),
        Err(rejection) => rejection_response(tag_id, rejection, None, None),
    }
}

/// `POST /api/tags/{id}/write`（§4.1）。
async fn post_write(
    State(state): State<WriteState>,
    Path(tag_id): Path<i64>,
    Extension(actor): Extension<AuditActor>,
    Json(body): Json<AdminWriteRequest>,
) -> Response {
    let meta = match WriteMeta::parse(body.correlation_id, None) {
        Ok(meta) => meta,
        Err(rejection) => return rejection_response(tag_id, rejection, None, None),
    };
    // パスの ID から外部名を引く(`execute_write` は外部名で引く)。照合の識別子はタグの行の
    // `id` も含むので、引いた後で同じ名前が別のタグに替わっても送らない。
    let Some(entry) = catalog_entry_by_id(state.manager.as_ref(), tag_id) else {
        return tag_not_found(tag_id);
    };
    let outcome = execute_write(
        &deps(&state),
        WritePrincipal::AdminUi {
            actor: &actor,
            expected_target: &body.expected_target,
        },
        &entry.external_name,
        super::parse_requested_value(&body.v),
        &meta,
    )
    .await;
    match outcome.result {
        Ok(ok) => {
            let mut response = json!({
                "tagId": tag_id,
                "tag": ok.tag,
                "result": "ok",
                // 成功は必ず log-before-write の行を作っている。
                "auditId": outcome.audit_id.unwrap_or_default(),
            });
            if let Some(id) = meta.correlation_id() {
                response["correlationId"] = json!(id);
            }
            if let Some(target) = ok.target {
                response["target"] = json!(target);
            }
            Json(response).into_response()
        }
        Err(WriteRejection::NotFound) => tag_not_found(tag_id),
        Err(rejection) => {
            rejection_response(tag_id, rejection, outcome.audit_id, meta.correlation_id())
        }
    }
}

/// 管理画面からの手動書き込みの口（このモジュールの doc）。
pub(super) fn admin_write_router(
    state: WriteState,
    auth: AuthState,
    audit: AuditLogService,
) -> Router {
    Router::new()
        .route("/api/tags/{id}/write-target", get(get_write_target))
        .route("/api/tags/{id}/write", post(post_write))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Editor,
                resource: "tags",
                audit,
            },
            require_session_role,
        ))
        .layer(middleware::from_fn_with_state(
            AuthGate {
                auth,
                operation: OperationKind::Normal,
            },
            require_session,
        ))
        .layer(middleware::from_fn(reject_api_key))
}
