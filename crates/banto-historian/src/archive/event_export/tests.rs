use std::fs;
use std::path::Path;

use banto_tarchive::{
    naming::parse_manifest_file_name, sha256_hex_of, OLD_GENERATION_RETENTION_MS,
};
use banto_tstore::{DataPlace, ManualClock};
use serde_json::Value;

use super::*;
use crate::archive::{archive_root, close_event_pass};
use crate::events::{
    EventBody, EventCategory, GapRange, GapReason, NewEvent, NewGap, LOCAL_PRODUCER,
};
use crate::test_support::{held_data, modes};

const START: i64 = 1_797_552_000_000;
const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;

thread_local! {
    static BEFORE_PUBLISH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn before_publish() {
    if let Some(hook) = BEFORE_PUBLISH.take() {
        hook();
    }
}

pub(in crate::archive) fn on_next_publish(hook: impl FnOnce() + 'static) {
    BEFORE_PUBLISH.set(Some(Box::new(hook)));
}

#[tokio::test]
async fn stop_or_clock_rollback_after_the_final_chunk_leaves_no_files_and_can_retry() {
    let temp = tempfile::tempdir().unwrap();
    let place = DataPlace::Path(temp.path().into());
    let clock = Arc::new(ManualClock::new(START, 0));
    let store = EventStore::open(&place, clock.clone(), "test")
        .await
        .unwrap();
    append(&store, "first").await;
    clock.advance_ms(DAY + HOUR);
    let dir = temp.path().join("archive/2026/12");
    for stopping in [true, false] {
        let (tx, stop) = watch::channel(false);
        let at_publish = clock.clone();
        let signal = tx.clone();
        let month = dir.clone();
        on_next_publish(move || {
            assert!(month.join("20261218.events.g0001.parquet.tmp").exists());
            if stopping {
                signal.send_replace(true);
            } else {
                at_publish.set_now_ms(START - DAY);
            }
        });
        let report = close_event_pass(&store, &place, &*clock, &stop).await;
        assert_eq!(report.stopped, stopping);
        assert!(report.failed.is_empty());
        assert!(report.exported.is_empty());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }
    // 時計が戻ったままなら、その境で巡回を完了し、次の確認では繰り返さない。
    let (_tx, stop) = watch::channel(false);
    let cutoff = closing_cutoff(&*clock);
    let mut report = PassReport::default();
    let visited = close_pass(
        &store,
        &archive_root(&place),
        cutoff,
        &*clock,
        &stop,
        &mut report,
    )
    .await;
    assert_eq!(visited, cutoff);
    assert_eq!(report, PassReport::default());
    clock.set_now_ms(START + DAY + HOUR);
    assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 1);
    store.close().await.unwrap();
}

async fn append(store: &EventStore, id: &str) {
    let event = NewEvent {
        producer: LOCAL_PRODUCER.into(),
        producer_event_id: id.into(),
        body: EventBody::new(EventCategory::Note, "memo", START),
    };
    store.append(&[event]).await.unwrap().remove(0).unwrap();
}

async fn pass(store: &EventStore, place: &DataPlace, clock: &ManualClock) -> PassReport {
    let (_tx, stop) = watch::channel(false);
    let report = close_event_pass(store, place, clock, &stop).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(!report.stopped);
    report
}

fn marker(dir: &Path, generation: u32) -> Value {
    let name = format!("20261218.events.g{generation:04}.events.json");
    assert!(parse_manifest_file_name(&name).is_none());
    serde_json::from_slice(&fs::read(dir.join(name)).unwrap()).unwrap()
}

#[tokio::test]
async fn only_existing_days_before_one_am_cutoff_are_sealed_even_if_empty() {
    let temp = tempfile::tempdir().unwrap();
    let place = DataPlace::Path(temp.path().into());
    let root = archive_root(&place);
    let clock = Arc::new(ManualClock::new(START, 0));
    let store = EventStore::open(&place, clock.clone(), "test")
        .await
        .unwrap();
    store.mark_alive(None).await.unwrap();
    store.register_producer("alarm", "炉").await.unwrap();
    store
        .write_gap(&NewGap {
            producer: LOCAL_PRODUCER.into(),
            reason: GapReason::Dropped,
            range: GapRange::Time {
                from_ms: START,
                to_ms: START,
            },
            count: Some(7),
        })
        .await
        .unwrap();
    let day = LocalDate::new(2026, 12, 18);
    let days = store
        .day_records(day, LocalDate::new(2026, 12, 19))
        .await
        .unwrap()
        .days;
    let state = |i: usize| event_day_state(&root, store.store_id(), &days[i]);
    assert_eq!(state(0).await.unwrap(), EventDayState::Unsealed);
    assert_eq!(state(1).await.unwrap(), EventDayState::NoRecord);
    clock.advance_ms(DAY + HOUR - 1);
    assert!(pass(&store, &place, &clock).await.exported.is_empty());
    assert!(!temp.path().join("archive").exists());
    clock.advance_ms(1);
    assert_eq!(pass(&store, &place, &clock).await.exported.len(), 1);
    assert_eq!(state(0).await.unwrap(), EventDayState::Partial);
    let dir = temp.path().join("archive/2026/12");
    let m = marker(&dir, 1);
    assert_eq!(m["rows"], 0);
    assert_eq!(m["alive_minutes"], 1);
    assert_eq!(m["gaps"][0]["count"], 7);
    assert_eq!(m["store_id"], store.store_id());
    assert_eq!(m["producers"].as_array().unwrap().len(), 2);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    clock.advance_ms(365 * DAY);
    assert_eq!(pass(&store, &place, &clock).await.up_to_date, 1);
    store.close().await.unwrap();
}

