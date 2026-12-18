//! 自動印刷の管理と補助アプリによる引き取り。API キーを受けないため
//! 他の管理操作と同じく OpenAPI の公開対象外。
use super::Actor;
use crate::{audit::AuditLogService, free_trends::FreeTrendActor, reports::print, users::Role};
use axum::{
    extract::{Path, State},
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
use sqlx::SqlitePool;

pub const RESOURCE: &str = "report_print";
type Services = (SqlitePool, AuditLogService);

fn authorize(session: &FreeTrendActor) -> Result<(), BantoError> {
    match session {
        FreeTrendActor::Account {
            role: Role::Admin, ..
        }
        | FreeTrendActor::LocalDesktop { role: Role::Admin } => Ok(()),
        _ => Err(BantoError::Forbidden),
    }
}

pub async fn overview_as(
    pool: &SqlitePool,
    session: &FreeTrendActor,
) -> Result<print::Overview, BantoError> {
    authorize(session)?;
    print::overview(pool).await
}

pub async fn configure_as(
    pool: &SqlitePool,
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &str,
    id: i64,
    printer: Option<&str>,
) -> Result<(), BantoError> {
    if let Err(error) = authorize(session) {
        record_denied_as(audit, actor, origin, RESOURCE, Some(json!({"reportId":id}))).await;
        return Err(error);
    }
    print::configure(pool, id, printer).await?;
    record_write_as(
        audit,
        Some(actor),
        origin,
        "configure",
        RESOURCE,
        Some(&id.to_string()),
        Some(json!({"reportId":id,"printer":printer})),
    )
    .await;
    Ok(())
}

async fn overview(
    State((pool, _)): State<Services>,
    actor: Actor,
) -> Result<Json<print::Overview>, ApiError> {
    Ok(Json(overview_as(&pool, &actor.free_trend_actor()).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configure {
    // 未指定を無効化とみなさない。明示的な null のみ受け付ける。
    #[serde(deserialize_with = "Option::<String>::deserialize")]
    printer: Option<String>,
}

async fn configure(
    State((pool, audit)): State<Services>,
    actor: Actor,
    Path(id): Path<i64>,
    Json(body): Json<Configure>,
) -> Result<Json<()>, ApiError> {
    configure_as(
        &pool,
        &audit,
        &actor.audit_actor(),
        &actor.free_trend_actor(),
        "rest",
        id,
        body.printer.as_deref(),
    )
    .await?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    printer: String,
}

async fn claim(
    State((pool, _)): State<Services>,
    actor: Actor,
    Json(body): Json<Claim>,
) -> Result<Json<Option<print::Claim>>, ApiError> {
    authorize(&actor.free_trend_actor())?;
    Ok(Json(print::claim(&pool, &body.printer).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    token: String,
    submitted: bool,
}

async fn finish(
    State((pool, _)): State<Services>,
    actor: Actor,
    Path(id): Path<i64>,
    Json(body): Json<Finish>,
) -> Result<Json<()>, ApiError> {
    authorize(&actor.free_trend_actor())?;
    print::finish(&pool, id, &body.token, body.submitted).await?;
    Ok(Json(()))
}

/// 印刷補助はローカルログイン専用。参加版では LocalDesktop の grant でも扱わない。
async fn require_local(
    axum::Extension(joined): axum::Extension<super::actor::Joined>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Result<axum::response::Response, ApiError> {
    if joined.0 {
        return Err(BantoError::Forbidden.into());
    }
    Ok(next.run(request).await)
}

pub(super) fn router(pool: SqlitePool, audit: AuditLogService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/report-print", get(overview))
        .route("/api/report-print/{id}", put(configure))
        .route("/api/report-print/claim", post(claim))
        .route("/api/report-print/{id}/finish", post(finish))
        .with_state((pool, audit))
        .layer(middleware::from_fn(require_local))
        .layer(middleware::from_fn_with_state(auth, require_auth))
}
