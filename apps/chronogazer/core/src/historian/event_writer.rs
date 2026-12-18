//! The collection event destination. The collector only has to acquire the
//! queue lock; a single task owns all database IO and retries.

use banto_collect::{CollectEvent, EventDestination, EventKind};
use banto_historian::events::{
    EventBody, EventCategory, EventStore, GapRange, GapReason, NewEvent, NewGap, LOCAL_PRODUCER,
};
use banto_tstore::Clock;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{broadcast, watch, Notify};

const QUEUE_CAPACITY: usize = 4096;
const BATCH_SIZE: usize = 128;
const RETRY_DELAY: Duration = Duration::from_millis(200);
const ATTEMPTS: usize = 3;
const HEARTBEAT: Duration = Duration::from_secs(60);

/// The names and units of the running collector configuration.
#[derive(Clone, Default)]
pub struct EventNames {
    pub connections: HashMap<String, String>,
    pub tags: HashMap<String, TagName>,
}

#[derive(Clone)]
pub struct TagName {
    pub name: String,
    pub unit: Option<String>,
}

struct QueuedEvent {
    row: NewEvent,
    event: CollectEvent,
    live: broadcast::Sender<CollectEvent>,
}

#[derive(Clone, Copy)]
struct Loss {
    from_ms: i64,
    to_ms: i64,
    count: i64,
}

#[derive(Clone)]
struct IdentifiedLoss {
    id: String,
    loss: Loss,
}

fn merge_loss(loss: &mut Option<Loss>, incoming: Loss) {
    match loss {
        Some(existing) => {
            existing.from_ms = existing.from_ms.min(incoming.from_ms);
            existing.to_ms = existing.to_ms.max(incoming.to_ms);
            existing.count = existing.count.saturating_add(incoming.count);
        }
        None => *loss = Some(incoming),
    }
}

impl Loss {
    fn one(time_ms: i64, clock: &dyn Clock) -> Self {
        // Invalid event timestamps cannot be used in EventStore gap ranges.
        let time_ms = if (-62_135_510_400_000..=253_402_214_400_000).contains(&time_ms) {
            time_ms
        } else {
            clock.now_ms()
        };
        Self {
            from_ms: time_ms,
            to_ms: time_ms,
            count: 1,
        }
    }

    fn gap(self) -> NewGap {
        NewGap {
            producer: LOCAL_PRODUCER.into(),
            reason: GapReason::Dropped,
            range: GapRange::Time {
                from_ms: self.from_ms,
                to_ms: self.to_ms,
            },
            count: Some(self.count),
        }
    }
}

#[derive(Default)]
struct State {
    names: EventNames,
    queue: VecDeque<QueuedEvent>,
    loss: Option<Loss>,
    pending_loss: Option<IdentifiedLoss>,
    busy: bool,
    sealed: bool,
    abandoned: bool,
    done: Option<Result<(), String>>,
}

impl State {
    fn is_empty(&self) -> bool {
        self.queue.is_empty() && self.loss.is_none() && self.pending_loss.is_none()
    }

    /// Freeze the payload before the first attempt. A failed/ambiguous
    /// commit must be retried with these same bytes; new losses accumulate
    /// separately for the next ID.
    fn prepare_gap(&mut self) -> Result<Option<IdentifiedLoss>, getrandom::Error> {
        if let (None, Some(loss)) = (&self.pending_loss, self.loss) {
            self.pending_loss = Some(IdentifiedLoss {
                id: random_id()?,
                loss,
            });
            self.loss = None;
        }
        Ok(self.pending_loss.clone())
    }
}

struct Worker {
    state: Mutex<State>,
    capacity: usize,
    store: Arc<EventStore>,
    clock: Arc<dyn Clock>,
    wake: Notify,
    changed: watch::Sender<()>,
}

impl Worker {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        self.changed.send_replace(());
    }
}

