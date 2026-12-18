//! 出来事の正本の試験。一時フォルダの実際のファイルで確かめる。

use std::path::Path;
use std::time::Duration;

use banto_tstore::ManualClock;

use super::*;
use crate::test_support::{held_data, modes};

mod alarm;
mod reading;

const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;
const JST: i64 = 9 * 3_600_000;
/// 2026-12-18 09:00 JST。
const T0: i64 = 1_797_552_000_000;

type Outcome = Result<Appended, EventRejection>;

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(T0, JST))
}

async fn open_at(root: &Path, clock: &Arc<ManualClock>) -> Result<EventStore, EventStoreError> {
    EventStore::open(&DataPlace::Path(root.into()), clock.clone(), "test").await
}

async fn open(root: &Path, clock: &Arc<ManualClock>) -> EventStore {
    open_at(root, clock).await.unwrap()
}

fn db_path(root: &Path) -> std::path::PathBuf {
    root.join(EVENTS_DIR).join(EVENTS_DB_FILE)
}

fn day(yyyymmdd: &str) -> LocalDate {
    LocalDate::parse_yyyymmdd(yyyymmdd).unwrap()
}

#[tokio::test]
async fn identified_dropped_gaps_count_separate_losses_and_retry_idempotently() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let gap = NewGap {
        producer: LOCAL_PRODUCER.into(),
        reason: GapReason::Dropped,
        range: GapRange::Time {
            from_ms: T0,
            to_ms: T0,
        },
        count: Some(2),
    };
    store.write_dropped_gap("first", &gap).await.unwrap();
    // A retry after a timezone change still refers to the original loss.
    clock.set_utc_offset_ms(-JST);
    store.write_dropped_gap("first", &gap).await.unwrap();
    clock.set_utc_offset_ms(JST);
    let changed = NewGap {
        count: Some(3),
        ..gap.clone()
    };
    assert!(store.write_dropped_gap("first", &changed).await.is_err());
    // A different batch with exactly the same times and count is another gap.
    store.write_dropped_gap("second", &gap).await.unwrap();
    // The pre-existing unkeyed API retains its own idempotent semantics.
    store.write_gap(&gap).await.unwrap();
    store.write_gap(&gap).await.unwrap();
    let rows = store
        .gaps_in_period(EventPeriod::default(), None)
        .await
        .unwrap();
    assert_eq!(rows.gaps.len(), 3);
    assert!(rows
        .gaps
        .iter()
        .all(|row| row.count == Some(2) && row.producer_event_id.is_none()));
    store.close().await.unwrap();
}

fn event(id: &str, time_ms: i64) -> NewEvent {
    event_of(LOCAL_PRODUCER, id, time_ms)
}

fn event_of(producer: &str, id: &str, time_ms: i64) -> NewEvent {
    let mut body = EventBody::new(EventCategory::Note, "memo", time_ms);
    body.text = Some(format!("text {id}"));
    NewEvent {
        producer: producer.into(),
        producer_event_id: id.into(),
        body,
    }
}

async fn append_ok(store: &EventStore, event: &NewEvent) -> Appended {
    let mut results = store.append(std::slice::from_ref(event)).await.unwrap();
    results.remove(0).unwrap()
}

fn days_gap(producer: &str, first: &str, last: &str, seq: Option<(i64, i64)>) -> NewGap {
    NewGap {
        producer: producer.into(),
        reason: GapReason::RetentionExpired,
        range: GapRange::Days {
            first_day: day(first),
            last_day: day(last),
            seq,
        },
        count: None,
    }
}

async fn sql(store: &EventStore, statement: &'static str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(statement)
        .execute(&store.pool)
        .await
        .map(|_| ())
}

async fn count(store: &EventStore, query: &'static str) -> i64 {
    let row = sqlx::query(query).fetch_one(&store.pool).await.unwrap();
    row.try_get(0).unwrap()
}

/// `(day, version)` の一覧。
async fn days(store: &EventStore) -> Vec<(String, i64)> {
    sqlx::query("SELECT day, version FROM event_days ORDER BY day")
        .fetch_all(&store.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

fn versions(expected: &[(&str, i64)]) -> Vec<(String, i64)> {
    expected.iter().map(|(d, v)| (d.to_string(), *v)).collect()
}

/// 観測不明の欠けの `(first_day, last_day, from_ms, to_ms)`。
async fn unobserved(store: &EventStore) -> Vec<(String, String, i64, i64)> {
    sqlx::query(
        "SELECT first_day, last_day, from_ms, to_ms FROM event_gaps \
         WHERE reason = 'unobserved' AND missing_count IS NULL ORDER BY gap_id",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap()
    .iter()
    .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
    .collect()
}

const COUNT_EVENTS: &str = "SELECT COUNT(*) FROM events";
const COUNT_ABNORMAL: &str = "SELECT COUNT(*) FROM events WHERE kind = 'abnormal_end'";
const COUNT_GAPS: &str = "SELECT COUNT(*) FROM event_gaps";
const COUNT_SHRUNK: &str = "SELECT COUNT(*) FROM event_gaps WHERE original_last_day IS NOT NULL";

// ---- 表 ----

#[tokio::test]
async fn the_schema_holds_exactly_the_listed_objects() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let names: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name",
    )
    .fetch_all(&store.pool)
    .await
    .unwrap()
    .iter()
    .map(|row| row.get(0))
    .collect();
    assert_eq!(names, schema::OBJECTS_V1);
    assert_eq!(
        count(&store, "PRAGMA user_version").await,
        SCHEMA_VERSION,
        "DDL の版と定数"
    );
    let mode: String = sqlx::query("PRAGMA journal_mode")
        .fetch_one(&store.pool)
        .await
        .unwrap()
        .get(0);
    assert_eq!(mode, "wal");
    store.close().await.unwrap();
}

#[tokio::test]
async fn triggers_refuse_updates_and_deletes_of_events() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    append_ok(&store, &event("a", T0)).await;
    for statement in [
        "UPDATE events SET text = 'x'",
        "UPDATE events SET internal_detail = NULL",
        "DELETE FROM events",
    ] {
        assert!(sql(&store, statement).await.is_err(), "{statement}");
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM events WHERE text = 'text a'").await,
        1
    );
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));
}

// ---- 書く ----

#[tokio::test]
async fn archive_retries_keep_the_first_detection_across_restarts_and_still_check_content() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let mut failure = event("archive:failure:source:1", T0);
    failure.body = EventBody::new(EventCategory::Store, KIND_ARCHIVE_FAILED, T0);
    failure.body.internal_detail = Some("private diagnostic".into());
    store.append_store_once(&failure).await.unwrap();
    store.close().await.unwrap();

    clock.advance_ms(DAY);
    let store = open(temp.path(), &clock).await;
    failure.body.time_ms += DAY;
    store.append_store_once(&failure).await.unwrap();
    let page = store
        .read_events(&EventFilter::default(), EventOrder::OldestFirst, 10, None)
        .await
        .unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].time_ms, T0);
    assert!(!format!("{:?}", page.events[0]).contains("private diagnostic"));
    // 同じ種類でも通常の口では時刻が違えば衝突する。
    assert!(matches!(
        store.append(std::slice::from_ref(&failure)).await.unwrap()[0],
        Err(EventRejection::Conflict { .. })
    ));
    failure.body.internal_detail = None;
    assert!(matches!(
        store.append_store_once(&failure).await,
        Err(EventStoreError::Rejected(EventRejection::Conflict { .. }))
    ));
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));
    assert_eq!(count(&store, COUNT_GAPS).await, 0);
    store.close().await.unwrap();
}

