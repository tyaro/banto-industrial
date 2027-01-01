//! 反映待ちの適用・取り消し・再試行を、今の状態ではできないときの応答（409）。

use super::common::{admin_post, audit_rows_for, test_env};
use crate::pending_changes::PendingChangesService;
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn pending_change_in_the_wrong_state_is_a_conflict() {
    const MARKER: &str = "payload-marker-7f3a";
    let env = test_env().await;
    let pending = PendingChangesService::new(env.pool.clone());
    let create = || async {
        pending
            .create_pending(
                "tags.create",
                &json!({ "name": MARKER }),
                0,
                None,
                None,
                None,
            )
            .await
            .unwrap()
            .id
    };

    let applied = create().await;
    pending.start_applying(applied).await.unwrap();
    pending.mark_applied(applied).await.unwrap();
    let canceled = create().await;
    pending.cancel_pending(canceled).await.unwrap();
    let applying = create().await;
    pending.start_applying(applying).await.unwrap();
    let failed = create().await;
    pending.start_applying(failed).await.unwrap();
    pending.mark_failed(failed, "boom").await.unwrap();

    let rows = || async {
        sqlx::query_as::<_, (i64, String, String, Option<String>)>(
            "SELECT id, state, updated_at, failure_reason FROM pending_changes ORDER BY id",
        )
        .fetch_all(&env.pool)
        .await
        .unwrap()
    };
    let before = rows().await;
    let audits = audit_rows_for(&env.pool, "pending_changes").await;

    for (id, action, expected) in [
        (applied, "apply", "適用済み"),
        (applied, "cancel", "適用済み"),
        (applied, "requeue", "適用済み"),
        (canceled, "apply", "取り消し済み"),
        (canceled, "requeue", "取り消し済み"),
        (applying, "apply", "適用の途中"),
        (applying, "cancel", "適用の途中"),
        (applying, "requeue", "適用の途中"),
        (failed, "apply", "適用に失敗"),
    ] {
        let (status, body) = admin_post(
            &env.router,
            &format!("/api/pending-changes/{id}/{action}"),
            &env.admin_token,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{action} {expected}: {body}");
        assert_eq!(body["kind"], "conflict", "{body}");
        assert!(
            body["message"].as_str().unwrap().contains(expected),
            "{body}"
        );
        assert!(body.get("current").is_none(), "{body}");
        assert!(!body.to_string().contains(MARKER), "{body}");
    }
    assert_eq!(rows().await, before);
    assert_eq!(audit_rows_for(&env.pool, "pending_changes").await, audits);

    for action in ["apply", "cancel", "requeue"] {
        let (status, body) = admin_post(
            &env.router,
            &format!("/api/pending-changes/999999/{action}"),
            &env.admin_token,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{action}: {body}");
    }
}
