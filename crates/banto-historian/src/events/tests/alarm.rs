use super::*;
use serde_json::{json, Value};

const SERVER: &str = "alarm-a";

fn row(seq: i64, id: &str, at: i64) -> Value {
    json!({
        "seq":seq, "event_id":id, "wall_time_ms":at, "observed_time_ms":at.saturating_sub(300),
        "kind":"acked", "source":"alarmServer", "hub_id":"hub-a",
        "alarm_id":"heat", "occurrence":"run-a", "recurrence":1, "quality":"good", "value":32.5,
        "actor":"op1", "actor_account_id":7, "actor_account_uid":"sub-7", "actor_source":"session",
        "actor_scada_id":null, "actor_terminal":null, "actor_api_key_id":null, "actor_api_key_label":null,
        "project_id":"plant-a", "project_revision":4, "detail":{"kind":"acked"}
    })
}

fn page(history: &str, seq: i64, events: Vec<Value>) -> Value {
    json!({"history_id":history, "reset":false, "reset_reason":null, "gap":null,
        "events":events, "next":format!("{history}:{seq}"), "more":false})
}

async fn commit(
    store: &EventStore,
    cursor: &AlarmCursor,
    page: &Value,
) -> Result<AlarmPageResult, EventStoreError> {
    store
        .commit_alarm_page(cursor, &serde_json::to_vec(page).unwrap())
        .await
}

async fn start(store: &EventStore) -> AlarmCursor {
    store.register_producer(SERVER, "警報").await.unwrap();
    store.alarm_cursor(SERVER).await.unwrap()
}

#[tokio::test]
async fn empty_more_tail_gap_and_day_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    assert!(store.alarm_cursor(LOCAL_PRODUCER).await.is_err());
    assert!(store.alarm_cursor(SERVER).await.is_err());
    let first = start(&store).await;
    assert_eq!(first.after(), None);
    let midnight = T0 + DAY - JST;
    clock.set_now_ms(midnight + 10 * MIN - 1);
    let empty = page("h", 0, vec![]);
    let cursor = commit(&store, &first, &empty).await.unwrap().next;
    assert_eq!(cursor.after().as_deref(), Some("h:0"));
    assert!(commit(&store, &first, &empty).await.is_err());
    assert_eq!(
        store
            .open_feed(SERVER)
            .await
            .unwrap()
            .unwrap()
            .complete_through_day,
        Some(day("20261217"))
    );
    clock.advance_ms(1);
    let mut body = page("h", 1, vec![row(1, "first", T0)]);
    body["more"] = json!(true);
    let next = commit(&store, &cursor, &body).await.unwrap();
    assert!(next.more);
    assert_eq!(
        store
            .open_feed(SERVER)
            .await
            .unwrap()
            .unwrap()
            .complete_through_day,
        Some(day("20261217"))
    );
    let mut tail = page("h", 4, vec![]);
    tail["gap"] = json!({"from":2,"to":4});
    let result = commit(&store, &next.next, &tail).await.unwrap();
    assert_eq!(result.gap, Some((2, 4)));
    assert_eq!(result.next.after().as_deref(), Some("h:4"));
    assert_eq!(
        store
            .open_feed(SERVER)
            .await
            .unwrap()
            .unwrap()
            .complete_through_day,
        Some(day("20261218"))
    );
    assert_eq!(count(&store,"SELECT count(*) FROM event_gaps WHERE reason='retention_expired' AND from_seq=2 AND to_seq=4 AND missing_count=3 AND first_day='20261218' AND last_day='20261219'").await,1);
    let again = page("h", 4, vec![]);
    let newer = commit(&store, &result.next, &again).await.unwrap().next;
    assert!(commit(&store, &result.next, &again).await.is_err());
    store.retire_producer(SERVER).await.unwrap();
    assert!(commit(&store, &newer, &again).await.is_err());
    store.close().await.unwrap();
}

