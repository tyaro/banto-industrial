use super::{
    recovery::{recover_acceptance, spawn_recovery_every, Backoff, Recovery},
    *,
};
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
        auto_resume: false,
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
    assert_eq!(
        progress.interrupt(&m, false, UnknownTimeout),
        Err(UnknownTimeout)
    );
    assert!(matches!(begin(&m, &c, "next").await, Err(Stopped)));
    let investigate = progress.confirm(&m, false, Ok(()));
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

/// #1710: `automatic` の定義。受付は「自動で戻す」を付けて再開しておく。
async fn setup_automatic() -> (Arc<CollectorManager>, Command) {
    let db = pool().await;
    let mut input = command();
    input.definition.resend = Some("automatic".into());
    let r = publish(&db, create(&db, "admin", input).await.unwrap()).await;
    let k = issue(&db, "admin", grant(&r, "execute")).await.unwrap();
    let c = resolve(&db, &k.secret, "batch", "execute").await.unwrap();
    let m = manager(db);
    let state = resume_with_mark(&m).await;
    assert_eq!(state["enabled"], true);
    assert_eq!(state["autoResume"], true);
    (m, c)
}

async fn resume_with_mark(m: &CollectorManager) -> Value {
    let mut input = acceptance(true);
    input.auto_resume = true;
    set_command_acceptance(m, "admin", input).await.unwrap()
}

/// 同じ設定 DB で起動し直す。
async fn restart(m: &CollectorManager) -> (Arc<CollectorManager>, Result<bool, Error>) {
    recover_commands(&m.pool()).await.unwrap();
    let m = manager(m.pool());
    let resumed = resume_commands_at_startup(&m).await;
    (m, resumed)
}

async fn saved_mark(m: &CollectorManager) -> bool {
    sqlx::query_scalar("SELECT auto_resume FROM hub_db_command_control")
        .fetch_one(&m.pool())
        .await
        .unwrap()
}

async fn break_audit(db: &SqlitePool) {
    for event in ["INSERT", "UPDATE"] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER break_{event} BEFORE {event} ON hub_db_audit
            BEGIN SELECT RAISE(ABORT,'full'); END"
        )))
        .execute(db)
        .await
        .unwrap();
    }
}

async fn fix_audit(db: &SqlitePool) {
    sqlx::raw_sql("DROP TRIGGER break_INSERT; DROP TRIGGER break_UPDATE")
        .execute(db)
        .await
        .unwrap();
}

async fn expect_stopped_without_mark(m: &CollectorManager, c: &Command) {
    let state = command_status(m).await.unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["autoResume"], false);
    assert!(matches!(begin(m, c, "refused").await, Err(Stopped)));
}

#[tokio::test]
async fn automatic_unknown_reply_keeps_acceptance_and_records_the_facts() {
    let (m, c) = setup_automatic().await;
    // 先に受け付けられて待っている別の要求。
    let waiting = begin(&m, &c, "waiting").await.unwrap();
    let results = [
        (Ok(()), "success"),
        (Err(Duplicate(Some(Content::Match))), "duplicate"),
        (Err(Database), "failed"),
        (Err(Timeout), "failed"),
        (Err(Unknown), "unknown"),
        (Err(UnknownTimeout), "unknown"),
    ];
    for (result, expected) in results {
        let receipt = begin(&m, &c, "batch-1").await.unwrap();
        let mut progress = Progress::Waiting;
        progress.start().unwrap();
        assert_eq!(
            progress.interrupt(&m, true, UnknownTimeout),
            Err(UnknownTimeout)
        );
        let unknown_reply = progress.confirm(&m, true, result);
        assert!(unknown_reply);
        finish(&m, receipt, result, Duration::ZERO, unknown_reply).await;
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["enabled"], true, "{expected}");
        assert_eq!(state["autoResume"], true);
        assert_eq!(state["unresolved"], 0);
        assert_eq!(state["recent"][0]["result"], expected);
        assert_eq!(state["recent"][0]["unknownReply"], true);
    }
    // 期限の前に分かった結果には印を付けない。
    let receipt = begin(&m, &c, "batch-2").await.unwrap();
    let mut progress = Progress::Waiting;
    progress.start().unwrap();
    assert!(!progress.confirm(&m, true, Ok(())));
    finish(&m, receipt, Ok(()), Duration::ZERO, false).await;
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["recent"][0]["unknownReply"], false);
    let marked = &state["unknownReplies"];
    assert_eq!(marked.as_array().unwrap().len(), 1);
    assert_eq!(marked[0]["resourceId"], c.id);
    assert_eq!(marked[0]["count"], results.len());
    assert!(marked[0]["lastAt"].is_string());
    assert!(saved_mark(&m).await);
    // 待っていた要求は、開始の直前の検査（受付と epoch）を通る。
    assert_eq!(waiting.epoch, m.command_state.lock().await.epoch);
    assert!(!m.command_halted.load(Ordering::SeqCst));
    // どれも初めから保持の枠に入る。
    let (retained, held) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT retained,(SELECT count(*) FROM hub_db_audit WHERE held=1)
         FROM hub_db_audit_limits WHERE category='command'",
    )
    .fetch_one(&m.pool())
    .await
    .unwrap();
    assert_eq!((retained, held), (7, 0));
}