#[tokio::test]
async fn activity_after_clock_rollback_and_frequent_rewrites_are_accounted_for() {
    let temp = tempfile::tempdir().unwrap();
    let place = DataPlace::Path(temp.path().into());
    let clock = Arc::new(ManualClock::new(START, 0));
    let store = EventStore::open(&place, clock.clone(), "test")
        .await
        .unwrap();
    store.mark_alive(None).await.unwrap();
    clock.advance_ms(DAY + HOUR);
    let dir = temp.path().join("archive/2026/12");
    assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 1);
    clock.set_now_ms(START + HOUR);
    store.mark_alive(None).await.unwrap();
    clock.set_now_ms(START + DAY + HOUR);
    assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 2);
    assert_eq!(marker(&dir, 1)["version"], marker(&dir, 2)["version"]);
    assert_eq!(marker(&dir, 2)["alive_minutes"], 2);
    clock.advance_ms(29 * DAY);
    append(&store, "late").await;
    assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 3);
    clock.advance_ms(DAY);
    append(&store, "later").await;
    let report = pass(&store, &place, &clock).await;
    assert_eq!(report.exported[0].1, 4);
    assert_eq!(
        report.old_generations_removed,
        ["2026/12/20261218.events.g0001.events.json"]
    );
    assert_eq!(marker(&dir, 2)["rows"], 0);
    assert_eq!(marker(&dir, 3)["rows"], 1);
    store.close().await.unwrap();
}

#[tokio::test]
async fn late_events_recover_orphans_and_keep_the_previous_generation_until_verified() {
    for mode in modes() {
        let temp = tempfile::tempdir().unwrap();
        let (_root, data) = held_data(temp.path(), mode);
        let dir = data.final_path().join("archive/2026/12");
        let place = DataPlace::Managed {
            dir: data,
            expected: None,
        };
        let clock = Arc::new(ManualClock::new(START, 0));
        let store = EventStore::open(&place, clock.clone(), "test")
            .await
            .unwrap();
        append(&store, "first").await;
        clock.advance_ms(DAY + HOUR);
        assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 1);
        let old = dir.join("20261218.events.g0001.parquet");
        let old_marker = marker(&dir, 1);
        assert_eq!(old_marker["rows"], 1);
        assert_eq!(old_marker["size"], fs::metadata(&old).unwrap().len());
        assert_eq!(
            old_marker["hash"],
            sha256_hex_of(&mut fs::File::open(&old).unwrap()).unwrap()
        );
        append(&store, "late").await;
        let day = LocalDate::new(2026, 12, 18);
        let record = &store.day_records(day, day).await.unwrap().days[0];
        let root = archive_root(&place);
        assert_eq!(
            event_day_state(&root, store.store_id(), record)
                .await
                .unwrap(),
            EventDayState::Unsealed
        );
        let new = dir.join("20261218.events.g0002.parquet");
        fs::write(&new, b"orphan").unwrap();
        fs::write(dir.join("20261218.events.g0002.events.json.tmp"), b"orphan").unwrap();
        assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 2);
        assert_eq!(marker(&dir, 2)["rows"], 2);
        assert_eq!(
            event_day_state(&root, store.store_id(), record)
                .await
                .unwrap(),
            EventDayState::Complete
        );
        assert_eq!(
            event_day_state(&root, "other", record).await.unwrap(),
            EventDayState::Unsealed
        );
        clock.advance_ms(OLD_GENERATION_RETENTION_MS - 1);
        assert!(pass(&store, &place, &clock)
            .await
            .old_generations_removed
            .is_empty());
        assert!(old.exists());
        clock.advance_ms(1);
        let original = fs::read(&new).unwrap();
        fs::write(&new, vec![0; original.len()]).unwrap();
        assert_eq!(pass(&store, &place, &clock).await.cleanup_warnings.len(), 1);
        assert_eq!(marker(&dir, 1), old_marker);
        fs::write(&new, original).unwrap();
        assert_eq!(
            pass(&store, &place, &clock)
                .await
                .old_generations_removed
                .len(),
            2
        );
        assert!(!old.exists());
        assert!(new.exists());
        fs::remove_file(&new).unwrap();
        assert_eq!(pass(&store, &place, &clock).await.exported[0].1, 3);
        store.close().await.unwrap();
    }
}
