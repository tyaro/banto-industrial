use super::common::{
    admin_delete, admin_get, admin_post, issue_api_key, test_env, v1_get, TestEnv, CLIENT_HEADER,
};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

#[tokio::test]
async fn db_management_requires_admin_session_and_csrf_even_for_key_issuance() {
    let env = test_env().await;
    let (status, issued) =
        issue_api_key(&env.router, &env.admin_token, "tag-admin", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    for path in ["/api/db-keys", "/api/db-resources"] {
        assert_eq!(
            v1_get(&env.router, &env.admin_token, path).await.0,
            StatusCode::FORBIDDEN
        );
        for (token, expected) in [
            (env.viewer_token.as_str(), StatusCode::FORBIDDEN),
            (issued["key"].as_str().unwrap(), StatusCode::UNAUTHORIZED),
        ] {
            assert_eq!(admin_get(&env.router, path, token).await.0, expected);
            assert_eq!(
                admin_post(&env.router, path, token, json!({})).await.0,
                expected
            );
        }
        assert_eq!(
            admin_get(&env.router, path, &env.admin_token).await,
            (StatusCode::OK, json!([]))
        );
    }
}

async fn request(
    env: &TestEnv,
    method: &str,
    path: &str,
    etag: Option<&str>,
    body: Value,
    expected: StatusCode,
) -> (Value, Option<String>) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("Authorization", format!("Bearer {}", env.admin_token))
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
        .header("content-type", "application/json");
    if let Some(tag) = etag {
        request = request.header("if-match", tag);
    }
    let response = env
        .router
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    assert_eq!(response.headers()["cache-control"], "no-store");
    let version = response
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
        version,
    )
}

async fn draft(env: &TestEnv) -> (i64, Value, String) {
    let (status, conn) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({"name":"erp-db","protocol":"postgres","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":5432,"database":"erp","username":"reader"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conn}");
    let definition = json!({"connectionId":conn["id"],"schema":"public","table":"recipes",
        "columns":[{"name":"rpm","column":"rpm","role":"output","dataType":"int32","nullable":false}]});
    let (created, tag) = request(
        env,
        "POST",
        "/api/db-resources",
        None,
        json!({"name":"recipes","kind":"dataset","definition":definition}),
        StatusCode::CREATED,
    )
    .await;
    let tag = tag.unwrap();
    assert_eq!(tag, format!("\"{}\"", created["generation"]));
    (created["id"].as_i64().unwrap(), definition, tag)
}

#[tokio::test]
async fn page_draft_can_be_read_and_recreated_for_another_connection() {
    let env = test_env().await;
    let (id, mut definition, tag) = draft(&env).await;
    definition["mode"] = json!("page");
    definition["page"] = json!({"key":["rpm"],"filters":[{"column":"rpm","ops":["gte"]}],
        "sorts":[[{"column":"rpm","direction":"desc"}]],"maxPageSize":50});
    let path = format!("/api/db-resources/{id}");
    request(
        &env,
        "PUT",
        &path,
        Some(&tag),
        json!({"definition":definition}),
        StatusCode::OK,
    )
    .await;
    let (row, _) = request(&env, "GET", &path, None, Value::Null, StatusCode::OK).await;
    assert_eq!(row["draft"]["page"], definition["page"]);
    let (status, conn) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({
            "name":"destination","protocol":"postgres","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":5432,"database":"other","username":"reader"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut copied = row["draft"].clone();
    copied["connectionId"] = conn["id"].clone();
    let (result, _) = request(
        &env,
        "POST",
        "/api/db-resources",
        None,
        json!({
            "name":"recipes_copy","kind":"dataset","definition":copied
        }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(result["draft"], copied);
    assert_eq!(result["validated"], false);
    assert!(result["contractVersion"].is_null());
}

#[tokio::test]
async fn draft_changes_require_current_strong_etag() {
    let env = test_env().await;
    let (id, mut definition, tag) = draft(&env).await;
    let path = format!("/api/db-resources/{id}");
    let (row, version) = request(&env, "GET", &path, None, Value::Null, StatusCode::OK).await;
    assert_eq!(version.as_deref(), Some(tag.as_str()));
    assert_eq!(row["validated"], false);
    for action in ["validate", "activate", "disable"] {
        request(
            &env,
            "POST",
            &format!("{path}/{action}"),
            None,
            Value::Null,
            StatusCode::PRECONDITION_REQUIRED,
        )
        .await;
    }
    request(
        &env,
        "POST",
        &format!("{path}/activate"),
        Some(&tag),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;
    definition["table"] = json!("recipes_2");
    let body = json!({"definition":definition});
    request(
        &env,
        "PUT",
        &path,
        None,
        body.clone(),
        StatusCode::PRECONDITION_REQUIRED,
    )
    .await;
    request(
        &env,
        "PUT",
        &path,
        Some(&format!("W/{tag}")),
        body.clone(),
        StatusCode::PRECONDITION_FAILED,
    )
    .await;
    let (updated, next) = request(&env, "PUT", &path, Some(&tag), body, StatusCode::OK).await;
    assert_eq!(updated["draft"]["table"], "recipes_2");
    request(
        &env,
        "DELETE",
        &path,
        Some(&tag),
        Value::Null,
        StatusCode::PRECONDITION_FAILED,
    )
    .await;
    request(
        &env,
        "DELETE",
        &path,
        next.as_deref(),
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;
    let rejected: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM hub_db_audit
        WHERE resource_id=? AND action='delete' AND result='http_412'
          AND previous_generation=? AND actor<>''",
    )
    .bind(id)
    .bind(row["generation"].as_i64().unwrap())
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(rejected, 1);
    request(&env, "GET", &path, None, Value::Null, StatusCode::NOT_FOUND).await;
}

#[tokio::test]
async fn db_key_secret_only_appears_at_issue_and_is_not_a_tag_key_or_session() {
    let env = test_env().await;
    let (id, _, tag) = draft(&env).await;
    // PostgreSQL への外部通信だけを省き、検証済みの下書きから開始する。
    sqlx::query("UPDATE hub_db_resource_versions SET validated=1 WHERE resource_id=?")
        .bind(id)
        .execute(&env.pool)
        .await
        .unwrap();
    let (active, _) = request(
        &env,
        "POST",
        &format!("/api/db-resources/{id}/activate"),
        Some(&tag),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    let (issued,_)=request(&env,"POST","/api/db-keys",None,json!({
        "name":"reader","expiresAt":"2099-01-01T00:00:00Z",
        "grants":[{"resourceId":id,"contractVersion":active["contractVersion"],"operations":["schema","rows"]}]
    }),StatusCode::CREATED).await;
    let secret = issued["secret"].as_str().unwrap();
    assert!(!secret.is_empty());
    assert_eq!(
        v1_get(&env.router, secret, "/api/v1/tags").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        admin_get(&env.router, "/api/db-keys", secret).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_, list) = admin_get(&env.router, "/api/db-keys", &env.admin_token).await;
    assert!(!list.to_string().contains(secret));
    assert!(list[0].get("hash").is_none());
    assert_eq!(list[0], issued["key"]);
    let path = format!("/api/db-keys/{}", list[0]["id"]);
    assert_eq!(
        admin_delete(&env.router, &path, &env.admin_token).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        admin_get(&env.router, "/api/db-keys", &env.admin_token)
            .await
            .1[0]["revoked"],
        true
    );
}