#[tokio::test]
async fn manual_unknown_stops_automatic_commands_and_clears_the_mark() {
    let (m, automatic) = setup_automatic().await;
    let manual = Command {
        definition: command().definition,
        ..resolved_again(&automatic)
    };
    let receipt = begin(&m, &manual, "batch-1").await.unwrap();
    let mut progress = Progress::Waiting;
    progress.start().unwrap();
    assert!(progress.interrupt(&m, false, UnknownTimeout).is_err());
    // 監査の確定を待たずに止まる。
    expect_stopped_without_mark(&m, &automatic).await;
    let unknown_reply = progress.confirm(&m, false, Ok(()));
    finish(&m, receipt, Ok(()), Duration::ZERO, unknown_reply).await;
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["stopUnsaved"], false);
    assert_eq!(state["unresolved"], 1);
    assert_eq!(state["recent"][0]["unknownReply"], false);
    assert_eq!(state["unknownReplies"], json!([]));
    assert!(!saved_mark(&m).await);
    let case = state["investigations"][0]["id"].as_i64().unwrap();
    close_investigation(&m, "admin", case, resolution(true))
        .await
        .unwrap();
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Ok(false));
    expect_stopped_without_mark(&m, &automatic).await;
    resume(&m).await.unwrap();
}

fn resolved_again(c: &Command) -> Command {
    Command {
        id: c.id,
        key_id: c.key_id,
        name: c.name.clone(),
        version: c.version.clone(),
        definition: c.definition.clone(),
        operations: c.operations.clone(),
    }
}

#[tokio::test]
async fn restart_resumes_only_when_nothing_needs_a_person() {
    // 処理中の automatic だけなら、印を付けて戻る。
    let (m, c) = setup_automatic().await;
    begin(&m, &c, "batch-1").await.unwrap();
    recover_commands(&m.pool()).await.unwrap();
    assert!(saved_mark(&m).await);
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Ok(true));
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["enabled"], true);
    assert_eq!(state["autoResume"], true);
    assert_eq!(state["unresolved"], 0);
    assert_eq!(state["pending"], 0);
    assert_eq!(state["recent"][0]["result"], "unknown");
    assert_eq!(state["recent"][0]["reason"], "restart");
    assert_eq!(state["recent"][0]["unknownReply"], true);
    assert_eq!(state["unknownReplies"][0]["count"], 1);
    let resumes = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM hub_db_audit WHERE action='command_resume' AND actor='hub'",
        )
        .fetch_one(&m.pool())
        .await
        .unwrap()
    };
    assert_eq!(resumes().await, 1);

    // manual か、受け付けたときの値が無い行が 1 件でもあれば、調査中にして印を外す。
    for old in [Some("manual"), None] {
        begin(&m, &c, "batch-1").await.unwrap();
        begin(&m, &c, "batch-1").await.unwrap();
        sqlx::query("UPDATE hub_db_audit SET resend=? WHERE id=(SELECT max(id) FROM hub_db_audit)")
            .bind(old)
            .execute(&m.pool())
            .await
            .unwrap();
        let (restarted, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(false));
        expect_stopped_without_mark(&restarted, &c).await;
        let state = command_status(&restarted).await.unwrap();
        assert_eq!(state["unresolved"], 1);
        assert_eq!(state["recent"][0]["unknownReply"], false);
        assert_eq!(state["recent"][1]["unknownReply"], true);
        assert!(!saved_mark(&restarted).await);
        let case = state["investigations"][0]["id"].as_i64().unwrap();
        close_investigation(&restarted, "admin", case, resolution(false))
            .await
            .unwrap();
        // 同じ場面を繰り返すため、起動し直した側で再開してから元の管理部へ戻す。
        resume_with_mark(&restarted).await;
        *m.command_state.lock().await = Default::default();
        assert_eq!(resume_commands_at_startup(&m).await, Ok(true));
    }

    // 印を付けなければ、今までどおり起動のたびに止まる。
    set_command_acceptance(&m, "admin", acceptance(false))
        .await
        .unwrap();
    resume(&m).await.unwrap();
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Ok(false));
    expect_stopped_without_mark(&m, &c).await;
}

