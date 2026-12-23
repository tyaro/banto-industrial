//! 警報接続は管理者のセッション専用。API キー・OpenAPI・MCP の対象外。
use super::Actor;
use crate::{
    alarm_feed::{Change, Service, Status},
    audit::AuditLogService,
    free_trends::FreeTrendActor,
    users::Role,
};
use axum::{
    extract::{rejection::JsonRejection, State},
    middleware,
    routing::get,
    Json, Router,
};
use banto_core::BantoError;
use banto_server::{
    require_auth,
    routes::{record_denied_as, AuditActor},
    ApiError, AuthState,
};
use serde_json::Value;

pub const RESOURCE: &str = "alarm_feed";

/// 管理者のログインのセッションか（`report_day_starts` も使う）。
pub(super) fn authorize(session: &FreeTrendActor) -> Result<(), BantoError> {
    match session {
        FreeTrendActor::Account {
            role: Role::Admin, ..
        }
        | FreeTrendActor::Subject {
            role: Role::Admin, ..
        }
        | FreeTrendActor::LocalDesktop { role: Role::Admin } => Ok(()),
        _ => Err(BantoError::Forbidden),
    }
}

pub async fn get_as(service: &Service, session: &FreeTrendActor) -> Result<Status, BantoError> {
    authorize(session)?;
    service.request(None).await
}

fn malformed() -> BantoError {
    BantoError::Validation {
        field_errors: vec![banto_core::FieldError {
            field: "input".into(),
            message: "警報サーバーの設定の形式を確認してください。".into(),
        }],
    }
}

pub async fn set_as(
    service: &Service,
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &'static str,
    input: Value,
) -> Result<Status, BantoError> {
    if let Err(err) = authorize(session) {
        record_denied_as(audit, actor, origin, RESOURCE, None).await;
        return Err(err);
    }
    // JSON の型違いでも入力値やフィールド名をエラーに含めない。
    let input = serde_json::from_value(input).map_err(|_| malformed())?;
    service
        .request(Some(Change {
            input,
            audit: audit.clone(),
            actor: actor.clone(),
            origin,
        }))
        .await
}

async fn read(
    State((service, _)): State<(Service, AuditLogService)>,
    actor: Actor,
) -> Result<Json<Status>, ApiError> {
    Ok(Json(get_as(&service, &actor.free_trend_actor()).await?))
}

async fn write(
    State((service, audit)): State<(Service, AuditLogService)>,
    actor: Actor,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Status>, ApiError> {
    let Json(input) = body.map_err(|_| malformed())?;
    Ok(Json(
        set_as(
            &service,
            &audit,
            &actor.audit_actor(),
            &actor.free_trend_actor(),
            "rest",
            input,
        )
        .await?,
    ))
}

pub(super) fn router(service: Service, audit: AuditLogService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/alarm-feed", get(read).put(write))
        .with_state((service, audit))
        .layer(middleware::from_fn_with_state(auth, require_auth))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{alarm_feed::channel, instance_lock::ChronoGazerHost};
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tokio::sync::watch;
    use tower::ServiceExt;

    #[tokio::test]
    async fn only_admins_read_or_change_the_connection() {
        let (_, admin, editor, viewer, pool, auth) =
            crate::rest::tests::router_with_role_tokens_pool_and_auth().await;
        let audit = AuditLogService::new(crate::db::Db::Sqlite(pool.clone()));
        let (service, controller) = channel("unused".into(), ChronoGazerHost::Serve);
        let (stop, signal) = watch::channel(false);
        let task = tokio::spawn(controller.run(pool.clone(), None, signal));
        let joined = FreeTrendActor::from_subject("operator", "admin", Some("sub-1"));
        assert!(get_as(&service, &joined).await.is_ok());
        assert!(get_as(&service, &FreeTrendActor::ReadOnly).await.is_err());
        let app = router(service, audit, auth);
        for (token, method, expected) in [
            (&admin, "GET", StatusCode::OK),
            (&editor, "GET", StatusCode::FORBIDDEN),
            (&viewer, "PUT", StatusCode::FORBIDDEN),
            (&admin, "PUT", StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let req = Request::builder()
                .method(method)
                .uri("/api/alarm-feed")
                .header("Authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"apiKey":"fixture-secret","enabled":"fixture-secret"}"#,
                ))
                .unwrap();
            let response = app.clone().oneshot(req).await.unwrap();
            assert_eq!(response.status(), expected);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("fixture-secret"));
            if expected == StatusCode::OK {
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["state"], "disabled");
                assert_eq!(body["hasKey"], false);
                assert!(body.get("apiKey").is_none());
            }
        }
        let count:i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE resource='alarm_feed' AND result='denied' AND COALESCE(detail,'') NOT LIKE '%fixture-secret%'").fetch_one(&pool).await.unwrap();
        assert_eq!(count, 1);
        stop.send_replace(true);
        task.await.unwrap();
    }
}
