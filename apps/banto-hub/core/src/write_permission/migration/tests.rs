//! 受入（docs/simple-tag-setup-design.md §8）の 1・16・17。

use super::*;
use crate::test_support::{test_drivers, FakePlcDriver};
use crate::write_permission::effective_writable_tags;
use banto_driver_api::DriverEntry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// 前の版の DB の形にする: 移行の印が無く、グループの値は新しいタグの初期値。
async fn old_db(pool: &SqlitePool) {
    sqlx::raw_sql(
        "DELETE FROM hub_group_write_permission_migration;
         INSERT INTO plc_connections (id, name, protocol, settings) VALUES
           (1, 'line', 'modbus-tcp', '{\"host\":\"127.0.0.1\",\"port\":502,\"unit_id\":1,\"word_order\":\"high_low\"}'),
           (2, 'gone', 'no-driver', '{}');
         INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, writable) VALUES
           (1, 'mixed', 1, 1000, 0), (2, 'all_off', 1, 1000, 1), (3, 'all_on', 1, 1000, 0),
           (4, 'empty_on', 1, 1000, 1), (5, 'empty_off', 1, 1000, 0),
           (6, 'inputs_on', 1, 1000, 1), (7, 'inputs_off', 1, 1000, 0),
           (8, 'unknown_off', 1, 1000, 1), (9, 'unknown_on', 1, 1000, 0),
           (10, 'unknown_mixed', 1, 1000, 0), (11, 'no_driver_on', 2, 1000, 0),
           (12, 'no_driver_off', 2, 1000, 1);
         INSERT INTO tags (id, name, collection_group_id, address, data_type, writable) VALUES
           (1, 'a', 1, '40001', 'i16', 1), (2, 'b', 1, '40002', 'i16', 0),
           (3, 'c', 2, '40003', 'i16', 0), (4, 'd', 2, '10001', 'bit', 1),
           (5, 'e', 3, '40004', 'i16', 1), (6, 'f', 3, '00001', 'bit', 1),
           (7, 'g', 6, '10002', 'bit', 0), (8, 'h', 7, '30001', 'i16', 1),
           (9, 'i', 8, 'bogus', 'i16', 0), (10, 'j', 9, 'bogus', 'i16', 1),
           (11, 'k', 10, 'bogus', 'i16', 1), (12, 'l', 10, '40005', 'i16', 0),
           (13, 'm', 11, 'D1', 'i16', 1), (14, 'n', 11, 'D2', 'i16', 0),
           (15, 'o', 12, 'D3', 'i16', 0);",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn groups(pool: &SqlitePool) -> BTreeMap<String, bool> {
    sqlx::query_as::<_, (String, bool)>("SELECT name, writable FROM collection_groups")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

async fn flags(pool: &SqlitePool) -> Vec<(i64, bool)> {
    sqlx::query_as("SELECT id, writable FROM tags ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn done(pool: &SqlitePool) -> bool {
    sqlx::query_scalar("SELECT count(*) > 0 FROM hub_group_write_permission_migration")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 前の版の式（印が 1 で、書ける種類）で書けるタグ。
async fn before(pool: &SqlitePool, registry: &DriverRegistry) -> BTreeSet<i64> {
    let connections: HashMap<i64, PlcConnection> =
        sqlx::query_as::<_, PlcConnection>("SELECT * FROM plc_connections")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .map(|c| (c.id, c))
            .collect();
    let owner: HashMap<i64, i64> =
        sqlx::query_as::<_, (i64, i64)>("SELECT id, plc_connection_id FROM collection_groups")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .collect();
    sqlx::query_as::<_, Tag>("SELECT * FROM tags")
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .filter(|tag| {
            let conn = &connections[&owner[&tag.collection_group_id]];
            tag.stored_writable
                && write_capability(registry, &conn.protocol, tag) == WriteCapability::Writable
        })
        .map(|tag| tag.id)
        .collect()
}

async fn after(pool: &SqlitePool, registry: &DriverRegistry) -> BTreeSet<i64> {
    let mut conn = pool.acquire().await.unwrap();
    effective_writable_tags(&mut conn, registry, None)
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// `no-driver` の接続のドライバを後から入れた registry。
fn with_the_missing_driver() -> DriverRegistry {
    let mut registry = DriverRegistry::new();
    registry
        .register(DriverEntry::session(Arc::new(FakePlcDriver::new(
            "modbus-tcp",
        ))))
        .unwrap();
    registry
        .register(DriverEntry::session(Arc::new(FakePlcDriver::with_grammar(
            "no-driver",
            "slmp",
        ))))
        .unwrap();
    registry
}

/// 受入 1・17: どのタグの可否も変わらず、タグの印も書き換えない。ドライバを後から入れても、
/// 前の版と同じタグだけが書ける。
#[tokio::test]
async fn acceptance_1_and_17_the_migration_changes_no_tags_writability() {
    let pool = crate::db::migrate_memory().await.unwrap();
    old_db(&pool).await;
    let registry = test_drivers().registry;
    let later = with_the_missing_driver();
    let (old, old_later) = (before(&pool, &registry).await, before(&pool, &later).await);
    assert_eq!(old, BTreeSet::from([1, 5, 6]));
    assert_eq!(old_later, BTreeSet::from([1, 5, 6, 13]));
    let stored = flags(&pool).await;

    run(&pool, Some(&registry)).await.unwrap();
    assert_eq!(
        groups(&pool).await,
        [
            ("mixed", true),
            ("all_off", false),
            ("all_on", true),
            ("empty_on", true),
            ("empty_off", false),
            ("inputs_on", true),
            ("inputs_off", false),
            ("unknown_off", false),
            ("unknown_on", true),
            ("unknown_mixed", true),
            ("no_driver_on", true),
            ("no_driver_off", false),
        ]
        .map(|(name, writable)| (name.to_string(), writable))
        .into()
    );
    assert_eq!(flags(&pool).await, stored);
    assert_eq!(after(&pool, &registry).await, old);
    assert_eq!(after(&pool, &later).await, old_later);
    assert!(done(&pool).await);
}

/// 受入 17: 古い形の反映待ちは適用できない状態で一覧に残り、ほかの行には触らない。
#[tokio::test]
async fn acceptance_17_old_queued_changes_are_marked_and_kept() {
    let pool = crate::db::migrate_memory().await.unwrap();
    old_db(&pool).await;
    let add = async |state: &str, source: &str, payload: &str| {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO pending_changes (state, source, payload, base_configured_revision)
             VALUES (?, ?, ?, 1) RETURNING id",
        )
        .bind(state)
        .bind(source)
        .bind(payload)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let input = r#"{"name":"x","plcConnectionId":1,"periodMs":1000,"defaultWritable":true}"#;
    let old = format!(r#"{{"id":2,"input":{input}}}"#);
    let refused = [
        add("pending", "collection_groups.update", &old).await,
        add("failed", "collection_groups.create", &old).await,
        add("applying", "collection_groups.update", &old).await,
        // タグは、前の版の `writable` の 3 つの形（true・false・省略の null）のどれも断る。
        add("pending", "tags.create", r#"{"input":{"writable":true}}"#).await,
        add(
            "pending",
            "tags.update",
            r#"{"id":1,"input":{"writable":false}}"#,
        )
        .await,
        add(
            "failed",
            "tags.batch_create",
            r#"{"tags":[{"writable":null}]}"#,
        )
        .await,
        add("applying", "tags.batch_update", r#"{"tags":[{"id":1}]}"#).await,
    ];
    let kept = [
        (
            add("canceled", "collection_groups.update", &old).await,
            "canceled",
        ),
        (
            add(
                "pending",
                "tags.update",
                r#"{"tagForm":2,"id":1,"input":{}}"#,
            )
            .await,
            "pending",
        ),
        (
            add("pending", "tags.delete", r#"{"id":1}"#).await,
            "pending",
        ),
        (
            add("pending", "tags.batch_delete", r#"{"ids":[1]}"#).await,
            "pending",
        ),
        (
            add("canceled", "tags.create", r#"{"input":{}}"#).await,
            "canceled",
        ),
        (
            add("pending", "collection_groups.delete", r#"{"id":2}"#).await,
            "pending",
        ),
        (
            add(
                "pending",
                "collection_groups.create",
                r#"{"groupForm":2,"input":{}}"#,
            )
            .await,
            "pending",
        ),
    ];
    run(&pool, Some(&test_drivers().registry)).await.unwrap();
    let row = async |id: i64| {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT state, failure_reason FROM pending_changes WHERE id = ?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    for id in refused {
        assert_eq!(
            row(id).await,
            (
                "failed".into(),
                Some(crate::rest::OLD_QUEUED_CHANGE_MESSAGE.into())
            )
        );
    }
    for (id, state) in kept {
        assert_eq!(row(id).await, (state.into(), None));
    }
}

/// 受入 16: 途中の失敗は全部戻って起動の失敗になり、次の起動で正しく終わる。その後に変えた
/// 許可は、再起動を繰り返しても、タグの印が変わっても決め直さない。
#[tokio::test]
async fn acceptance_16_a_failed_migration_is_undone_and_a_finished_one_never_runs_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.sqlite3");
    let registry = test_drivers().registry;
    let start = async || crate::db::init_db_with_registry(&path, &registry).await;
    let pool = start().await.unwrap();
    assert!(done(&pool).await, "a new database is marked as done");
    old_db(&pool).await;
    let old = groups(&pool).await;
    // グループの値を変えた後、印を入れる所で失敗させる。
    sqlx::raw_sql(
        "CREATE TRIGGER stop_here BEFORE INSERT ON hub_group_write_permission_migration
         BEGIN SELECT RAISE(ABORT, 'stopped'); END;",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    for _ in 0..2 {
        assert!(start().await.is_err(), "the Hub must not start");
    }

    let raw = banto_storage::connect_sqlite(&path).await.unwrap();
    assert_eq!(groups(&raw).await, old);
    assert!(!done(&raw).await);
    sqlx::raw_sql("DROP TRIGGER stop_here")
        .execute(&raw)
        .await
        .unwrap();
    raw.close().await;

    let pool = start().await.unwrap();
    assert!(done(&pool).await);
    assert!(groups(&pool).await["mixed"]);
    sqlx::raw_sql(
        "UPDATE collection_groups SET writable = 0 WHERE name = 'mixed';
         UPDATE tags SET writable = 1;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let chosen = groups(&pool).await;
    pool.close().await;
    for _ in 0..3 {
        let pool = start().await.unwrap();
        assert_eq!(groups(&pool).await, chosen);
        pool.close().await;
    }
}

/// 番地の種類が分からない入口は、グループのある DB を決めずに次の Hub の起動へ残す。
#[tokio::test]
async fn an_entrance_without_drivers_leaves_the_decision_to_the_hub() {
    let pool = crate::db::migrate_memory().await.unwrap();
    assert!(done(&pool).await);
    old_db(&pool).await;
    let old = groups(&pool).await;
    run(&pool, None).await.unwrap();
    assert_eq!((groups(&pool).await, done(&pool).await), (old, false));
}