/// A bounded writer that can be shared with an `EventSink`. Stop the collector
/// before draining and finishing. The caller's shutdown budget applies to
/// these waits; cancelling a wait does not cancel the DB task.
pub struct EventWriter {
    worker: Arc<Worker>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl EventWriter {
    pub fn spawn(store: Arc<EventStore>, clock: Arc<dyn Clock>) -> Arc<Self> {
        Self::spawn_with_capacity(store, clock, QUEUE_CAPACITY)
    }

    fn spawn_with_capacity(
        store: Arc<EventStore>,
        clock: Arc<dyn Clock>,
        capacity: usize,
    ) -> Arc<Self> {
        let (changed, _) = watch::channel(());
        let worker = Arc::new(Worker {
            state: Mutex::new(State::default()),
            capacity,
            store,
            clock,
            wake: Notify::new(),
            changed,
        });
        let task = tokio::spawn(run(worker.clone()));
        Arc::new(Self {
            worker,
            task: tokio::sync::Mutex::new(Some(task)),
        })
    }

    pub fn set_names(&self, names: EventNames) {
        self.worker.state().names = names;
    }

    pub fn store(&self) -> &Arc<EventStore> {
        &self.worker.store
    }

    /// Wait until all outstanding events and losses are accounted for. The
    /// queue is still usable for subsequent submissions.
    pub async fn drain(&self) -> Result<(), String> {
        let mut changes = self.worker.changed.subscribe();
        loop {
            {
                let state = self.worker.state();
                if let Some(result) = &state.done {
                    return result.clone();
                }
                if !state.busy && state.is_empty() {
                    return Ok(());
                }
            }
            changes.changed().await.map_err(|e| e.to_string())?;
        }
    }

    /// No new collection submissions may follow. Mark a clean stop only if
    /// both the events and the lost-event ranges have been written.
    pub async fn finish(&self) -> Result<(), String> {
        self.worker.state().sealed = true;
        self.worker.wake.notify_one();
        let mut task = self.task.lock().await;
        // Poll the task by reference so a shutdown timeout cannot detach it.
        if let Some(handle) = task.as_mut() {
            if let Err(error) = handle.await {
                self.worker.state().done = Some(Err(error.to_string()));
            }
            *task = None;
        }
        let result = {
            let state = self.worker.state();
            if let Some(Err(error)) = &state.done {
                Err(error.clone())
            } else if !state.is_empty() {
                Err("書き終えていない出来事または欠けがあります".into())
            } else {
                state
                    .done
                    .clone()
                    .unwrap_or_else(|| Err("出来事の書き手が異常終了しました".into()))
            }
        };
        match result {
            Ok(()) => self.store().close().await.map_err(|e| e.to_string()),
            Err(error) => {
                self.store().close_without_mark().await;
                Err(error)
            }
        }
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        // A caller that drops the writer without finish still leaves an
        // abnormal run, but must not leave a permanently idle worker alive.
        {
            let mut state = self.worker.state();
            state.sealed = true;
            state.abandoned = true;
        }
        self.worker.wake.notify_one();
    }
}

fn random_id() -> Result<String, getrandom::Error> {
    let mut id = [0u8; 16];
    getrandom::fill(&mut id)?;
    Ok(format!("{:032x}", u128::from_be_bytes(id)))
}

fn new_row(event: &CollectEvent, names: &EventNames) -> Result<NewEvent, getrandom::Error> {
    let category = match event.kind {
        EventKind::ThresholdEntered | EventKind::ThresholdCleared => EventCategory::Threshold,
        _ => EventCategory::Collection,
    };
    let mut body = EventBody::new(category, event.kind.as_str(), event.ts_ms);
    body.connection_key = event.connection_key.clone();
    body.connection_name = event
        .connection_key
        .as_ref()
        .and_then(|key| names.connections.get(key))
        .cloned();
    body.tag_key = event.tag_key.clone();
    if let Some(tag) = event.tag_key.as_ref().and_then(|key| names.tags.get(key)) {
        body.tag_name = Some(tag.name.clone());
        body.unit = tag.unit.clone();
    }
    body.level = event.level.map(|level| level.as_str().into());
    body.value = event.value;
    body.limit_value = event.limit_value;
    body.internal_detail = event.detail.clone();
    Ok(NewEvent {
        producer: LOCAL_PRODUCER.into(),
        producer_event_id: random_id()?,
        body,
    })
}

impl EventDestination for EventWriter {
    fn submit(&self, event: CollectEvent, live: &broadcast::Sender<CollectEvent>) {
        {
            let mut state = self.worker.state();
            if !state.sealed && state.queue.len() < self.worker.capacity {
                if let Ok(row) = new_row(&event, &state.names) {
                    state.queue.push_back(QueuedEvent {
                        row,
                        event,
                        live: live.clone(),
                    });
                    self.worker.wake.notify_one();
                    return;
                }
            }
            merge_loss(
                &mut state.loss,
                Loss::one(event.ts_ms, self.worker.clock.as_ref()),
            );
        }
        self.worker.wake.notify_one();
        // Full queue / failed ID creation is terminal for this event. There
        // is no unbounded secondary queue just to delay its live notification.
        let _ = live.send(event);
    }
}

async fn write_batch(worker: &Worker, batch: Vec<QueuedEvent>) {
    let rows: Vec<_> = batch.iter().map(|item| item.row.clone()).collect();
    let mut results = None;
    for attempt in 0..ATTEMPTS {
        match worker.store.append(&rows).await {
            Ok(written) => {
                results = Some(written);
                break;
            }
            Err(error) => {
                eprintln!("ChronoGazer: 出来事の書き込みに失敗しました: {error}");
                if attempt + 1 < ATTEMPTS {
                    tokio::time::sleep(RETRY_DELAY).await;
                }
            }
        }
    }
    for (index, item) in batch.into_iter().enumerate() {
        let written = results
            .as_ref()
            .and_then(|results| results.get(index))
            .is_some_and(Result::is_ok);
        if !written {
            merge_loss(
                &mut worker.state().loss,
                Loss::one(item.event.ts_ms, worker.clock.as_ref()),
            );
        }
        let _ = item.live.send(item.event);
    }
}

async fn run(worker: Arc<Worker>) {
    let mut heartbeat = tokio::time::interval(HEARTBEAT);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut next_alive = tokio::time::Instant::now();
    loop {
        if tokio::time::Instant::now() >= next_alive {
            // Capture the time under the queue lock, so arrivals cannot pass
            // us while the preceding events/gaps are still unconfirmed.
            let confirmed = {
                let state = worker.state();
                state.is_empty().then(|| worker.clock.now_ms())
            };
            if let Err(error) = worker.store.mark_alive(confirmed).await {
                eprintln!("ChronoGazer: 出来事の稼働記録に失敗しました: {error}");
            }
            next_alive = tokio::time::Instant::now() + HEARTBEAT;
        }
        let (batch, pending_loss, done, abandoned) = {
            let mut state = worker.state();
            let count = state.queue.len().min(BATCH_SIZE);
            let batch: Vec<_> = state.queue.drain(..count).collect();
            let loss = state.prepare_gap();
            state.busy = !batch.is_empty() || !state.is_empty();
            let done = !state.busy && state.sealed;
            if done {
                state.done = Some(Ok(()));
            }
            (batch, loss, done, state.abandoned)
        };
        if batch.is_empty() && matches!(pending_loss, Ok(None)) {
            worker.changed();
            if done {
                if abandoned {
                    worker.store.close_without_mark().await;
                }
                return;
            }
            tokio::select! {
                _ = worker.wake.notified() => {},
                _ = heartbeat.tick() => {},
            }
            continue;
        }
        if !batch.is_empty() {
            write_batch(&worker, batch).await;
        }
        let error = match pending_loss {
            Ok(Some(loss)) => write_loss(&worker, &loss).await.err(),
            Ok(None) => None,
            Err(error) => Some(error.to_string()),
        };
        let failed = error.is_some();
        if let Some(error) = error {
            eprintln!("ChronoGazer: 出来事の欠けを書き込めませんでした: {error}");
            let (done, abandoned) = {
                let mut state = worker.state();
                let done = state.sealed && state.queue.is_empty();
                if done {
                    state.done = Some(Err(error));
                }
                (done, state.abandoned)
            };
            if done {
                worker.changed();
                if abandoned {
                    worker.store.close_without_mark().await;
                }
                return;
            }
        }
        worker.state().busy = false;
        worker.changed();
        // A failed gap remains a pending item. Avoid an IO retry spin even
        // when further live events keep arriving.
        if failed {
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }
}

async fn write_loss(worker: &Worker, pending: &IdentifiedLoss) -> Result<(), String> {
    let gap = pending.loss.gap();
    for attempt in 0..ATTEMPTS {
        match worker.store.write_dropped_gap(&pending.id, &gap).await {
            Ok(()) => {
                worker.state().pending_loss = None;
                return Ok(());
            }
            Err(error) if attempt + 1 == ATTEMPTS => return Err(error.to_string()),
            Err(_) => tokio::time::sleep(RETRY_DELAY).await,
        }
    }
    unreachable!("ATTEMPTS is positive")
}

#[cfg(test)]
mod tests {
    use super::*;
    use banto_collect::ThresholdLevel;
    use banto_historian::events::{EventFilter, EventOrder, EventPeriod};
    use banto_tstore::{DataPlace, ManualClock};

    const T0: i64 = 1_797_552_000_000;

    fn threshold(time_ms: i64) -> CollectEvent {
        CollectEvent {
            ts_ms: time_ms,
            kind: EventKind::ThresholdEntered,
            connection_key: Some("c".into()),
            tag_key: Some("t".into()),
            level: Some(ThresholdLevel::H),
            value: Some(12.0),
            limit_value: Some(10.0),
            detail: Some("internal".into()),
        }
    }

    #[test]
    fn retry_retains_loss_id_and_payload_while_new_losses_accumulate() {
        let clock = ManualClock::new(T0, 0);
        let mut state = State {
            loss: Some(Loss::one(T0, &clock)),
            ..State::default()
        };
        let first = state.prepare_gap().unwrap().unwrap();
        // The attempt failed, possibly after commit. A new loss arrived.
        merge_loss(&mut state.loss, Loss::one(T0 + 1, &clock));
        let retried = state.prepare_gap().unwrap().unwrap();
        assert_eq!(retried.id, first.id);
        assert_eq!(retried.loss.gap(), first.loss.gap());
        // A successful retry clears only the frozen loss, not the new one.
        state.pending_loss = None;
        let next = state.prepare_gap().unwrap().unwrap();
        assert_ne!(next.id, first.id);
        assert_eq!(next.loss.from_ms, T0 + 1);
        assert_eq!(next.loss.count, 1);
    }

    #[tokio::test]
    async fn separate_overflows_at_same_timestamp_each_leave_a_gap() {
        let temp = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(T0, 0));
        let store = Arc::new(
            EventStore::open(&DataPlace::Path(temp.path().into()), clock.clone(), "test")
                .await
                .unwrap(),
        );
        let writer = EventWriter::spawn_with_capacity(store.clone(), clock, 0);
        let (live, _) = broadcast::channel(8);
        for _ in 0..2 {
            writer.submit(threshold(T0), &live);
            writer.drain().await.unwrap();
        }
        let rows = store
            .gaps_in_period(EventPeriod::default(), None)
            .await
            .unwrap();
        assert_eq!(rows.gaps.len(), 2);
        assert_ne!(rows.gaps[0].gap_id, rows.gaps[1].gap_id);
        assert!(rows.gaps.iter().all(|row| row.count == Some(1)));
        writer.finish().await.unwrap();
    }

    #[tokio::test]
    async fn bounded_queue_snapshots_names_and_records_overflow() {
        let temp = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(T0, 0));
        let store = Arc::new(
            EventStore::open(&DataPlace::Path(temp.path().into()), clock.clone(), "test")
                .await
                .unwrap(),
        );
        let writer = EventWriter::spawn_with_capacity(store.clone(), clock, 2);
        writer.set_names(EventNames {
            connections: HashMap::from([("c".into(), "Original connection".into())]),
            tags: HashMap::from([(
                "t".into(),
                TagName {
                    name: "Original tag".into(),
                    unit: Some("V".into()),
                },
            )]),
        });
        let (live, mut receiver) = broadcast::channel(8);
        writer.submit(threshold(T0 - 3), &live);
        writer.submit(threshold(T0 - 2), &live);
        assert!(receiver.try_recv().is_err());
        writer.submit(threshold(T0 - 1), &live);
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0 - 1);
        writer.set_names(EventNames::default());
        writer.drain().await.unwrap();
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0 - 3);
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0 - 2);
        let list = store
            .list_events(
                &EventFilter::default(),
                EventOrder::OldestFirst,
                0,
                10,
                None,
            )
            .await
            .unwrap();
        assert_eq!(list.total_count, 2);
        for row in &list.events {
            assert_eq!(row.category, EventCategory::Threshold);
            assert_eq!(row.tag_name.as_deref(), Some("Original tag"));
            assert_eq!(row.connection_name.as_deref(), Some("Original connection"));
            assert_eq!(row.unit.as_deref(), Some("V"));
            assert_eq!(row.text, None);
        }
        assert!(list.events[0].seq < list.events[1].seq);
        assert_ne!(
            list.events[0].producer_event_id,
            list.events[1].producer_event_id
        );
        let gaps = store
            .gaps_in_period(EventPeriod::default(), None)
            .await
            .unwrap();
        assert_eq!(gaps.gaps.len(), 1);
        assert_eq!(gaps.gaps[0].reason, GapReason::Dropped);
        assert_eq!(gaps.gaps[0].time_ms, Some((T0 - 1, T0 - 1)));
        assert_eq!(gaps.gaps[0].count, Some(1));
        writer.finish().await.unwrap();
    }

    #[tokio::test]
    async fn failed_gap_does_not_close_run_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let place = DataPlace::Path(temp.path().into());
        let clock = Arc::new(ManualClock::new(T0, 0));
        let store = Arc::new(
            EventStore::open(&place, clock.clone(), "test")
                .await
                .unwrap(),
        );
        let writer = EventWriter::spawn_with_capacity(store.clone(), clock.clone(), 1);
        let (live, mut receiver) = broadcast::channel(8);
        writer.submit(threshold(T0), &live);
        writer.submit(threshold(T0 + 1), &live);
        // Forbid all IO while keeping the run's clean-end marker unset.
        store.close_without_mark().await;
        assert!(writer.finish().await.is_err());
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0 + 1);
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0);
        let reopened = EventStore::open(&place, clock, "test").await.unwrap();
        let rows = reopened
            .list_events(
                &EventFilter::default(),
                EventOrder::OldestFirst,
                0,
                10,
                None,
            )
            .await
            .unwrap();
        assert!(rows.events.iter().any(|row| row.kind == "abnormal_end"));
        reopened.close().await.unwrap();
    }

    const CRASH_TEST_DAY_MS: i64 = 86_400_000;

    // Invoked in an isolated subprocess so killing it cannot terminate the test runner.
    #[tokio::test]
    async fn child_with_blocked_event_writer() {
        use banto_historian::events::{EVENTS_DB_FILE, EVENTS_DIR};
        use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};

        let Some(root) = std::env::var_os("CHRONOGAZER_EVENT_WRITER_KILL_TEST_ROOT") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let clock = Arc::new(ManualClock::new(T0, 0));
        let store = Arc::new(
            EventStore::open(&DataPlace::Path(root.clone()), clock.clone(), "test")
                .await
                .unwrap(),
        );
        let writer = EventWriter::spawn_with_capacity(store.clone(), clock.clone(), 2);
        let (live, mut receiver) = broadcast::channel(8);
        writer.submit(threshold(T0), &live);
        writer.drain().await.unwrap();
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0);
        store.mark_alive(Some(T0)).await.unwrap();

        // An independent SQLite connection holds a write lock, just as a temporarily
        // unavailable store would. Neither the real clock nor a real data root is touched.
        let mut blocker = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(root.join(EVENTS_DIR).join(EVENTS_DB_FILE)),
        )
        .await
        .unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut blocker)
            .await
            .unwrap();
        clock.set_now_ms(T0 + 1);
        writer.submit(threshold(T0 + 1), &live);
        writer.submit(threshold(T0 + 2), &live);
        writer.submit(threshold(T0 + 3), &live);
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0 + 3);
        clock.set_now_ms(T0 + CRASH_TEST_DAY_MS);
        writer.submit(threshold(T0 + CRASH_TEST_DAY_MS), &live);
        assert_eq!(receiver.try_recv().unwrap().ts_ms, T0 + CRASH_TEST_DAY_MS);

        assert!(
            tokio::time::timeout(Duration::from_millis(100), writer.drain())
                .await
                .is_err()
        );
        assert!(!writer.worker.state().is_empty());
        std::fs::write(root.join("ready"), b"").unwrap();
        // Keep the lock and writer alive until the parent kills this process.
        tokio::time::sleep(Duration::from_secs(60)).await;
        drop(blocker);
    }

    #[tokio::test]
    async fn blocked_writer_killed_across_midnight_reports_unknown_previous_day() {
        let temp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "historian::event_writer::tests::child_with_blocked_event_writer",
            ])
            .env("CHRONOGAZER_EVENT_WRITER_KILL_TEST_ROOT", temp.path())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ready = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if temp.path().join("ready").exists() {
                    return true;
                }
                if child.try_wait().unwrap().is_some() {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or(false);
        let killed = child.kill();
        let status = child.wait().unwrap();
        assert!(ready, "child could not establish blocked writes");
        killed.unwrap();
        assert!(!status.success());

        let reopen_ms = T0 + CRASH_TEST_DAY_MS;
        let place = DataPlace::Path(temp.path().into());
        let clock = Arc::new(ManualClock::new(reopen_ms, 0));
        let store = EventStore::open(&place, clock.clone(), "test")
            .await
            .unwrap();
        let period = EventPeriod {
            from_ms: Some(T0 + 1),
            to_ms: Some(reopen_ms - 1),
        };
        let gaps = store
            .gaps_in_period(period, Some(LOCAL_PRODUCER))
            .await
            .unwrap();
        assert_eq!(gaps.gaps.len(), 1);
        let gap = &gaps.gaps[0];
        assert_eq!(gap.reason, GapReason::Unobserved);
        assert_eq!(gap.time_ms, Some((T0, reopen_ms)));
        assert_eq!(gap.count, None);
        assert_eq!(gap.first_day.to_yyyymmdd(), "20261218");
        assert_eq!(gap.last_day.to_yyyymmdd(), "20261219");
        let list = store
            .list_events(
                &EventFilter {
                    period,
                    ..Default::default()
                },
                EventOrder::OldestFirst,
                0,
                10,
                None,
            )
            .await
            .unwrap();
        assert_eq!(list.total_count, 0);
        assert!(list.events.is_empty());
        assert!(list.gap_in_period, "empty day must be reported as unknown");
        let all = store
            .list_events(
                &EventFilter::default(),
                EventOrder::OldestFirst,
                0,
                10,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            all.events
                .iter()
                .filter(|row| row.kind == "threshold_entered")
                .count(),
            1
        );
        assert_eq!(
            all.events
                .iter()
                .filter(|row| row.kind == "abnormal_end")
                .count(),
            1
        );
        store.close().await.unwrap();
        let store = EventStore::open(&place, clock, "test").await.unwrap();
        let all = store
            .list_events(
                &EventFilter::default(),
                EventOrder::OldestFirst,
                0,
                10,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            all.events
                .iter()
                .filter(|row| row.kind == "abnormal_end")
                .count(),
            1
        );
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_writer_drains_then_releases_store_without_clean_mark() {
        let temp = tempfile::tempdir().unwrap();
        let place = DataPlace::Path(temp.path().into());
        let clock = Arc::new(ManualClock::new(T0, 0));
        let store = Arc::new(
            EventStore::open(&place, clock.clone(), "test")
                .await
                .unwrap(),
        );
        let writer = EventWriter::spawn(store.clone(), clock.clone());
        let (live, mut receiver) = broadcast::channel(8);
        writer.submit(threshold(T0), &live);
        drop(writer);
        let event = tokio::time::timeout(Duration::from_secs(3), receiver.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.ts_ms, T0);
        let reopened = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(reopened) = EventStore::open(&place, clock.clone(), "test").await {
                    break reopened;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let rows = reopened
            .list_events(
                &EventFilter::default(),
                EventOrder::OldestFirst,
                0,
                10,
                None,
            )
            .await
            .unwrap();
        assert!(rows
            .events
            .iter()
            .any(|row| row.kind == "threshold_entered"));
        assert!(rows.events.iter().any(|row| row.kind == "abnormal_end"));
        reopened.close().await.unwrap();
    }
}
