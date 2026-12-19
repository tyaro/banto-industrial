use super::common::{
    admin_delete, admin_post, admin_put, issue_api_key, session_call, session_login,
    session_request, test_env, TestEnv, CLIENT_HEADER,
};
use crate::{
    db::Db,
    users::{Role, UsersService},
};
use axum::{body::Body, http::StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const PATH: &str = "/api/config-bundle?dryRun=true";

fn declaration() -> Value {
    json!({"version":1,"bundle":"leaps-main","connections":[{
        "name":"line1","protocol":"slmp","enabled":true,"simulation":false,
        "settings":{"host":"192.0.2.10","port":5007}
    }]})
}

async fn preview(env: &TestEnv, body: Value) -> (String, Value) {
    let req = session_request("PUT", PATH, Some(&env.admin_token), Some(body));
    let response = env.router.clone().oneshot(req).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(parts.status, StatusCode::OK, "{bytes:?}");
    let etag = parts.headers["etag"].to_str().unwrap();
    assert!(etag.starts_with('"') && etag.ends_with('"') && etag.len() == 66);
    assert_eq!(parts.headers["cache-control"], "no-store");
    (etag.into(), serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn preview_only_accepts_explicit_dry_run_from_admin_session() {
    let env = test_env().await;
    let router = &env.router;
    let admin = &env.admin_token;
    UsersService::new(Db::Sqlite(env.pool.clone()))
        .create_user("editor1", "password123", "編集者", Role::Editor)
        .await
        .unwrap();
    let editor = session_login(router, "editor1", false).await;
    let (status, key) = issue_api_key(router, admin, "bundle-test", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    for (token, expected) in [
        (editor.as_str(), StatusCode::FORBIDDEN),
        (env.viewer_token.as_str(), StatusCode::FORBIDDEN),
        (key["key"].as_str().unwrap(), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(
            admin_put(router, PATH, token, declaration()).await.0,
            expected
        );
    }
    let request = || session_request("PUT", PATH, Some(admin), Some(declaration()));
    let mut csrf = request();
    csrf.headers_mut().remove(CLIENT_HEADER.0);
    assert_eq!(session_call(router, csrf).await.0, StatusCode::FORBIDDEN);
    for path in [
        "/api/config-bundle",
        "/api/config-bundle?dryRun=false",
        "/api/config-bundle?dryRun=true&dryRun=false",
    ] {
        let (status, reply) = admin_put(router, path, admin, declaration()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(reply["field_errors"][0]["field"], "dryRun");
    }
    let mut raw = request();
    *raw.body_mut() = Body::from(r#"{"version":1,"bundle":"private","bundle":"ok"}"#);
    let (status, reply) = session_call(router, raw).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!reply.to_string().contains("private"));
}

async fn counts_and_revision(env: &TestEnv) -> (i64, i64, i64, u64) {
    let (connections, pending, audit):(i64,i64,i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM plc_connections), (SELECT COUNT(*) FROM pending_changes), (SELECT COUNT(*) FROM audit_log)"
    ).fetch_one(&env.pool).await.unwrap();
    (
        connections,
        pending,
        audit,
        env.manager.catalog_with_revision().1,
    )
}

#[tokio::test]
async fn preview_is_read_only_and_binds_confirmation_to_declaration_and_saved_settings() {
    let env = test_env().await;
    let before = counts_and_revision(&env).await;
    let (first, add) = preview(&env, declaration()).await;
    assert_eq!(add["dryRun"], true);
    assert_eq!(add["add"][0]["name"], "line1");
    assert_eq!(add["blockers"], json!([]));
    assert!(add["savedRevision"].is_string());
    assert_eq!(add.get("appliedRevision"), Some(&Value::Null));
    assert_eq!(add["applied"], false);
    let mut equivalent = declaration();
    equivalent["prune"] = json!(false);
    equivalent["connections"][0]["settings"]["cpu_type"] = json!("R");
    assert_eq!(
        preview(&env, equivalent.clone()).await,
        (first.clone(), add.clone())
    );
    equivalent["bundle"] = json!("other");
    assert_ne!(preview(&env, equivalent).await.0, first);
    assert_eq!(counts_and_revision(&env).await, before);

    let (status, saved) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        declaration()["connections"][0].clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let after = counts_and_revision(&env).await;
    let (second, identical) = preview(&env, declaration()).await;
    assert_ne!(first, second);
    assert_ne!(identical["savedRevision"], add["savedRevision"]);
    for field in ["add", "change", "remove"] {
        assert_eq!(identical[field], json!([]), "{identical}");
    }
    let mut changed = declaration();
    changed["connections"][0]["settings"]["port"] = json!(5010);
    let (_, change) = preview(&env, changed).await;
    assert_eq!(change["change"][0]["name"], "line1");
    assert_eq!(preview(&env, declaration()).await, (second, identical));
    assert_eq!(counts_and_revision(&env).await, after);
}

#[tokio::test]
async fn preview_matches_admin_resources_and_counts_only_undeclared_group_tags() {
    let env = test_env().await;
    let create = async |path: &str, body: Value| {
        let (status, reply) = admin_post(&env.router, path, &env.admin_token, body).await;
        assert!(status.is_success(), "{path}: {reply}");
        reply
    };
    let mut desired = declaration();
    let conn = create("/api/plc-connections", desired["connections"][0].clone()).await;
    let group = create(
        "/api/collection-groups",
        json!({"plcConnectionId":conn["id"],"name":"fast","periodMs":1000,"enabled":true}),
    )
    .await;
    desired["groups"] = json!([{
        "connection":"line1","name":"fast","periodMs":1000,"enabled":true,
        "publication":{"rest":true,"grpc":true,"opcua":true,"mcp":true,"mqtt":true}
    }]);
    let mut tags = Vec::new();
    for (name, address, writable, kind) in [
        ("alive", "D101", true, "heartbeat"),
        ("count", "D102", false, "normal"),
        ("output", "D103", true, "normal"),
    ] {
        let mut tag = json!({"name":name,"address":address,"dataType":"i16","enabled":true,
            "writable":writable,"writeKind":kind});
        let mut payload = tag.clone();
        payload["collectionGroupId"] = group["id"].clone();
        create("/api/tags", payload).await;
        tag["connection"] = json!("line1");
        tag["group"] = json!("fast");
        tags.push(tag);
    }
    desired["tags"] = Value::Array(tags);
    let block = json!({"name":"line1.plan.rows","connection":"line1","address":"ZR100000",
        "wordCount":320016,"writable":true,"timing":{"deadlineMs":2000,"reserveMs":200,"stepMs":35}});
    create("/api/word-blocks", block.clone()).await;
    desired["wordBlocks"] = json!([block]);

    let before = counts_and_revision(&env).await;
    assert!(env.manager.sessions().connection_ids().is_empty());
    let initial = preview(&env, desired.clone()).await;
    for field in ["add", "change", "remove", "blockers"] {
        assert_eq!(initial.1[field], json!([]), "{}", initial.1);
    }
    let mut changed = desired.clone();
    changed["groups"][0]["periodMs"] = json!(500);
    for (declared, other, writable) in [(3, 0, 0), (1, 2, 1)] {
        changed["tags"].as_array_mut().unwrap().truncate(declared);
        let (_, reply) = preview(&env, changed.clone()).await;
        assert_eq!(reply["add"], json!([]));
        assert_eq!(reply["remove"], json!([]));
        assert_eq!(reply["change"].as_array().unwrap().len(), 1, "{reply}");
        let change = &reply["change"][0];
        assert_eq!(change["kind"], "group");
        assert_eq!(change["field"], "periodMs");
        assert_eq!(change["before"], 1000);
        assert_eq!(change["after"], 500);
        assert_eq!(change["undeclaredTagCount"], other);
        assert_eq!(change["undeclaredWritableTagCount"], writable);
    }
    assert_eq!(preview(&env, desired).await, initial);
    assert_eq!(counts_and_revision(&env).await, before);
    assert!(env.manager.sessions().connection_ids().is_empty());
}

#[tokio::test]
async fn unchanged_diff_still_detects_publication_and_group_recreation() {
    let env = test_env().await;
    let (router, token) = (&env.router, &env.admin_token);
    let (status, conn) = admin_post(
        router,
        "/api/plc-connections",
        token,
        declaration()["connections"][0].clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conn}");
    let create = async || {
        let (status, group) = admin_post(
            router,
            "/api/collection-groups",
            token,
            json!({"name":"fast","periodMs":1000,"plcConnectionId":conn["id"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{group}");
        group["id"].as_i64().unwrap()
    };
    let id = create().await;
    let path = format!("/api/collection-groups/{id}");
    let (first, initial) = preview(&env, declaration()).await;
    let routes = json!({"rest":false,"mqtt":true,"grpc":true,"mcp":true,"opcua":true});
    let (status, reply) = admin_put(router, &format!("{path}/publication"), token, routes).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let published = preview(&env, declaration()).await;
    assert!(admin_delete(router, &path, token).await.0.is_success());
    assert_ne!(id, create().await);
    for (tag, reply) in [published, preview(&env, declaration()).await] {
        assert_eq!(reply["change"], json!([]));
        assert_ne!(reply["savedRevision"], initial["savedRevision"]);
        assert_ne!(tag, first);
    }
}

#[tokio::test]
async fn preview_reports_running_and_pending_without_enqueuing() {
    let env = test_env().await;
    let post =
        async |path: &str, body: Value| admin_post(&env.router, path, &env.admin_token, body).await;
    assert_eq!(
        post("/api/collection/start", json!({})).await.0,
        StatusCode::OK
    );
    let (running, reply) = preview(&env, declaration()).await;
    assert_eq!(reply["blockers"], json!(["collectionRunning"]));
    assert_eq!(
        post(
            "/api/plc-connections",
            declaration()["connections"][0].clone()
        )
        .await
        .0,
        StatusCode::ACCEPTED
    );
    let before = counts_and_revision(&env).await;
    let (pending, reply) = preview(&env, declaration()).await;
    assert_ne!(running, pending);
    assert_eq!(
        reply["blockers"],
        json!(["collectionRunning", "pendingChanges"])
    );
    assert_eq!(counts_and_revision(&env).await, before);
    assert_eq!(
        post("/api/collection/stop", json!({})).await.0,
        StatusCode::OK
    );
}
