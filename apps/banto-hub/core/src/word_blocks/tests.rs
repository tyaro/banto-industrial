use super::*;

fn actor() -> AuditActor {
    AuditActor {
        username: "operator".into(),
        id: None,
        uid: None,
        role: "admin".into(),
        kind: "grant:localAdmin".into(),
    }
}

fn block() -> WordBlock {
    WordBlock {
        name: "line1.plan.rows".into(),
        connection: "line1".into(),
        address: "ZR100000".into(),
        word_count: 320016,
        writable: true,
        timing: Some(WordTiming {
            deadline_ms: 2000,
            reserve_ms: 500,
            step_ms: 50,
        }),
    }
}

async fn register(db: &SqlitePool, input: WordBlock) -> Result<Resolved, Error> {
    let drivers = crate::test_support::test_drivers();
    create(db, &drivers.registry, &actor(), input).await
}

async fn setup() -> SqlitePool {
    let db = crate::db::init_db_memory().await.unwrap();
    sqlx::query(
        "INSERT INTO plc_connections(id,name,protocol) VALUES(1,'line1','slmp'),(2,'line2','slmp')",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO collection_groups(id,name,plc_connection_id,period_ms) VALUES(1,'plan',1,500),(2,'plan',2,100)")
        .execute(&db).await.unwrap();
    sqlx::query(
        "INSERT INTO api_keys(id,name,prefix,key_hash,scopes) VALUES(7,'test','abc','unused','[]')",
    )
    .execute(&db)
    .await
    .unwrap();
    db
}

#[test]
fn validate_full_span_and_checked_timing() {
    let registry = crate::test_support::test_drivers().registry;
    let mut b = block();
    assert!(validate(&DriverRegistry::new(), &mut b).is_err());
    validate(&registry, &mut b).unwrap();
    assert_eq!(
        word_origin(registry.get("slmp").unwrap().base(), "W1A"),
        Some((SlmpDevice::W, 26))
    );
    for invalid in ["ZR16777215", "X10", "D0.1", "label", "@label", "U3E0\\G100"] {
        b.address = invalid.into();
        assert!(validate(&registry, &mut b).is_err());
    }
    let mut b = block();
    b.word_count = 0;
    assert!(validate(&registry, &mut b).is_err());
    let mut b = block();
    for (deadline_ms, reserve_ms, step_ms) in [
        (0, 1, 1),
        (60001, 1, 1),
        (10, 0, 1),
        (10, 1, 0),
        (10, 5, 6),
        (20, 1, u32::MAX),
    ] {
        b.timing = Some(WordTiming {
            deadline_ms,
            reserve_ms,
            step_ms,
        });
        assert!(validate(&registry, &mut b).is_err());
    }
}

#[tokio::test]
async fn names_guards_and_identity_survive_mixed_use() {
    let db = setup().await;
    let r = register(&db, block()).await.unwrap();
    sqlx::query("UPDATE plc_connections SET enabled=0 WHERE id=1")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(recheck(&db, &r).await, Err(Error::Conflict));
    sqlx::query("UPDATE plc_connections SET enabled=1 WHERE id=1")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(period_ms(&db, 1).await.unwrap(), None);
    assert_eq!(list(&db).await.unwrap(), vec![block()]);
    assert_eq!(lookup(&db, &r.block.name).await.unwrap(), Some(r.clone()));
    let mut other = block();
    other.name = "line1.plan.extra".into();
    other.timing = None;
    assert_eq!(register(&db, other).await, Err(Error::Conflict));
    for sql in [
        "UPDATE plc_connections SET simulation=1 WHERE id=1",
        "INSERT INTO tags(name,collection_group_id,address,data_type) VALUES('rows',1,'D0','i16')",
    ] {
        assert!(sqlx::query(sql).execute(&db).await.is_err());
    }
    sqlx::query(
        "INSERT INTO tags(name,collection_group_id,address,data_type) VALUES('rows',2,'D0','i16')",
    )
    .execute(&db)
    .await
    .unwrap();
    assert!(sqlx::query("UPDATE tags SET collection_group_id=1")
        .execute(&db)
        .await
        .is_err());
    let mut collision = block();
    collision.name = "line2.plan.rows".into();
    assert_eq!(register(&db, collision).await, Err(Error::Conflict));
    assert!(delete(&db, &actor(), &r.block.name).await.unwrap());
    let replacement = register(&db, block()).await.unwrap();
    assert_ne!(replacement.id, r.id);
    assert_eq!(recheck(&db, &r).await, Err(Error::Conflict));
}

#[tokio::test]
async fn audit_failure_rolls_back_registration() {
    let db = setup().await;
    sqlx::query("CREATE TRIGGER fail_word_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT,'failed'); END")
        .execute(&db).await.unwrap();
    assert_eq!(register(&db, block()).await, Err(Error::Storage));
    assert!(list(&db).await.unwrap().is_empty());
}

async fn detail(db: &SqlitePool) -> serde_json::Value {
    let data: Vec<String> = sqlx::query_scalar("SELECT detail FROM hub_write_audit")
        .fetch_all(db)
        .await
        .unwrap();
    assert_eq!(data.len(), 1);
    serde_json::from_str(&data[0]).unwrap()
}

#[tokio::test]
async fn restart_keeps_confirmed_unknown_and_unsent_in_one_row() {
    let db = setup().await;
    let r = register(&db, block()).await.unwrap();
    let a = begin(
        &db,
        7,
        &r.block.name,
        Some(&r),
        16,
        2048,
        Some("plan-18"),
        None,
    )
    .await
    .unwrap();
    a.sending(960).await.unwrap();
    assert!(a.sending(960).await.is_err());
    assert!(a.confirmed(0, 1).await.is_err());
    assert!(a.confirmed(1, 960).await.is_err());
    a.confirmed(0, 960).await.unwrap();
    a.confirmed(0, 960).await.unwrap();
    a.sending(960).await.unwrap();
    assert!(a.confirmed(0, 960).await.is_err());
    assert!(a.finish("partial", "timeout", 0, 0, 1920).await.is_err());
    assert!(delete(&db, &actor(), &r.block.name).await.is_err());
    assert!(sqlx::query("DELETE FROM hub_write_audit")
        .execute(&db)
        .await
        .is_err());
    initialize(&db).await.unwrap();
    let d = detail(&db).await;
    assert_eq!(d["result"], "unknown");
    assert_eq!(d["confirmedWords"], 960);
    assert_eq!(d["unknownWords"], 960);
    assert_eq!(d["unsentWords"], 128);
    assert_eq!(d["blockId"], r.id);
    assert!(a.confirmed(960, 960).await.is_err());
    assert!(delete(&db, &actor(), &r.block.name).await.unwrap());
}

#[tokio::test]
async fn confirmed_write_and_validation_rejection_are_distinct_requests() {
    let db = setup().await;
    let r = register(&db, block()).await.unwrap();
    let first = begin(
        &db,
        7,
        &r.block.name,
        Some(&r),
        0,
        32,
        None,
        Some("operator"),
    )
    .await
    .unwrap();
    first.sending(32).await.unwrap();
    first.confirmed(0, 32).await.unwrap();
    first.finish("ok", "ok", 0, 0, 32).await.unwrap();
    let next = begin(&db, 7, &r.block.name, Some(&r), 0, 8193, None, None)
        .await
        .unwrap();
    next.finish("failed", "range", 0, 0, 0).await.unwrap();
    let rows:Vec<(String,i64,i64)>=sqlx::query_as("SELECT result,json_extract(detail,'$.confirmedWords'),json_extract(detail,'$.unsentWords') FROM hub_write_audit ORDER BY id").fetch_all(&db).await.unwrap();
    assert_eq!(rows, vec![("ok".into(), 32, 0), ("failed".into(), 0, 8193)]);
}

#[tokio::test]
async fn mixed_connection_needs_a_fresh_collection_and_heartbeat_for_each_reservation() {
    use crate::{
        broker_glue::{BrokerSimRegistry, HubSessions},
        computed::{ComputedEngine, ServerTagStore},
        heartbeat::HeartbeatWriter,
    };
    use std::{sync::Arc, time::Duration};
    let db = setup().await;
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let settings = serde_json::json!({"host":"127.0.0.1","port":listener.local_addr().unwrap().port(),"word_order":"low_high","cpu_type":"R"});
    sqlx::query("DELETE FROM collection_groups WHERE id=2")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM plc_connections WHERE id=2")
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE plc_connections SET settings=? WHERE id=1")
        .bind(settings.to_string())
        .execute(&db)
        .await
        .unwrap();
    // 空・文字列のみ・無効タグのみの短周期グループは採取されない。
    sqlx::query(
        "INSERT INTO collection_groups(id,name,plc_connection_id,period_ms)
        VALUES(3,'empty',1,100),(4,'text',1,200),(5,'disabled',1,100)",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO tags(id,name,collection_group_id,address,data_type,string_length,enabled)
        VALUES(3,'message',4,'D10','string',8,1),(4,'note',1,'D20','string',8,1),
              (5,'unused',5,'D30','i16',NULL,0)",
    )
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(period_ms(&db, 1).await.unwrap(), None);
    sqlx::query(
        "INSERT INTO tags(id,name,collection_group_id,address,data_type,writable,write_kind)
        VALUES(1,'alive',1,'D1','i16',1,'heartbeat'),(2,'other',1,'D2','i16',0,'normal')",
    )
    .execute(&db)
    .await
    .unwrap();
    let mut b = block();
    b.timing = Some(WordTiming {
        deadline_ms: 2000,
        reserve_ms: 50,
        step_ms: 10,
    });
    assert_eq!(period_ms(&db, 1).await.unwrap(), Some(500));
    let r = register(&db, b).await.unwrap();
    let manager = Arc::new(crate::hub::CollectorManager::new(
        db.clone(),
        dir.path().to_owned(),
        Arc::new(banto_tstore::SystemClock),
        Default::default(),
        Arc::new(HubSessions::new(
            Default::default(),
            crate::test_support::test_drivers(),
        )),
        Arc::new(BrokerSimRegistry::new()),
        Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new()))),
    ));
    let audit = crate::write_audit::WriteAuditService::new(db.clone());
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(&db).await.unwrap())
        .await
        .unwrap();
    manager
        .apply_run(crate::controller::RunMode::Configured)
        .await
        .unwrap();
    let current = manager.current_values().unwrap();
    let wait_tick = |after: std::time::Instant| {
        let current = current.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !["tag:1", "tag:2"]
                    .iter()
                    .all(|s| current.received_good_at(s).is_some_and(|t| t > after))
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    wait_tick(std::time::Instant::now()).await;
    assert!(reserve(&manager, None, &audit, &r, 1).await.is_err());
    let target = crate::write_path::heartbeat_current_target(&manager, None, 1)
        .await
        .unwrap();
    let beat = || {
        audit.heartbeats().record_success(
            1,
            &target,
            manager.write_target_epoch(),
            HeartbeatWriter {
                api_key_id: 7,
                name: "test".into(),
                prefix: "abc".into(),
            },
            Some(1.0),
        );
    };
    beat();
    let first = reserve(&manager, None, &audit, &r, 2).await.unwrap();
    first.check(2).await.unwrap();
    first.check(1).await.unwrap();
    assert!(reserve(&manager, None, &audit, &r, 1).await.is_err());
    drop(first);
    assert!(reserve(&manager, None, &audit, &r, 1).await.is_err());
    wait_tick(std::time::Instant::now()).await;
    assert!(reserve(&manager, None, &audit, &r, 1).await.is_err());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let waiting = reserve_until(&manager, None, &audit, &r, 1, deadline);
    tokio::pin!(waiting);
    tokio::select! {
        _=&mut waiting=>panic!("the previous heartbeat must not be reused"),
        _=tokio::time::sleep(Duration::from_millis(30))=>beat(),
    }
    let second = waiting.await.unwrap();
    second.check(1).await.unwrap();
    drop(second);
    manager.stop().await;
}

#[tokio::test]
async fn explicit_refusal_and_restart_between_frames() {
    for interrupted in [true, false] {
        let db = setup().await;
        let r = register(&db, block()).await.unwrap();
        let a = begin(&db, 7, &r.block.name, Some(&r), 0, 2048, None, None)
            .await
            .unwrap();
        a.sending(960).await.unwrap();
        a.confirmed(0, 960).await.unwrap();
        if !interrupted {
            a.sending(960).await.unwrap();
            a.finish("partial", "rejected", 960, 0, 960).await.unwrap();
        }
        initialize(&db).await.unwrap();
        let d = detail(&db).await;
        assert_eq!(d["result"], "partial");
        assert_eq!(d["unknownWords"], 0);
        assert_eq!(d["rejectedWords"], if interrupted { 0 } else { 960 });
        assert_eq!(d["unsentWords"], if interrupted { 1088 } else { 128 });
    }
}
