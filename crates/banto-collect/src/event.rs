//! Collection events (recorder-requirements.md §3.5) and their two-output
//! delivery ([`EventSink`]): a live `tokio::sync::broadcast` channel for the
//! UI and a durable `collect_events` row for the later Events screen.
//!
//! Emitting never waits for storage (2026-12-29,
//! docs/crates/banto-collect-save-queue-design.md §9): the event goes into a
//! queue and a background task inserts it, then broadcasts it (`event_queue.rs`
//! has the promises on order, retries and losses). Only
//! `collection_started`/`collection_stopped` wait until they are saved, at most
//! [`LIFECYCLE_SAVE_WAIT`].
//!
//! ## Why threshold events are pure state-change edges, nothing more
//!
//! [`EventSink`] emits `threshold_entered`/`threshold_cleared` only when a
//! tag's classified level actually changes (the edge detection lives in
//! `task.rs`), comparing the *scaled* value against fixed H/HH/L/LL limits.
//! There is deliberately no deadband, on-delay, or ACK/latch state here:
//! alarm state-transition management (ACK, shelving, escalation) is
//! explicitly out of scope for v1 (recorder-requirements.md §7, plan.md §4's
//! "スコープの護り") - this crate records that a limit was crossed and that
//! it later cleared, and stops there. Anything richer belongs to a future
//! alarm-management layer, not the recorder's collection engine.

use serde::Serialize;
use sqlx::SqlitePool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

use crate::event_queue::EventQueue;

/// Default live-channel capacity. `broadcast` drops the oldest buffered
/// event for a slow receiver once this many are outstanding (the receiver
/// observes a `RecvError::Lagged`) - fine for a live UI feed, which only
/// needs "roughly the recent events" and always has the durable
/// `collect_events` table as the complete record. Generous enough that a
/// normally-responsive UI never lags.
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 1024;

/// How long starting and stopping a collector wait for their own event, and
/// everything emitted before it, to be saved. Below SQLite's `busy_timeout`
/// (5 s): banto-hub's shell has 5 s in all for its cleanup at OS shutdown, and
/// waits at most 3 s for its database pool to close.
pub const LIFECYCLE_SAVE_WAIT: Duration = Duration::from_secs(3);

