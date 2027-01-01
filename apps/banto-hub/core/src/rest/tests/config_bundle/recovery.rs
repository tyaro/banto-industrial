//! #1584 保存が成功した後の反映完了だけを妨げ、復旧時の原子性を確認する。
use super::*;

const CHECK: &str = "/api/config-bundle/correction?dryRun=true";
const CORRECT: &str = "/api/config-bundle/correction?dryRun=false";

async fn sql(env: &TestEnv, stmt: &'static str) {
    sqlx::query(stmt).execute(&env.pool).await.unwrap();
}

async fn fail_reflection(env: &TestEnv) -> String {
    // 是正取引中の保全済み旧版の削除は許可し、新版を反映済みとする段階で失敗。
    sql(
        env,
        "CREATE TRIGGER fail_reflect BEFORE DELETE ON hub_config_bundle_pending
        WHEN NOT EXISTS(SELECT 1 FROM hub_config_bundle_backups WHERE revision=OLD.revision)
        BEGIN SELECT RAISE(ABORT,'fail'); END",
    )
    .await;
    let body = full_bundle();
    let (tag, _) = preview(env, body.clone()).await;
    let response = apply(env, &body, &tag, StatusCode::OK).await;
    assert_eq!(response["saved"], true);
    assert_eq!(response["applied"], false);
    assert_eq!(response["blockers"], json!(["reflectionPending"]));
    assert!(env.manager.bundle_pending());
    response["savedRevision"].as_str().unwrap().to_owned()
}

async fn reapply(env: &TestEnv, revision: Option<&str>) -> StatusCode {
    let mut request = session_request(
        "POST",
        "/api/collection/reapply",
        Some(&env.admin_token),
        None,
    );
    if let Some(revision) = revision {
        request
            .headers_mut()
            .insert("x-banto-expected-saved-revision", revision.parse().unwrap());
    }
    session_call(&env.router, request).await.0
}

fn correction(revision: &str, period: u64) -> Value {
    let mut body = full_bundle();
    body["groups"][0]["periodMs"] = json!(period);
    json!({"expectedSavedRevision":revision,"reason":"周期を修正","configuration":body})
}

pub(super) async fn check(env: &TestEnv, body: &Value) -> String {
    check_reply(env, body).await.0
}

/// `check` と同じ確認で、応答の本体も返す。
pub(super) async fn check_reply(env: &TestEnv, body: &Value) -> (String, Value) {
    let request = session_request("PUT", CHECK, Some(&env.admin_token), Some(body.clone()));
    let response = env.router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    assert_eq!(parts.status, StatusCode::OK, "{bytes:?}");
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["applied"], false);
    assert_eq!(reply["blockers"], json!([]));
    let etag = parts.headers["etag"].to_str().unwrap().to_owned();
    (etag, reply)
}

pub(super) async fn correct(env: &TestEnv, body: &Value, tag: &str, expected: StatusCode) -> Value {
    let mut req = session_request("PUT", CORRECT, Some(&env.admin_token), Some(body.clone()));
    req.headers_mut().insert("if-match", tag.parse().unwrap());
    let (status, response) = session_call(&env.router, req).await;
    assert_eq!(status, expected, "{response}");
    response
}