#[tokio::test]
async fn concurrent_archive_detections_are_atomic_and_only_for_local_archive_kinds() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let mut first = event("archive:rewrite:source:2", T0);
    first.body = EventBody::new(EventCategory::Store, KIND_ARCHIVE_REWRITTEN, T0);
    let mut second = first.clone();
    second.body.time_ms += MIN;
    let (a, b) = tokio::join!(
        store.append_store_once(&first),
        store.append_store_once(&second)
    );
    a.unwrap();
    b.unwrap();
    let changes: [fn(&mut NewEvent); 3] = [
        |e| e.producer = "external".into(),
        |e| e.body.category = EventCategory::Note,
        |e| e.body.kind = KIND_ABNORMAL_END.into(),
    ];
    for change in changes {
        let mut other = first.clone();
        change(&mut other);
        assert!(matches!(
            store.append_store_once(&other).await,
            Err(EventStoreError::InvalidInput(_))
        ));
    }
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_resend_stays_one_event_and_different_content_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let mut first = event("a", T0);
    first.body.value = Some(0.1 + 0.2);
    first.body.limit_value = Some(f64::NAN);
    first.body.payload = Some(serde_json::json!({"b": 0.1 + 0.2, "a": [1, null, "x"]}));
    first.body.internal_detail = Some("192.0.2.1".into());
    let written = append_ok(&store, &first).await;
    assert!(!written.duplicate);
    assert_eq!((written.revision, written.day), (1, day("20261218")));
    assert_eq!(written.event_id.len(), 32);

    // 時計と時差が変わった後の送り直しも同じ 1 件。
    clock.advance_ms(3 * DAY);
    clock.set_utc_offset_ms(0);
    let again = append_ok(&store, &first).await;
    assert!(again.duplicate);
    assert_eq!(
        (again.seq, &again.event_id),
        (written.seq, &written.event_id)
    );
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));

    // どの欄が違っても断る。
    let changes: [fn(&mut EventBody); 5] = [
        |b| b.text = Some("other".into()),
        |b| b.time_ms += 1,
        |b| b.value = None,
        |b| b.payload = None,
        |b| b.internal_detail = None,
    ];
    for change in changes {
        let mut other = first.clone();
        change(&mut other.body);
        let results = store.append(&[other]).await.unwrap();
        assert_eq!(
            results,
            [Err(EventRejection::Conflict {
                event_id: written.event_id.clone(),
                revision: 1
            })]
        );
    }
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));
}

#[tokio::test]
async fn one_bad_event_does_not_lose_the_rest_of_the_batch() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    append_ok(&store, &event("old", T0)).await;
    let mut conflicting = event("old", T0);
    conflicting.body.text = None;
    let mut no_kind = event("no-kind", T0);
    no_kind.body.kind.clear();
    let results = store
        .append(&[
            event("new1", T0),
            conflicting,
            event_of("nobody", "x", T0),
            event("", T0),
            no_kind,
            event("far", i64::MAX),
            event("new2", T0),
            event("new2", T0),
        ])
        .await
        .unwrap();
    let written = |r: &Outcome| matches!(r, Ok(a) if !a.duplicate);
    assert!(written(&results[0]), "{:?}", results[0]);
    assert!(matches!(results[1], Err(EventRejection::Conflict { .. })));
    assert_eq!(
        results[2],
        Err(EventRejection::UnknownProducer("nobody".into()))
    );
    for invalid in &results[3..6] {
        assert!(matches!(invalid, Err(EventRejection::Invalid(_))));
    }
    assert!(written(&results[6]));
    assert!(
        matches!(&results[7], Ok(a) if a.duplicate),
        "同じまとめの中"
    );
    assert_eq!(count(&store, COUNT_EVENTS).await, 3);
}

#[tokio::test]
async fn a_failed_batch_rolls_back_the_events_and_the_day_versions() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    append_ok(&store, &event("a", T0)).await;
    sql(
        &store,
        "CREATE TRIGGER boom BEFORE INSERT ON events WHEN NEW.producer_event_id = 'boom' \
         BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .await
    .unwrap();
    let batch = [event("b", T0), event("c", T0 - DAY), event("boom", T0)];
    let err = store.append(&batch).await.unwrap_err();
    assert!(matches!(err, EventStoreError::Storage(_)), "{err:?}");
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));
    // 戻った後も、続けて書ける。
    append_ok(&store, &event("b", T0)).await;
    assert_eq!(days(&store).await, versions(&[("20261218", 2)]));
}

#[tokio::test]
async fn the_day_is_decided_by_the_offset_when_written() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    // 2026-12-18 00:00 JST の前後。
    let midnight = T0 - 9 * 3_600_000;
    assert_eq!(
        append_ok(&store, &event("a", midnight - 1)).await.day,
        day("20261217")
    );
    let b = append_ok(&store, &event("b", midnight)).await;
    assert_eq!(b.day, day("20261218"));
    clock.set_utc_offset_ms(0);
    assert_eq!(
        append_ok(&store, &event("c", midnight)).await.day,
        day("20261217")
    );
    // 直しても、前の版の日のまま。
    let revised = store
        .revise(&revision(&b, "b2", &event("b", midnight).body))
        .await
        .unwrap();
    assert_eq!(revised.day, day("20261218"));
    assert_eq!(
        days(&store).await,
        versions(&[("20261217", 2), ("20261218", 2)])
    );
}

// ---- 版を足す ----

fn revision(seen: &Appended, op: &str, body: &EventBody) -> EventRevision {
    EventRevision {
        event_id: seen.event_id.clone(),
        base_revision: seen.revision,
        producer_event_id: op.into(),
        body: body.clone(),
    }
}

fn void(seen: &Appended, op: &str) -> EventVoid {
    EventVoid {
        event_id: seen.event_id.clone(),
        base_revision: seen.revision,
        producer_event_id: op.into(),
        actor_uid: Some("u2".into()),
        actor_name: None,
    }
}

#[tokio::test]
async fn a_revision_is_added_without_touching_the_old_one_and_cannot_move_in_time() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let mut original = event("a", T0 - 5 * DAY);
    original.body.end_ms = Some(T0 - 4 * DAY);
    let v1 = append_ok(&store, &original).await;

    let moves: [fn(&mut EventBody); 3] = [
        |b| b.time_ms += 1,
        |b| b.end_ms = None,
        |b| b.end_ms = Some(T0),
    ];
    for change in moves {
        let mut body = original.body.clone();
        change(&mut body);
        let moved = store.revise(&revision(&v1, "op", &body)).await;
        assert!(matches!(moved, Err(EventStoreError::TimeChanged)));
    }
    let mut body = original.body.clone();
    body.category = EventCategory::Alarm;
    assert!(matches!(
        store.revise(&revision(&v1, "op", &body)).await,
        Err(EventStoreError::CategoryChanged)
    ));
    assert_eq!(days(&store).await, versions(&[("20261213", 1)]));

    let mut body = original.body.clone();
    body.text = Some("fixed".into());
    let v2 = store.revise(&revision(&v1, "op", &body)).await.unwrap();
    assert_eq!((v2.revision, v2.duplicate), (2, false));
    assert_eq!((&v2.event_id, v2.day), (&v1.event_id, v1.day));
    assert_eq!(days(&store).await, versions(&[("20261213", 2)]));
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM events WHERE (revision, text) IN ((1, 'text a'), (2, 'fixed'))"
        )
        .await,
        2
    );
    // 版 1 の送り直しは、直した後も成功のまま。
    assert!(append_ok(&store, &original).await.duplicate);
}

