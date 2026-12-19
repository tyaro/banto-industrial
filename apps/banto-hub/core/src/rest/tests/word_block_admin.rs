use super::common::{admin_delete, admin_get, admin_post, issue_api_key, test_env, v1_get};
use axum::http::StatusCode;
use serde_json::{json, Value};

const ROOT: &str = "/api/word-blocks";
const ITEM: &str = "/api/word-blocks/line1.plan.rows";

fn block() -> Value {
    json!({
        "name":"line1.plan.rows","connection":"line1","address":"ZR100000",
        "wordCount":320016,"writable":true,
        "timing":{"deadlineMs":2000,"reserveMs":500,"stepMs":50}
    })
}

#[tokio::test]
async fn admin_session_and_csrf_are_required_for_word_blocks() {
    let env = test_env().await;
    let router = &env.router;
    let (status, key) = issue_api_key(router, &env.admin_token, "block-test", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        v1_get(router, &env.admin_token, ROOT).await.0,
        StatusCode::FORBIDDEN
    );
    for (token, expected) in [
        (env.viewer_token.as_str(), StatusCode::FORBIDDEN),
        (key["key"].as_str().unwrap(), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(admin_get(router, ROOT, token).await.0, expected);
        assert_eq!(admin_post(router, ROOT, token, block()).await.0, expected);
        assert_eq!(admin_delete(router, ITEM, token).await.0, expected);
    }
}

#[tokio::test]
async fn word_block_changes_only_while_stopped_with_audit() {
    let env = test_env().await;
    let router = &env.router;
    let token = &env.admin_token;
    let (status, conn) = admin_post(
        router,
        "/api/plc-connections",
        token,
        json!({
            "name":"line1","protocol":"slmp","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":15101}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conn}");
    let (status, group) = admin_post(
        router,
        "/api/collection-groups",
        token,
        json!({
            "name":"fast","plcConnectionId":conn["id"],"periodMs":1000
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let mut invalid = block();
    invalid["wordCount"] = json!(0);
    assert_eq!(
        admin_post(router, ROOT, token, invalid).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, saved) = admin_post(router, ROOT, token, block()).await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    assert_eq!(saved, block());
    assert_eq!(
        admin_post(router, ROOT, token, block()).await.0,
        StatusCode::CONFLICT
    );

    let (status, start) = admin_post(router, "/api/collection/start", token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let mut other = block();
    other["name"] = json!("line1.plan.other");
    other["address"] = json!("ZR500000");
    assert_eq!(
        admin_post(router, ROOT, token, other).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        admin_delete(router, ITEM, token).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        admin_get(router, ROOT, token).await,
        (StatusCode::OK, json!([block()]))
    );
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(pending, 0);
    assert_eq!(
        admin_post(router, "/api/collection/stop", token, json!({}))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        admin_delete(router, ITEM, token).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        admin_delete(router, ITEM, token).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        admin_get(router, ROOT, token).await,
        (StatusCode::OK, json!([]))
    );
    let actors:Vec<String>=sqlx::query_scalar("SELECT actor_username FROM audit_log WHERE resource='word_blocks' AND result='ok' ORDER BY id").fetch_all(&env.pool).await.unwrap();
    assert_eq!(actors, ["testadmin", "testadmin"]);
}