#[tokio::test]
async fn startup_stays_stopped_with_an_open_case_or_a_failed_audit() {
    let (m, c) = setup_automatic().await;
    let db = m.pool();
    break_audit(&db).await;
    let (failed, resumed) = restart(&m).await;
    assert_eq!(resumed, Err(Error::Storage));
    let state = command_status(&failed).await.unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["auditFailed"], true);
    assert!(matches!(begin(&failed, &c, "batch-1").await, Err(Stopped)));
    let enabled: bool = sqlx::query_scalar("SELECT enabled FROM hub_db_command_control")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(!enabled);
    assert!(saved_mark(&m).await);
    fix_audit(&db).await;

    open_investigation(&m, "admin", report("line1", None))
        .await
        .unwrap();
    // 停止を保存できていなかった場合と同じく、印だけが残っている。
    sqlx::query("UPDATE hub_db_command_control SET auto_resume=1")
        .execute(&db)
        .await
        .unwrap();
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Err(Error::Conflict));
    expect_stopped_without_mark(&m, &c).await;
    assert!(!saved_mark(&m).await);
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["stopUnsaved"], false);

    // 調査を閉じて再起動しても、管理者が再開するまで戻らない。
    let case = state["investigations"][0]["id"].as_i64().unwrap();
    close_investigation(&m, "admin", case, resolution(false))
        .await
        .unwrap();
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Ok(false));
    expect_stopped_without_mark(&m, &c).await;
    assert_eq!(resume_with_mark(&m).await["enabled"], true);
    begin(&m, &c, "batch-2").await.unwrap();

    // 印を外す書込みが失敗しても、停止のまま。
    let (m, c) = setup_automatic().await;
    let db = m.pool();
    open_investigation(&m, "admin", report("line1", None))
        .await
        .unwrap();
    sqlx::query("UPDATE hub_db_command_control SET auto_resume=1")
        .execute(&db)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TRIGGER keep_mark BEFORE UPDATE ON hub_db_command_control WHEN NEW.auto_resume=0
        BEGIN SELECT RAISE(ABORT,'full'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Err(Error::Storage));
    expect_stopped_without_mark(&m, &c).await;
    assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], true);
    assert!(saved_mark(&m).await);
}

#[tokio::test]
async fn a_stop_or_a_report_clears_the_mark_for_good() {
    for reporting in [false, true] {
        let (m, c) = setup_automatic().await;
        let state = if reporting {
            open_investigation(&m, "admin", report("line1", None)).await
        } else {
            set_command_acceptance(&m, "admin", acceptance(false)).await
        }
        .unwrap();
        assert_eq!(state["stopUnsaved"], false);
        expect_stopped_without_mark(&m, &c).await;
        if reporting {
            let case = state["investigations"][0]["id"].as_i64().unwrap();
            close_investigation(&m, "admin", case, resolution(false))
                .await
                .unwrap();
        }
        let (m, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(false));
        expect_stopped_without_mark(&m, &c).await;
        assert_eq!(resume_with_mark(&m).await["autoResume"], true);
    }
}

#[tokio::test]
async fn refused_operations_change_nothing() {
    let (m, c) = setup_automatic().await;
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    let mut other = report("line1", Some(receipt_id(&m).await));
    let mut both = acceptance(false);
    both.auto_resume = true;
    assert!(matches!(
        set_command_acceptance(&m, "admin", both).await,
        Err(Error::Invalid(_))
    ));
    // 処理中の要求は調査にできない。
    assert_eq!(
        open_investigation(&m, "admin", report("line1", other.request_id))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    other.request_id = Some(i64::MAX);
    assert!(matches!(
        open_investigation(&m, "admin", other).await,
        Err(Error::Invalid(_))
    ));
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["enabled"], true);
    assert_eq!(state["autoResume"], true);
    assert_eq!(state["stopUnsaved"], false);
    assert_eq!(state["unresolved"], 0);
    assert!(saved_mark(&m).await);
    // 断られた報告の間に待っていた要求も、そのまま始められる。
    assert_eq!(receipt.epoch, m.command_state.lock().await.epoch);
    begin(&m, &c, "batch-2").await.unwrap();
}

async fn receipt_id(m: &CollectorManager) -> i64 {
    command_status(m).await.unwrap()["recent"][0]["id"]
        .as_i64()
        .unwrap()
}

#[tokio::test]
async fn an_unsaved_stop_or_report_stays_in_effect() {
    for reporting in [false, true] {
        let (m, c) = setup_automatic().await;
        let db = m.pool();
        break_audit(&db).await;
        let error = if reporting {
            open_investigation(&m, "admin", report("line1", None)).await
        } else {
            set_command_acceptance(&m, "admin", acceptance(false)).await
        }
        .unwrap_err();
        assert_eq!(error, Error::Storage);
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["enabled"], false);
        assert_eq!(state["autoResume"], false);
        assert_eq!(state["stopUnsaved"], true);
        assert!(saved_mark(&m).await);
        fix_audit(&db).await;
        // 直っても、管理者が操作するまで戻らない。
        expect_stopped_without_mark(&m, &c).await;
        let state = set_command_acceptance(&m, "admin", acceptance(false))
            .await
            .unwrap();
        assert_eq!(state["stopUnsaved"], false);
        assert!(!saved_mark(&m).await);
    }
}