#[tokio::test]
async fn a_revision_based_on_an_old_version_is_refused_but_its_resend_succeeds() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let v1 = append_ok(&store, &event("a", T0)).await;
    let body = |text: &str| EventBody {
        text: Some(text.into()),
        ..event("a", T0).body
    };
    let first = revision(&v1, "op1", &body("one"));
    let v2 = store.revise(&first).await.unwrap();

    let stale = store.revise(&revision(&v1, "op2", &body("two"))).await;
    assert!(matches!(stale, Err(EventStoreError::Stale { latest: 2 })));
    // 同じ文でも、別の操作なら断る。
    let stale = store.revise(&revision(&v1, "op2", &body("one"))).await;
    assert!(matches!(stale, Err(EventStoreError::Stale { latest: 2 })));

    store
        .revise(&revision(&v2, "op2", &body("two")))
        .await
        .unwrap();
    let resent = store.revise(&first).await.unwrap();
    assert_eq!((resent.seq, resent.duplicate), (v2.seq, true));
    // 同じ操作の id で中身が違えば断る。
    let err = store
        .revise(&revision(&v1, "op1", &body("x")))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EventStoreError::Rejected(EventRejection::Conflict { revision: 2, .. })
    ));
    for base_revision in [0, -1, 4, i64::MAX] {
        let ahead = EventRevision {
            base_revision,
            ..first.clone()
        };
        let err = store.revise(&ahead).await.unwrap_err();
        assert!(matches!(err, EventStoreError::Stale { latest: 3 }));
    }
    // 別の出来事の同じ番号の版で使った操作の id は使えない。
    let b = append_ok(&store, &event("b", T0)).await;
    let err = store
        .revise(&revision(&b, "op1", &body("one")))
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        EventStoreError::Rejected(EventRejection::Conflict { .. })
    ));
    let unknown = EventRevision {
        event_id: "none".into(),
        ..first
    };
    assert!(matches!(
        store.revise(&unknown).await,
        Err(EventStoreError::NotFound(_))
    ));
    assert_eq!(count(&store, COUNT_EVENTS).await, 4);
    assert_eq!(days(&store).await, versions(&[("20261218", 4)]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_one_of_many_simultaneous_revisions_wins() {
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(open(temp.path(), &clock()).await);
    let v1 = append_ok(&store, &event("a", T0)).await;
    let tasks: Vec<_> = (0..8)
        .map(|i| {
            let store = store.clone();
            let revision = revision(&v1, &format!("op{i}"), &event("a", T0).body);
            tokio::spawn(async move { store.revise(&revision).await })
        })
        .collect();
    let mut won = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(_) => won += 1,
            Err(EventStoreError::Stale { latest: 2 }) => {}
            Err(err) => panic!("{err:?}"),
        }
    }
    assert_eq!(won, 1);
    assert_eq!(count(&store, COUNT_EVENTS).await, 2);
}

#[tokio::test]
async fn voiding_copies_the_content_and_ends_the_event() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let original = event("a", T0);
    let v1 = append_ok(&store, &original).await;
    let v2 = store.void(&void(&v1, "void")).await.unwrap();
    assert_eq!((v2.revision, v2.duplicate), (2, false));
    assert!(store.void(&void(&v1, "void")).await.unwrap().duplicate);
    assert!(matches!(
        store.void(&void(&v1, "other")).await,
        Err(EventStoreError::Stale { latest: 2 })
    ));
    assert!(matches!(
        store.void(&void(&v2, "other")).await,
        Err(EventStoreError::Voided)
    ));
    assert!(matches!(
        store.revise(&revision(&v2, "other", &original.body)).await,
        Err(EventStoreError::Voided)
    ));
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM events \
             WHERE voided = 1 AND revision = 2 AND text = 'text a' AND actor_uid = 'u2'"
        )
        .await,
        1
    );
    assert_eq!(days(&store).await, versions(&[("20261218", 2)]));
}

// ---- 欠けと日の版 ----

#[tokio::test]
async fn a_gap_over_many_days_advances_only_the_days_that_exist() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    for (id, ago) in [("a", 10), ("b", 5), ("c", 3), ("d", 0)] {
        append_ok(&store, &event(id, T0 - ago * DAY)).await;
    }
    let before = versions(&[
        ("20261208", 1),
        ("20261213", 1),
        ("20261215", 1),
        ("20261218", 1),
    ]);
    assert_eq!(days(&store).await, before);
    let gap = NewGap {
        producer: LOCAL_PRODUCER.into(),
        reason: GapReason::Dropped,
        range: GapRange::Time {
            from_ms: T0 - 7 * DAY,
            to_ms: T0 - 3 * DAY,
        },
        count: Some(4),
    };
    store.write_gap(&gap).await.unwrap();
    let after = versions(&[
        ("20261208", 1),
        ("20261213", 2),
        ("20261215", 2),
        ("20261218", 1),
    ]);
    assert_eq!(days(&store).await, after);

    // 送り直しと、逆の順で渡した同じ範囲は、増やさず版も進めない。
    store.write_gap(&gap).await.unwrap();
    let reversed = NewGap {
        range: GapRange::Time {
            from_ms: T0 - 3 * DAY,
            to_ms: T0 - 7 * DAY,
        },
        ..gap.clone()
    };
    store.write_gap(&reversed).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 1);
    assert_eq!(days(&store).await, after);

    for bad in [
        NewGap {
            producer: "nobody".into(),
            ..gap.clone()
        },
        NewGap {
            count: Some(-1),
            ..gap.clone()
        },
        NewGap {
            range: GapRange::Time {
                from_ms: i64::MIN,
                to_ms: T0,
            },
            ..gap
        },
        days_gap(LOCAL_PRODUCER, "20261131", "20261218", None),
    ] {
        assert!(store.write_gap(&bad).await.is_err(), "{bad:?}");
    }
    assert_eq!(count(&store, COUNT_GAPS).await, 1);
    assert_eq!(days(&store).await, after);
}

#[tokio::test]
async fn a_clock_jump_to_2099_adds_a_single_day() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    append_ok(&store, &event("a", T0)).await;
    let far = T0 + 73 * 365 * DAY;
    clock.set_now_ms(far);
    append_ok(&store, &event("b", far)).await;
    store.mark_alive(None).await.unwrap();
    store
        .write_gap(&NewGap {
            producer: LOCAL_PRODUCER.into(),
            reason: GapReason::Dropped,
            range: GapRange::Time {
                from_ms: T0,
                to_ms: far,
            },
            count: None,
        })
        .await
        .unwrap();
    let days = days(&store).await;
    assert_eq!(days.len(), 2, "{days:?}");
    assert_eq!(days[0], ("20261218".into(), 2));
    assert!(days[1].0.starts_with("2099"), "{days:?}");
    assert_eq!(days[1].1, 2);
}

// ---- 外の書き手 ----