/// The kind of a [`CollectEvent`]. Serialized to the snake_case string form
/// stored in `collect_events.kind` and sent over the wire to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// The collector started (emitted once by [`crate::Collector::start`]).
    CollectionStarted,
    /// The collector stopped (emitted once by [`crate::Collector::stop`]).
    CollectionStopped,
    /// A connection established its socket for the first time.
    PlcConnected,
    /// A connection that was last known to be working failed a read
    /// (`detail` carries the reason). Episode-edge: a read that fails while
    /// the connection has not yet been confirmed working again emits nothing,
    /// because the outage already on record simply continues (#344).
    PlcDisconnected,
    /// A connection is working again after a [`EventKind::PlcDisconnected`]
    /// (recorder-requirements.md §3.1: "復旧後に自動再接続").
    ///
    /// **Anchored to the first successful `read_batch` after the disconnect,
    /// not to a successful `connect()` (#344, 2026-09-15)** - i.e. it means
    /// "reading works again", and its `ts_ms` is the `ptime_ms` of the tick
    /// that proved it. Emitting it at connect time instead made this event
    /// meaningless for a client reading through a shared session, where a
    /// `connect()` can succeed against a session that is no longer usable;
    /// see `task.rs`'s module doc ("What `plc_reconnected` means") for the
    /// full derivation and the ≈13,000-rows/hour flap it produced in
    /// banto-hub.
    PlcReconnected,
    /// A tag's scaled value crossed into a threshold band (`level`/`value`
    /// set).
    ThresholdEntered,
    /// A tag's scaled value left a threshold band (`level` = the band it
    /// left, `value` = the reading that cleared it).
    ThresholdCleared,
    /// H4 (2026-08-08 オーナー決定, docs/improvement-plan.md): a connection
    /// saw the collection PC's wall clock more than 1 s below the highest
    /// value it had seen so far - it was moved backwards (NTP sync, manual
    /// correction). A smaller step back is waited out and not reported
    /// (2026-12-25 オーナー決定). Episode-edge, like `threshold_entered`:
    /// emitted once when the regression is first observed, not on every
    /// subsequent regressed tick (`detail` carries the before/after ms, and
    /// `ts_ms` is the clock value itself). See
    /// `schedule::ClockRegressionTracker`.
    ClockRegressionEntered,
    /// The companion edge to [`EventKind::ClockRegressionEntered`]: this
    /// connection's clock climbed back to (or past) the high-water mark
    /// recorded before the regression - emitted once.
    ClockRegressionCleared,
    /// H4: `banto_tstore::TsWriter::append` started failing for one of this
    /// connection's groups - emitted once when a failure streak begins, not
    /// on every failed tick (`detail` names the group and carries the
    /// underlying error). Storage/append failures used to be silently
    /// swallowed (`let _ = writer.append(...)` in `task.rs`); this and
    /// [`EventKind::AppendFailureCleared`] are what replaced that silence
    /// with a recorded anomaly. Collection itself never stops on this - see
    /// `task.rs`'s module doc.
    AppendFailureEntered,
    /// The companion edge to [`EventKind::AppendFailureEntered`]: an append
    /// for this connection/group succeeded again after one or more failures -
    /// emitted once (`detail` carries how many consecutive appends failed).
    AppendFailureCleared,
    /// A group's read started later than half its period or 500 ms, whichever
    /// is shorter (2026-12-25 オーナー決定,
    /// docs/crates/banto-collect-clock-grid-design.md §4). The row carries the
    /// tick, so this is where the lateness shows. Emitted once when an episode
    /// begins (`ts_ms` is the late tick, `detail` names the group and the ms).
    CollectionLateEntered,
    /// The companion edge to [`EventKind::CollectionLateEntered`]: a minute
    /// passed without another late read, or collection stopped. `detail`
    /// carries how many reads were late, the latest one, and how many ticks
    /// were skipped.
    CollectionLateCleared,
    /// Rows started being dropped, i.e. they will be missing from the records
    /// (2026-12-28 オーナー決定, docs/crates/banto-collect-save-queue-design.md
    /// §3.1・§3.3): too many rows were waiting to be saved, or the final write
    /// of a data file failed. Collector-wide, emitted once per episode;
    /// `detail` says why.
    SaveDroppedEntered,
    /// The companion edge to [`EventKind::SaveDroppedEntered`]: everything that
    /// was waiting has been handed over again, or the data file was closed.
    /// `detail` carries how many rows were dropped.
    SaveDroppedCleared,
    /// Saving values takes too long (2026-12-28 オーナー決定,
    /// docs/crates/banto-collect-save-queue-design.md §4): more than 1.5 s from
    /// queueing a row until the writer was done with it, or not done yet after
    /// that long. No row is missing because of it. Collector-wide, emitted once
    /// per episode; `detail` carries the wait and the rows not saved yet.
    SaveLateEntered,
    /// The companion edge to [`EventKind::SaveLateEntered`]: a minute passed
    /// without another late row, or collection stopped. `detail` carries the
    /// longest wait, the most rows not saved yet, and how many were dropped.
    SaveLateCleared,
    /// Events could not be saved and are missing from `collect_events`
    /// (2026-12-29, docs/crates/banto-collect-save-queue-design.md §9). One row
    /// for the whole gap, inserted once saving works again: `detail` carries
    /// how many and from when to when, `ts_ms` is the last of them. Only in the
    /// table, never on the live channel (which did carry the events), and never
    /// submitted to an [`EventDestination`], which records its own gaps.
    EventsDropped,
}

impl EventKind {
    /// The exact string persisted in `collect_events.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::CollectionStarted => "collection_started",
            EventKind::CollectionStopped => "collection_stopped",
            EventKind::PlcConnected => "plc_connected",
            EventKind::PlcDisconnected => "plc_disconnected",
            EventKind::PlcReconnected => "plc_reconnected",
            EventKind::ThresholdEntered => "threshold_entered",
            EventKind::ThresholdCleared => "threshold_cleared",
            EventKind::ClockRegressionEntered => "clock_regression_entered",
            EventKind::ClockRegressionCleared => "clock_regression_cleared",
            EventKind::AppendFailureEntered => "append_failure_entered",
            EventKind::AppendFailureCleared => "append_failure_cleared",
            EventKind::CollectionLateEntered => "collection_late_entered",
            EventKind::CollectionLateCleared => "collection_late_cleared",
            EventKind::SaveDroppedEntered => "save_dropped_entered",
            EventKind::SaveDroppedCleared => "save_dropped_cleared",
            EventKind::SaveLateEntered => "save_late_entered",
            EventKind::SaveLateCleared => "save_late_cleared",
            EventKind::EventsDropped => "events_dropped",
        }
    }
}