#[tokio::test]
async fn a_dropped_stop_or_report_stays_in_effect() {
    for reporting in [false, true] {
        let (m, c) = setup_automatic().await;
        // 書込みの順番を先に取り、DB の最初の await で必ず待たせてから、呼び出し側が捨てる。
        // 取らないと、DB が速いときに 1 回の poll で最後まで進む。
        let pool = m.pool();
        let writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let done = if reporting {
            open_investigation(&m, "admin", report("line1", None))
                .now_or_never()
                .is_some()
        } else {
            set_command_acceptance(&m, "admin", acceptance(false))
                .now_or_never()
                .is_some()
        };
        assert!(!done);
        writer.rollback().await.unwrap();
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["stopUnsaved"], true);
        expect_stopped_without_mark(&m, &c).await;
    }
}

#[tokio::test]
async fn an_audit_failure_keeps_the_mark_and_the_unknown_reply() {
    let (m, c) = setup_automatic().await;
    let db = m.pool();
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    break_audit(&db).await;
    finish(&m, receipt, Ok(()), Duration::ZERO, true).await;
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["auditFailed"], true);
    assert_eq!(state["autoResume"], true);
    assert_eq!(state["stopUnsaved"], false);
    fix_audit(&db).await;
    // 書き直しでも、事実の結果と印が残り、調査は起きない。
    let state = set_command_acceptance(&m, "admin", acceptance(false))
        .await
        .unwrap();
    assert_eq!(state["recent"][0]["result"], "success");
    assert_eq!(state["recent"][0]["unknownReply"], true);
    assert_eq!(state["unresolved"], 0);
    assert_eq!(state["autoResume"], false);

    // manual の結果不明を書けなければ、停止も保存できていない。
    let manual = Command {
        definition: command().definition,
        ..resolved_again(&c)
    };
    resume_with_mark(&m).await;
    let receipt = begin(&m, &manual, "batch-1").await.unwrap();
    break_audit(&db).await;
    finish(&m, receipt, Err(Unknown), Duration::ZERO, true).await;
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["autoResume"], false);
    assert_eq!(state["stopUnsaved"], true);
    fix_audit(&db).await;
    let state = set_command_acceptance(&m, "admin", acceptance(false))
        .await
        .unwrap();
    assert_eq!(state["stopUnsaved"], false);
    assert_eq!(state["unresolved"], 1);
    assert_eq!(state["recent"][0]["unknownReply"], false);
}

#[tokio::test]
async fn a_marked_request_can_be_investigated_later() {
    let (m, c) = setup_automatic().await;
    let receipt = begin(&m, &c, "batch-1").await.unwrap();
    finish(&m, receipt, Err(Unknown), Duration::ZERO, true).await;
    let request = receipt_id(&m).await;
    let state = open_investigation(&m, "admin", report("line1", Some(request)))
        .await
        .unwrap();
    assert_eq!(state["unresolved"], 1);
    assert_eq!(state["investigations"][0]["requestId"], request);
    assert_eq!(state["investigations"][0]["result"], "unknown");
    assert!(!saved_mark(&m).await);
    expect_stopped_without_mark(&m, &c).await;
    let case = state["investigations"][0]["id"].as_i64().unwrap();
    let state = close_investigation(&m, "admin", case, resolution(false))
        .await
        .unwrap();
    assert_eq!(state["unresolved"], 0);
    assert_eq!(state["recent"][0]["result"], "unknown");
    assert_eq!(state["unknownReplies"][0]["count"], 1);
    resume(&m).await.unwrap();
}

/// `hub` が書いた受付まわりの監査。`setup_automatic` の再開は管理者なので入らない。
async fn hub_actions(m: &CollectorManager) -> Vec<String> {
    sqlx::query_scalar("SELECT action FROM hub_db_audit WHERE actor='hub' ORDER BY id")
        .fetch_all(&m.pool())
        .await
        .unwrap()
}

/// 受付中に監査を書けなくする（登録の受付の INSERT が失敗する）。
async fn fail_acceptance(m: &CollectorManager, c: &Command) {
    break_audit(&m.pool()).await;
    assert!(matches!(begin(m, c, "refused").await, Err(Storage)));
}

fn as_manual(c: &Command) -> Command {
    Command {
        definition: command().definition,
        ..resolved_again(c)
    }
}

