use super::*;
use crate::db_resources::{
    create, issue,
    tests::{command, grant, pool, publish},
    Error,
};

fn manager(pool: SqlitePool) -> Arc<CollectorManager> {
    let sessions = Arc::new(crate::broker_glue::HubSessions::new(
        banto_broker::BackoffConfig::default(),
        crate::test_support::test_drivers(),
    ));
    let computed = Arc::new(crate::computed::ComputedEngine::new(Arc::new(
        crate::computed::ServerTagStore::new(),
    )));
    Arc::new(CollectorManager::new(
        pool,
        Default::default(),
        Arc::new(banto_tstore::SystemClock),
        banto_collect::CollectorOptions::default(),
        sessions,
        Arc::new(crate::broker_glue::BrokerSimRegistry::new()),
        computed,
    ))
}

async fn setup() -> (Arc<CollectorManager>, Command, String) {
    let db = pool().await;
    let r = publish(&db, create(&db, "admin", command()).await.unwrap()).await;
    let mut input = grant(&r, "execute");
    input.grants[0].operations.push("schema".into());
    let k = issue(&db, "admin", input).await.unwrap();
    let c = resolve(&db, &k.secret, "batch", "execute").await.unwrap();
    (manager(db), c, k.secret)
}

fn acceptance(enabled: bool) -> AcceptanceInput {
    AcceptanceInput {
        enabled,
        transactions_ended: enabled,
        replay_prevented: enabled,
    }
}
async fn resume(m: &CollectorManager) -> Result<Value, Error> {
    set_command_acceptance(m, "admin", acceptance(true)).await
}

fn report(source: &str, request_id: Option<i64>) -> InvestigationInput {
    InvestigationInput {
        source_id: source.to_owned(),
        correlation_id: "batch-1".into(),
        request_id,
    }
}

fn resolution(stored: bool) -> ResolutionInput {
    ResolutionInput {
        transactions_ended: true,
        resolution: if stored { "stored" } else { "unprovable" }.into(),
        comparison: "match".into(),
        evidence: if stored { "audit" } else { "none" }.into(),
    }
}

#[test]
fn status_counts_unknown_timeouts_as_timeouts() {
    let count = || {
        json!(postgres::slot_status())[1]["timeouts"]
            .as_u64()
            .unwrap()
    };
    let before = count();
    assert_eq!(response(Err(UnknownTimeout), Some(("v1", "run"))).0, 504);
    assert!(count() > before);
}

#[test]
fn strict_object_and_correlation_validation() {
    for bad in [
        r#"{"correlationId":"x","contractVersion":"v","recordName":"r","batchId":"1","triggeredAt":"t","values":{"a":1,"\u0061":2}}"#,
        r#"{"correlationId":"x","contractVersion":"v","recordName":"r","batchId":"1","batchId":"2","triggeredAt":"t","values":{}}"#,
        r##"{"correlationId":"#invalid","contractVersion":"v","recordName":"r","batchId":"1","triggeredAt":"t","values":{}}"##,
        r#"{"correlationId":"x","contractVersion":"v","recordName":"r","batchId":"1","triggeredAt":"t","values":{},"sql":"x"}"#,
        r#"["v","x","r","1","t",{}]"#,
    ] {
        assert_eq!(input::parse(bad.as_bytes()), Err(Invalid))
    }
}

#[tokio::test]
async fn command_schema_and_stopped_registration() {
    let (m, c, key) = setup().await;
    let db = m.pool();
    assert_eq!(
        command_list(&db, &key).await.unwrap(),
        json!([{"name":"batch","contractVersion":c.version}])
    );
    let schema = command_schema(&db, &key, "batch").await.unwrap();
    assert_eq!(schema["batchId"], json!({"type":"int64","nullable":false}));
    assert!(!schema.to_string().contains("batches"));
    assert_eq!(
        command_schema(&db, &key, "other").await.unwrap_err(),
        Forbidden
    );
    let body = json!({"contractVersion":c.version,"correlationId":"batch-1","recordName":"result",
        "batchId":"42","triggeredAt":"2026-01-01T00:00:00Z","values":{"rpm":1234567}})
    .to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (status, reply) = command_execute(&m, &key, "batch", body.as_bytes(), deadline).await;
    assert_eq!(status, 503);
    assert_eq!(reply["code"], "registration_stopped");
    assert_eq!(reply["correlationId"], "batch-1");
    let (_, denied) = command_execute(&m, "tag", "batch", b"{}", deadline).await;
    assert_eq!(denied["started"], false);
    let mut invalid = acceptance(true);
    invalid.replay_prevented = false;
    assert!(set_command_acceptance(&m, "admin", invalid).await.is_err());
    assert_eq!(command_status(&m).await.unwrap()["enabled"], false);
}