#[tokio::test]
async fn a_feed_commits_events_cursor_days_and_gaps_together() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    assert!(matches!(
        store.start_feed("alarm-1", "h1", None).await,
        Err(EventStoreError::Rejected(EventRejection::UnknownProducer(
            _
        )))
    ));
    for (id, ago) in [("w", 20), ("x", 0)] {
        append_ok(&store, &event(id, T0 - ago * DAY)).await;
    }
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    assert_eq!(store.open_feed("alarm-1").await.unwrap().unwrap(), feed);
    assert_eq!(
        store.start_feed("alarm-1", "h1", Some(9)).await.unwrap(),
        feed
    );
    assert!(matches!(
        store.start_feed("alarm-1", "h2", None).await,
        Err(EventStoreError::AnotherFeedOpen { .. })
    ));

    // 3 日動いた。
    for _ in 0..3 {
        store.mark_alive(None).await.unwrap();
        clock.advance_ms(DAY);
    }
    let before = days(&store).await;
    assert_eq!(
        before,
        versions(&[
            ("20261128", 1),
            ("20261218", 2),
            ("20261219", 1),
            ("20261220", 1)
        ])
    );
    let commit = FeedCommit {
        events: vec![event_of("alarm-1", "e1", T0 + DAY)],
        cursor: Some(7),
        complete_through_day: Some(day("20261219")),
        gaps: vec![days_gap("alarm-1", "20261220", "20261220", Some((5, 6)))],
    };

    // 最後の書き込み（カーソル）で失敗すると、全部が戻る。
    sql(
        &store,
        "CREATE TRIGGER boom BEFORE UPDATE OF cursor ON event_feeds \
         BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .await
    .unwrap();
    assert!(store.advance_feed(feed.feed_id, &commit).await.is_err());
    assert_eq!(days(&store).await, before);
    assert_eq!(count(&store, COUNT_EVENTS).await, 2);
    assert_eq!(count(&store, COUNT_GAPS).await, 0);
    assert_eq!(store.open_feed("alarm-1").await.unwrap().unwrap(), feed);
    sql(&store, "DROP TRIGGER boom").await.unwrap();

    let results = store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert!(matches!(&results[..], [Ok(a)] if !a.duplicate));
    let state = store.open_feed("alarm-1").await.unwrap().unwrap();
    assert_eq!(
        (state.cursor, state.complete_through_day),
        (Some(7), Some(day("20261219")))
    );
    // 使い始める前の日（11-28）は、取り終えた日では進まない。12-19 は出来事と取り終えた日で 2 つ。
    let after = versions(&[
        ("20261128", 1),
        ("20261218", 3),
        ("20261219", 3),
        ("20261220", 2),
    ]);
    assert_eq!(days(&store).await, after);

    // 同じ 1 回分の送り直しは、何も変えない。取り終えた日は戻らない。
    store.advance_feed(feed.feed_id, &commit).await.unwrap();
    let back = FeedCommit {
        complete_through_day: Some(day("20261218")),
        ..FeedCommit::default()
    };
    store.advance_feed(feed.feed_id, &back).await.unwrap();
    assert_eq!(store.open_feed("alarm-1").await.unwrap().unwrap(), state);
    assert_eq!(days(&store).await, after);
    assert_eq!(count(&store, COUNT_GAPS).await, 1);
}

#[tokio::test]
async fn a_feed_refuses_wrong_input_as_a_whole() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", Some(5)).await.unwrap();
    let good = FeedCommit {
        events: vec![event_of("alarm-1", "e1", T0)],
        cursor: Some(6),
        ..FeedCommit::default()
    };
    let bad = [
        FeedCommit {
            cursor: Some(4),
            ..good.clone()
        },
        FeedCommit {
            events: vec![event_of("alarm-1", "e1", T0), event("x", T0)],
            ..good.clone()
        },
        FeedCommit {
            gaps: vec![days_gap(LOCAL_PRODUCER, "20261218", "20261218", None)],
            ..good.clone()
        },
        // 今日はまだ終わっていない。
        FeedCommit {
            complete_through_day: Some(day("20261218")),
            ..good.clone()
        },
    ];
    for commit in &bad {
        assert!(store.advance_feed(feed.feed_id, commit).await.is_err());
    }
    assert!(matches!(
        store.advance_feed(99, &good).await,
        Err(EventStoreError::FeedNotOpen(99))
    ));
    assert_eq!(count(&store, COUNT_EVENTS).await, 0);
    assert_eq!(store.open_feed("alarm-1").await.unwrap().unwrap(), feed);

    // 1 件の食い違いでは、残りもカーソルも止めない。
    store.advance_feed(feed.feed_id, &good).await.unwrap();
    let mut conflicting = event_of("alarm-1", "e1", T0);
    conflicting.body.text = None;
    let commit = FeedCommit {
        events: vec![conflicting, event_of("alarm-1", "e2", T0)],
        cursor: Some(8),
        ..FeedCommit::default()
    };
    let results = store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert!(matches!(
        &results[..],
        [Err(EventRejection::Conflict { .. }), Ok(_)]
    ));
    let state = store.open_feed("alarm-1").await.unwrap().unwrap();
    assert_eq!(state.cursor, Some(8));
}

#[tokio::test]
async fn a_recreated_history_closes_the_old_feed_and_starts_a_new_one() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    store.mark_alive(None).await.unwrap();
    clock.advance_ms(DAY);
    store.mark_alive(None).await.unwrap();
    clock.advance_ms(DAY);
    let old = store.start_feed("alarm-1", "h1", None).await.unwrap();
    let commit = FeedCommit {
        events: vec![event_of("alarm-1", "e1", T0)],
        cursor: Some(50),
        complete_through_day: Some(day("20261218")),
        gaps: Vec::new(),
    };
    store.advance_feed(old.feed_id, &commit).await.unwrap();
    let last = FeedCommit {
        gaps: vec![NewGap {
            reason: GapReason::HistoryRecreated,
            ..days_gap("alarm-1", "20261219", "20261220", None)
        }],
        ..FeedCommit::default()
    };
    store
        .close_feed(old.feed_id, &last, "history_changed")
        .await
        .unwrap();
    assert_eq!(store.open_feed("alarm-1").await.unwrap(), None);
    assert!(matches!(
        store.advance_feed(old.feed_id, &commit).await,
        Err(EventStoreError::FeedNotOpen(_))
    ));
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM event_feeds WHERE closed_at_ms IS NOT NULL AND cursor = 50 \
             AND close_reason = 'history_changed' AND complete_through_day = '20261218'"
        )
        .await,
        1
    );
    let before = days(&store).await;

    // 新しい履歴は初めからたどる。同じ警報は 1 件のままで、前に取り終えた日の版は進まない。
    let new = store.start_feed("alarm-1", "h2", None).await.unwrap();
    assert_ne!(new.feed_id, old.feed_id);
    let commit = FeedCommit {
        cursor: Some(3),
        ..commit
    };
    let results = store.advance_feed(new.feed_id, &commit).await.unwrap();
    assert!(matches!(&results[..], [Ok(a)] if a.duplicate));
    assert_eq!(days(&store).await, before);
}

#[tokio::test]
async fn a_producer_can_stop_and_come_back() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.mark_alive(None).await.unwrap();
    store.register_producer("alarm-1", "炉").await.unwrap();
    store.register_producer("alarm-1", "炉 1").await.unwrap();
    assert_eq!(days(&store).await, versions(&[("20261218", 2)]));
    store.retire_producer("alarm-1").await.unwrap();
    clock.advance_ms(DAY);
    store.mark_alive(None).await.unwrap();
    store.retire_producer("alarm-1").await.unwrap();
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM event_producers WHERE producer = 'alarm-1' \
             AND label = '炉 1' AND first_day = '20261218' AND last_day = '20261218'"
        )
        .await,
        1
    );
    store.register_producer("alarm-1", "炉 1").await.unwrap();
    // 間の日（12-19）がまた有効になった。
    assert_eq!(
        days(&store).await,
        versions(&[("20261218", 2), ("20261219", 2)])
    );
    assert!(store.register_producer("", "x").await.is_err());
    assert!(store.retire_producer("nobody").await.is_err());
}

// ---- 生きている印 ----

#[tokio::test]
async fn being_alive_is_counted_by_the_minute_without_a_new_version() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let alive = || async {
        let row = sqlx::query(
            "SELECT version, first_alive_ms, last_alive_ms, alive_minutes FROM event_days \
             WHERE day = '20261218'",
        )
        .fetch_one(&store.pool)
        .await
        .unwrap();
        (
            row.get::<i64, _>(0),
            row.get::<i64, _>(1),
            row.get::<i64, _>(2),
            row.get::<i64, _>(3),
        )
    };
    let confirmed = || count(&store, "SELECT confirmed_through_ms FROM event_runs");
    // 出来事が先に作った行にも入る。
    append_ok(&store, &event("a", T0)).await;
    store.mark_alive(Some(T0 - 1)).await.unwrap();
    assert_eq!(alive().await, (1, T0, T0, 1));
    assert_eq!(confirmed().await, T0 - 1, "渡された時刻をそのまま入れる");

    clock.set_now_ms(T0 + MIN);
    store.mark_alive(Some(T0 + MIN - 1)).await.unwrap();
    store.mark_alive(None).await.unwrap();
    assert_eq!(alive().await, (1, T0, T0 + MIN, 2), "同じ分は 1 回だけ");
    assert_eq!(confirmed().await, T0 + MIN - 1);

    // 時計が戻っている間は動いていた分を数えない。確かだった時刻は、今より先は今までとし、前の値
    // より前でもそのまま入れる。
    clock.set_now_ms(T0 - 10 * MIN);
    store.mark_alive(Some(T0 + 60 * MIN)).await.unwrap();
    assert_eq!(alive().await, (1, T0 - 10 * MIN, T0 + MIN, 2));
    assert_eq!(confirmed().await, T0 - 10 * MIN);

    // 行の無い日は作る。
    clock.set_now_ms(T0 + DAY);
    store.mark_alive(None).await.unwrap();
    assert_eq!(
        days(&store).await,
        versions(&[("20261218", 1), ("20261219", 1)])
    );
}