#[tokio::test]
async fn a_recovered_audit_resumes_only_with_the_mark() {
    for mark in [true, false] {
        let (m, c) = setup_automatic().await;
        let db = m.pool();
        if !mark {
            set_command_acceptance(&m, "admin", acceptance(false))
                .await
                .unwrap();
            resume(&m).await.unwrap();
        }
        assert_eq!(recover_acceptance(&m).await, Recovery::Idle);
        let receipt = begin(&m, &c, "batch-1").await.unwrap();
        break_audit(&db).await;
        finish(&m, receipt, Ok(()), Duration::ZERO, false).await;
        let failed = command_status(&m).await.unwrap();
        assert_eq!(failed["recent"][0]["result"], "pending");
        let epoch = m.command_state.lock().await.epoch;
        // 直るまでは、何度試しても止まったまま。
        for _ in 0..2 {
            assert_eq!(recover_acceptance(&m).await, Recovery::Failed);
            assert!(matches!(begin(&m, &c, "refused").await, Err(Stopped)));
        }
        assert_eq!(m.command_state.lock().await.epoch, epoch);
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["auditFailed"], true);
        assert_eq!(state["resumesAfterRecovery"], mark);
        fix_audit(&db).await;

        let expected = if mark {
            // 書き直しも再開の監査も書けて、COMMIT だけが失敗しても、止まったまま。
            sqlx::raw_sql(
                "CREATE TABLE commit_parent(id INTEGER PRIMARY KEY);
                 CREATE TABLE commit_child(id INTEGER REFERENCES commit_parent(id)
                    DEFERRABLE INITIALLY DEFERRED);
                 CREATE TRIGGER fail_commit AFTER INSERT ON hub_db_audit
                    WHEN NEW.action='command_resume'
                    BEGIN INSERT INTO commit_child VALUES(1); END",
            )
            .execute(&db)
            .await
            .unwrap();
            assert_eq!(recover_acceptance(&m).await, Recovery::Failed);
            let state = command_status(&m).await.unwrap();
            assert_eq!(state["enabled"], false);
            assert_eq!(state["auditFailed"], true);
            assert_eq!(state["recent"][0]["result"], "pending");
            sqlx::raw_sql("DROP TRIGGER fail_commit")
                .execute(&db)
                .await
                .unwrap();
            (Recovery::Resumed, "command_resume")
        } else {
            (Recovery::Saved, "audit_recovered")
        };
        assert_eq!(recover_acceptance(&m).await, expected.0);
        assert_eq!(recover_acceptance(&m).await, Recovery::Idle);
        assert_eq!(hub_actions(&m).await, [expected.1]);
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["enabled"], mark);
        assert_eq!(state["autoResume"], mark);
        assert_eq!(state["resumesAfterRecovery"], false);
        assert_eq!(state["auditFailed"], false);
        assert_eq!(state["stopUnsaved"], false);
        assert!(state["lastAuditFailureAt"].is_string());
        assert_eq!(state["recent"].as_array().unwrap().len(), 1);
        assert_eq!(state["recent"][0]["id"], failed["recent"][0]["id"]);
        assert_eq!(state["recent"][0]["result"], "success");
        assert_eq!(saved_mark(&m).await, mark);
        if !mark {
            assert!(matches!(begin(&m, &c, "refused").await, Err(Stopped)));
            resume(&m).await.unwrap();
        }
        // 溜めた更新が無い障害（受付の INSERT の失敗）でも同じ。
        fail_acceptance(&m, &c).await;
        assert_eq!(recover_acceptance(&m).await, Recovery::Failed);
        fix_audit(&db).await;
        assert_eq!(recover_acceptance(&m).await, expected.0);
        assert_eq!(command_status(&m).await.unwrap()["enabled"], mark);
    }
}

#[tokio::test]
async fn a_stop_during_an_audit_failure_is_saved_and_never_undone() {
    for cause in ["stop", "report", "manual_unknown"] {
        let (m, c) = setup_automatic().await;
        let db = m.pool();
        let waiting = begin(&m, &as_manual(&c), "batch-1").await.unwrap();
        fail_acceptance(&m, &c).await;
        let unknown = cause == "manual_unknown";
        match cause {
            "stop" => assert_eq!(
                set_command_acceptance(&m, "admin", acceptance(false)).await,
                Err(Error::Storage)
            ),
            "report" => assert_eq!(
                open_investigation(&m, "admin", report("line1", None)).await,
                Err(Error::Storage)
            ),
            _ => {}
        }
        let result = if unknown { Err(Unknown) } else { Ok(()) };
        finish(&m, waiting, result, Duration::ZERO, unknown).await;
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["stopUnsaved"], true, "{cause}");
        assert_eq!(state["resumesAfterRecovery"], false, "{cause}");
        assert!(saved_mark(&m).await);
        assert_eq!(recover_acceptance(&m).await, Recovery::Failed);
        assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], true);
        fix_audit(&db).await;

        assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
        assert_eq!(recover_acceptance(&m).await, Recovery::Idle);
        assert_eq!(hub_actions(&m).await, ["command_stop"]);
        expect_stopped_without_mark(&m, &c).await;
        assert!(!saved_mark(&m).await);
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["stopUnsaved"], false);
        assert_eq!(state["auditFailed"], false);
        assert_eq!(state["pending"], 0);
        assert_eq!(state["unresolved"], i64::from(unknown));
        let (m, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(false));
        expect_stopped_without_mark(&m, &c).await;
    }
}