#[tokio::test]
async fn restart_preserves_identity_and_unconfirmed_never_becomes_success() {
    let (m, c, _) = setup().await;
    resume(&m).await.unwrap();
    begin(&m, &c, "batch-1").await.unwrap();
    let status = set_command_acceptance(&m, "admin", acceptance(false))
        .await
        .unwrap();
    assert_eq!(status["pending"], 1);
    assert_eq!(resume(&m).await.unwrap_err(), Error::Conflict);
    let db = m.pool();
    recover_commands(&db).await.unwrap();
    recover_commands(&db).await.unwrap();
    let restarted = manager(db.clone());
    let state = command_status(&restarted).await.unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["unresolved"], 1);
    assert_eq!(state["recent"][0]["id"], status["recent"][0]["id"]);
    assert_eq!(state["recent"][0]["result"], "unknown");
    let case = state["investigations"][0]["id"].as_i64().unwrap();
    assert!(
        close_investigation(&restarted, "admin", case, resolution(true))
            .await
            .is_err()
    );
    assert!(resume(&restarted).await.is_err());
    let done = close_investigation(&restarted, "admin", case, resolution(false))
        .await
        .unwrap();
    assert_eq!(done["recent"][0]["result"], "unknown");
    assert_eq!(done["enabled"], false);
    assert_eq!(resume(&restarted).await.unwrap()["enabled"], true);
}

#[tokio::test]
async fn timeout_stops_registration_and_late_success_is_still_investigated() {
    let (m, c, _) = setup().await;
    resume(&m).await.unwrap();
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    let mut progress = Progress::Waiting;
    progress.start().unwrap();
    assert_eq!(progress.interrupt(&m, UnknownTimeout), Err(UnknownTimeout));
    assert!(matches!(begin(&m, &c, "next").await, Err(Stopped)));
    let investigate = progress.confirm(&m, Ok(()));
    finish(&m, receipt, Ok(()), Duration::from_secs(5), investigate).await;
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["recent"][0]["result"], "success");
    assert_eq!(state["unresolved"], 1);
    assert_eq!(state["enabled"], false);
    let request = state["recent"][0]["id"].as_i64();
    let same = open_investigation(&m, "admin", report("line_1", request))
        .await
        .unwrap();
    assert_eq!(same["unresolved"], 1);
    let id = same["investigations"][0]["id"].as_i64().unwrap();
    let mut missing = resolution(true);
    missing.comparison = "missing".into();
    assert!(close_investigation(&m, "admin", id, missing).await.is_err());
    close_investigation(&m, "admin", id, resolution(true))
        .await
        .unwrap();
    resume(&m).await.unwrap();
}

#[tokio::test]
async fn audit_write_failure_only_retries_the_same_receipt() {
    let (m, c, _) = setup().await;
    resume(&m).await.unwrap();
    let db = m.pool();
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    sqlx::query("CREATE TRIGGER stop_update BEFORE UPDATE ON hub_db_audit BEGIN SELECT RAISE(ABORT,'full'); END").execute(&db).await.unwrap();
    finish(&m, receipt, Ok(()), Duration::ZERO, false).await;
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["pending"], 1);
    assert_eq!(state["enabled"], false);
    assert_eq!(state["auditFailed"], true);
    assert!(state["lastAuditFailureAt"].is_string());
    assert_eq!(state["slots"][0]["kind"], "dataset");
    assert_eq!(state["slots"][0]["capacity"], 8);
    assert_eq!(state["slots"][1]["kind"], "command");
    assert_eq!(state["slots"][1]["capacity"], 4);
    assert!(resume(&m).await.is_err());
    assert!(set_command_acceptance(&m, "admin", acceptance(false))
        .await
        .is_err());
    sqlx::query("DROP TRIGGER stop_update")
        .execute(&db)
        .await
        .unwrap();
    let fixed = set_command_acceptance(&m, "admin", acceptance(false))
        .await
        .unwrap();
    assert_eq!(fixed["recent"][0]["id"], state["recent"][0]["id"]);
    assert_eq!(fixed["recent"][0]["result"], "success");
    assert_eq!(fixed["pending"], 0);
    assert_eq!(fixed["auditFailed"], false);
    assert!(fixed["lastAuditFailureAt"].is_string());
    resume(&m).await.unwrap();
}

#[tokio::test]
async fn investigation_identity_and_retention_do_not_merge_scada_sources() {
    let (m, _, _) = setup().await;
    let db = m.pool();
    assert!(open_investigation(&m, "admin", report("a", Some(i64::MAX)))
        .await
        .is_err());
    for source in ["a", "b", "a"] {
        open_investigation(&m, "admin", report(source, None))
            .await
            .unwrap();
    }
    let status = command_status(&m).await.unwrap();
    assert_eq!(status["unresolved"], 2);
    assert_eq!(status["recent"], json!([]));
    sqlx::query("UPDATE hub_db_audit_limits SET capacity=1 WHERE category='command'")
        .execute(&db)
        .await
        .unwrap();
    for case in status["investigations"].as_array().unwrap() {
        close_investigation(&m, "admin", case["id"].as_i64().unwrap(), resolution(false))
            .await
            .unwrap();
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM hub_db_investigations")
            .fetch_one(&db)
            .await
            .unwrap(),
        1
    );
}
