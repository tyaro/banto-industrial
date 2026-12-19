use super::*;
use crate::db_resources::{
    create, disable, issue, revoke,
    tests::{dataset, grant, pool, publish},
    update, validate_definition, CreateResource, EditResource, IssuedKey, Resource,
};
use DatasetError::*;

fn recipe() -> CreateResource {
    let mut input = dataset();
    input.definition.mode = Some("zeroOrOne".into());
    input.definition.columns[0].column = "secret_output".into();
    input.definition.columns.push(serde_json::from_value(json!({
        "name":"number","column":"secret_key","role":"argument","dataType":"int32","nullable":false
    })).unwrap());
    input
}

async fn setup() -> (SqlitePool, Resource, IssuedKey) {
    let db = pool().await;
    let r = publish(&db, create(&db, "admin", recipe()).await.unwrap()).await;
    let mut input = grant(&r, "schema");
    input.grants[0].operations.push("rows".into());
    let k = issue(&db, "admin", input).await.unwrap();
    (db, r, k)
}

#[test]
fn require_explicit_mode_and_one_non_nullable_number_or_string() {
    let mut d = dataset().definition;
    assert!(validate_definition("dataset", &d).is_ok());
    d.mode = Some("zeroOrOne".into());
    assert!(validate_definition("dataset", &d).is_err());
    let mut d = recipe().definition;
    assert!(validate_definition("dataset", &d).is_ok());
    d.columns[1].nullable = true;
    assert!(validate_definition("dataset", &d).is_err());
    d.columns[1].nullable = false;
    d.columns[1].data_type = "bool".into();
    assert!(validate_definition("dataset", &d).is_err());
    d.columns[1].data_type = "string".into();
    d.columns[1].max_bytes = Some(3);
    assert!(validate_definition("dataset", &d).is_ok());
    d.mode = Some("invalid".into());
    assert!(validate_definition("dataset", &d).is_err());
}

#[test]
fn strict_rows_request_rejects_ambiguous_json_and_conversions() {
    let mut r = Recipe {
        id: 1,
        version: "v".into(),
        definition: recipe().definition,
        operations: vec![],
    };
    for bad in [
        r#"{"contractVersion":"v","correlationId":"x","args":{"number":1,"n\u0075mber":2}}"#,
        r#"{"contractVersion":"v","correlationId":"x","args":{},"args":{"number":1}}"#,
        r#"{"contractVersion":"v","correlationId":"x","args":{"number":1},"pageSize":1}"#,
        r#"{"contractVersion":"v","correlationId":"","args":{"number":1}}"#,
        r#"{"contractVersion":"v","correlationId":"x","args":{"other":1}}"#,
        r#"["v","x",{"number":1}]"#,
    ] {
        assert_eq!(input::parse(bad.as_bytes(), &r).unwrap_err(), Invalid)
    }
    let valid = |r: &Recipe, value: Value| {
        input::parse(
            &serde_json::to_vec(
                &json!({"contractVersion":"v","correlationId":"job-1","args":{"number":value}}),
            )
            .unwrap(),
            r,
        )
        .is_ok()
    };
    for bad in [
        json!(1.0),
        Value::Null,
        json!("1"),
        json!(2147483648_i64),
        json!(true),
    ] {
        assert!(!valid(&r, bad))
    }
    assert!(valid(&r, json!(i32::MIN)));
    r.definition.columns[1].data_type = "int16".into();
    assert!(!valid(&r, json!(32768)));
    r.definition.columns[1].data_type = "int64".into();
    for bad in ["01", "-0", "+1", "9223372036854775808"] {
        assert!(!valid(&r, json!(bad)))
    }
    assert!(valid(&r, json!(i64::MIN.to_string())));
    r.definition.columns[1].data_type = "string".into();
    r.definition.columns[1].max_bytes = Some(3);
    assert!(valid(&r, json!("東")));
    assert!(!valid(&r, json!("東京")));
}

