//! `/api/report-day-starts*`（#1628、帳票の 1 日の始まり。
//! docs/chronogazer/report-day-boundary-design.md §3・§7）。
//!
//! | Method | Path                                                      | Body                    | Response |
//! |--------|-----------------------------------------------------------|-------------------------|----------|
//! | GET    | `/api/report-day-starts`                                  | -                       | `ReportDayStartSettings`（viewer 以上、キーは `read`） |
//! | POST   | `/api/report-day-starts`                                  | `ReportDayStartPayload` | 変更後の `ReportDayStartSettings`（admin のログインだけ） |
//! | PUT    | `/api/report-day-starts/{applyFrom}`                      | `ReportDayStartTimePayload` | 時刻の変更。変更後の `ReportDayStartSettings`（admin のログインだけ） |
//! | DELETE | `/api/report-day-starts/{applyFrom}?expectedRevision=N`   | -                       | 変更後の `ReportDayStartSettings`（admin のログインだけ） |
//!
//! 変えた人（`changedBy`）は、変更できる相手（管理者のログイン）だけに返し、ほかには欄ごと省く。
//! REST も Tauri も [`list_as`] で読む。
//!
//! 変更は API キーを通さない集まりに置く（`report_finals` と同じ。OpenAPI には載せない）。版の
//! 食い違いは `409`、日付・時刻の誤りと完成版に掛かる変更は `422`、無い行の変更・取り消しは `404`。
//! 検証は `crate::reports::day_start::settings` の 1 か所で、Tauri も [`add_as`]・
//! [`replace_as`]・[`remove_as`] を通る。

use super::{alarm_feed::authorize, require_session_or_api_key, Actor, RevisionConflictRejection};
use crate::{
    audit::AuditLogService,
    collect::CollectorService,
    free_trends::FreeTrendActor,
    reports::day_start::settings::{
        DayStartEdit, ReportDayStartPayload, ReportDayStartSettings, ReportDayStartTimePayload,
        AUDIT_RESOURCE,
    },
};
use axum::{
    extract::{Path, Query, State},
    middleware,
    routing::{get, post, put},
    Json, Router,
};
use banto_core::BantoError;
use banto_server::{
    require_auth,
    routes::{record_denied_as, record_write_as, AuditActor},
    ApiError, AuthState,
};
use serde::Deserialize;
use serde_json::json;

pub const RESOURCE: &str = AUDIT_RESOURCE;

async fn require_admin(
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &str,
    apply_from: &str,
) -> Result<(), BantoError> {
    if let Err(error) = authorize(session) {
        // まだ検証していない文字列なので、日付の長さまでしか残さない。
        let date: String = apply_from.chars().take(10).collect();
        let detail = json!({ "applyFrom": date });
        record_denied_as(audit, actor, origin, RESOURCE, Some(detail)).await;
        return Err(error);
    }
    Ok(())
}

/// 適用開始日に有効な時刻の前後と、変更後の版を残す。
async fn record(
    audit: &AuditLogService,
    actor: &AuditActor,
    origin: &str,
    action: &str,
    apply_from: &str,
    edit: &DayStartEdit,
) {
    record_write_as(
        audit,
        Some(actor),
        origin,
        action,
        RESOURCE,
        Some(apply_from),
        Some(json!({
            "applyFrom": apply_from,
            "before": edit.before,
            "after": edit.after,
            "revision": edit.settings.revision,
        })),
    )
    .await;
}

/// 設定の全体。変えられない相手には、変えた人の名前を除いて返す。読んでよい相手かは経路が確かめる。
pub async fn list_as(
    collect: &CollectorService,
    session: &FreeTrendActor,
) -> Result<ReportDayStartSettings, BantoError> {
    let settings = collect.report_day_starts().await?;
    Ok(match authorize(session) {
        Ok(()) => settings,
        Err(_) => settings.without_changed_by(),
    })
}

/// 適用開始日の追加。経路が検証したセッションを受け取り、権限と監査をここで扱う。
pub async fn add_as(
    collect: &CollectorService,
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &str,
    payload: &ReportDayStartPayload,
) -> Result<ReportDayStartSettings, BantoError> {
    require_admin(audit, actor, session, origin, &payload.apply_from).await?;
    let edit = collect
        .add_report_day_start(&actor.username, payload)
        .await?;
    record(audit, actor, origin, "create", &payload.apply_from, &edit).await;
    Ok(edit.settings)
}

