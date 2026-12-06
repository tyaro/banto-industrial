//! `/api/tag-integration/*`（#1306 段 2b ②、記録計の側のタグごとの積算の設定）。
//!
//! | Method | Path                           | Body                    | Response |
//! |--------|--------------------------------|-------------------------|----------|
//! | GET    | `/api/tag-integration`         | -                       | `TagIntegration[]`（viewer 以上。設定のある（行のある）タグだけ、タグ ID 順） |
//! | GET    | `/api/tag-integration/{tagId}` | -                       | `TagIntegration`（viewer 以上。設定の無いタグは `kind: "none"`・`revision: 0`。タグが無ければ `404`） |
//! | PUT    | `/api/tag-integration/{tagId}` | `TagIntegrationPayload` | `TagIntegration`（editor 以上。全項目置換。版の食い違いは `409`） |
//!
//! 作法は `rest::tag_thresholds` と同じ（読み取りはルーター全体の
//! [`require_session_or_api_key`]、書き込みは [`TagIntegrationOps::update`] で
//! editor 以上 / `config`。拒否は `denied` で監査、成功した書き込みだけ監査する。
//! `resource: "tag_integration"`、`origin: "rest"`）。検証は
//! `crate::tag_integration::validate_integration_for` だけ。版の食い違いは
//! `409 Conflict`（本文は `kind: "validation"`、`field_errors` の `expectedRevision`）。
//! 削除の口は無い（`kind: "none"` で保存すれば設定なし）。タグを消すと行も消える。

use axum::extract::{Path, State};
use axum::middleware;
use axum::routing::get;
use axum::{Json, Router};
use banto_core::BantoError;
use banto_server::{ApiError, AuthState};

use super::{require_session_or_api_key, Actor, RevisionConflictRejection};
use crate::audit::AuditLogService;
use crate::ops::{require_configure, Via};
use crate::tag_integration::{
    audit_detail, TagIntegration, TagIntegrationPayload, TagIntegrationService, AUDIT_RESOURCE,
};

/// 書き込みの権限の確かめ・監査を持つ状態。
#[derive(Clone)]
pub(crate) struct TagIntegrationOps {
    pub(crate) tag_integration: TagIntegrationService,
    pub(crate) audit: AuditLogService,
}

impl TagIntegrationOps {
    /// 全項目の置き換え（REST `PUT /api/tag-integration/{tagId}`）。
    pub(crate) async fn update(
        &self,
        actor: &Actor,
        via: &Via<'_>,
        tag_id: i64,
        payload: &TagIntegrationPayload,
    ) -> Result<TagIntegration, BantoError> {
        require_configure(actor, &self.audit, via, AUDIT_RESOURCE).await?;
        let updated = self.tag_integration.update(tag_id, payload).await?;
        actor
            .record(
                &self.audit,
                via.origin(),
                "update",
                AUDIT_RESOURCE,
                Some(&tag_id.to_string()),
                Some(audit_detail(&updated)),
            )
            .await;
        Ok(updated.integration)
    }
}

#[utoipa::path(
    get,
    path = "/api/tag-integration",
    tag = "tag-integration",
    operation_id = "tag_integration_list",
    summary = "積算の設定の一覧",
    description = "積算の設定を保存したタグの一覧。読み取り（`read` キーで足りる）。",
    responses(
        (status = 200, description = "積算の設定の一覧", body = Vec<TagIntegration>),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn list(
    State(state): State<TagIntegrationOps>,
) -> Result<Json<Vec<TagIntegration>>, ApiError> {
    Ok(Json(state.tag_integration.list().await?))
}

#[utoipa::path(
    get,
    path = "/api/tag-integration/{tag_id}",
    tag = "tag-integration",
    operation_id = "tag_integration_get",
    summary = "積算の設定の取得",
    description = "タグ 1 件の積算の設定（未設定なら kind none・revision 0）。読み取り（`read` キーで足りる）。",
    params(("tag_id" = i64, Path, description = "対象のタグの id")),
    responses(
        (status = 200, description = "積算の設定", body = TagIntegration),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
        (status = 404, description = "指定の id が無い"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn get_one(
    State(state): State<TagIntegrationOps>,
    Path(tag_id): Path<i64>,
) -> Result<Json<TagIntegration>, ApiError> {
    Ok(Json(state.tag_integration.get(tag_id).await?))
}

#[utoipa::path(
    put,
    path = "/api/tag-integration/{tag_id}",
    tag = "tag-integration",
    operation_id = "tag_integration_update",
    summary = "積算の設定の更新",
    description = "タグ 1 件の積算の設定を更新する（全項目を送る）。書き込み（`config` キーが要る）。成功した書き込みは監査ログに残る。",
    params(("tag_id" = i64, Path, description = "対象のタグの id")),
    request_body = TagIntegrationPayload,
    responses(
        (status = 200, description = "更新後の積算の設定", body = TagIntegration),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "`read` キー（`config` スコープが無い）、または editor 未満のロール"),
        (status = 404, description = "指定の id が無い"),
        (status = 422, description = "入力の検証エラー（`field_errors` に項目ごとの理由）"),
        (status = 409, description = "`expectedRevision` が古い（他で先に更新された。本文は `kind: validation`、`field_errors` の `expectedRevision`）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn update(
    State(state): State<TagIntegrationOps>,
    actor: Actor,
    Path(tag_id): Path<i64>,
    Json(payload): Json<TagIntegrationPayload>,
) -> Result<Json<TagIntegration>, RevisionConflictRejection> {
    let updated = state
        .update(
            &actor,
            &Via::Rest {
                method: "PUT",
                path: "/api/tag-integration/{tagId}",
            },
            tag_id,
            &payload,
        )
        .await?;
    Ok(Json(updated))
}

/// `/api/tag-integration/*` のルーター（モジュール doc の表）。
pub(super) fn tag_integration_router(
    tag_integration: TagIntegrationService,
    audit: AuditLogService,
    auth: AuthState,
) -> Router {
    let state = TagIntegrationOps {
        tag_integration,
        audit,
    };
    Router::new()
        .route("/api/tag-integration", get(list))
        .route("/api/tag-integration/{tag_id}", get(get_one).put(update))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            auth,
            require_session_or_api_key,
        ))
}

#[cfg(test)]
mod tests;
