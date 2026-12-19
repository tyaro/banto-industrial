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
fn status_counts_unknown_timeouts_but_not_disconnects() {
    let count = || {
        json!(postgres::slot_status())[1]["timeouts"]
            .as_u64()
            .unwrap()
    };
    let before = count();
    assert_eq!(response(Err(ClientDisconnected), None).0, 503);
    assert_eq!(count(), before);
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
    let (_socket, transport) = watch::channel(());
    let (status, reply) = command_execute(
        &m,
        &key,
        "batch",
        body.as_bytes(),
        deadline,
        transport.clone(),
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(reply["code"], "registration_stopped");
    assert_eq!(reply["correlationId"], "batch-1");
    let (_, denied) = command_execute(&m, "tag", "batch", b"{}", deadline, transport).await;
    assert_eq!(denied["started"], false);
    let mut invalid = acceptance(true);
    invalid.replay_prevented = false;
    assert!(set_command_acceptance(&m, "admin", invalid).await.is_err());
    assert_eq!(command_status(&m).await.unwrap()["enabled"], false);
}

#[tokio::test]
async fn cancelled_expired_and_shutdown_before_start_record_only_rejections() {
    for (expired, drop_handler, reason) in [
        (false, true, ClientDisconnected),
        (false, false, ClientDisconnected),
        (true, false, Timeout),
    ] {
        let (m, c, key) = setup().await;
        resume(&m).await.unwrap();
        let (client, caller) = oneshot::channel();
        let (socket, transport) = watch::channel(());
        let cancelled = CommandCancellation { caller, transport };
        let now = Instant::now();
        let request = Execution {
            manager: m.clone(),
            command: c,
            secret: key,
            body: json!({"correlationId":"batch-1"}),
            deadline: if expired {
                now
            } else {
                now + Duration::from_secs(5)
            },
            progress: Arc::new(Mutex::new(Progress::default())),
        };
        if drop_handler {
            drop(client);
        } else if !expired {
            drop(socket);
        }
        assert_eq!(request.run(cancelled).await, Err(reason));
        assert_rejected_only(&m, reason.code()).await;
    }
    let (m, c, key) = setup().await;
    resume(&m).await.unwrap();
    m.detached().close();
    let body = json!({"contractVersion":c.version,"correlationId":"batch-1","recordName":"result",
        "batchId":"42","triggeredAt":"2026-01-01T00:00:00Z","values":{"rpm":42}})
    .to_string();
    let (_socket, transport) = watch::channel(());
    let (status, reply) = command_execute(
        &m,
        &key,
        "batch",
        body.as_bytes(),
        Instant::now() + Duration::from_secs(5),
        transport,
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(reply["code"], "registration_stopped");
    assert_rejected_only(&m, "registration_stopped").await;
}

#[tokio::test]
async fn transport_closure_prevents_commit_before_http_handler_resumes() {
    let (client, caller) = oneshot::channel();
    let (socket, transport) = watch::channel(());
    let mut cancelled = CommandCancellation { caller, transport };
    let deadline = Instant::now() + Duration::from_secs(5);
    assert_eq!(cancelled.check(deadline), Ok(()));
    // 取引の中で INSERT が先に完了し、HTTP 側の select! はまだ再開していない。
    drop(socket);
    assert_eq!(cancelled.check(deadline), Err(ClientDisconnected));
    assert!(!client.is_closed());
    let (status, reply) = response(Err(ClientDisconnected), Some(("v1", "run")));
    assert_eq!(status, 503);
    assert_eq!(reply["code"], "client_disconnected");
    assert_eq!(reply["outcome"], "failed");
    tokio::time::timeout_at(deadline, cancelled.disconnected())
        .await
        .unwrap();
}

async fn assert_rejected_only(m: &CollectorManager, reason: &str) {
    let rows = sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT category,result,reason FROM hub_db_audit WHERE action='execute'",
    )
    .fetch_all(&m.pool())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![(
            "dataset".to_string(),
            "rejected".to_string(),
            Some(reason.to_owned())
        )]
    );
    let status = command_status(m).await.unwrap();
    assert_eq!(status["pending"], 0);
    assert_eq!(status["inFlight"], 0);
    assert_eq!(status["unresolved"], 0);
}

