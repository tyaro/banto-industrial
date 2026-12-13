use super::common::*;
use crate::api_keys::{ApiKeyLookup, ApiKeyMode, HubScopeChecks};
use axum::http::StatusCode;
use serde_json::{json, Value};

async fn preview(env: &TestEnv, id: i64) -> Value {
    let (status, body) = admin_get(
        &env.router,
        &format!("/api/api-keys/{id}/upgrade-preview"),
        &env.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn confirmation(p: &Value) -> Value {
    json!({"confirm":true,"expectedToken":p["expectedToken"]})
}

#[tokio::test]
async fn admin_upgrade_requires_current_preview_and_changes_only_the_confirmed_key() {
    let env = test_env().await;
    let publication = super::group_publication::fixture(&env).await;
    let (_, old) = legacy_api_key(
        &env.pool,
        "receiver",
        &["read:line1.fast.temp01", "admin", "ingest:#8"],
    )
    .await;
    let (_, other) = legacy_api_key(&env.pool, "also-reads", &["read"]).await;
    let id = old["id"].as_i64().unwrap();
    let path = format!("/api/api-keys/{id}/upgrade");
    let first = preview(&env, id).await;
    assert_eq!(first["readGroupCount"], 2);
    assert_eq!(first["legacyReadOnlyKeys"], json!(["also-reads"]));
    assert_eq!(first["retainedScopes"], json!(["admin", "ingest:#8"]));
    assert_eq!(first["writeEnabled"], false);
    assert_eq!(first["writeTargetCheckEnabled"], true);
    let output = first["writeTags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["externalName"] == "line1.fast.output")
        .unwrap();
    assert_eq!(output["routes"], json!(["rest", "grpc", "mcp"]));
    let key = old["key"].as_str().unwrap();
    assert!(!first.to_string().contains(key));
    for (token, expected) in [
        (key, StatusCode::UNAUTHORIZED),
        (env.viewer_token.as_str(), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            admin_get(&env.router, &format!("{path}-preview"), token)
                .await
                .0,
            expected
        );
        assert_eq!(
            admin_post(&env.router, &path, token, confirmation(&first))
                .await
                .0,
            expected
        );
    }
    let post =
        async |p: &Value| admin_post(&env.router, &path, &env.admin_token, confirmation(p)).await;
    let mut cancel = confirmation(&first);
    cancel["confirm"] = json!(false);
    assert_eq!(
        admin_post(&env.router, &path, &env.admin_token, cancel)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    let (status, _) = admin_put(
        &env.router,
        &publication,
        &env.admin_token,
        json!({"rest":false,"grpc":false,"mcp":false,"mqtt":true,"opcua":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(post(&first).await.0, StatusCode::CONFLICT);
    let hidden = preview(&env, id).await;
    assert_eq!(hidden["readGroupCount"], 1);
    assert!(!hidden["writeTags"]
        .to_string()
        .contains("line1.fast.output"));
    assert_eq!(
        admin_post(
            &env.router,
            "/api/write-control/enable",
            &env.admin_token,
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(post(&hidden).await.0, StatusCode::CONFLICT);
    let latest = preview(&env, id).await;
    assert_eq!(latest["writeEnabled"], true);
    let (one, two) = tokio::join!(post(&latest), post(&latest));
    let ((status, result), second) = if one.0 == StatusCode::OK {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(second.0, StatusCode::CONFLICT);
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["scopes"], json!(["admin", "ingest:#8"]));
    assert_eq!(post(&latest).await.0, StatusCode::CONFLICT);
    let ApiKeyLookup::Valid(ctx) = env.api_keys.lookup(key, 0).await.unwrap() else {
        panic!()
    };
    assert_eq!(ctx.mode, Some(ApiKeyMode::Published));
    assert!(ctx.has_admin_scope() && ctx.can_ingest(8) && ctx.has_write_scope("a.b.c"));
    let ApiKeyLookup::Valid(other) = env
        .api_keys
        .lookup(other["key"].as_str().unwrap(), 0)
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(other.mode, Some(ApiKeyMode::Legacy));
    assert!(!other.has_write_scope("a.b.c"));
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT actor_username,entity_id,detail,actor_uid FROM audit_log
         WHERE action='upgrade' AND resource='api_keys'",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].0.is_empty());
    assert!(!rows[0].3.is_empty());
    assert_eq!(rows[0].1, id.to_string());
    let detail: Value = serde_json::from_str(&rows[0].2).unwrap();
    assert_eq!(detail["beforeScopes"], old["scopes"]);
    assert_eq!(detail["writeTagCount"], latest["writeTagCount"]);
    assert!(!rows[0].2.contains(key));
}

#[tokio::test]
async fn upgrade_rolls_back_on_audit_error_and_preserves_expiry_and_trip() {
    let env = test_env().await;
    let (_, old) = legacy_api_key(&env.pool, "reader", &["read"]).await;
    let id = old["id"].as_i64().unwrap();
    let expires = env.manager.clock().now_ms() + 3_600_000;
    sqlx::query("UPDATE api_keys SET expires_at=? WHERE id=?")
        .bind(expires.to_string())
        .bind(id)
        .execute(&env.pool)
        .await
        .unwrap();
    let before = env.api_keys.trip(id).await.unwrap();
    let p = preview(&env, id).await;
    let path = format!("/api/api-keys/{id}/upgrade");
    sqlx::query(
        "CREATE TRIGGER fail_upgrade BEFORE INSERT ON audit_log
         WHEN NEW.action='upgrade' BEGIN SELECT RAISE(ABORT,'test'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    assert!(
        admin_post(&env.router, &path, &env.admin_token, confirmation(&p))
            .await
            .0
            .is_server_error()
    );
    assert_eq!(env.api_keys.list().await.unwrap()[0], before);
    sqlx::query("DROP TRIGGER fail_upgrade")
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(
        admin_post(&env.router, &path, &env.admin_token, confirmation(&p))
            .await
            .0,
        StatusCode::OK
    );
    let after = env.api_keys.list().await.unwrap().remove(0);
    assert_eq!(after.mode, Some(ApiKeyMode::Published));
    assert!(after.scopes.is_empty());
    assert_eq!(after.expires_at, Some(expires));
    assert_eq!(after.tripped_at, before.tripped_at);
    assert_eq!(after.prefix, before.prefix);
}

#[tokio::test]
async fn revoked_or_expired_key_is_previewable_for_reissue_but_cannot_be_upgraded() {
    let env = test_env().await;
    for name in ["expired", "revoked"] {
        let (_, key) = legacy_api_key(&env.pool, name, &["read"]).await;
        let id = key["id"].as_i64().unwrap();
        if name == "expired" {
            sqlx::query("UPDATE api_keys SET expires_at='1' WHERE id=?")
                .bind(id)
                .execute(&env.pool)
                .await
                .unwrap();
        } else {
            env.api_keys.revoke(id).await.unwrap();
        }
        let p = preview(&env, id).await;
        assert_eq!(p["expired"], name == "expired");
        assert_eq!(p["revokedAt"].is_string(), name == "revoked");
        let path = format!("/api/api-keys/{id}/upgrade");
        assert_eq!(
            admin_post(&env.router, &path, &env.admin_token, confirmation(&p))
                .await
                .0,
            StatusCode::CONFLICT
        );
    }
}