/// 既にある適用開始日の時刻の変更（[`add_as`] と同じ権限・監査）。
pub async fn replace_as(
    collect: &CollectorService,
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &str,
    apply_from: &str,
    payload: &ReportDayStartTimePayload,
) -> Result<ReportDayStartSettings, BantoError> {
    require_admin(audit, actor, session, origin, apply_from).await?;
    let edit = collect
        .replace_report_day_start(&actor.username, apply_from, payload)
        .await?;
    record(audit, actor, origin, "update", apply_from, &edit).await;
    Ok(edit.settings)
}

/// 適用開始日の取り消し（[`add_as`] と同じ権限・監査）。
pub async fn remove_as(
    collect: &CollectorService,
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &str,
    apply_from: &str,
    expected_revision: Option<i64>,
) -> Result<ReportDayStartSettings, BantoError> {
    require_admin(audit, actor, session, origin, apply_from).await?;
    let edit = collect
        .remove_report_day_start(apply_from, expected_revision)
        .await?;
    record(audit, actor, origin, "delete", apply_from, &edit).await;
    Ok(edit.settings)
}

#[utoipa::path(
    get,
    path = "/api/report-day-starts",
    tag = "reports",
    operation_id = "report_day_starts_list",
    summary = "帳票の 1 日の始まりの設定",
    description = "日報・月報・年報に共通の 1 日の始まりの設定。適用開始日と時刻の一覧、今の版、今日の時刻、追加で選べる最も早い適用開始日を返す。どの適用開始日よりも前の日は 00:00。読み取り（`read` キーで足りる）。変えた人（`changedBy`）は管理者のログインだけに返し、ほかのロールと API キーには欄ごと省く。変更は管理者のログインだけで、API キーではできない。",
    responses(
        (status = 200, description = "1 日の始まりの設定", body = ReportDayStartSettings),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn list(
    State(collect): State<CollectorService>,
    actor: Actor,
) -> Result<Json<ReportDayStartSettings>, ApiError> {
    Ok(Json(list_as(&collect, &actor.free_trend_actor()).await?))
}

type Services = (CollectorService, AuditLogService);

async fn add(
    State((collect, audit)): State<Services>,
    actor: Actor,
    Json(payload): Json<ReportDayStartPayload>,
) -> Result<Json<ReportDayStartSettings>, RevisionConflictRejection> {
    Ok(Json(
        add_as(
            &collect,
            &audit,
            &actor.audit_actor(),
            &actor.free_trend_actor(),
            "rest",
            &payload,
        )
        .await?,
    ))
}

async fn replace(
    State((collect, audit)): State<Services>,
    actor: Actor,
    Path(apply_from): Path<String>,
    Json(payload): Json<ReportDayStartTimePayload>,
) -> Result<Json<ReportDayStartSettings>, RevisionConflictRejection> {
    Ok(Json(
        replace_as(
            &collect,
            &audit,
            &actor.audit_actor(),
            &actor.free_trend_actor(),
            "rest",
            &apply_from,
            &payload,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveQuery {
    expected_revision: Option<i64>,
}

async fn remove(
    State((collect, audit)): State<Services>,
    actor: Actor,
    Path(apply_from): Path<String>,
    Query(query): Query<RemoveQuery>,
) -> Result<Json<ReportDayStartSettings>, RevisionConflictRejection> {
    Ok(Json(
        remove_as(
            &collect,
            &audit,
            &actor.audit_actor(),
            &actor.free_trend_actor(),
            "rest",
            &apply_from,
            query.expected_revision,
        )
        .await?,
    ))
}

pub(super) fn reads(collect: CollectorService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/report-day-starts", get(list))
        .with_state(collect)
        .layer(middleware::from_fn_with_state(
            auth,
            require_session_or_api_key,
        ))
}

pub(super) fn writes(collect: CollectorService, audit: AuditLogService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/report-day-starts", post(add))
        .route(
            "/api/report-day-starts/{applyFrom}",
            put(replace).delete(remove),
        )
        .with_state((collect, audit))
        .layer(middleware::from_fn_with_state(auth, require_auth))
}

#[cfg(test)]
mod tests;