#[tokio::test]
async fn recovery_waits_for_requests_in_progress() {
    let (m, c) = setup_automatic().await;
    let db = m.pool();
    let first = begin(&m, &c, "batch-1").await.unwrap();
    let second = begin(&m, &c, "batch-2").await.unwrap();
    break_audit(&db).await;
    finish(&m, first, Ok(()), Duration::ZERO, false).await;
    fix_audit(&db).await;
    // 監査の書き直しは確定し、待つ間は監査を増やさない。
    for _ in 0..3 {
        assert_eq!(
            recover_acceptance(&m).await,
            Recovery::Waiting { in_flight: true }
        );
    }
    assert_eq!(hub_actions(&m).await, ["audit_recovered"]);
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["auditFailed"], false);
    assert_eq!(state["pending"], 1);
    assert_eq!(state["recent"][1]["result"], "success");
    assert!(matches!(begin(&m, &c, "refused").await, Err(Stopped)));
    finish(&m, second, Ok(()), Duration::ZERO, false).await;
    assert_eq!(recover_acceptance(&m).await, Recovery::Resumed);
    assert_eq!(command_status(&m).await.unwrap()["enabled"], true);

    // 受付の INSERT が、書けたのに失敗と見えた行。人か再起動が片付けるまで待つ。
    sqlx::query(
        "INSERT INTO hub_db_audit(category,actor,action,correlation_id,result,resend)
        VALUES('command','db_key','execute','lost','pending','automatic')",
    )
    .execute(&db)
    .await
    .unwrap();
    fail_acceptance(&m, &c).await;
    fix_audit(&db).await;
    for _ in 0..2 {
        assert_eq!(
            recover_acceptance(&m).await,
            Recovery::Waiting { in_flight: false }
        );
    }
    assert_eq!(command_status(&m).await.unwrap()["enabled"], false);
    let (m, resumed) = restart(&m).await;
    assert_eq!(resumed, Ok(true));
    begin(&m, &c, "batch-3").await.unwrap();
}

#[tokio::test]
async fn recovery_leaves_what_needs_a_person() {
    for halted in [true, false] {
        let (m, c) = setup_automatic().await;
        let db = m.pool();
        fail_acceptance(&m, &c).await;
        fix_audit(&db).await;
        if halted {
            m.command_halted.store(true, Ordering::SeqCst);
        } else {
            sqlx::raw_sql(
                "INSERT INTO hub_db_audit(category,actor,action,correlation_id,result,held)
                    VALUES('command','admin','external_report','batch-1','unknown',1);
                 INSERT INTO hub_db_investigations(audit_id,correlation_id,opened_by)
                    SELECT max(id),'batch-1','admin' FROM hub_db_audit",
            )
            .execute(&db)
            .await
            .unwrap();
        }
        assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
        assert_eq!(m.command_halted.load(Ordering::SeqCst), halted);
        expect_stopped_without_mark(&m, &c).await;
        assert!(!saved_mark(&m).await);
        assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], false);
        let (m, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(false));
        expect_stopped_without_mark(&m, &c).await;
    }
}

#[tokio::test]
async fn a_startup_failure_clears_but_does_not_resume() {
    for unreadable in [false, true] {
        let (m, c) = setup_automatic().await;
        let db = m.pool();
        recover_commands(&db).await.unwrap();
        let m = manager(db.clone());
        let rename = |from: &str, to: &str| {
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "ALTER TABLE {from} RENAME TO {to}"
            )))
            .execute(&db)
        };
        if unreadable {
            rename("hub_db_command_control", "hidden").await.unwrap();
        } else {
            break_audit(&db).await;
        }
        assert_eq!(resume_commands_at_startup(&m).await, Err(Error::Storage));
        // 起動時の失敗は、直っても自動では戻さない。
        assert_eq!(
            command_status(&m).await.unwrap()["resumesAfterRecovery"],
            false
        );
        // 読めない・書けない間は復旧できず、表示の印も変わらない。
        let before = command_status(&m).await.unwrap()["autoResume"].clone();
        assert_eq!(before, !unreadable);
        assert_eq!(recover_acceptance(&m).await, Recovery::Failed);
        assert_eq!(command_status(&m).await.unwrap()["autoResume"], before);
        if unreadable {
            rename("hidden", "hub_db_command_control").await.unwrap();
        } else {
            fix_audit(&db).await;
        }
        assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
        assert!(matches!(begin(&m, &c, "refused").await, Err(Stopped)));
        let state = command_status(&m).await.unwrap();
        assert_eq!(state["auditFailed"], false);
        assert_eq!(state["enabled"], false);
        // 読めなかった印を消さず、読み直して表示する。
        assert_eq!(state["autoResume"], true);
        assert!(saved_mark(&m).await);
        let (_, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(true));
    }
}