#[tokio::test]
async fn reapply_requires_the_pending_revision_and_does_not_save_twice() {
    let env = test_env().await;
    let revision = fail_reflection(&env).await;
    let body = full_bundle();
    let (tag, report) = preview(&env, body.clone()).await;
    assert_eq!(report["savedRevision"], revision);
    assert_eq!(report["blockers"], json!(["reflectionPending"]));
    let noop = apply(&env, &body, &tag, StatusCode::OK).await;
    assert_eq!(noop["saved"], false);
    assert_eq!(noop["applied"], false);
    let changed = correction(&revision, 500)["configuration"].clone();
    let (tag, _) = preview(&env, changed.clone()).await;
    apply(&env, &changed, &tag, StatusCode::CONFLICT).await;
    for path in ["/api/collection/start", "/api/plc-connections"] {
        let req = session_request("POST", path, Some(&env.admin_token), Some(json!({})));
        assert_eq!(session_call(&env.router, req).await.0, StatusCode::CONFLICT);
    }
    assert_eq!(reapply(&env, None).await, StatusCode::PRECONDITION_REQUIRED);
    assert_eq!(
        reapply(&env, Some("stale")).await,
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        reapply(&env, Some(&revision)).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(env.manager.bundle_pending());
    sql(&env, "DROP TRIGGER fail_reflect").await;
    for _ in 0..2 {
        assert_eq!(reapply(&env, Some(&revision)).await, StatusCode::OK);
    }
    assert!(!env.manager.bundle_pending());
    let (_, report) = preview(&env, body).await;
    assert_eq!(report["savedRevision"], revision);
    assert_eq!(report["appliedRevision"], revision);
    assert_eq!(report["applied"], true);
    assert_eq!(successes(&env).await, 1);
    let reapplications: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action='reapply' AND result='ok'")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(reapplications, 1);
    assert_eq!(
        admin_put(
            &env.router,
            CHECK,
            &env.admin_token,
            correction(&revision, 500)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn correction_binds_admin_confirmation_to_operation_bundle_revision_and_reason() {
    let env = test_env().await;
    let revision = fail_reflection(&env).await;
    let body = correction(&revision, 500);
    assert_eq!(
        admin_put(&env.router, CHECK, &env.viewer_token, body.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        admin_put(&env.router, CORRECT, &env.admin_token, body.clone())
            .await
            .0,
        StatusCode::PRECONDITION_REQUIRED
    );
    let mut wrong = body.clone();
    wrong["configuration"]["bundle"] = json!("another");
    assert_eq!(
        admin_put(&env.router, CHECK, &env.admin_token, wrong)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let mut wrong = body.clone();
    wrong["reason"] = json!("   ");
    assert_eq!(
        admin_put(&env.router, CHECK, &env.admin_token, wrong)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let noop = correction(&revision, 1000);
    let tag = check(&env, &noop).await;
    let response = correct(&env, &noop, &tag, StatusCode::OK).await;
    assert_eq!(response["saved"], false);
    assert_eq!(response["applied"], false);
    let tag = check(&env, &body).await;
    let mut wrong = body.clone();
    wrong["reason"] = json!("別の理由");
    correct(&env, &wrong, &tag, StatusCode::PRECONDITION_FAILED).await;
    correct(
        &env,
        &correction("stale", 500),
        &tag,
        StatusCode::PRECONDITION_FAILED,
    )
    .await;
    let (ordinary, _) = preview(&env, body["configuration"].clone()).await;
    correct(&env, &body, &ordinary, StatusCode::PRECONDITION_FAILED).await;
    assert_eq!(successes(&env).await, 1);
}

#[tokio::test]
async fn corrections_are_atomic_and_keep_each_failed_version_and_audit() {
    let env = test_env().await;
    let first = fail_reflection(&env).await;
    let body = correction(&first, 500);
    let tag = check(&env, &body).await;
    for trigger in [
        "CREATE TRIGGER fail_save BEFORE INSERT ON hub_config_bundle_backups BEGIN SELECT RAISE(ABORT,'test'); END",
        "CREATE TRIGGER fail_save BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'test'); END",
    ] {
        sql(&env,trigger).await;
        correct(&env, &body, &tag, StatusCode::INTERNAL_SERVER_ERROR).await;
        sql(&env, "DROP TRIGGER fail_save").await;
        assert_eq!(check(&env, &body).await, tag);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hub_config_bundle_backups")
            .fetch_one(&env.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        assert_eq!(successes(&env).await, 1);
    }
    let response = correct(&env, &body, &tag, StatusCode::OK).await;
    assert_eq!(response["saved"], true);
    assert_eq!(response["applied"], false);
    let second = response["savedRevision"].as_str().unwrap();
    assert_ne!(first, second);
    assert!(env.manager.bundle_pending());
    correct(&env, &body, &tag, StatusCode::PRECONDITION_FAILED).await;
    sql(&env, "DROP TRIGGER fail_reflect").await;
    let body = correction(second, 2000);
    let tag = check(&env, &body).await;
    let final_response = correct(&env, &body, &tag, StatusCode::OK).await;
    assert_eq!(final_response["applied"], true);
    assert_eq!(
        final_response["savedRevision"],
        final_response["appliedRevision"]
    );
    assert!(!env.manager.bundle_pending());
    let backups=sqlx::query_as::<_,(String,i64,i64,String)>(
        "SELECT revision,json_extract(declaration,'$.groups[0].periodMs'),json_array_length(owners),reason FROM hub_config_bundle_backups ORDER BY id")
        .fetch_all(&env.pool).await.unwrap();
    assert_eq!(
        backups,
        vec![
            (first.clone(), 1000, 4, "周期を修正".to_owned()),
            (second.to_owned(), 500, 4, "周期を修正".to_owned())
        ]
    );
    let audits=sqlx::query_as::<_,(String,String,String,String)>(
        "SELECT actor_username,json_extract(detail,'$.beforeRevision'),json_extract(detail,'$.afterRevision'),json_extract(detail,'$.reason')
        FROM audit_log WHERE resource='config_bundle' AND action='correct' AND result='ok' ORDER BY id")
        .fetch_all(&env.pool).await.unwrap();
    assert_eq!(
        audits,
        vec![
            (
                "testadmin".to_owned(),
                first,
                second.to_owned(),
                "周期を修正".to_owned()
            ),
            (
                "testadmin".to_owned(),
                second.to_owned(),
                final_response["savedRevision"].as_str().unwrap().to_owned(),
                "周期を修正".to_owned()
            )
        ]
    );
    assert_eq!(successes(&env).await, 3);
}

/// 是正で消えるタグの「以前の設定で読み取り専用」の印は、保全から分かる。
#[tokio::test]
async fn a_correction_archives_the_read_only_marks() {
    let env = test_env().await;
    let mut body = full_bundle();
    let mut row = body["tags"][0].clone();
    row["name"] = json!("count");
    row["address"] = json!("D102");
    row["writeKind"] = json!("normal");
    body["tags"].as_array_mut().unwrap().push(row);
    let (tag, _) = preview(&env, body.clone()).await;
    apply(&env, &body, &tag, StatusCode::OK).await;
    permission::mark(&env, "UPDATE tags SET writable=0 WHERE name='count'").await;
    sql(
        &env,
        "CREATE TRIGGER fail_reflect BEFORE DELETE ON hub_config_bundle_pending
         BEGIN SELECT RAISE(ABORT,'fail'); END",
    )
    .await;
    body["groups"][0]["periodMs"] = json!(500);
    let (tag, _) = preview(&env, body.clone()).await;
    let saved = apply(&env, &body, &tag, StatusCode::OK).await;
    assert_eq!(saved["applied"], false);
    sql(&env, "DROP TRIGGER fail_reflect").await;

    let mut body = correction(saved["savedRevision"].as_str().unwrap(), 500);
    body["configuration"]["prune"] = json!(true);
    let tag = check(&env, &body).await;
    let reply = correct(&env, &body, &tag, StatusCode::OK).await;
    assert_eq!(reply["applied"], true, "{reply}");
    assert_eq!(reply["remove"].as_array().unwrap().len(), 1, "{reply}");
    let archived: String =
        sqlx::query_scalar("SELECT configuration FROM hub_config_bundle_backups")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let archived: Value = serde_json::from_str(&archived).unwrap();
    assert_eq!(
        archived["readOnlyMarks"],
        json!([{"connection":"line1","group":"fast","name":"count"}])
    );
    assert_eq!(archived["tags"].as_array().unwrap().len(), 2);
}
