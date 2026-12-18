//! #1323 のセッション専用ルート。API キーの拒否と CSRF 検査は親ルーターで行う。
use super::{Actor, RevisionConflictRejection};
use crate::{
    audit::AuditLogService,
    collect::CollectorService,
    ops::Via,
    trend_notes::{
        NoteCreate, NoteEdit, NoteList, NoteQuery, NoteVoid, TrendNote, TrendNoteService,
    },
};
use axum::{
    extract::{Path, State},
    middleware,
    routing::{get, post, put},
    Json, Router,
};
use banto_core::BantoError;
use banto_server::{require_auth, ApiError, AuthState};

#[derive(Clone)]
struct Notes {
    service: TrendNoteService,
    audit: AuditLogService,
}
impl Notes {
    async fn record(
        &self,
        actor: &Actor,
        action: &str,
        via: Via<'_>,
        result: Result<TrendNote, BantoError>,
    ) -> Result<Json<TrendNote>, RevisionConflictRejection> {
        match &result {
            Ok(note) => {
                actor
                    .record(
                        &self.audit,
                        "rest",
                        action,
                        "trend_notes",
                        Some(&note.id),
                        Some(serde_json::json!({"revision":note.revision,"tagId":note.tag_id})),
                    )
                    .await
            }
            Err(BantoError::Forbidden) => {
                actor.record_denied(&self.audit, &via, "trend_notes").await
            }
            Err(_) => {}
        }
        Ok(Json(result?))
    }
}
async fn list(
    State(s): State<Notes>,
    actor: Actor,
    Json(q): Json<NoteQuery>,
) -> Result<Json<NoteList>, ApiError> {
    Ok(Json(s.service.list(&actor.free_trend_actor(), &q).await?))
}
async fn history(
    State(s): State<Notes>,
    actor: Actor,
    Path(id): Path<String>,
) -> Result<Json<Vec<TrendNote>>, ApiError> {
    Ok(Json(
        s.service.history(&actor.free_trend_actor(), &id).await?,
    ))
}
async fn create(
    State(s): State<Notes>,
    actor: Actor,
    Json(q): Json<NoteCreate>,
) -> Result<Json<TrendNote>, RevisionConflictRejection> {
    let result = s.service.create(&actor.free_trend_actor(), &q).await;
    s.record(
        &actor,
        "create",
        Via::Rest {
            method: "POST",
            path: "/api/trend-notes",
        },
        result,
    )
    .await
}
async fn edit(
    State(s): State<Notes>,
    actor: Actor,
    Path(id): Path<String>,
    Json(q): Json<NoteEdit>,
) -> Result<Json<TrendNote>, RevisionConflictRejection> {
    let result = s.service.edit(&actor.free_trend_actor(), &id, &q).await;
    s.record(
        &actor,
        "update",
        Via::Rest {
            method: "PUT",
            path: "/api/trend-notes/{id}",
        },
        result,
    )
    .await
}
async fn cancel(
    State(s): State<Notes>,
    actor: Actor,
    Path(id): Path<String>,
    Json(q): Json<NoteVoid>,
) -> Result<Json<TrendNote>, RevisionConflictRejection> {
    let result = s.service.void(&actor.free_trend_actor(), &id, &q).await;
    s.record(
        &actor,
        "void",
        Via::Rest {
            method: "POST",
            path: "/api/trend-notes/{id}/void",
        },
        result,
    )
    .await
}
pub(super) fn router(collect: CollectorService, audit: AuditLogService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/trend-notes/query", post(list))
        .route("/api/trend-notes/{id}/history", get(history))
        .route("/api/trend-notes", post(create))
        .route("/api/trend-notes/{id}", put(edit))
        .route("/api/trend-notes/{id}/void", post(cancel))
        .with_state(Notes {
            service: TrendNoteService::new(collect),
            audit,
        })
        .layer(middleware::from_fn_with_state(auth, require_auth))
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_only_and_public_viewers_cannot_write() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use banto_server::{GrantKind, GrantSpec, Identity};
    use std::sync::Arc;
    use tower::ServiceExt;

    let (router, _, _, viewer, pool, auth) =
        super::tests::router_with_role_tokens_pool_and_auth().await;
    let kind = GrantKind::new(GrantKind::PUBLIC_VIEWER).unwrap();
    let spec = GrantSpec::new(
        kind.clone(),
        Identity {
            id: banto_server::PUBLIC_VIEWER_ID.into(),
            name: "閲覧".into(),
            role: "viewer".into(),
            account_id: None,
        },
        Arc::new(|| Box::pin(async { Ok(true) })),
    );
    let public = auth
        .issue_grant_token(&spec, auth.grant_generation(&kind))
        .unwrap();
    let key = crate::api_keys::ApiKeysService::new(pool.clone())
        .issue("writer", vec!["config".into()], None)
        .await
        .unwrap()
        .key;
    for (token, csrf) in [(&public, true), (&viewer, false), (&key, false)] {
        let mut req = Request::post("/api/trend-notes")
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json");
        if csrf {
            req = req.header("X-Banto-Client", "banto");
        }
        let body = serde_json::json!({"tagId":1,"timeMs":100,"text":"記録","requestId":"e2ba4105-16af-4724-85b9-c8b8baf8d1ad"});
        let response = router
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let denied: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE resource='trend_notes' AND result='denied'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(denied, 1);
}