/// 調査中の案件があり、DB の印が残ったまま、起動時の印の読取りだけが失敗した状態。
async fn marked_with_open_case() -> (Arc<CollectorManager>, Command, i64) {
    let (m, c) = setup_automatic().await;
    let db = m.pool();
    sqlx::raw_sql(
        "INSERT INTO hub_db_audit(category,actor,action,correlation_id,result,held)
            VALUES('command','admin','external_report','batch-1','unknown',1);
         INSERT INTO hub_db_investigations(audit_id,correlation_id,opened_by)
            SELECT max(id),'batch-1','admin' FROM hub_db_audit",
    )
    .execute(&db)
    .await
    .unwrap();
    let case = sqlx::query_scalar("SELECT max(id) FROM hub_db_investigations")
        .fetch_one(&db)
        .await
        .unwrap();
    recover_commands(&db).await.unwrap();
    let m = manager(db.clone());
    sqlx::raw_sql("ALTER TABLE hub_db_command_control RENAME TO hidden")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(resume_commands_at_startup(&m).await, Err(Error::Storage));
    sqlx::raw_sql("ALTER TABLE hidden RENAME TO hub_db_command_control")
        .execute(&db)
        .await
        .unwrap();
    assert!(saved_mark(&m).await);
    (m, c, case)
}

#[tokio::test]
async fn an_open_case_never_leaves_the_mark_to_resume() {
    for close_first in [false, true] {
        let (m, c, case) = marked_with_open_case().await;
        let close = || close_investigation(&m, "admin", case, resolution(false));
        if close_first {
            close().await.unwrap();
            assert!(!saved_mark(&m).await);
        }
        assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
        expect_stopped_without_mark(&m, &c).await;
        assert!(!saved_mark(&m).await);
        assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], false);
        if !close_first {
            assert_eq!(hub_actions(&m).await, ["command_stop"]);
            close().await.unwrap();
        }
        let (m, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(false));
        expect_stopped_without_mark(&m, &c).await;
        resume(&m).await.unwrap();
        begin(&m, &c, "batch-2").await.unwrap();
    }
}

#[tokio::test]
async fn a_refused_close_changes_nothing_and_a_failed_one_still_clears_the_mark() {
    let (m, c, case) = marked_with_open_case().await;
    let db = m.pool();
    let mut invalid = resolution(false);
    invalid.comparison = "other".into();
    assert!(matches!(
        close_investigation(&m, "admin", case, invalid).await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        close_investigation(&m, "admin", case + 1, resolution(false)).await,
        Err(Error::NotFound)
    );
    assert!(saved_mark(&m).await);
    assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], false);
    break_audit(&db).await;
    assert_eq!(
        close_investigation(&m, "admin", case, resolution(false)).await,
        Err(Error::Storage)
    );
    assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], true);
    fix_audit(&db).await;
    assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
    expect_stopped_without_mark(&m, &c).await;
    assert!(!saved_mark(&m).await);
    assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], false);
}

#[tokio::test]
async fn a_failed_resume_does_not_leave_the_mark() {
    for auto_resume in [false, true] {
        let (m, c) = setup_automatic().await;
        let db = m.pool();
        // 起動時の失敗で、前の印が DB に残ったまま停止している状態。
        break_audit(&db).await;
        let (m, resumed) = restart(&m).await;
        assert_eq!(resumed, Err(Error::Storage));
        fix_audit(&db).await;
        assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
        assert!(saved_mark(&m).await);
        break_audit(&db).await;
        let mut input = acceptance(true);
        input.auto_resume = auto_resume;
        assert_eq!(
            set_command_acceptance(&m, "admin", input).await,
            Err(Error::Storage)
        );
        fix_audit(&db).await;
        if auto_resume {
            // COMMIT は成功していて、その応答だけが失われた場合の DB。
            sqlx::query("UPDATE hub_db_command_control SET enabled=1,auto_resume=1")
                .execute(&db)
                .await
                .unwrap();
        }
        assert!(saved_mark(&m).await);
        assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], true);
        assert_eq!(recover_acceptance(&m).await, Recovery::Saved);
        expect_stopped_without_mark(&m, &c).await;
        assert!(!saved_mark(&m).await);
        assert_eq!(command_status(&m).await.unwrap()["stopUnsaved"], false);
        let (m, resumed) = restart(&m).await;
        assert_eq!(resumed, Ok(false));
        expect_stopped_without_mark(&m, &c).await;
        resume_with_mark(&m).await;
    }
}