/// A threshold band (recorder-requirements.md §3.2: "タグ毎に H/HH/L/LL").
/// Ordered low-to-high only as a label; the comparison logic lives in
/// `task.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThresholdLevel {
    /// Low-low (value <= LL limit).
    Ll,
    /// Low (value <= L limit).
    L,
    /// High (value >= H limit).
    H,
    /// High-high (value >= HH limit).
    Hh,
}

impl ThresholdLevel {
    /// The exact string persisted in `collect_events.level`.
    pub fn as_str(self) -> &'static str {
        match self {
            ThresholdLevel::Ll => "LL",
            ThresholdLevel::L => "L",
            ThresholdLevel::H => "H",
            ThresholdLevel::Hh => "HH",
        }
    }
}

/// One collection event. Cloned into every live subscriber (hence
/// `#[derive(Clone)]`) and rendered into one `collect_events` row.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectEvent {
    /// UTC epoch milliseconds (the collection PC's clock).
    pub ts_ms: i64,
    pub kind: EventKind,
    /// The connection this concerns (`None` for collector-wide events).
    pub connection_key: Option<String>,
    /// The tag this concerns (`Some` only for `threshold_*`).
    pub tag_key: Option<String>,
    /// The threshold band (`Some` only for `threshold_*`).
    pub level: Option<ThresholdLevel>,
    /// The scaled value involved (`Some` only for `threshold_*`).
    pub value: Option<f64>,
    /// The limit the judgement was made against - the `level` band's own
    /// H/HH/L/LL value at the time (`Some` only for `threshold_*`; for
    /// `threshold_cleared`, the limit of the band that was left). #532
    /// (2026-10-08 owner decision): thresholds are a user-side setting that
    /// can be edited later, so the alarm record keeps the value it was judged
    /// by rather than leaving readers to look up today's setting.
    pub limit_value: Option<f64>,
    /// Free-text detail (e.g. a disconnect reason).
    pub detail: Option<String>,
}

impl CollectEvent {
    /// A collector-wide event with no connection/tag/level/value.
    pub(crate) fn lifecycle(ts_ms: i64, kind: EventKind) -> Self {
        Self {
            ts_ms,
            kind,
            connection_key: None,
            tag_key: None,
            level: None,
            value: None,
            limit_value: None,
            detail: None,
        }
    }

    /// A collector-wide event with a `detail` (`save_dropped_*`,
    /// `save_late_*`, `events_dropped`).
    pub(crate) fn collector(ts_ms: i64, kind: EventKind, detail: String) -> Self {
        Self {
            detail: Some(detail),
            ..Self::lifecycle(ts_ms, kind)
        }
    }

    /// A connection-scoped event (`plc_*`, and the `clock_regression_*`,
    /// `append_failure_*` and `collection_late_*` edges), with an optional
    /// `detail`.
    pub(crate) fn connection(
        ts_ms: i64,
        kind: EventKind,
        connection_key: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            ts_ms,
            kind,
            connection_key: Some(connection_key.into()),
            tag_key: None,
            level: None,
            value: None,
            limit_value: None,
            detail,
        }
    }

    /// A threshold-edge event for one tag. `limit_value` is the `level`
    /// band's limit the reading was judged against (#532).
    pub(crate) fn threshold(
        ts_ms: i64,
        kind: EventKind,
        connection_key: impl Into<String>,
        tag_key: impl Into<String>,
        level: ThresholdLevel,
        value: f64,
        limit_value: Option<f64>,
    ) -> Self {
        Self {
            ts_ms,
            kind,
            connection_key: Some(connection_key.into()),
            tag_key: Some(tag_key.into()),
            level: Some(level),
            value: Some(value),
            limit_value,
            detail: None,
        }
    }
}

/// An application-provided destination for collected events.
///
/// Submission must return without waiting for storage or queue capacity. The
/// destination is responsible for sending the event to `live` after committing
/// it, or after a terminal failure. It can clone `live` to retain it for a
/// background writer. It must still publish dropped events so that an unavailable
/// store does not silence the live feed.
pub trait EventDestination: Send + Sync {
    fn submit(&self, event: CollectEvent, live: &broadcast::Sender<CollectEvent>);
}

#[derive(Clone)]
enum Persistence {
    Sqlite(Arc<EventQueue>),
    Destination(Arc<dyn EventDestination>),
}