#[tokio::test]
async fn restore_rollback_replay_and_combined_gaps_survive_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let first = start(&store).await;
    let original = page("old", 2, vec![row(1, "a", T0 - 2 * DAY), row(2, "b", T0)]);
    let cursor = commit(&store, &first, &original).await.unwrap().next;
    let mut restored = page("new", 1, vec![row(1, "a", T0 - 2 * DAY)]);
    restored["reset"] = json!(true);
    restored["reset_reason"] = json!("history_changed");
    restored["more"] = json!(true);
    // 新しい履歴を書き進める直前の失敗で、旧履歴の終了と欠けまで巻き戻る。
    sql(&store,"CREATE TRIGGER fail BEFORE UPDATE ON event_feeds WHEN NEW.history_id='new' BEGIN SELECT RAISE(ABORT,'test'); END").await.unwrap();
    assert!(matches!(
        commit(&store, &cursor, &restored).await,
        Err(EventStoreError::Storage(_))
    ));
    assert_eq!(store.alarm_cursor(SERVER).await.unwrap(), cursor);
    assert_eq!(count(&store, COUNT_GAPS).await, 0);
    assert_eq!(count(&store, "SELECT count(*) FROM event_feeds").await, 1);
    sql(&store, "DROP TRIGGER fail").await.unwrap();
    let result = commit(&store, &cursor, &restored).await.unwrap();
    assert_eq!(result.reset_reason, Some(AlarmReset::HistoryChanged));
    assert!(result.results[0].as_ref().unwrap().duplicate);
    assert!(commit(&store, &cursor, &restored).await.is_err());
    store.close().await.unwrap();

    let store = open(temp.path(), &clock).await;
    let cursor = store.alarm_cursor(SERVER).await.unwrap();
    assert_eq!(cursor, result.next);
    let mut following = page("new", 5, vec![row(5, "c", T0 - DAY)]);
    following["gap"] = json!({"from":2,"to":4});
    let cursor = commit(&store, &cursor, &following).await.unwrap().next;
    // 復元直後の直前は a。DB に最後に入った b の日からは決めない。
    assert_eq!(count(&store,"SELECT count(*) FROM event_gaps WHERE reason='retention_expired' AND first_day='20261216' AND last_day='20261217'").await,1);
    let mut ahead = page("new", 2, vec![row(2, "d", T0)]);
    ahead["reset"] = json!(true);
    ahead["reset_reason"] = json!("cursor_ahead");
    ahead["gap"] = json!({"from":1,"to":1});
    let result = commit(&store, &cursor, &ahead).await.unwrap();
    assert_eq!(result.reset_reason, Some(AlarmReset::CursorAhead));
    assert_eq!(result.next.after().as_deref(), Some("new:2"));
    assert_eq!(count(&store, COUNT_EVENTS).await, 4);
    assert_eq!(count(&store,"SELECT count(*) FROM event_feeds WHERE close_reason IN ('history_changed','cursor_ahead')").await,2);
    assert_eq!(count(&store,"SELECT count(*) FROM event_gaps WHERE reason='history_recreated' AND missing_count IS NULL").await,2);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM event_gaps WHERE reason='retention_expired'"
        )
        .await,
        2
    );
    assert_eq!(count(&store,"SELECT count(*) FROM events WHERE category='alarm' AND kind='acked' AND actor_uid='sub-7' AND actor_name='op1' AND value=32.5 AND json_extract(payload,'$.project_revision')=4 AND json_extract(payload,'$.observed_time_ms')=time_ms-300").await,4);
    store.close().await.unwrap();
}