#[test]
fn recovery_backs_off_and_does_not_restart_the_interval_on_a_relapse() {
    let seconds = Duration::from_secs;
    let mut backoff = Backoff::new(seconds(5), seconds(60));
    let start = Instant::now();
    assert_eq!(backoff.woken(start), seconds(5));
    for next in [10, 20] {
        assert_eq!(backoff.after(Recovery::Failed, start), Some(seconds(next)));
    }
    // 登録の終わりを待つだけなら 5 秒ごと。残った行を待つなら延ばす。
    let waiting = |in_flight| Recovery::Waiting { in_flight };
    assert_eq!(backoff.after(waiting(true), start), Some(seconds(5)));
    for next in [40, 60, 60] {
        assert_eq!(backoff.after(waiting(false), start), Some(seconds(next)));
    }
    assert_eq!(backoff.after(Recovery::Resumed, start), None);
    assert_eq!(backoff.woken(start + seconds(59)), seconds(60));
    assert_eq!(backoff.after(Recovery::Idle, start + seconds(59)), None);
    assert_eq!(backoff.woken(start + seconds(60)), seconds(5));
    // 直ってはすぐ壊れるのを繰り返すと、復帰のたびに延びる。
    let mut now = start + seconds(60);
    for next in [10, 20, 40, 60, 60] {
        assert_eq!(backoff.after(Recovery::Saved, now), None);
        now += seconds(1);
        assert_eq!(backoff.woken(now), seconds(next));
    }
}

async fn until_enabled(m: &CollectorManager) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while command_status(m).await.unwrap()["enabled"] != true {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("復帰しない");
}

#[tokio::test]
async fn the_recovery_task_wakes_retries_and_stops() {
    let (m, c) = setup_automatic().await;
    let db = m.pool();
    // 始める前の障害の合図も失われない。
    fail_acceptance(&m, &c).await;
    let short = Duration::from_millis(5);
    let mut task = spawn_recovery_every(m.clone(), Backoff::new(short, short * 4));
    fix_audit(&db).await;
    until_enabled(&m).await;
    // 動いている間の障害でも起きる。
    fail_acceptance(&m, &c).await;
    fix_audit(&db).await;
    until_enabled(&m).await;
    assert!(task.stop_and_join(Duration::from_secs(30)).await);

    // 待ちの途中でも合図で止まり、止めた後は戻さない。
    fail_acceptance(&m, &c).await;
    fix_audit(&db).await;
    let long = Duration::from_secs(3600);
    let mut task = spawn_recovery_every(m.clone(), Backoff::new(long, long));
    assert!(task.stop_and_join(Duration::from_secs(30)).await);
    assert_eq!(command_status(&m).await.unwrap()["enabled"], false);
}

/// 0129 までの設定 DB を更新しても、受付は止まったまま、残った登録は人が調べる。
#[tokio::test]
async fn an_upgraded_db_stays_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let old_set = dir.path().join("migrations-before-0130");
    std::fs::create_dir(&old_set).unwrap();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations-sqlite");
    for entry in std::fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().as_ref() < "0130_" {
            std::fs::copy(entry.path(), old_set.join(entry.file_name())).unwrap();
        }
    }
    let path = dir.path().join("registry.sqlite3");
    let db = banto_storage::connect_sqlite(&path).await.unwrap();
    let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
        .await
        .unwrap();
    old.dangerous_set_table_name(crate::db::MIGRATIONS_TABLE);
    old.run(&db).await.unwrap();
    sqlx::raw_sql(
        "UPDATE hub_db_command_control SET enabled=1;
         INSERT INTO hub_db_audit(category,actor,action,resource_id,contract_version,correlation_id,result)
         VALUES ('command','db_key','execute',1,'v1','batch-1','pending')",
    )
    .execute(&db)
    .await
    .unwrap();
    db.close().await;

    let db = crate::db::init_db(&path).await.unwrap();
    let m = manager(db.clone());
    assert_eq!(resume_commands_at_startup(&m).await, Ok(false));
    let state = command_status(&m).await.unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["autoResume"], false);
    assert_eq!(state["unresolved"], 1);
    assert_eq!(state["investigations"][0]["result"], "unknown");
    assert_eq!(state["recent"][0]["unknownReply"], false);
    db.close().await;
}