#[tokio::test]
async fn scada_report_can_link_a_late_hub_id_without_replaying_or_double_counting() {
    let (m, c, _) = setup().await;
    let db = m.pool();
    resume(&m).await.unwrap();
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    let status = open_investigation(&m, "operator", report("line1", None))
        .await
        .unwrap();
    let first = &status["investigations"][0];
    let case = first["id"].as_i64().unwrap();
    let request = status["recent"][0]["id"].as_i64().unwrap();
    let link = || open_investigation(&m, "reviewer", report("line1", Some(request)));
    assert_eq!(link().await.unwrap_err(), Error::Conflict); // pending
    finish(&m, receipt, Ok(()), Duration::ZERO, false).await;
    let retained = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT retained FROM hub_db_audit_limits WHERE category='command'",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
    assert_eq!(retained().await, 1);
    let placeholder =
        sqlx::query_scalar::<_, i64>("SELECT audit_id FROM hub_db_investigations WHERE id=?")
            .bind(case)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        open_investigation(&m, "reviewer", report("line1", Some(placeholder)))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let mut other = report("line1", Some(request));
    other.correlation_id = "different".into();
    assert_eq!(
        open_investigation(&m, "reviewer", other).await.unwrap_err(),
        Error::Conflict
    );
    // 参照変更後の仮監査除去に失敗しても、元監査の保持と参照変更を両方戻す。
    sqlx::query(
        "CREATE TRIGGER keep_report BEFORE DELETE ON hub_db_audit WHEN OLD.action='external_report'
        BEGIN SELECT RAISE(ABORT,'fixture'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    assert!(link().await.is_err());
    assert_eq!(retained().await, 1);
    assert_eq!(
        command_status(&m).await.unwrap()["investigations"][0],
        *first
    );
    sqlx::query("DROP TRIGGER keep_report")
        .execute(&db)
        .await
        .unwrap();
    let linked = link().await.unwrap();
    assert_eq!(linked["unresolved"], 1);
    let item = &linked["investigations"][0];
    assert_eq!(item["id"], case);
    assert_eq!(item["openedAt"], first["openedAt"]);
    assert_eq!(item["result"], "success");
    assert_eq!(item["requestId"], request);
    assert_eq!(link().await.unwrap()["unresolved"], 1);
    assert_eq!(retained().await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT opened_by FROM hub_db_investigations WHERE id=?")
            .bind(case)
            .fetch_one(&db)
            .await
            .unwrap(),
        "operator"
    );
    assert_eq!(
        open_investigation(&m, "reviewer", report("line2", Some(request)))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        open_investigation(&m, "reviewer", report("line1", Some(placeholder)))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    close_investigation(&m, "reviewer", case, resolution(true))
        .await
        .unwrap();
    assert_eq!(retained().await, 1);
    assert_eq!(link().await.unwrap_err(), Error::Conflict);
    assert_eq!(
        open_investigation(&m, "reviewer", report("line1", None))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let saved = sqlx::query_as::<_, (i64, String, String, i64)>(
        "SELECT id,action,result,held FROM hub_db_audit WHERE category='command'",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        saved,
        vec![(request, "execute".to_owned(), "success".to_owned(), 0)]
    );
    resume(&m).await.unwrap();
}

#[tokio::test]
async fn scada_placeholder_merges_with_completion_investigation_by_explicit_request() {
    merge_after_pending_report(false).await;
}

#[tokio::test]
async fn scada_placeholder_merges_with_recovery_investigation_by_explicit_request() {
    merge_after_pending_report(true).await;
}

async fn merge_after_pending_report(restart: bool) {
    let (m, c, _) = setup().await;
    let db = m.pool();
    resume(&m).await.unwrap();
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    let opened = open_investigation(&m, "operator", report("line1", None))
        .await
        .unwrap();
    let request = opened["recent"][0]["id"].as_i64().unwrap();
    let case = opened["investigations"][0]["id"].as_i64().unwrap();
    // 別送信元の同じ相関 ID も独立した案件のまま残す。
    let other = open_investigation(&m, "operator", report("line2", None))
        .await
        .unwrap()["investigations"][1]
        .clone();
    let m = if restart {
        recover_commands(&db).await.unwrap();
        manager(db.clone())
    } else {
        finish(&m, receipt, Err(Unknown), Duration::ZERO, true).await;
        m
    };
    let before = open_investigation(&m, "reviewer", report("line1", None))
        .await
        .unwrap();
    assert_eq!(before["unresolved"], 3);
    assert_eq!(before["recent"][0]["result"], "unknown");
    let mut wrong = report("line1", Some(request));
    wrong.correlation_id = "another".into();
    assert_eq!(
        open_investigation(&m, "reviewer", wrong).await.unwrap_err(),
        Error::Conflict
    );
    let link = || open_investigation(&m, "reviewer", report("line1", Some(request)));
    // 自動調査を外した後に失敗した場合も、両方の調査と元監査を戻す。
    sqlx::query(
        "CREATE TRIGGER block_merge BEFORE UPDATE OF audit_id ON hub_db_investigations
        BEGIN SELECT RAISE(ABORT,'fixture'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    assert!(link().await.is_err());
    assert_eq!(
        command_status(&m).await.unwrap()["investigations"],
        before["investigations"]
    );
    sqlx::query("DROP TRIGGER block_merge")
        .execute(&db)
        .await
        .unwrap();
    let linked = link().await.unwrap();
    assert_eq!(linked["unresolved"], 2);
    assert_eq!(linked["investigations"][1], other);
    let item = &linked["investigations"][0];
    assert_eq!(item["id"], case);
    assert_eq!(item["sourceId"], "line1");
    assert_eq!(item["requestId"], request);
    assert_eq!(item["result"], "unknown");
    assert_eq!(item["openedAt"], opened["investigations"][0]["openedAt"]);
    assert_eq!(linked["recent"], before["recent"]);
    assert_eq!(
        link().await.unwrap()["investigations"],
        linked["investigations"]
    );
    assert_eq!(
        open_investigation(&m, "reviewer", report("line2", Some(request)))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let counts = || {
        sqlx::query_as::<_, (i64, i64)>(
        "SELECT retained,(SELECT count(*) FROM hub_db_audit WHERE category='command' AND held=1)
         FROM hub_db_audit_limits WHERE category='command'",
    ).fetch_one(&db)
    };
    assert_eq!(counts().await.unwrap(), (0, 2));
    let closed = close_investigation(&m, "reviewer", case, resolution(false))
        .await
        .unwrap();
    assert_eq!(closed["unresolved"], 1);
    assert_eq!(closed["recent"], before["recent"]);
    assert_eq!(counts().await.unwrap(), (1, 1));
    assert_eq!(link().await.unwrap_err(), Error::Conflict);
    assert_eq!(resume(&m).await.unwrap_err(), Error::Conflict);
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