#[tokio::test]
async fn published_schema_only_and_no_metadata_leaks() {
    let (db, r, k) = setup().await;
    let mut old = dataset();
    old.name = "legacy".into();
    let old = publish(&db, create(&db, "admin", old).await.unwrap()).await;
    let legacy = issue(&db, "admin", grant(&old, "schema")).await.unwrap();
    assert_eq!(dataset_list(&db, &legacy.secret).await.unwrap(), json!([]));
    assert_eq!(
        dataset_schema(&db, &legacy.secret, "legacy")
            .await
            .unwrap_err(),
        Forbidden
    );
    let edited = update(
        &db,
        "admin",
        r.id,
        r.generation,
        EditResource {
            definition: dataset().definition,
        },
    )
    .await
    .unwrap();
    assert_eq!(edited.active_mode.as_deref(), Some("zeroOrOne"));
    assert_eq!(
        dataset_list(&db, &k.secret).await.unwrap(),
        json!([{"name":"recipe","contractVersion":r.contract_version}])
    );
    let schema = dataset_schema(&db, &k.secret, "recipe").await.unwrap();
    assert_eq!(
        schema["args"],
        json!([{"name":"number","type":"int32","nullable":false}])
    );
    assert_eq!(
        schema["columns"],
        json!([{"name":"rpm","type":"int32","nullable":false}])
    );
    for private in [
        "secret_output",
        "secret_key",
        "connectionId",
        "recipes",
        "public",
    ] {
        assert!(!schema.to_string().contains(private))
    }
    let only_rows = issue(&db, "admin", grant(&r, "rows")).await.unwrap();
    assert_eq!(
        dataset_list(&db, &only_rows.secret).await.unwrap(),
        json!([])
    );
    assert_eq!(
        dataset_schema(&db, &only_rows.secret, "recipe")
            .await
            .unwrap_err(),
        Forbidden
    );
    assert_eq!(dataset_list(&db, "tag").await.unwrap_err(), Unauthorized);
}

#[tokio::test]
async fn unvalidated_draft_is_rejected_without_waiting_for_the_active_reader() {
    let (db, r, _) = setup().await;
    let g = gate(r.contract_version.as_deref().unwrap()).unwrap();
    let _reader = g.read().await;
    let draft = update(
        &db,
        "admin",
        r.id,
        r.generation,
        EditResource {
            definition: r.draft,
        },
    )
    .await
    .unwrap();
    let result = timeout(
        Duration::from_millis(500),
        crate::db_resources::activate(&db, "admin", draft.id, draft.generation),
    )
    .await;
    assert_eq!(result.unwrap().unwrap_err(), Error::Conflict);
    assert!(g.try_read().is_ok());
}

#[tokio::test]
async fn queued_requests_recheck_revocation_and_switch_waits_for_reader() {
    let (db, r, k) = setup().await;
    let pending = resolve(
        &db,
        &k.secret,
        "recipe",
        "rows",
        &mut Audit::new(&db, "rows"),
    )
    .await
    .unwrap();
    revoke(&db, "admin", k.key.id).await.unwrap();
    assert_eq!(
        recheck(&db, &k.secret, "recipe", &pending)
            .await
            .unwrap_err(),
        Unauthorized
    );
    let fresh = issue(&db, "admin", grant(&r, "rows")).await.unwrap();
    recheck(&db, &fresh.secret, "recipe", &pending)
        .await
        .unwrap();
    let g = gate(&pending.version).unwrap();
    let reader = g.read().await;
    let mut change = std::pin::pin!(disable(&db, "admin", r.id, r.generation));
    assert!(timeout(Duration::from_millis(50), &mut change)
        .await
        .is_err());
    // 切替待ちでも SQLite の書込みは可能。
    revoke(&db, "admin", k.key.id).await.unwrap_err();
    drop(reader);
    change.await.unwrap();
    assert_eq!(
        recheck(&db, &fresh.secret, "recipe", &pending)
            .await
            .unwrap_err(),
        Forbidden
    );
}

fn manager(pool: SqlitePool) -> Arc<crate::hub::CollectorManager> {
    let sessions = Arc::new(crate::broker_glue::HubSessions::new(
        banto_broker::BackoffConfig::default(),
        crate::test_support::test_drivers(),
    ));
    let computed = Arc::new(crate::computed::ComputedEngine::new(Arc::new(
        crate::computed::ServerTagStore::new(),
    )));
    Arc::new(crate::hub::CollectorManager::new(
        pool,
        Default::default(),
        Arc::new(banto_tstore::SystemClock),
        banto_collect::CollectorOptions::default(),
        sessions,
        Arc::new(crate::broker_glue::BrokerSimRegistry::new()),
        computed,
    ))
}

