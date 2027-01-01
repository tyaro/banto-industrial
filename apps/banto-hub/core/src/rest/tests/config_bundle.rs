use super::common::{
    admin_delete, admin_post, admin_put, issue_api_key, session_call, session_login,
    session_request, test_env, test_env_with_drivers, TestEnv, CLIENT_HEADER,
};
use crate::{
    db::Db,
    users::{Role, UsersService},
};
use axum::{body::Body, http::StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const PATH: &str = "/api/config-bundle?dryRun=true";
const APPLY: &str = "/api/config-bundle?dryRun=false";

fn declaration() -> Value {
    json!({"version":2,"bundle":"app-main","connections":[{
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

async fn submit(env: &TestEnv, body: &Value, etag: &str) -> (StatusCode, Value) {
    let mut req = session_request("PUT", APPLY, Some(&env.admin_token), Some(body.clone()));
    req.headers_mut().insert("if-match", etag.parse().unwrap());
    session_call(&env.router, req).await
}

async fn apply(env: &TestEnv, body: &Value, etag: &str, expected: StatusCode) -> Value {
    let (status, reply) = submit(env, body, etag).await;
    assert_eq!(status, expected, "{reply}");
    reply
}

#[tokio::test]
async fn bundle_requires_admin_session_and_explicit_mode() {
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
        for mode in [PATH, APPLY] {
            assert_eq!(
                admin_put(router, mode, token, declaration()).await.0,
                expected
            );
        }
    }
    let request = || session_request("PUT", PATH, Some(admin), Some(declaration()));
    for mode in [PATH, APPLY] {
        let mut csrf = session_request("PUT", mode, Some(admin), Some(declaration()));
        csrf.headers_mut().remove(CLIENT_HEADER.0);
        assert_eq!(session_call(router, csrf).await.0, StatusCode::FORBIDDEN);
    }
    for path in [
        "/api/config-bundle",
        "/api/config-bundle?dryRun=true&dryRun=false",
    ] {
        let (status, reply) = admin_put(router, path, admin, declaration()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(reply["field_errors"][0]["field"], "dryRun");
    }
    let mut raw = request();
    *raw.body_mut() = Body::from(r#"{"version":2,"bundle":"private","bundle":"ok"}"#);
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
        "connection":"line1","name":"fast","periodMs":1000,"enabled":true,"writable":true,
        "publication":{"rest":true,"grpc":true,"opcua":true,"mcp":true,"mqtt":true}
    }]);
    let mut tags = Vec::new();
    for (name, address, kind) in [
        ("alive", "D101", "heartbeat"),
        ("count", "D102", "normal"),
        ("output", "D103", "normal"),
    ] {
        let mut tag = json!({"name":name,"address":address,"dataType":"i16","enabled":true,
            "writeKind":kind});
        let mut payload = tag.clone();
        payload["collectionGroupId"] = group["id"].clone();
        create("/api/tags", payload).await;
        tag["connection"] = json!("line1");
        tag["group"] = json!("fast");
        tags.push(tag);
    }
    desired["tags"] = Value::Array(tags);
    sqlx::query("UPDATE tags SET writable = 0 WHERE name = 'count'")
        .execute(&env.pool)
        .await
        .unwrap();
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
    assert_eq!(
        initial.1["readOnlyTags"],
        json!([{"connection":"line1","group":"fast","name":"count"}])
    );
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
    apply(
        &env,
        &declaration(),
        &first,
        StatusCode::PRECONDITION_FAILED,
    )
    .await;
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
    apply(&env, &declaration(), &running, StatusCode::CONFLICT).await;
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
    let (stopped, reply) = preview(&env, declaration()).await;
    assert_eq!(reply["blockers"], json!(["pendingChanges"]));
    apply(&env, &declaration(), &stopped, StatusCode::CONFLICT).await;
    assert_eq!(counts_and_revision(&env).await.1, before.1);
}

fn full_bundle() -> Value {
    let mut body = declaration();
    body["groups"] = json!([{
        "connection":"line1","name":"fast","periodMs":1000,"enabled":true,"writable":true,
        "publication":{"rest":false,"grpc":true,"opcua":true,"mcp":true,"mqtt":true}
    }]);
    body["tags"] = json!([{
        "connection":"line1","group":"fast","name":"alive","address":"D101",
        "dataType":"i16","enabled":true,"writeKind":"heartbeat"
    }]);
    body["wordBlocks"] = json!([{
        "name":"line1.plan.rows","connection":"line1","address":"ZR100000",
        "wordCount":320016,"writable":true,"timing":{"deadlineMs":2000,"reserveMs":200,"stepMs":35}
    }]);
    body
}

async fn successes(env: &TestEnv) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE resource='config_bundle' AND result='ok'",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn apply_requires_a_single_fresh_strong_confirmation_of_this_body() {
    let env = test_env().await;
    let body = declaration();
    let before = counts_and_revision(&env).await;
    let (etag, _) = preview(&env, body.clone()).await;
    assert_eq!(
        admin_put(&env.router, APPLY, &env.admin_token, body.clone())
            .await
            .0,
        StatusCode::PRECONDITION_REQUIRED
    );
    for invalid in [
        "*".to_owned(),
        format!("W/{etag}"),
        format!("{etag}, {etag}"),
    ] {
        apply(&env, &body, &invalid, StatusCode::PRECONDITION_FAILED).await;
    }
    let mut changed = body.clone();
    changed["connections"][0]["settings"]["port"] = json!(5010);
    apply(&env, &changed, &etag, StatusCode::PRECONDITION_FAILED).await;
    assert_eq!(counts_and_revision(&env).await.0, before.0);
    assert_eq!(successes(&env).await, 0);
}

#[tokio::test]
async fn audit_failure_rolls_back_bundle_then_retry_and_noop_record_only_one_success() {
    let env = test_env().await;
    let body = full_bundle();
    let (etag, diff) = preview(&env, body.clone()).await;
    assert_eq!(diff["add"].as_array().unwrap().len(), 4);
    let before = counts_and_revision(&env).await;
    sqlx::query(
        "CREATE TRIGGER fail_bundle BEFORE INSERT ON audit_log
        WHEN NEW.resource = 'config_bundle' BEGIN SELECT RAISE(ABORT,'test'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    apply(&env, &body, &etag, StatusCode::INTERNAL_SERVER_ERROR).await;
    assert_eq!(counts_and_revision(&env).await, before);
    assert_eq!(
        preview(&env, body.clone()).await,
        (etag.clone(), diff.clone())
    );
    assert!(env.manager.tag_map().get("line1.fast.alive").is_none());
    sqlx::query("DROP TRIGGER fail_bundle")
        .execute(&env.pool)
        .await
        .unwrap();
    let saved = apply(&env, &body, &etag, StatusCode::OK).await;
    assert_eq!(saved["saved"], true);
    assert_eq!(saved["applied"], true);
    assert_ne!(saved["savedRevision"], diff["savedRevision"]);
    for field in ["add", "change", "remove"] {
        assert_eq!(saved[field], diff[field]);
    }
    let catalog = env.manager.tag_map();
    let tag = catalog.get("line1.fast.alive").unwrap();
    assert!(tag.writable && tag.heartbeat);
    assert!(env
        .manager
        .published(crate::hub::Route::Rest)
        .get("line1.fast.alive")
        .is_none());
    assert!(env.manager.sessions().connection_ids().is_empty());
    apply(&env, &body, &etag, StatusCode::PRECONDITION_FAILED).await;
    let after = counts_and_revision(&env).await;
    let (fresh, identical) = preview(&env, body.clone()).await;
    assert_ne!(etag, fresh);
    assert_eq!(identical["savedRevision"], saved["savedRevision"]);
    assert_eq!(identical["appliedRevision"], saved["savedRevision"]);
    for field in ["add", "change", "remove"] {
        assert_eq!(identical[field], json!([]), "{identical}");
    }
    let noop = apply(&env, &body, &fresh, StatusCode::OK).await;
    assert_eq!(noop["saved"], false);
    assert_eq!(noop["savedRevision"], saved["savedRevision"]);
    assert_eq!(preview(&env, body).await, (fresh, identical));
    assert_eq!(counts_and_revision(&env).await, after);
    assert_eq!(successes(&env).await, 1);
}

#[tokio::test]
async fn protected_block_rejects_the_whole_update_and_tag_metadata_survives_valid_update() {
    let env = test_env().await;
    let mut body = full_bundle();
    let (first, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &first, StatusCode::OK).await;
    let name = "line1.fast.alive";
    let ids = env.manager.tag_map().get(name).unwrap().ids;
    // A field not managed by the bundle, already present in the database.
    sqlx::query("UPDATE tags SET comment='keep' WHERE id=?")
        .bind(ids.2)
        .execute(&env.pool)
        .await
        .unwrap();
    body["groups"][0]["periodMs"] = json!(500);
    body["groups"][0]["publication"]["rest"] = json!(true);
    body["tags"][0]["address"] = json!("D102");
    let mut protected = body.clone();
    protected["wordBlocks"][0]["address"] = json!("ZR200000");
    let (etag, diff) = preview(&env, protected.clone()).await;
    assert_eq!(diff["blockers"], json!(["wordBlockInUse"]));
    apply(&env, &protected, &etag, StatusCode::CONFLICT).await;
    assert_eq!(preview(&env, protected).await, (etag, diff));
    assert_eq!(successes(&env).await, 1);
    let (fresh, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &fresh, StatusCode::OK).await;
    let published = env.manager.published(crate::hub::Route::Rest);
    let tag = published.get(name).unwrap();
    assert_eq!(tag.ids, ids);
    assert_eq!(tag.address, "D102");
    assert_eq!(tag.period_ms, 500);
    let comment: String = sqlx::query_scalar("SELECT comment FROM tags WHERE id=?")
        .bind(ids.2)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(comment, "keep");
    assert_eq!(successes(&env).await, 2);
}

async fn configuration_rows(env: &TestEnv) -> (i64, i64, Vec<(String, String)>) {
    let (connections, pending): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM plc_connections),
                (SELECT COUNT(*) FROM hub_config_bundle_pending)",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let tags = sqlx::query_as("SELECT name, write_kind FROM tags ORDER BY id")
        .fetch_all(&env.pool)
        .await
        .unwrap();
    (connections, pending, tags)
}

/// 受入 14: 許可していないグループへ生存信号を置く宣言は、dry-run で位置を示して断る。
/// 本適用しても何も保存しない。
#[tokio::test]
async fn acceptance_14_a_bundle_cannot_put_a_heartbeat_into_a_group_that_is_off() {
    let env = test_env().await;
    let mut body = full_bundle();
    body.as_object_mut().unwrap().remove("wordBlocks");
    body["tags"][0]["writeKind"] = json!("normal");
    let (first, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &first, StatusCode::OK).await;
    body["groups"][0]["writable"] = json!(false);
    let (etag, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &etag, StatusCode::OK).await;
    let (etag, _) = preview(&env, body.clone()).await;
    let before = configuration_rows(&env).await;

    let mut changed = body.clone();
    changed["tags"][0]["writeKind"] = json!("heartbeat");
    let mut added = body.clone();
    let mut tag = changed["tags"][0].clone();
    tag["name"] = json!("alive2");
    tag["address"] = json!("D102");
    added["tags"].as_array_mut().unwrap().push(tag);
    // グループを宣言しなければ、保存済みの許可で見る。
    let mut undeclared = changed.clone();
    undeclared.as_object_mut().unwrap().remove("groups");
    for (declared, index) in [(&changed, 0), (&added, 1), (&undeclared, 0)] {
        let (status, reply) =
            admin_put(&env.router, PATH, &env.admin_token, declared.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(
            reply["field_errors"][0]["field"],
            format!("tags[{index}].writeKind")
        );
        // 確認できない宣言の本適用は、今までどおり 412。
        apply(&env, declared, &etag, StatusCode::PRECONDITION_FAILED).await;
        assert_eq!(configuration_rows(&env).await, before);
    }

    // すでに生存信号の同じタグは、そのまま宣言できる。
    sqlx::query("UPDATE tags SET write_kind = 'heartbeat'")
        .execute(&env.pool)
        .await
        .unwrap();
    preview(&env, changed).await;
}

/// 受入 14: 保存の後でしか分からない理由（書込みに対応しないドライバ）も、本適用はタグ名を示し、
/// 何も保存しない。
#[tokio::test]
async fn acceptance_14_applying_a_bundle_names_the_unwritable_heartbeat() {
    let env = test_env_with_drivers(crate::test_support::drivers_with_read_only_slmp()).await;
    let mut body = full_bundle();
    body.as_object_mut().unwrap().remove("wordBlocks");
    let (etag, _) = preview(&env, body.clone()).await;
    let before = configuration_rows(&env).await;
    let reply = apply(&env, &body, &etag, StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(
        reply["field_errors"][0]["field"], "configuration",
        "{reply}"
    );
    let message = reply["field_errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("line1.fast.alive"), "{message}");
    assert_eq!(configuration_rows(&env).await, before);
    assert!(!env.manager.bundle_pending());
}

#[tokio::test]
async fn prune_only_removes_unchanged_owned_rows_after_reference_check() {
    let env = test_env().await;
    let mut body = full_bundle();
    body["prune"] = json!(true);
    let (etag, diff) = preview(&env, body.clone()).await;
    assert_eq!(diff["add"].as_array().unwrap().len(), 4);
    apply(&env, &body, &etag, StatusCode::OK).await;
    let mut empty = json!({"version":2,"bundle":"app-main","prune":true,
        "connections":[],"groups":[],"tags":[],"wordBlocks":[]});
    let (etag, diff) = preview(&env, empty.clone()).await;
    assert_eq!(diff["remove"].as_array().unwrap().len(), 4);
    empty["bundle"] = json!("other");
    assert_eq!(preview(&env, empty.clone()).await.1["remove"], json!([]));
    empty["bundle"] = json!("app-main");
    sqlx::query("UPDATE tags SET comment='edited' WHERE name='alive'")
        .execute(&env.pool)
        .await
        .unwrap();
    apply(&env, &empty, &etag, StatusCode::PRECONDITION_FAILED).await;
    let (blocked, diff) = preview(&env, empty.clone()).await;
    assert_eq!(diff["remove"].as_array().unwrap().len(), 3);
    assert!(diff["remove"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["kind"] == "group" && v["blockedBy"][0]["name"] == "alive"));
    apply(&env, &empty, &blocked, StatusCode::CONFLICT).await;
    empty["connections"] = body["connections"].clone();
    empty["groups"] = body["groups"].clone();
    let (fresh, diff) = preview(&env, empty.clone()).await;
    assert_eq!(diff["remove"].as_array().unwrap().len(), 1);
    assert_eq!(diff["remove"][0]["kind"], "wordBlock");
    apply(&env, &empty, &fresh, StatusCode::OK).await;
    assert_eq!(preview(&env, empty).await.1["remove"], json!([]));
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT comment FROM tags WHERE name='alive'")
            .fetch_one(&env.pool)
            .await
            .unwrap(),
        "edited"
    );
}

#[tokio::test]
async fn prune_can_replace_an_owned_word_block_with_a_tag_of_the_same_external_name() {
    let env = test_env().await;
    let mut body = full_bundle();
    body["wordBlocks"][0]["name"] = json!("line1.fast.rows");
    let (etag, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &etag, StatusCode::OK).await;

    body["wordBlocks"] = json!([]);
    body["tags"].as_array_mut().unwrap().push(json!({
        "connection":"line1","group":"fast","name":"rows","address":"D102",
        "dataType":"i16","enabled":true,"writeKind":"normal"
    }));
    // 省略だけならワード列が残るので、外部名の重複を引き続き拒否する。
    let req = session_request("PUT", PATH, Some(&env.admin_token), Some(body.clone()));
    let (status, reply) = session_call(&env.router, req).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["field_errors"][0]["field"], "tags[1].name");

    body["prune"] = json!(true);
    let (etag, diff) = preview(&env, body.clone()).await;
    assert_eq!(diff["blockers"], json!([]));
    assert_eq!(diff["remove"][0]["kind"], "wordBlock");
    assert_eq!(diff["remove"][0]["name"], "line1.fast.rows");
    assert_eq!(diff["add"][0]["kind"], "tag");
    assert_eq!(diff["add"][0]["name"], "rows");
    let result = apply(&env, &body, &etag, StatusCode::OK).await;
    assert_eq!(result["applied"], true);
    let (_, diff) = preview(&env, body).await;
    for field in ["add", "change", "remove", "blockers"] {
        assert_eq!(diff[field], json!([]), "{diff}");
    }
}

#[tokio::test]
async fn prune_rechecks_unfinished_word_writes_and_invalidates_old_confirmations() {
    use crate::word_blocks;

    let env = test_env().await;
    let mut body = full_bundle();
    let (etag, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &etag, StatusCode::OK).await;
    let name = "line1.plan.rows";
    let block = word_blocks::lookup(&env.pool, name).await.unwrap().unwrap();
    let (status, _) = issue_api_key(&env.router, &env.admin_token, "prune", &[]).await;
    assert_eq!(status, StatusCode::CREATED);
    let key = sqlx::query_scalar("SELECT id FROM api_keys WHERE name='prune'")
        .fetch_one(&env.pool)
        .await
        .unwrap();
    body["prune"] = json!(true);
    body["wordBlocks"] = json!([]);
    let (before, _) = preview(&env, body.clone()).await;

    // 実際の監査開始だけで word_pending と detail.blockId を設定。PLC には送信しない。
    let audit = word_blocks::begin(&env.pool, key, name, Some(&block), 0, 32, None, None)
        .await
        .unwrap();
    apply(&env, &body, &before, StatusCode::PRECONDITION_FAILED).await;
    let (blocked, diff) = preview(&env, body.clone()).await;
    assert_eq!(diff["remove"][0]["kind"], "wordBlock");
    assert_eq!(diff["remove"][0]["name"], name);
    assert_eq!(
        diff["remove"][0]["blockedBy"],
        json!([{"kind":"unfinishedWrite"}])
    );
    assert_eq!(diff["blockers"], json!(["pruneBlocked"]));
    apply(&env, &body, &blocked, StatusCode::CONFLICT).await;
    assert_eq!(
        word_blocks::lookup(&env.pool, name).await.unwrap(),
        Some(block)
    );
    assert_eq!(successes(&env).await, 1);

    audit.finish("failed", "range", 0, 0, 0).await.unwrap();
    apply(&env, &body, &blocked, StatusCode::PRECONDITION_FAILED).await;
    let (fresh, diff) = preview(&env, body.clone()).await;
    assert_eq!(diff["blockers"], json!([]));
    apply(&env, &body, &fresh, StatusCode::OK).await;
    assert!(word_blocks::lookup(&env.pool, name)
        .await
        .unwrap()
        .is_none());
    assert_eq!(successes(&env).await, 2);
}

#[tokio::test]
async fn prune_reports_computed_and_sink_references_even_if_disabled() {
    let env = test_env().await;
    let mut body = full_bundle();
    let (etag, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &etag, StatusCode::OK).await;
    body["prune"] = json!(true);
    body["tags"] = json!([]);
    let (confirmed, _) = preview(&env, body.clone()).await;
    sqlx::query("INSERT INTO tags(name,collection_group_id,address,data_type,enabled,tag_kind,expression)
        SELECT 'calculated',id,'','f64',0,'computed','line1.fast.alive + 1' FROM collection_groups WHERE name='fast'")
        .execute(&env.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO hub_sink_groups(id,name,db_connection_id,mode,interval_ms,table_name,enabled)
        VALUES(33,'archive',999,'interval',1000,'history',0)",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO hub_sink_group_tags(sink_group_id,tag_id) SELECT 33,id FROM tags WHERE name='alive'")
        .execute(&env.pool).await.unwrap();
    apply(&env, &body, &confirmed, StatusCode::PRECONDITION_FAILED).await;
    let (etag, diff) = preview(&env, body.clone()).await;
    assert_eq!(
        diff["remove"][0]["blockedBy"],
        json!([
            {"kind":"computed","name":"line1.fast.calculated"},{"kind":"sink","id":33}
        ])
    );
    apply(&env, &body, &etag, StatusCode::CONFLICT).await;
    assert_eq!(successes(&env).await, 1);
}

#[tokio::test]
async fn prune_deletes_children_before_parents_and_is_idempotent() {
    let env = test_env().await;
    let body = full_bundle();
    let (etag, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &etag, StatusCode::OK).await;
    let empty = json!({"version":2,"bundle":"app-main","prune":true,
        "connections":[],"groups":[],"tags":[],"wordBlocks":[]});
    let (etag, _) = preview(&env, empty.clone()).await;
    let result = apply(&env, &empty, &etag, StatusCode::OK).await;
    assert_eq!(result["remove"].as_array().unwrap().len(), 4);
    assert_eq!(preview(&env, empty).await.1["remove"], json!([]));
    assert_eq!(
        preview(&env, body).await.1["add"].as_array().unwrap().len(),
        4
    );
    assert_eq!(successes(&env).await, 2);
}

#[tokio::test]
async fn concurrent_apply_consumes_one_confirmation_and_audits_only_the_summary() {
    let env = test_env().await;
    let body = full_bundle();
    let (etag, diff) = preview(&env, body.clone()).await;
    let (one, two) = tokio::join!(submit(&env, &body, &etag), submit(&env, &body, &etag));
    let (winner, loser) = if one.0 == StatusCode::OK {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(winner.0, StatusCode::OK, "{winner:?}");
    assert_eq!(loser.0, StatusCode::PRECONDITION_FAILED, "{loser:?}");
    let (fresh, current) = preview(&env, body).await;
    assert_ne!(etag, fresh);
    assert_eq!(winner.1["savedRevision"], current["savedRevision"]);
    assert_eq!(successes(&env).await, 1);
    let (actor,detail):(String,String)=sqlx::query_as(
        "SELECT actor_username,detail FROM audit_log WHERE resource='config_bundle' AND result='ok'"
    ).fetch_one(&env.pool).await.unwrap();
    assert_eq!(actor, "testadmin");
    for private in [
        "192.0.2.10",
        "D101",
        "ZR100000",
        "line1.plan.rows",
        "connections",
        "wordBlocks",
    ] {
        assert!(
            !detail.contains(private),
            "unexpected configuration in audit: {private}"
        );
    }
    let summary: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(summary["beforeRevision"], diff["savedRevision"]);
    assert_eq!(summary["afterRevision"], current["savedRevision"]);
    assert_eq!(summary["addCount"], 4);
    assert_eq!(summary["changeCount"], 0);
    assert_eq!(summary["removeCount"], 0);
}

mod permission;
mod recovery;