#[tokio::test]
async fn sequence_errors_are_atomic_and_row_errors_are_gaps() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let first = start(&store).await;
    let page1 = page("h", 1, vec![row(1, "e1", T0)]);
    let (a, b) = tokio::join!(
        commit(&store, &first, &page1),
        commit(&store, &first, &page1)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let cursor = a.or(b).unwrap().next;
    let valid = page("h", 2, vec![row(2, "e2", T0)]);
    for changes in [
        json!({"history_id":"wrong","next":"wrong:2"}),
        json!({"reset":true,"reset_reason":"history_changed"}),
        json!({"reset":true,"reset_reason":"cursor_ahead"}),
        json!({"reset_reason":"cursor_ahead"}),
        json!({"gap":{"from":2,"to":2}}),
        json!({"gap":{"from":3,"to":2}}),
        json!({"events":[],"next":"h:1","more":true}),
        json!({"events":[row(2,"a",T0),row(4,"c",T0)],"next":"h:4"}),
        json!({"events":[row(1,"a",T0)],"next":"h:1"}),
        json!({"next":"h:3"}),
        json!({"next":"x:2"}),
    ] {
        let mut bad = valid.clone();
        bad.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        assert!(commit(&store, &cursor, &bad).await.is_err());
    }
    assert!(store.commit_alarm_page(&cursor, b"{}").await.is_err());
    assert_eq!(store.alarm_cursor(SERVER).await.unwrap(), cursor);
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(count(&store, COUNT_GAPS).await, 0);
    let body = page(
        "h",
        5,
        vec![
            row(2, "", T0),
            row(3, "bad", i64::MAX),
            row(4, "e1", T0 + 1),
            row(5, "ok", T0),
        ],
    );
    let result = commit(&store, &cursor, &body).await.unwrap();
    assert!(result.results[..3].iter().all(Result::is_err));
    assert!(result.results[3].is_ok());
    assert_eq!(result.next.after().as_deref(), Some("h:5"));
    assert_eq!(count(&store, COUNT_EVENTS).await, 2);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM event_gaps WHERE reason='rejected'"
        )
        .await,
        3
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn upgrade_v1_keeps_the_store_and_rejects_a_mislabelled_schema() {
    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let id = store.store_id().to_owned();
    store.register_producer(SERVER, "警報").await.unwrap();
    let feed = store.start_feed(SERVER, "h", Some(8)).await.unwrap();
    append_ok(&store, &event("memo", T0)).await;
    store.close().await.unwrap();
    with_raw(temp.path(),"ALTER TABLE event_feeds DROP COLUMN last_event_day; ALTER TABLE event_feeds DROP COLUMN page_version;").await;
    assert!(matches!(
        open_at(temp.path(), &clock).await,
        Err(EventStoreError::Corrupt(_))
    ));
    with_raw(temp.path(), "PRAGMA user_version = 1").await;
    let store = open(temp.path(), &clock).await;
    assert_eq!(store.store_id(), id);
    assert_eq!(count(&store, "PRAGMA user_version").await, 2);
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(store.open_feed(SERVER).await.unwrap(), Some(feed));
    let cursor = store.alarm_cursor(SERVER).await.unwrap();
    assert_eq!(cursor.after().as_deref(), Some("h:8"));
    commit(&store, &cursor, &page("h", 9, vec![row(9, "new", T0)]))
        .await
        .unwrap();
    store.close().await.unwrap();
}

fn labelled(mut row: Value, labels: Value) -> Value {
    row["labels"] = labels;
    row
}

async fn payloads(store: &EventStore) -> Vec<Value> {
    store
        .read_events(&EventFilter::default(), EventOrder::OldestFirst, 100, None)
        .await
        .unwrap()
        .events
        .into_iter()
        .map(|e| e.payload.unwrap())
        .collect()
}