#[tokio::test]
async fn elapsed_request_budget_prevents_postgres_even_before_http_timeout() {
    let (db, r, k) = setup().await;
    let manager = manager(db.clone());
    let body = serde_json::to_vec(
        &json!({"contractVersion":r.contract_version,"correlationId":"late","args":{"number":42}}),
    )
    .unwrap();
    // 本文受信で 4.9 秒を使った場合、残る 100 ms は監査用。接続設定は読まない。
    let deadline = Instant::now() + Duration::from_millis(100);
    let timeouts = || {
        json!(postgres::slot_status())[0]["timeouts"]
            .as_u64()
            .unwrap()
    };
    let before = timeouts();
    assert_eq!(
        dataset_rows(&manager, &k.secret, "recipe", &body, deadline)
            .await
            .unwrap_err(),
        Timeout
    );
    let reason: String = sqlx::query_scalar("SELECT reason FROM hub_db_audit WHERE action='rows'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(reason, "timeout");
    assert!(timeouts() > before);
}

#[tokio::test]
async fn audit_failure_and_invalid_requests_stop_before_postgres() {
    let (db, r, k) = setup().await;
    let manager = manager(db.clone());
    let request = |version: &str| {
        serde_json::to_vec(
            &json!({"contractVersion":version,"correlationId":"test_1","args":{"number":1234567}}),
        )
        .unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    assert_eq!(
        dataset_rows(&manager, &k.secret, "recipe", &request("old"), deadline)
            .await
            .unwrap_err(),
        ContractChanged
    );
    let schema = issue(&db, "admin", grant(&r, "schema")).await.unwrap();
    assert_eq!(
        dataset_rows(&manager, &schema.secret, "recipe", b"bad", deadline)
            .await
            .unwrap_err(),
        Forbidden
    );
    assert_eq!(
        dataset_rows(&manager, &k.secret, "recipe", b"bad", deadline)
            .await
            .unwrap_err(),
        Invalid
    );
    sqlx::query(
        "CREATE TRIGGER fail_receipt BEFORE INSERT ON hub_db_audit WHEN NEW.result='pending'
        BEGIN SELECT RAISE(ABORT,'offline'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    let body = request(r.contract_version.as_deref().unwrap());
    assert_eq!(
        dataset_rows(&manager, &k.secret, "recipe", &body, deadline)
            .await
            .unwrap_err(),
        Storage
    );
    let reasons: Vec<String> =
        sqlx::query_scalar("SELECT reason FROM hub_db_audit WHERE category='dataset' ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        reasons,
        [
            "contract_changed",
            "forbidden",
            "invalid_request",
            "audit_unavailable"
        ]
    );
}

#[tokio::test]
async fn retention_excludes_pending_and_other_categories() {
    let db = pool().await;
    sqlx::query("UPDATE hub_db_audit_limits SET capacity=1 WHERE category='dataset'")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO hub_db_audit(actor,action,result) VALUES ('admin','create','ok')")
        .execute(&db)
        .await
        .unwrap();
    let mut receipt = Audit::new(&db, "rows");
    receipt.pending().await.unwrap();
    dataset_rejected(&db, "schema", "forbidden").await.unwrap();
    dataset_rejected(&db, "list", "unauthorized").await.unwrap();
    let actions = || {
        sqlx::query_scalar::<_, String>("SELECT action FROM hub_db_audit ORDER BY id")
            .fetch_all(&db)
    };
    assert_eq!(actions().await.unwrap(), ["create", "rows", "list"]);
    receipt.finish(Ok(())).await.unwrap();
    assert_eq!(actions().await.unwrap(), ["create", "list"]);
    sqlx::query("UPDATE hub_db_audit SET at=datetime('now','-91 days') WHERE category='dataset'")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE hub_db_audit_limits SET capacity=100 WHERE category='dataset'")
        .execute(&db)
        .await
        .unwrap();
    dataset_rejected(&db, "schema", "forbidden").await.unwrap();
    assert_eq!(actions().await.unwrap(), ["create", "schema"]);
}