// ---- 開いた回 ----

#[tokio::test]
async fn a_normal_close_leaves_nothing_behind() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let id = store.store_id().to_owned();
    append_ok(&store, &event("a", T0)).await;
    store.close().await.unwrap();
    store.close().await.unwrap();
    assert!(matches!(
        store.append(&[event("b", T0)]).await,
        Err(EventStoreError::Closed)
    ));
    clock.advance_ms(DAY);
    let store = open(temp.path(), &clock).await;
    assert_eq!(store.store_id(), id);
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(count(&store, COUNT_GAPS).await, 0);
    assert_eq!(days(&store).await, versions(&[("20261218", 1)]));
    store.close().await.unwrap();
}

#[tokio::test]
async fn each_abnormal_end_is_recorded_once_with_the_unobserved_range() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    append_ok(&store, &event("a", T0)).await;
    clock.advance_ms(MIN);
    store.mark_alive(Some(T0 + MIN)).await.unwrap();
    store.close_without_mark().await;

    // 日をまたいで開くと、前日の分から欠けになる。
    let second = T0 + DAY;
    clock.set_now_ms(second);
    let store = open(temp.path(), &clock).await;
    let first_gap = ("20261218".into(), "20261219".into(), T0 + MIN, second);
    assert_eq!(unobserved(&store).await, std::slice::from_ref(&first_gap));
    assert_eq!(count(&store, COUNT_ABNORMAL).await, 1);
    assert_eq!(
        days(&store).await,
        versions(&[("20261218", 2), ("20261219", 2)])
    );
    // 印を 1 度も打たずに落ち、時計が戻ってから開く。早い方から遅い方まで。
    store.close_without_mark().await;
    let third = second - 2 * DAY;
    clock.set_now_ms(third);
    let store = open(temp.path(), &clock).await;
    // 確かだった時刻（second）が今より先なので、記録した時刻のうち今以下の物は無く、欠けは今だけ。
    let second_gap = ("20261217".into(), "20261217".into(), third, third);
    // 初めの欠けは今より先に書いた物なので、時計が先へ飛んでいたとみなして今までに直り、同じ範囲になる。
    assert_eq!(unobserved(&store).await.last(), Some(&second_gap));
    assert_eq!(count(&store, COUNT_ABNORMAL).await, 2);
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    store.close().await.unwrap();

    // 始末した回は、二度と残さない。
    let store = open(temp.path(), &clock).await;
    assert_eq!(count(&store, COUNT_ABNORMAL).await, 2);
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    // 時計が直ると、縮めた初めの欠けは元の範囲に戻り、2 つ目の欠けも残る。
    clock.set_now_ms(second + MIN);
    store.mark_alive(None).await.unwrap();
    assert_eq!(unobserved(&store).await, [first_gap, second_gap]);
    store.close().await.unwrap();
}

#[tokio::test]
async fn several_unclosed_runs_are_all_settled() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    sql(
        &store,
        "INSERT INTO event_runs (opened_at_ms, confirmed_through_ms) \
         SELECT opened_at_ms - 2000, opened_at_ms - 1000 FROM event_runs",
    )
    .await
    .unwrap();
    store.close_without_mark().await;
    clock.advance_ms(MIN);
    let store = open(temp.path(), &clock).await;
    assert_eq!(count(&store, COUNT_ABNORMAL).await, 2);
    assert_eq!(
        unobserved(&store).await,
        [
            ("20261218".into(), "20261218".into(), T0, T0 + MIN),
            ("20261218".into(), "20261218".into(), T0 - 1000, T0 + MIN),
        ]
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn an_open_that_fails_midway_does_not_record_the_abnormal_end_twice() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    sql(
        &store,
        "CREATE TRIGGER boom BEFORE INSERT ON event_runs \
         BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .await
    .unwrap();
    store.close_without_mark().await;
    for _ in 0..2 {
        assert!(matches!(
            open_at(temp.path(), &clock).await,
            Err(EventStoreError::Storage(_))
        ));
    }
    with_raw(temp.path(), "DROP TRIGGER boom").await;
    let store = open(temp.path(), &clock).await;
    assert_eq!(count(&store, COUNT_ABNORMAL).await, 1);
    assert_eq!(count(&store, COUNT_GAPS).await, 1);
    store.close().await.unwrap();
}

/// 子のプロセスとして呼ばれたときだけ動く（[`a_killed_process_leaves_its_committed_events`]）。
#[tokio::test]
async fn child_that_waits_to_be_killed() {
    let Some(root) = std::env::var_os("BANTO_EVENTS_KILL_TEST_ROOT") else {
        return;
    };
    let root = Path::new(&root);
    let store = open(root, &clock()).await;
    append_ok(&store, &event("a", T0)).await;
    std::fs::write(root.join("ready"), b"").unwrap();
    tokio::time::sleep(Duration::from_secs(60)).await;
}

#[tokio::test]
async fn a_killed_process_leaves_its_committed_events() {
    let temp = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "events::tests::child_that_waits_to_be_killed"])
        .env("BANTO_EVENTS_KILL_TEST_ROOT", temp.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..300 {
        if temp.path().join("ready").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let ready = temp.path().join("ready").exists();
    let clock = clock();
    clock.advance_ms(MIN);
    let while_running = open_at(temp.path(), &clock).await.err();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(ready, "子が開けなかった");
    assert!(matches!(
        while_running,
        Some(EventStoreError::AlreadyOpen { owner: Some(_) })
    ));

    let store = open(temp.path(), &clock).await;
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM events WHERE producer_event_id = 'a'"
        )
        .await,
        1
    );
    assert_eq!(count(&store, COUNT_ABNORMAL).await, 1);
    assert_eq!(
        unobserved(&store).await,
        [("20261218".into(), "20261218".into(), T0, T0 + MIN)]
    );
    store.close().await.unwrap();
}

// ---- 開く・閉じる ----

/// 排他を通さずに 1 文だけ流す。
async fn with_raw(root: &Path, statement: &'static str) {
    let pool = SqlitePool::connect_with(SqliteConnectOptions::new().filename(db_path(root)))
        .await
        .unwrap();
    sqlx::raw_sql(statement).execute(&pool).await.unwrap();
    pool.close().await;
}

#[tokio::test]
async fn a_second_open_is_refused_until_the_first_closes() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let root = temp.path().join("data");
    let store = open(&root, &clock).await;
    assert_eq!(store.lock_warning(), None);
    // 綴りの違う同じフォルダも同じ正本。
    for same in [root.clone(), root.join("..").join("data")] {
        match open_at(&same, &clock).await {
            Err(EventStoreError::AlreadyOpen { owner: Some(owner) }) => {
                assert_eq!(owner.host_kind, "test")
            }
            other => panic!("{:?}", other.err()),
        }
    }
    // 別の置き場は開ける。
    let other = open(&temp.path().join("other"), &clock).await;
    other.close().await.unwrap();
    store.close().await.unwrap();
    open(&root, &clock).await.close().await.unwrap();
}