#[tokio::test]
async fn labels_stay_in_the_payload_and_reach_the_sealed_parquet() {
    use crate::archive::close_event_pass;
    use arrow_array::{Array, StringArray};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

    let temp = tempfile::tempdir().unwrap();
    let clock = clock();
    let store = open(temp.path(), &clock).await;
    let first = start(&store).await;
    let body = page(
        "h",
        4,
        vec![
            labelled(row(1, "a", T0), json!({"process":"pretreat"})),
            labelled(row(2, "b", T0), json!({})),
            labelled(row(3, "c", T0), Value::Null),
            row(4, "d", T0),
        ],
    );
    commit(&store, &first, &body).await.unwrap();
    let stored = payloads(&store).await;
    assert_eq!(stored[0]["labels"], json!({"process":"pretreat"}));
    assert_eq!(stored[1]["labels"], json!({}));
    assert!(stored[2].get("labels").is_none());
    assert!(stored[3].get("labels").is_none());

    clock.advance_ms(DAY + 60 * MIN);
    let place = banto_tstore::DataPlace::Path(temp.path().into());
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let report = close_event_pass(&store, &place, &*clock, &stop).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let file = std::fs::File::open(
        temp.path()
            .join("archive/2026/12/20261218.events.g0001.parquet"),
    )
    .unwrap();
    let batch = ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let column = batch
        .column_by_name("payload")
        .unwrap()
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    let sealed: Vec<Value> = (0..column.len())
        .map(|i| serde_json::from_str(column.value(i)).unwrap())
        .collect();
    assert_eq!(sealed, stored);
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_resend_with_labels_matches_a_row_saved_without_them() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let first = start(&store).await;
    let original = page("old", 1, vec![row(1, "a", T0)]);
    let cursor = commit(&store, &first, &original).await.unwrap().next;
    let before = payloads(&store).await;

    let mut restored = page(
        "new",
        1,
        vec![labelled(row(1, "a", T0), json!({"process":"pretreat"}))],
    );
    restored["reset"] = json!(true);
    restored["reset_reason"] = json!("history_changed");
    let result = commit(&store, &cursor, &restored).await.unwrap();
    assert!(result.results[0].as_ref().unwrap().duplicate);
    assert_eq!(result.next.after().as_deref(), Some("new:1"));
    assert_eq!(count(&store, COUNT_EVENTS).await, 1);
    assert_eq!(payloads(&store).await, before);
    // 増える欠けは作り直しの 1 件だけ。
    assert_eq!(count(&store, COUNT_GAPS).await, 1);
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM event_gaps WHERE reason='history_recreated'"
        )
        .await,
        1
    );
    store.close().await.unwrap();
}

#[tokio::test]
async fn other_differences_in_labelled_alarms_are_still_refused() {
    let temp = tempfile::tempdir().unwrap();
    let store = open(temp.path(), &clock()).await;
    let first = start(&store).await;
    let pre = json!({"process":"pretreat"});
    let original = page(
        "h",
        2,
        vec![
            labelled(row(1, "with", T0), pre.clone()),
            row(2, "without", T0),
        ],
    );
    let cursor = commit(&store, &first, &original).await.unwrap().next;
    let mut other_actor = labelled(row(7, "without", T0), pre.clone());
    other_actor["actor"] = json!("op2");
    let resent = page(
        "h",
        7,
        vec![
            row(3, "with", T0),
            labelled(row(4, "with", T0), Value::Null),
            labelled(row(5, "with", T0), json!({"process":"paint"})),
            labelled(row(6, "with", T0), json!({})),
            other_actor,
        ],
    );
    let result = commit(&store, &cursor, &resent).await.unwrap();
    assert_eq!(result.results.len(), 5);
    for refused in &result.results {
        assert!(matches!(refused, Err(EventRejection::Conflict { .. })));
    }
    assert_eq!(count(&store, COUNT_EVENTS).await, 2);

    // 警報でない出来事は、labels だけの差でも断る。
    let mut note = event("note", T0);
    note.body.payload = Some(json!({"a":1}));
    append_ok(&store, &note).await;
    note.body.payload = Some(json!({"a":1,"labels":{}}));
    let refused = store.append(std::slice::from_ref(&note)).await.unwrap();
    assert!(matches!(refused[0], Err(EventRejection::Conflict { .. })));
    store.close().await.unwrap();
}