/// The event delivery seam handed to [`crate::Collector::start`]. Cloneable
/// so every per-connection task holds its own handle; once the last clone is
/// gone, what is still queued is saved and the background task ends. Build
/// one with [`EventSink::new`], subscribe live consumers with
/// [`EventSink::subscribe`].
#[derive(Clone)]
pub struct EventSink {
    tx: broadcast::Sender<CollectEvent>,
    persistence: Persistence,
}

impl EventSink {
    /// Create a sink persisting to `pool` (the app's shared database - the
    /// same one [`crate::build_config`] read the registry from and
    /// [`crate::migrate`] created `collect_events` in) with the default live
    /// channel capacity.
    pub fn new(pool: SqlitePool) -> Self {
        Self::with_capacity(pool, DEFAULT_EVENT_CHANNEL_CAPACITY)
    }

    /// As [`EventSink::new`] but with an explicit broadcast buffer capacity.
    pub fn with_capacity(pool: SqlitePool, capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity);
        Self {
            persistence: Persistence::Sqlite(Arc::new(EventQueue::new(pool, tx.clone()))),
            tx,
        }
    }

    /// Create a sink whose destination owns persistence and live publication.
    pub fn with_destination(destination: Arc<dyn EventDestination>) -> Self {
        let (tx, _rx) = broadcast::channel(DEFAULT_EVENT_CHANNEL_CAPACITY);
        Self {
            tx,
            persistence: Persistence::Destination(destination),
        }
    }

    /// Subscribe a live consumer. Each receiver sees every event emitted
    /// after it subscribed (a `broadcast` receiver does not replay history -
    /// the configured durable destination is where past events live).
    pub fn subscribe(&self) -> broadcast::Receiver<CollectEvent> {
        self.tx.subscribe()
    }

    /// Emit one event to the configured destination, without waiting for it to
    /// be saved.
    ///
    /// Neither output can stop collection (recorder-requirements.md §3.5's
    /// "発行失敗（broadcast の受信者ゼロ等）は収集を止めない"), and not being
    /// `async` this cannot hold up a read either. A custom destination is
    /// responsible for broadcasting after committing or terminal failure.
    pub(crate) fn emit(&self, event: CollectEvent) {
        match &self.persistence {
            Persistence::Sqlite(queue) => queue.push(event),
            Persistence::Destination(destination) => destination.submit(event, &self.tx),
        }
    }

    /// [`Self::emit`], then wait until the event is saved
    /// ([`Self::wait_saved`], at most [`LIFECYCLE_SAVE_WAIT`]).
    pub(crate) async fn emit_and_wait(&self, event: CollectEvent) {
        let kind = event.kind;
        self.emit(event);
        if !self.wait_saved(LIFECYCLE_SAVE_WAIT).await {
            eprintln!(
                "banto-collect: 出来事 {} の保存が {} 秒で終わらないため、待たずに先へ進みます（保存は続けます）",
                kind.as_str(),
                LIFECYCLE_SAVE_WAIT.as_secs()
            );
        }
    }

    /// Wait until every event emitted so far is in `collect_events` (or was
    /// given up, see `event_queue.rs`), at most `limit`. Returns `false` if the
    /// limit came first; saving goes on. A custom destination has its own way
    /// to wait: this returns `true` at once.
    pub async fn wait_saved(&self, limit: Duration) -> bool {
        match &self.persistence {
            Persistence::Sqlite(queue) => queue.wait_settled(limit).await,
            Persistence::Destination(_) => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    struct QueuedDestination {
        queue: mpsc::UnboundedSender<(CollectEvent, broadcast::Sender<CollectEvent>)>,
    }

    impl EventDestination for QueuedDestination {
        fn submit(&self, event: CollectEvent, live: &broadcast::Sender<CollectEvent>) {
            self.queue.send((event, live.clone())).unwrap();
        }
    }

    #[tokio::test]
    async fn injected_destination_controls_deferred_publication() {
        let (queue, mut pending) = mpsc::unbounded_channel();
        let sink = EventSink::with_destination(Arc::new(QueuedDestination { queue }));
        let mut live = sink.subscribe();
        let event = CollectEvent::lifecycle(123, EventKind::CollectionStarted);

        // The collector completes submission even if the destination has not
        // persisted anything. Only the background writer publishes the event.
        sink.clone().emit(event.clone());
        assert!(matches!(
            live.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        let (queued, publisher) = pending.try_recv().unwrap();
        assert_eq!(queued, event);
        publisher.send(queued).unwrap();
        assert_eq!(live.try_recv().unwrap(), event);
        assert!(matches!(
            live.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }
}