#[tokio::test]
async fn an_unknown_version_is_refused_without_touching_the_file() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    append_ok(&store, &event("a", T0)).await;
    store.close().await.unwrap();
    with_raw(temp.path(), "PRAGMA user_version = 3").await;
    let before = std::fs::read(db_path(temp.path())).unwrap();
    for _ in 0..2 {
        assert!(matches!(
            open_at(temp.path(), &clock).await,
            Err(EventStoreError::UnsupportedVersion {
                found: 3,
                supported: 2
            })
        ));
    }
    assert!(std::fs::read(db_path(temp.path())).unwrap() == before);
    // 断った後は排他も残らない。
    with_raw(temp.path(), "PRAGMA user_version = 2").await;
    open(temp.path(), &clock).await.close().await.unwrap();
}

#[tokio::test]
async fn a_broken_or_foreign_file_is_refused_and_kept() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let place = |name: &str| {
        let root = temp.path().join(name);
        std::fs::create_dir_all(root.join(EVENTS_DIR)).unwrap();
        root
    };
    let garbage = place("garbage");
    std::fs::write(db_path(&garbage), vec![0x5a; 8192]).unwrap();
    let foreign = place("foreign");
    std::fs::write(db_path(&foreign), b"").unwrap();
    with_raw(
        &foreign,
        "PRAGMA journal_mode = WAL; CREATE TABLE other (x)",
    )
    .await;
    let missing = place("missing");
    open(&missing, &clock).await.close().await.unwrap();
    with_raw(&missing, "DROP TRIGGER events_bump_day").await;

    for root in [&garbage, &foreign, &missing] {
        let before = std::fs::read(db_path(root)).unwrap();
        for _ in 0..2 {
            let err = open_at(root, &clock).await.err();
            assert!(
                matches!(err, Some(EventStoreError::Corrupt(_))),
                "{root:?}: {err:?}"
            );
        }
        assert!(
            std::fs::read(db_path(root)).unwrap() == before,
            "{root:?} の中身が変わった"
        );
    }

    // 空のファイルは作りかけとみなす。
    let empty = place("empty");
    std::fs::write(db_path(&empty), b"").unwrap();
    open(&empty, &clock).await.close().await.unwrap();

    // フォルダの席がファイル。
    let blocked = temp.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(blocked.join(EVENTS_DIR), b"x").unwrap();
    assert!(matches!(
        open_at(&blocked, &clock).await,
        Err(EventStoreError::Storage(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_folder_works_the_same_and_shares_the_lock_with_the_path() {
    for mode in modes() {
        let temp = tempfile::tempdir().unwrap();
        let clock = clock();
        let (_root, data) = held_data(temp.path(), mode);
        let root = data.final_path().to_path_buf();
        let place = DataPlace::Managed {
            dir: data,
            expected: None,
        };
        let store = EventStore::open(&place, clock.clone(), "service")
            .await
            .unwrap();
        append_ok(&store, &event("a", T0)).await;
        store.mark_alive(Some(T0)).await.unwrap();
        // パスで開く側とも、同じ正本として衝突する。
        assert!(
            matches!(
                open_at(&root, &clock).await,
                Err(EventStoreError::AlreadyOpen { owner: Some(_) })
            ),
            "{mode:?}"
        );
        let rename = || std::fs::rename(db_path(&root), root.join(EVENTS_DIR).join("moved"));
        if mode == banto_safe_root::Mode::Guarded {
            assert!(rename().is_err(), "握っている間は動かせない");
        }
        store.close_without_mark().await;

        clock.advance_ms(MIN);
        let store = EventStore::open(&place, clock.clone(), "service")
            .await
            .unwrap();
        assert_eq!(count(&store, COUNT_ABNORMAL).await, 1, "{mode:?}");
        assert_eq!(count(&store, COUNT_EVENTS).await, 2, "{mode:?}");
        store.close().await.unwrap();
        // 閉じたら、パスでも開け、握りも残っていない。
        let store = open(&root, &clock).await;
        assert_eq!(count(&store, COUNT_EVENTS).await, 2, "{mode:?}");
        store.close().await.unwrap();
        rename().unwrap();
    }
}

/// 記述子の形を渡すと、`events/` もその形で作り、ファイルを確かめて開く。別の形の `events/` は断る。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_folder_with_an_expected_acl_creates_and_checks_the_child() {
    let sid = banto_safe_root::acl::current_user_sid().unwrap();
    let access = banto_safe_root::DirAccess::with_install_user(sid);
    let clock = clock();
    for existing in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (root, data) = held_data(temp.path(), banto_safe_root::Mode::Guarded);
        let db = db_path(data.final_path());
        if existing {
            std::fs::create_dir(data.final_path().join(EVENTS_DIR)).unwrap();
        }
        let place = DataPlace::Managed {
            dir: data,
            expected: Some(access.clone()),
        };
        // 本番ではエンジンより先にこの見張りを起こす（サービス起動の手順 11・12）。
        // 前の作業の通知を吸い取り、新しい events/ の作成が DACL の変更と通知されないかを見る。
        use banto_safe_root::mode::WatchEvent;
        let mut watch = root.pinned().unwrap().watch_security().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            match watch.wait(Duration::from_millis(500)).unwrap() {
                WatchEvent::Timeout => break,
                _ if std::time::Instant::now() > deadline => panic!("通知が止まらない"),
                _ => continue,
            }
        }
        let opened = EventStore::open(&place, clock.clone(), "service").await;
        if existing {
            assert!(matches!(opened, Err(EventStoreError::Storage(_))));
            assert!(!db.exists());
        } else {
            let store = opened.unwrap();
            append_ok(&store, &event("a", T0)).await;
            // 「変更」の利用者は、作った後の `events/` を所有者を変える権利では開き直せない
            // （本番は LocalSystem）ので、昇格なしではもう一度は開かない。
            store.close().await.unwrap();
            assert_eq!(
                watch.wait(Duration::from_millis(1500)).unwrap(),
                WatchEvent::Timeout,
                "events/ の作成・書き込み・正常終了で SECURITY の通知が来た"
            );
        }
    }
}

// ---- 時計が先へ飛び、後で直ったとき ----

/// 2099 年ごろ。
const FAR: i64 = T0 + 73 * 365 * DAY;

fn day_of(ms: i64) -> String {
    LocalDate::from_epoch_ms(ms, JST).to_yyyymmdd()
}

async fn max_complete(store: &EventStore) -> String {
    sqlx::query("SELECT MAX(complete_through_day) FROM event_feeds")
        .fetch_one(&store.pool)
        .await
        .unwrap()
        .get(0)
}

async fn complete_until(store: &EventStore, feed_id: i64, ms: i64) {
    let commit = FeedCommit {
        complete_through_day: Some(LocalDate::from_epoch_ms(ms, JST)),
        ..FeedCommit::default()
    };
    store.advance_feed(feed_id, &commit).await.unwrap();
}

/// `after` の版が `before` に比べて、`bumped` の日だけ 1 つ進んでいる。
fn assert_bumped(before: &[(String, i64)], after: &[(String, i64)], bumped: &[&str]) {
    let expected: Vec<(String, i64)> = before
        .iter()
        .map(|(d, v)| (d.clone(), v + i64::from(bumped.contains(&d.as_str()))))
        .collect();
    assert_eq!(after, expected, "bumped: {bumped:?}");
}

#[tokio::test]
async fn an_unobserved_gap_does_not_run_past_now_after_a_clock_jump() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    clock.set_now_ms(FAR);
    store.mark_alive(Some(FAR)).await.unwrap();
    assert_eq!(
        count(&store, "SELECT confirmed_through_ms FROM event_runs").await,
        FAR
    );
    // 直った後に確かだと言えた時刻から、今までが欠けになる。
    clock.set_now_ms(T0 + 10 * MIN);
    store.mark_alive(Some(T0 + 10 * MIN)).await.unwrap();
    clock.advance_ms(5 * MIN);
    store.close_without_mark().await;
    let store = open(temp.path(), &clock).await;
    let first = (
        "20261218".into(),
        "20261218".into(),
        T0 + 10 * MIN,
        T0 + 15 * MIN,
    );
    assert_eq!(unobserved(&store).await, std::slice::from_ref(&first));

    // 直った後に確かだと言えなかったなら、開いた時刻から今まで。2099 年の日は含まない。
    clock.set_now_ms(FAR);
    store.mark_alive(Some(FAR)).await.unwrap();
    clock.set_now_ms(T0 + 16 * MIN);
    store.mark_alive(None).await.unwrap();
    clock.advance_ms(MIN);
    store.close_without_mark().await;
    let store = open(temp.path(), &clock).await;
    let second = (
        "20261218".into(),
        "20261218".into(),
        T0 + 15 * MIN,
        T0 + 17 * MIN,
    );
    assert_eq!(unobserved(&store).await, [first.clone(), second.clone()]);

    // 印を 1 度も打たなければ、開いた時刻から。
    clock.advance_ms(MIN);
    store.close_without_mark().await;
    let store = open(temp.path(), &clock).await;
    let third = (
        "20261218".into(),
        "20261218".into(),
        T0 + 17 * MIN,
        T0 + 18 * MIN,
    );
    assert_eq!(unobserved(&store).await, [first, second, third]);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_day_finished_during_a_clock_jump_is_taken_back_and_its_version_advances() {
    // 閉じた履歴に誤りが残っていても、昨日までに直る。
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    append_ok(&store, &event("a", T0)).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    clock.set_now_ms(FAR - DAY);
    store.mark_alive(None).await.unwrap();
    clock.set_now_ms(FAR);
    store.mark_alive(None).await.unwrap();
    complete_until(&store, feed.feed_id, FAR - DAY).await;
    assert_eq!(max_complete(&store).await, day_of(FAR - DAY));
    store
        .close_feed(feed.feed_id, &FeedCommit::default(), "history_changed")
        .await
        .unwrap();
    let second = store.start_feed("alarm-1", "h2", None).await.unwrap();
    for offset in [DAY, 2 * DAY] {
        clock.set_now_ms(T0 + offset);
        store.mark_alive(None).await.unwrap();
    }
    clock.set_now_ms(T0 + 3 * DAY);
    let before = days(&store).await;
    complete_until(&store, second.feed_id, T0 + 2 * DAY).await;
    let yesterday = day_of(T0 + 2 * DAY);
    assert_eq!(
        store
            .open_feed("alarm-1")
            .await
            .unwrap()
            .unwrap()
            .complete_through_day,
        Some(day(&yesterday))
    );
    assert_eq!(
        max_complete(&store).await,
        yesterday,
        "閉じた履歴の誤りも直る"
    );
    assert_bumped(
        &before,
        &days(&store).await,
        &["20261218", "20261219", "20261220", &day_of(FAR - DAY)],
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_good_complete_day_after_the_given_day_wins_over_the_wrong_one() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    append_ok(&store, &event("a", T0)).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    for offset in [DAY, 2 * DAY] {
        clock.set_now_ms(T0 + offset);
        store.mark_alive(None).await.unwrap();
    }
    clock.set_now_ms(T0 + 3 * DAY);
    complete_until(&store, feed.feed_id, T0 + 2 * DAY).await;
    store
        .close_feed(feed.feed_id, &FeedCommit::default(), "history_changed")
        .await
        .unwrap();
    let second = store.start_feed("alarm-1", "h2", None).await.unwrap();
    clock.set_now_ms(FAR - DAY);
    store.mark_alive(None).await.unwrap();
    clock.set_now_ms(FAR);
    complete_until(&store, second.feed_id, FAR - DAY).await;
    clock.set_now_ms(T0 + 3 * DAY);
    let before = days(&store).await;
    // 直った後に、残りの最大（12-20）より前の日が来ても、取り終えた日は失わない。
    complete_until(&store, second.feed_id, T0 + DAY).await;
    assert_eq!(
        store
            .open_feed("alarm-1")
            .await
            .unwrap()
            .unwrap()
            .complete_through_day,
        Some(day("20261220"))
    );
    assert_eq!(max_complete(&store).await, "20261220");
    assert_bumped(&before, &days(&store).await, &[&day_of(FAR - DAY)]);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_producer_registered_during_a_clock_jump_starts_today_after_it() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    append_ok(&store, &event("a", T0)).await;
    clock.set_now_ms(FAR);
    store.register_producer("alarm-1", "炉").await.unwrap();
    store.register_producer("alarm-2", "窯").await.unwrap();
    store.retire_producer("alarm-2").await.unwrap();
    store.mark_alive(None).await.unwrap();
    clock.set_now_ms(T0 + DAY);
    store.mark_alive(None).await.unwrap();
    let before = days(&store).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let first_day = |producer: &'static str| {
        let pool = store.pool.clone();
        async move {
            sqlx::query("SELECT first_day, last_day FROM event_producers WHERE producer = ?")
                .bind(producer)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let row = first_day("alarm-1").await;
    assert_eq!(row.get::<String, _>(0), "20261219");
    assert_bumped(&before, &days(&store).await, &["20261219"]);

    // やめていた書き手も、今日から。やめた日（2099 年）より後の日が無いので、他は進まない。
    let before = days(&store).await;
    store.register_producer("alarm-2", "窯").await.unwrap();
    let row = first_day("alarm-2").await;
    assert_eq!(row.get::<String, _>(0), "20261219");
    assert_eq!(row.get::<Option<String>, _>(1), None);
    assert_bumped(&before, &days(&store).await, &["20261219"]);
    store.close().await.unwrap();
}

#[tokio::test]
async fn re_registering_a_retired_producer_bumps_the_days_between() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("p", "炉").await.unwrap();
    append_ok(&store, &event("a", T0)).await;
    store.retire_producer("p").await.unwrap();
    for n in 1..=3 {
        append_ok(&store, &event(&format!("b{n}"), T0 + n * DAY)).await;
    }
    clock.advance_ms(3 * DAY);
    let before = days(&store).await;
    store.register_producer("p", "炉").await.unwrap();
    assert_bumped(
        &before,
        &days(&store).await,
        &["20261219", "20261220", "20261221"],
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn retiring_bumps_the_days_after_the_last_day_only_the_first_time() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("p", "炉").await.unwrap();
    append_ok(&store, &event("a", T0)).await;
    append_ok(&store, &event("b", T0 + 2 * DAY)).await;
    let before = days(&store).await;
    store.retire_producer("p").await.unwrap();
    let after = days(&store).await;
    assert_bumped(&before, &after, &["20261220"]);
    store.retire_producer("p").await.unwrap();
    assert_eq!(days(&store).await, after);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_resent_rejected_event_stays_one_gap_across_days() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    store
        .advance_feed(
            feed.feed_id,
            &FeedCommit {
                events: vec![event_of("alarm-1", "k", T0)],
                cursor: Some(1),
                ..FeedCommit::default()
            },
        )
        .await
        .unwrap();
    let mut changed = event_of("alarm-1", "k", T0);
    changed.body.text = Some("別の中身".into());
    let resend = FeedCommit {
        events: vec![changed, event_of("alarm-1", "bad", i64::MAX)],
        cursor: Some(5),
        ..FeedCommit::default()
    };
    store.advance_feed(feed.feed_id, &resend).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);

    // 翌日になり、取り終えた日が進んでから、同じ出来事を同じカーソルで送り直す。
    clock.advance_ms(DAY);
    store.mark_alive(None).await.unwrap();
    store
        .advance_feed(
            feed.feed_id,
            &FeedCommit {
                cursor: Some(5),
                complete_through_day: Some(day("20261218")),
                ..FeedCommit::default()
            },
        )
        .await
        .unwrap();
    let before = days(&store).await;
    store.advance_feed(feed.feed_id, &resend).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    assert_eq!(days(&store).await, before);
    store.close().await.unwrap();
}

#[tokio::test]
async fn gap_lookups_use_their_indexes() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    for (query, index, params) in [
        (
            super::feed::GAP_EXISTS_BY_EVENT_ID,
            "event_gaps_by_event_id",
            6,
        ),
        (super::feed::GAP_EXISTS_BY_ALL, "event_gaps_by_day", 11),
        (
            super::feed::GAP_EXISTS_BY_ALL,
            "event_gaps_by_original_day",
            11,
        ),
    ] {
        let mut plan = sqlx::query(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")));
        for _ in 0..params {
            plan = plan.bind(None::<i64>);
        }
        let rows = plan.fetch_all(&store.pool).await.unwrap();
        let text: Vec<String> = rows.iter().map(|r| r.get::<String, _>(3)).collect();
        assert!(
            text.iter().any(|t| t.contains(index)),
            "{index} が使われない: {text:?}"
        );
        assert!(
            text.iter().all(|t| !t.contains("SCAN event_gaps")),
            "全走査している: {text:?}"
        );
    }
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_rejected_event_with_a_day_cursor_in_one_commit_resends_unchanged() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    for d in 0..4 {
        append_ok(&store, &event(&format!("l{d}"), T0 + d * DAY)).await;
    }
    clock.advance_ms(3 * DAY);
    let commit = FeedCommit {
        events: vec![event_of("alarm-1", "bad", i64::MAX)],
        cursor: Some(1),
        complete_through_day: Some(day("20261220")),
        ..FeedCommit::default()
    };
    store.advance_feed(feed.feed_id, &commit).await.unwrap();
    let gaps = count(&store, COUNT_GAPS).await;
    assert_eq!(gaps, 1);
    let before = days(&store).await;
    store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, gaps);
    assert_eq!(days(&store).await, before);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_rejected_gap_shrunk_by_the_clock_is_not_added_again_on_resend() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    clock.set_now_ms(FAR);
    let first = FeedCommit {
        events: vec![event_of("alarm-1", "k", FAR)],
        cursor: Some(1),
        ..FeedCommit::default()
    };
    store.advance_feed(feed.feed_id, &first).await.unwrap();
    // 時刻が使えない件と、在る鍵と中身の違う件（時刻は先の時計の物）を断る。
    let mut changed = event_of("alarm-1", "k", FAR);
    changed.body.text = Some("別の中身".into());
    let commit = FeedCommit {
        events: vec![changed, event_of("alarm-1", "bad", i64::MAX)],
        cursor: Some(2),
        ..FeedCommit::default()
    };
    store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    clock.set_now_ms(T0);
    store.mark_alive(None).await.unwrap();
    let shrunk = "SELECT COUNT(*) FROM event_gaps WHERE original_last_day IS NOT NULL";
    assert_eq!(count(&store, shrunk).await, 2);
    let timed = "SELECT COUNT(*) FROM event_gaps WHERE original_from_ms IS NOT NULL";
    assert_eq!(count(&store, timed).await, 1);
    store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_rejected_event_without_an_id_has_an_unknown_count() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    store
        .advance_feed(
            feed.feed_id,
            &FeedCommit {
                events: vec![event_of("alarm-1", "", i64::MAX)],
                cursor: Some(1),
                ..FeedCommit::default()
            },
        )
        .await
        .unwrap();
    let row = sqlx::query("SELECT missing_count, producer_event_id FROM event_gaps")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(row.get::<Option<i64>, _>(0), None);
    assert_eq!(row.get::<Option<String>, _>(1), None);
    store.close().await.unwrap();
}

#[tokio::test]
async fn rejected_events_in_a_feed_commit_stay_as_gaps() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    store.register_producer("alarm-1", "炉").await.unwrap();
    let feed = store.start_feed("alarm-1", "h1", None).await.unwrap();
    let first = FeedCommit {
        events: vec![event_of("alarm-1", "k", T0)],
        cursor: Some(1),
        ..FeedCommit::default()
    };
    store.advance_feed(feed.feed_id, &first).await.unwrap();
    append_ok(&store, &event("local", T0 + 2 * DAY)).await;
    clock.advance_ms(3 * DAY);

    let mut changed = event_of("alarm-1", "k", T0);
    changed.body.text = Some("別の中身".into());
    let commit = FeedCommit {
        events: vec![
            changed,
            event_of("alarm-1", "bad", i64::MAX),
            event_of("alarm-1", "g", T0 + DAY),
        ],
        cursor: Some(5),
        ..FeedCommit::default()
    };

    // 最後の書き込み（カーソル）で失敗すると、欠けもカーソルも残らない。
    let before = days(&store).await;
    sql(
        &store,
        "CREATE TRIGGER boom BEFORE UPDATE OF cursor ON event_feeds \
         BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .await
    .unwrap();
    assert!(store.advance_feed(feed.feed_id, &commit).await.is_err());
    assert_eq!(count(&store, COUNT_GAPS).await, 0);
    assert_eq!(days(&store).await, before);
    assert_eq!(
        store.open_feed("alarm-1").await.unwrap().unwrap().cursor,
        Some(1)
    );
    sql(&store, "DROP TRIGGER boom").await.unwrap();

    let results = store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert!(matches!(
        &results[..],
        [
            Err(EventRejection::Conflict { .. }),
            Err(EventRejection::Invalid(_)),
            Ok(a)
        ] if !a.duplicate
    ));
    assert_eq!(
        store.open_feed("alarm-1").await.unwrap().unwrap().cursor,
        Some(5)
    );
    let after = days(&store).await;
    // 扱えない時刻の欠け（12-18〜12-21）が、行のある 12-20 の版を進める。
    let version_of = |list: &[(String, i64)], d: &str| list.iter().find(|x| x.0 == d).unwrap().1;
    assert_eq!(
        version_of(&after, "20261220"),
        version_of(&before, "20261220") + 1
    );

    let rows = |store: &EventStore| {
        let pool = store.pool.clone();
        async move {
            sqlx::query(
                "SELECT reason, producer_event_id, detail, first_day, last_day, from_ms, to_ms, \
                   missing_count FROM event_gaps ORDER BY gap_id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let gaps = rows(&store).await;
    assert_eq!(gaps.len(), 2);
    let g = &gaps[0];
    assert_eq!(g.get::<String, _>(0), "rejected");
    assert_eq!(g.get::<Option<String>, _>(1).as_deref(), Some("k"));
    assert!(g.get::<Option<String>, _>(2).unwrap().contains("同じ鍵"));
    assert_eq!(
        (g.get::<String, _>(3), g.get::<String, _>(4)),
        ("20261218".to_string(), "20261218".to_string())
    );
    assert_eq!(
        (g.get::<Option<i64>, _>(5), g.get::<Option<i64>, _>(6)),
        (Some(T0), Some(T0))
    );
    assert_eq!(g.get::<Option<i64>, _>(7), Some(1));
    let g = &gaps[1];
    assert_eq!(g.get::<Option<String>, _>(1).as_deref(), Some("bad"));
    assert_eq!(
        (g.get::<String, _>(3), g.get::<String, _>(4)),
        ("20261218".to_string(), "20261221".to_string())
    );
    assert_eq!(g.get::<Option<i64>, _>(5), None);
    assert_eq!(g.get::<Option<i64>, _>(7), Some(1));

    // 同じまとめの送り直しでは、欠けも日の版も増えない。
    store.advance_feed(feed.feed_id, &commit).await.unwrap();
    assert_eq!(count(&store, COUNT_GAPS).await, 2);
    assert_eq!(days(&store).await, after);

    // 開き直しても残っている。
    store.close().await.unwrap();
    let store = open(temp.path(), &clock).await;
    assert_eq!(rows(&store).await.len(), 2);
    store.close().await.unwrap();
}
