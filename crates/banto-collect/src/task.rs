//! The per-connection collection loop - one `tokio` task per PLC connection
//! (recorder-requirements.md §3.1, plan.md §5's I3b design), the crate's
//! central concurrency decision.
//!
//! ## Why one task per connection, with an in-task scheduler
//!
//! A single connection's socket must never be read by two `read_batch` calls
//! at once. Rather than a sub-task per group feeding an mpsc to a socket-owner
//! task, this uses the simpler shape the design permitted: **one task owns the
//! one client and services every group on that connection sequentially**. The
//! groups' independent periods are multiplexed by [`crate::schedule::ClockGrid`]
//! instead of N `tokio::time::Interval`s + a dynamic `select!`.
//!
//! ## Reads happen on the clock's ticks (owner decision 2026-12-25)
//!
//! docs/crates/banto-collect-clock-grid-design.md. A group is read on the
//! multiples of its period on the collection PC's wall clock, and its row
//! carries exactly that tick (`08:02:06.000`), not the moment the read
//! started. The clocks are read again **right before each group**
//! ([`GroupTimer::take_due`]): when an earlier group's read runs into the
//! next tick, the later group is recorded as the current tick, not as the old
//! one. A tick nobody got to is simply absent (never caught up on by firing
//! twice back-to-back) - the correct record-of-fact for a recorder
//! (recorder-requirements.md §3.1: a missed sample is a gap, not something to
//! back-fill with a burst).
//!
//! Because the row no longer shows how late a read started, the lateness is
//! kept elsewhere: `collection_late_entered` / `collection_late_cleared`
//! episode edges, and the per-group counters behind
//! [`crate::Collector::timing`]. It is measured on the monotonic clock, so
//! setting the PC's clock is never lateness.
//!
//! The first read of a task is at the first tick after it starts, so nothing
//! is recorded at the moment of starting itself. A wait is at most 1 s, so a
//! changed wall clock is noticed soon even by a 60 s group.
//!
//! Because everything runs in one task with one `await` in flight at a time,
//! single-socket exclusivity is structural, not enforced by a lock.
//!
//! ## Ticks never stop, even while disconnected
//!
//! The scheduler keeps firing on every group's ticks regardless of
//! connection state. When the connection is down (or a reconnect is in
//! flight), a fired group appends an all-NULL row and marks its tags Bad
//! (recorder-requirements.md §3.1: "PLC 断で Bad を記録し続け" - the gap is an
//! explicit row of NULLs, present in the timeline, not a hole). Reconnection
//! runs in a *spawned* sub-task (so a slow `connect()` cannot stall the
//! scheduler) with exponential backoff (1s, 2s, 4s ... capped at 30s),
//! reset to immediate on a fresh drop and on any success.
//!
//! ## What `plc_reconnected` means (#344, 2026-09-15)
//!
//! The connection events this task emits are **episode edges**, not per-tick
//! records, and `plc_reconnected` in particular means *"reading works
//! again"* - not *"`connect()` returned `Ok`"*. Concretely:
//!
//! - `plc_connected` - emitted once, when the very first `connect()` of this
//!   task's lifetime succeeds. Unchanged.
//! - `plc_disconnected` - emitted when a `read_batch` fails **while this
//!   connection was last known to be working**. A read that fails while the
//!   connection has not yet been confirmed working again emits nothing: the
//!   outage that is already on record simply continues.
//! - `plc_reconnected` - emitted on the **first `read_batch` that succeeds
//!   after a `plc_disconnected`**, carrying that tick's time. A
//!   successful `connect()` only *arms* it (`pending_reconnect_event`).
//!
//! That indirection exists because a successful `connect()` is a claim about
//! the transport, and for a client whose transport is a *shared session* it
//! can be a stale one. [`crate::BrokerReadClient`] (the one production client
//! since R2b-3a-3) reads through a session owned by a separate `banto-broker`
//! task; its `connect()` answers from that task's status watch, which can legitimately still say `Connected` for the
//! brief moment between a session failing and the broker task noticing. Under
//! the previous rule ("emit `plc_reconnected` the moment `connect()`
//! succeeds") that window produced a `plc_reconnected`/`plc_disconnected`
//! pair that described nothing real - and before #344 fixed that adapter's
//! `connect()` as well, the window was permanent: one bogus pair *per
//! connection per collection period*, ≈13,000 rows/hour at 1 s over two
//! connections, drowning the genuine edges in `collect_events` and bloating
//! the table through a multi-hour outage.
//!
//! Anchoring the edge to an actual successful read closes that window for
//! every client, shared-session or not: the next tick reads immediately
//! after a successful connect anyway, so the event simply lands one tick
//! later with a `ptime_ms` that is now provably backed by data.
//!
//! **R2b-3a-3 (ChronoGazer on the broker)**: until then ChronoGazer read
//! through direct `ModbusTcpClient`/`SlmpClient`s whose `connect()` dialed a
//! socket of their own. Through the broker the same rule holds, with two
//! shifts in timing: a reconnect is noticed when the broker's session is back
//! (its own backoff, 1 s → 30 s) plus up to one collection period, and a
//! session that blips and recovers within [`crate::BROKER_RECONNECT_GRACE`]
//! between two reads is not an outage at all (no event pair).
//!
//! ## H4 (owner decision 2026-08-08): clock regression and append failure are
//! ## recorded anomalies, not silence
//!
//! Two things this task used to let pass without a trace now both surface as
//! [`crate::event::EventKind`] episode-edge events (docs/improvement-plan.md
//! H4) - never per tick, only on the state transition, mirroring the
//! `threshold_entered`/`threshold_cleared` edge-only pattern this file
//! already uses for tag thresholds (`classify_threshold`/`record_group`
//! below):
//!
//! - **Clock regression.** [`ClockRegressionTracker`] remembers the highest
//!   wall clock value a connection's task has seen; a value more than 1 s
//!   below it means the collection PC's clock was moved backwards (NTP sync,
//!   manual correction). The clock is always trusted: the ticks are chosen
//!   anew from the new time and `banto-tstore`'s upsert (owner decision
//!   2026-08-08, docs/improvement-plan.md H4, `banto_tstore::writer`'s module
//!   doc) lets the newest write win when a tick is recorded a second time.
//!   This crate does *not* clamp the time to be monotonic; it only makes the
//!   fact that it regressed observable. A step back of 1 s or less is waited
//!   out instead: no overwrite, no event (owner decision 2026-12-25).
//! - **Append failure.** [`AppendHealth`] tracks, per group, whether
//!   `TsWriter::append` is currently in a failing streak. What used to be
//!   `let _ = writer.append(...).await;` (failure silently swallowed) is now
//!   `eprintln!` on every failure (operator-visible in logs immediately) plus
//!   an event on the two edges (failing streak started / recovered). The
//!   24/365 design is unchanged: a storage failure still never stops the tick
//!   loop, it is just no longer silent. This includes `banto-tstore`'s #424
//!   rejection (`TstoreError::PtimeOutsideFileDate`, owner decision
//!   2026-09-24): if the wall clock jumps by about a day between taking a
//!   tick and the `append`, that one sample would land in a
//!   file a query covering its time could miss, so it is dropped (not retried) and
//!   reported through this same failure path; the next tick comes from the
//!   jumped clock and is written normally.
//!
//! ## External connections (#383 段階3 P3)
//!
//! A `"push"` connection has no socket: [`run_external_connection`] runs the
//! **same** scheduler ([`GroupTimer`]), the same clock-regression, lateness
//! and append-failure trackers, and the same row/cache/threshold step
//! (`record_ticks`) as [`run_connection`] - only the source of a tick's values
//! differs. On every wake in which a group is due it takes
//! a [`crate::external::ExternalSource::snapshot`] (synchronous and
//! lock-light, never the network), takes a new one within the same wake only
//! when a later group is due for a newer tick (an earlier group's storage ran
//! into it), turns the link state into
//! `plc_connected` / `plc_disconnected` / `plc_reconnected` edges
//! ([`crate::external::LinkTracker`], the #344 rule) and the per-tag
//! readings into cache + row values ([`crate::external::classify_external`]).
//! A Live + good value is recorded on **every** tick however long the source
//! has been silent about it (on-change delivery, H4). See `crate::external`'s
//! module doc for the mapping table.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use banto_driver_api::{FatalError, ItemError, ReadQuality, Reading, Value};
use banto_tags::scale_raw;
use banto_tstore::{Clock, TsWriter};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::client::{ClientFactory, CollectClient, ReadBatchDetailed};
use crate::config::{ConnectionPlan, GroupPlan};
use crate::current::{CurrentUpdate, CurrentValuesHandle, Quality};
use crate::event::{CollectEvent, EventKind, EventSink, ThresholdLevel};
use crate::external::{
    classify_external, ExternalLink, ExternalSnapshot, ExternalSource, LinkEdge, LinkTracker,
};
use crate::schedule::{
    ClockGrid, ClockRegressionTracker, ClockTransition, DueTick, GroupTiming, LatenessSummary,
    LatenessTracker,
};

/// Reconnect backoff bounds (recorder-requirements.md §3.1: "失敗時バックオフ
/// 1s→2s→...上限30s、成功でリセット"). Parameterized so tests can shrink the
/// timings (design: "バックオフはテスト用に短縮可能なパラメータ化").
#[derive(Debug, Clone, Copy)]
pub struct BackoffConfig {
    pub base: Duration,
    pub max: Duration,
}

impl Default for BackoffConfig {
    fn default() -> Self {
        Self {
            base: Duration::from_secs(1),
            max: Duration::from_secs(30),
        }
    }
}

/// Backoff delay before connect attempt number `attempt` (1-based). Attempt 0
/// is immediate (the very first startup attempt, and the first retry right
/// after a fresh drop): `base * 2^(attempt-1)`, saturating and capped at
/// `max`. So attempt 1 -> `base`, 2 -> `2*base`, 3 -> `4*base`, ... -> `max`.
pub(crate) fn backoff_delay(attempt: u32, cfg: BackoffConfig) -> Duration {
    if attempt == 0 {
        return Duration::ZERO;
    }
    let factor = 1u64.checked_shl(attempt - 1).unwrap_or(u64::MAX);
    let ms = (cfg.base.as_millis() as u64).saturating_mul(factor);
    Duration::from_millis(ms).min(cfg.max)
}

/// Per-connection status (recorder-requirements.md §5's health display,
/// design: "Connected / Reconnecting{attempt} / Stopped"). `attempt` is the
/// number of the connect attempt currently in flight or scheduled (starts at
/// 1 for the initial connect).
///
/// An **external** (`"push"`) connection has no connect attempts of its own to
/// count - the subscription behind it reconnects itself and the loop only
/// samples its state each tick - so it reports
/// `Reconnecting { attempt: `[`EXTERNAL_RECONNECT_ATTEMPT`]` }` (= 0, "no
/// count") while the link is not Live; a display must not print a number
/// for 0 (#383 P5: it used to read "reconnecting, attempt 1" forever).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Connected,
    Reconnecting { attempt: u32 },
    Stopped,
}

/// The `attempt` an external connection reports while its link is not Live:
/// 0 = there is no attempt counter (PLC connections count from 1). See
/// [`ConnectionStatus`].
pub const EXTERNAL_RECONNECT_ATTEMPT: u32 = 0;

/// Shared status map: each connection task writes its own key; `Collector`
/// reads the whole map. `std::sync::RwLock` for the same reason as the
/// current-value cache (short, non-async critical sections; sync readers).
pub(crate) type StatusMap = Arc<RwLock<HashMap<String, ConnectionStatus>>>;

/// Drop every status entry whose key is not in `keys` - the [`StatusMap`]
/// twin of [`crate::current::CurrentValuesHandle::retain`] (T7-1,
/// docs/hub/tag-server-design.md §4.3: a connection removed by
/// [`crate::collector::Collector::apply_config`] must not leave a stale
/// `Stopped`/`Reconnecting` entry behind forever).
pub(crate) fn retain_status(status: &StatusMap, keys: &HashSet<String>) {
    status
        .write()
        .expect("status map lock poisoned")
        .retain(|k, _| keys.contains(k));
}

/// Every collected group's punctuality, by group key (unique across the
/// config; a group belongs to one connection). Same lock choice as
/// [`StatusMap`].
pub(crate) type TimingMap = Arc<RwLock<HashMap<String, GroupTiming>>>;

/// Start counting `plan`'s groups from zero - called before the connection's
/// task is spawned, so a replaced connection never adds to its old numbers.
pub(crate) fn reset_timing(timing: &TimingMap, plan: &ConnectionPlan) {
    let mut map = timing.write().expect("timing map lock poisoned");
    for group in &plan.groups {
        let fresh = GroupTiming {
            connection_key: plan.key.clone(),
            period_ms: u64::from(group.period_ms),
            ..GroupTiming::default()
        };
        map.insert(group.key.clone(), fresh);
    }
}

/// Drop every timing entry whose group is not in `keys` (cf.
/// [`retain_status`]).
pub(crate) fn retain_timing(timing: &TimingMap, keys: &HashSet<String>) {
    timing
        .write()
        .expect("timing map lock poisoned")
        .retain(|k, _| keys.contains(k));
}

/// Everything one connection task shares with the rest of the engine.
pub(crate) struct TaskContext {
    /// The *current* writer, read fresh on every append via `borrow().clone()`
    /// rather than held for the task's lifetime (T7-1, docs/hub/tag-server-design.md
    /// §4.3): [`crate::collector::Collector::apply_config`] can rotate the
    /// writer (a config change that alters the collected tag/group set - and
    /// therefore the frozen `StoreConfig` schema - forces a fresh file) while
    /// this connection's task keeps running untouched. A `watch` channel
    /// (not a `Mutex<Arc<TsWriter>>`) because the update is a simple
    /// broadcast-the-latest-value, not a read-modify-write. See
    /// `collector.rs`'s module doc for the full picture.
    pub writer_rx: watch::Receiver<Arc<TsWriter>>,
    pub clock: Arc<dyn Clock>,
    pub current: CurrentValuesHandle,
    pub events: EventSink,
    pub status: StatusMap,
    pub timing: TimingMap,
    pub backoff: BackoffConfig,
    /// Effective per-connection simulation mode for this task. This is
    /// carried in the shared task context so record_group does not need an
    /// extra per-call flag argument.
    pub simulation: bool,
    /// See [`ClientFactory`]'s doc comment.
    pub factory: ClientFactory,
}

/// `(client, connect result)` handed back from a spawned connect attempt -
/// the client is returned either way so a failed attempt's socket is dropped
/// by us (uniform ownership), not left dangling in the sub-task.
type ConnectOutcome = (Box<dyn CollectClient>, Result<(), FatalError>);

/// Connection lifecycle state within one task.
enum ConnState {
    /// Waiting until `at` to spawn the next connect attempt.
    Backoff { at: Instant },
    /// A connect attempt is running in a spawned sub-task.
    Connecting(JoinHandle<ConnectOutcome>),
    /// Connected and owning the live client.
    Connected(Box<dyn CollectClient>),
}

/// What woke the connection side of the `select!`.
enum ConnEvent {
    /// A backoff window elapsed - time to spawn the next connect attempt.
    Due,
    /// A spawned connect attempt finished.
    Finished(ConnectOutcome),
    /// The spawned connect task itself panicked/was cancelled (treated as a
    /// failed attempt).
    JoinError,
}

/// Await the connection side's next event, borrowing `state` only for the
/// duration of the await (released before the `select!` handler runs, so the
/// group-fire handler can re-borrow `state` to read the client). `Connected`
/// has no pending connection event, so it parks forever here and only the
/// group scheduler (or stop) can win the `select!`.
async fn next_conn_event(state: &mut ConnState) -> ConnEvent {
    match state {
        ConnState::Connected(_) => std::future::pending().await,
        ConnState::Backoff { at } => {
            tokio::time::sleep_until(*at).await;
            ConnEvent::Due
        }
        ConnState::Connecting(handle) => match handle.await {
            Ok(outcome) => ConnEvent::Finished(outcome),
            Err(_join_err) => ConnEvent::JoinError,
        },
    }
}

fn set_status(ctx: &TaskContext, key: &str, status: ConnectionStatus) {
    ctx.status
        .write()
        .expect("status map lock poisoned")
        .insert(key.to_string(), status);
}

/// The transition [`AppendHealth::record`] reports - `None` on every
/// non-edge call (a repeat failure within an already-reported streak, or a
/// success while already healthy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppendTransition {
    /// The first failure of a new streak (`streak` is always 1 here).
    Entered { streak: u64 },
    /// A success ended a streak of `streak` (>= 1) consecutive failures.
    Recovered { streak: u64 },
}

/// One group's `TsWriter::append` failure-streak tracker (H4, this module's
/// doc comment) - the append-failure twin of [`ClockRegressionTracker`],
/// same "pure edge detector, `record_group` drives it" shape. Kept per group
/// (not per connection): `TsWriter::append`'s `UnknownGroup` failure mode
/// (`collector.rs`'s module doc, step 4 of `apply_config`) can affect one
/// group on a connection while its siblings keep succeeding, so a single
/// connection-wide flag could flap between "recovered" and "entered" from
/// unrelated groups' successes/failures within the very same tick.
#[derive(Debug, Default, Clone, Copy)]
struct AppendHealth {
    failing: bool,
    streak: u64,
}

impl AppendHealth {
    /// Record one append outcome. `succeeded = false` increments the streak
    /// and reports `Entered` the moment it starts (streak 0 -> 1);
    /// `succeeded = true` reports `Recovered` (with the streak length that
    /// just ended) iff a streak was in progress, then resets it to 0.
    fn record(&mut self, succeeded: bool) -> Option<AppendTransition> {
        if succeeded {
            if self.failing {
                let streak = self.streak;
                self.failing = false;
                self.streak = 0;
                Some(AppendTransition::Recovered { streak })
            } else {
                None
            }
        } else {
            self.streak += 1;
            if self.failing {
                None
            } else {
                self.failing = true;
                Some(AppendTransition::Entered {
                    streak: self.streak,
                })
            }
        }
    }
}

/// How much of a wait is left to [`std::thread::sleep`]. More than one tick of
/// the coarse timer (about 15 ms on Windows), so `tokio`'s sleep, which may
/// overrun by that much, still ends before the target.
const FINE_WAIT: Duration = Duration::from_millis(30);

/// Wait for `wait`, waking close to the target (design §5): `tokio`'s timer
/// covers all but the last [`FINE_WAIT`], and a blocking thread sleeps the
/// rest with the OS's high-resolution timer.
///
/// Dropping this in a `select!` is harmless: the blocking thread cannot be
/// cancelled, but it touches nothing and ends by itself within [`FINE_WAIT`].
async fn precise_sleep(wait: Duration) {
    let target = Instant::now() + wait;
    if wait > FINE_WAIT {
        tokio::time::sleep_until(target - FINE_WAIT).await;
    }
    if target <= Instant::now() {
        return;
    }
    let slept = tokio::task::spawn_blocking(move || {
        // Measured on the thread: starting it takes time too.
        std::thread::sleep(target.saturating_duration_since(Instant::now()));
    })
    .await;
    if slept.is_err() {
        // The blocking pool did not run it (the runtime is shutting down).
        // Still wait, or the caller's loop would spin.
        tokio::time::sleep_until(target).await;
    }
}

/// The time side of a connection's loop, shared by [`run_connection`] and
/// [`run_external_connection`]: reads both clocks, drives the pure parts of
/// [`crate::schedule`], and turns what they report into events and counters.
struct GroupTimer<'a> {
    ctx: &'a TaskContext,
    conn_key: &'a str,
    groups: &'a [GroupPlan],
    grid: ClockGrid,
    /// H4: one per connection - a clock regression is a fact about the
    /// collection PC, not about a group or about PLC connectivity.
    clock_tracker: ClockRegressionTracker,
    /// One per group.
    late: Vec<LatenessTracker>,
}

impl<'a> GroupTimer<'a> {
    fn new(ctx: &'a TaskContext, conn_key: &'a str, groups: &'a [GroupPlan]) -> Self {
        let now_ms = ctx.clock.now_ms();
        let mut clock_tracker = ClockRegressionTracker::default();
        clock_tracker.observe(now_ms);
        Self {
            ctx,
            conn_key,
            groups,
            grid: ClockGrid::new(groups.iter().map(|g| g.period_ms), now_ms, Instant::now()),
            clock_tracker,
            late: groups
                .iter()
                .map(|g| LatenessTracker::new(g.period_ms))
                .collect(),
        }
    }

    /// Read both clocks and let the grid and the regression tracker see them.
    /// Reporting a regression may wait for storage, so the clocks are read
    /// again after it: the returned pair is always fresh.
    async fn read_clocks(&mut self) -> (i64, Instant) {
        loop {
            let (wall_ms, mono) = (self.ctx.clock.now_ms(), Instant::now());
            self.grid.observe(wall_ms, mono);
            match self.clock_tracker.observe(wall_ms) {
                Some(transition) => {
                    emit_clock_transition(self.ctx, self.conn_key, transition).await;
                }
                None => return (wall_ms, mono),
            }
        }
    }

    /// The top of the loop: close quiet lateness episodes, look at the clock,
    /// and say how long to wait.
    async fn next_wait(&mut self) -> Duration {
        for i in 0..self.groups.len() {
            if let Some(summary) = self.late[i].poll(Instant::now()) {
                self.emit_late_cleared(i, summary, false).await;
            }
        }
        let (wall_ms, _) = self.read_clocks().await;
        self.grid.next_wait(wall_ms)
    }

    /// The tick group `i` has to record now, if any. Call it right before
    /// reading the group: the time from here on is the read's own.
    async fn take_due(&mut self, i: usize) -> Option<DueTick> {
        let (wall_ms, mono) = self.read_clocks().await;
        let due = self.grid.take_due(i, wall_ms, mono)?;
        self.ctx
            .timing
            .write()
            .expect("timing map lock poisoned")
            .entry(self.groups[i].key.clone())
            .or_default()
            .record(&due, self.late[i].is_over(&due));
        Some(due)
    }

    /// Take `due`'s lateness into group `i`'s episode. Separate from
    /// [`Self::take_due`] and called after the group was recorded, so that
    /// reporting a late read does not delay that read further.
    async fn note_lateness(&mut self, i: usize, due: &DueTick) {
        if !self.late[i].record(due, Instant::now()) {
            return;
        }
        self.ctx
            .events
            .emit(CollectEvent::connection(
                due.tick_ms,
                EventKind::CollectionLateEntered,
                self.conn_key,
                Some(format!(
                    "グループ {} の読み始めが予定より {}ms 遅れました（境界 {}ms）",
                    self.groups[i].key,
                    due.late_ms,
                    self.late[i].limit_ms()
                )),
            ))
            .await;
    }

    /// Close the lateness episodes still open when the task stops.
    async fn finish(&mut self) {
        for i in 0..self.groups.len() {
            if let Some(summary) = self.late[i].finish() {
                self.emit_late_cleared(i, summary, true).await;
            }
        }
    }

    async fn emit_late_cleared(&self, i: usize, summary: LatenessSummary, stopping: bool) {
        let key = &self.groups[i].key;
        let how = if stopping {
            "が続いたまま収集を止めました"
        } else {
            "が収まりました"
        };
        self.ctx
            .events
            .emit(CollectEvent::connection(
                self.ctx.clock.now_ms(),
                EventKind::CollectionLateCleared,
                self.conn_key,
                Some(format!(
                    "グループ {key} の読み始めの遅れ{how}\
                     （超えた回数 {}、最大 {}ms、飛ばした刻み {}）",
                    summary.over_count, summary.max_late_ms, summary.skipped
                )),
            ))
            .await;
    }
}

/// Run one connection's collection loop until `stop_rx` flips to `true`.
pub(crate) async fn run_connection(
    plan: ConnectionPlan,
    ctx: TaskContext,
    mut stop_rx: watch::Receiver<bool>,
) {
    let conn_key = plan.key.clone();
    let group_count = plan.groups.len();

    let mut timer = GroupTimer::new(&ctx, &conn_key, &plan.groups);
    // Per-group per-tag active threshold levels.
    let mut threshold_state: Vec<Vec<Option<ThresholdLevel>>> = plan
        .groups
        .iter()
        .map(|g| vec![None; g.tags.len()])
        .collect();
    // H4: one append-failure tracker per group (`AppendHealth`'s own doc
    // comment explains why per-group, not per-connection).
    let mut append_health: Vec<AppendHealth> = vec![AppendHealth::default(); group_count];

    // Start out wanting to connect immediately.
    let mut attempt: u32 = 0;
    let mut ever_connected = false;
    // #344: a reconnect that `connect()` reported but no `read_batch` has
    // confirmed yet - see this module's doc comment ("What
    // `plc_reconnected` means").
    let mut pending_reconnect_event = false;
    let mut state = ConnState::Backoff { at: Instant::now() };
    set_status(
        &ctx,
        &conn_key,
        ConnectionStatus::Reconnecting { attempt: 1 },
    );

    loop {
        let wait = timer.next_wait().await;

        tokio::select! {
            biased;

            // Stop first: a stop request should win over pending ticks.
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }

            conn_event = next_conn_event(&mut state) => {
                match conn_event {
                    ConnEvent::Due => {
                        // Spawn the connect off-task so a slow connect() never
                        // stalls the group scheduler.
                        attempt += 1;
                        set_status(
                            &ctx,
                            &conn_key,
                            ConnectionStatus::Reconnecting { attempt },
                        );
                        let mut client = (ctx.factory)(&conn_key);
                        let handle = tokio::spawn(async move {
                            let result = client.connect().await;
                            (client, result)
                        });
                        state = ConnState::Connecting(handle);
                    }
                    ConnEvent::Finished((client, Ok(()))) => {
                        attempt = 0;
                        state = ConnState::Connected(client);
                        set_status(&ctx, &conn_key, ConnectionStatus::Connected);
                        if ever_connected {
                            // #344: do NOT announce the recovery here. A
                            // successful `connect()` is a claim about the
                            // transport, and for a shared-session client
                            // (banto-hub's `BrokerReadClient`) that claim can
                            // be momentarily stale. Arm the edge instead and
                            // let the first successful read below fire it -
                            // see this module's doc comment.
                            pending_reconnect_event = true;
                        } else {
                            ever_connected = true;
                            let now_ms = ctx.clock.now_ms();
                            ctx.events
                                .emit(CollectEvent::connection(
                                    now_ms,
                                    EventKind::PlcConnected,
                                    conn_key.clone(),
                                    None,
                                ))
                                .await;
                        }
                    }
                    ConnEvent::Finished((_, Err(_))) | ConnEvent::JoinError => {
                        // Failed attempt: drop the client, back off before the
                        // next try. No disconnect event here - we were already
                        // disconnected/never-connected (the drop that started
                        // this reconnect already emitted plc_disconnected).
                        let delay = backoff_delay(attempt, ctx.backoff);
                        state = ConnState::Backoff {
                            at: Instant::now() + delay,
                        };
                        set_status(
                            &ctx,
                            &conn_key,
                            ConnectionStatus::Reconnecting { attempt: attempt + 1 },
                        );
                    }
                }
            }

            _ = precise_sleep(wait) => {
                for i in 0..group_count {
                    let Some(due) = timer.take_due(i).await else {
                        continue;
                    };
                    let ptime_ms = due.tick_ms;
                    let time = (ptime_ms, Some(timer.grid.deadline(i)));

                    // Read this group iff currently connected. The match's
                    // borrow of `state` is released at the end of the
                    // statement, before we may reassign `state` below.
                    let read_outcome: Option<ReadBatchDetailed> =
                        match &mut state {
                            ConnState::Connected(client) => {
                                Some(client.read_batch_detailed(&plan.groups[i].requests).await)
                            }
                            _ => None,
                        };

                    match read_outcome {
                        Some(Ok(results)) => {
                            // #344: the reconnect edge fires here - the first
                            // read that actually came back after a drop -
                            // never at `connect()` time.
                            if pending_reconnect_event {
                                pending_reconnect_event = false;
                                ctx.events
                                    .emit(CollectEvent::connection(
                                        ptime_ms,
                                        EventKind::PlcReconnected,
                                        conn_key.clone(),
                                        None,
                                    ))
                                    .await;
                            }
                            record_group(
                                &plan.groups[i],
                                Some(&results),
                                time,
                                &ctx,
                                &conn_key,
                                &mut threshold_state[i],
                                &mut append_health[i],
                            )
                            .await;
                        }
                        Some(Err(err)) => {
                            // Connection-fatal read failure: record this tick
                            // as all-Bad, emit the disconnect, and drop into an
                            // immediate reconnect (attempt reset to 0).
                            record_group(
                                &plan.groups[i],
                                None,
                                time,
                                &ctx,
                                &conn_key,
                                &mut threshold_state[i],
                                &mut append_health[i],
                            )
                            .await;
                            // #344: only a *transition out of a working
                            // connection* is a disconnect. If the reconnect
                            // edge is still armed, this connection has never
                            // actually come back since the disconnect we
                            // already reported - stay silent and keep it
                            // armed rather than emitting a second
                            // `plc_disconnected` for the same outage.
                            if !pending_reconnect_event {
                                ctx.events
                                    .emit(CollectEvent::connection(
                                        ptime_ms,
                                        EventKind::PlcDisconnected,
                                        conn_key.clone(),
                                        Some(err.to_string()),
                                    ))
                                    .await;
                            }
                            attempt = 0;
                            state = ConnState::Backoff { at: Instant::now() };
                            set_status(
                                &ctx,
                                &conn_key,
                                ConnectionStatus::Reconnecting { attempt: 1 },
                            );
                        }
                        None => {
                            // Disconnected/reconnecting: keep the timeline
                            // going with an all-NULL row.
                            record_group(
                                &plan.groups[i],
                                None,
                                time,
                                &ctx,
                                &conn_key,
                                &mut threshold_state[i],
                                &mut append_health[i],
                            )
                            .await;
                        }
                    }
                    timer.note_lateness(i, &due).await;
                }
            }
        }
    }

    // Graceful task exit: close the socket if we still hold one, and mark the
    // connection Stopped.
    timer.finish().await;
    if let ConnState::Connected(mut client) = state {
        client.disconnect().await;
    }
    set_status(&ctx, &conn_key, ConnectionStatus::Stopped);
}

/// One tag on one tick, ready to be cached and recorded: what the
/// current-value cache shows (`shown`, with `quality`) and what the data
/// file's column gets (`recorded`). For a PLC tag the two values are the
/// same; an external tag can be shown but not recorded (`crate::external`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct TagTick {
    shown: Option<f64>,
    quality: Quality,
    recorded: Option<f64>,
    /// The device's time of a Good reading (an OPC UA SourceTimestamp); `None`
    /// when the device gave none and for every non-Good tick (the cache keeps
    /// the previous one). Shown only; never recorded.
    source_time_ms: Option<i64>,
}

/// The PLC mapping table as one pure function (mirrors `classify_external`):
///
/// - Good Bit/F64 -> shown and recorded, Good;
/// - **Uncertain** Bit/F64 (OPC UA) -> a stored Stale: shown with its value,
///   recorded as no value, so it never becomes Good, is not judged against
///   thresholds and does not move `last_good_ms` (2026-11 オーナー決定);
///   its device time is not taken either (the cache keeps the last Good's);
/// - a Good reading's device time (`source_time_ms`) rides along to the cache
///   only; records keep the period time;
///   a non-finite Uncertain value is Bad;
/// - a string, a per-item error, no reading at all, or a quality this crate
///   does not know (the enum is `#[non_exhaustive]`) -> Bad.
fn classify_plc(
    reading: Option<&Result<Reading, ItemError>>,
    scaling: Option<&banto_tags::Scaling>,
) -> TagTick {
    const BAD: TagTick = TagTick {
        shown: None,
        quality: Quality::Bad,
        recorded: None,
        source_time_ms: None,
    };
    let Some(Ok(reading)) = reading else {
        return BAD;
    };
    let number = match &reading.value {
        Value::Bit(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::F64(raw) => match scaling {
            Some(s) => scale_raw(*raw, s),
            None => *raw,
        },
        Value::Str(_) => return BAD,
    };
    match reading.quality {
        ReadQuality::Good => TagTick {
            shown: Some(number),
            quality: Quality::Good,
            recorded: Some(number),
            source_time_ms: reading.source_time_ms,
        },
        ReadQuality::Uncertain if number.is_finite() => TagTick {
            shown: Some(number),
            quality: Quality::Stale,
            recorded: None,
            source_time_ms: None,
        },
        _ => BAD,
    }
}

/// Turn one group's read outcome into a stored row, cache updates, and
/// threshold edge events. `results = None` means "no reading this tick"
/// (disconnected or fatal): every tag becomes `None`/Bad. Threshold state is
/// only evaluated on a Good numeric reading - a Bad/absent reading leaves the
/// active level untouched (a comms loss must not spuriously "clear" an alarm).
async fn record_group(
    group: &GroupPlan,
    results: Option<&[Result<Reading, ItemError>]>,
    time: (i64, Option<Instant>),
    ctx: &TaskContext,
    conn_key: &str,
    threshold_state: &mut [Option<ThresholdLevel>],
    append_health: &mut AppendHealth,
) {
    let ticks: Vec<TagTick> = group
        .tags
        .iter()
        .enumerate()
        .map(|(idx, tag)| classify_plc(results.map(|r| &r[idx]), tag.scaling.as_ref()))
        .collect();
    record_ticks(
        group,
        &ticks,
        time,
        ctx,
        conn_key,
        threshold_state,
        append_health,
    )
    .await;
}

/// #383 段階3 P3: an external group's tick - each tag's reading from the
/// tick's `snapshot`, mapped by [`classify_external`] (the
/// `crate::external` table), then the same [`record_ticks`] a PLC group uses.
async fn record_external_group(
    group: &GroupPlan,
    snapshot: &ExternalSnapshot,
    ptime_ms: i64,
    ctx: &TaskContext,
    conn_key: &str,
    threshold_state: &mut [Option<ThresholdLevel>],
    append_health: &mut AppendHealth,
) {
    let ticks: Vec<TagTick> = group
        .external_names
        .iter()
        .map(|name| {
            let outcome = classify_external(snapshot.reading(name));
            TagTick {
                shown: outcome.shown,
                quality: outcome.quality,
                recorded: outcome.recorded,
                source_time_ms: None,
            }
        })
        .collect();
    record_ticks(
        group,
        &ticks,
        (ptime_ms, None),
        ctx,
        conn_key,
        threshold_state,
        append_health,
    )
    .await;
}

/// The step every tick of every group ends in (PLC or external): cache each
/// tag, raise threshold edges on Good values, and append one row of the
/// `recorded` values. `ticks` is aligned with `group.tags`.
async fn record_ticks(
    group: &GroupPlan,
    ticks: &[TagTick],
    (ptime_ms, next_fire): (i64, Option<Instant>),
    ctx: &TaskContext,
    conn_key: &str,
    threshold_state: &mut [Option<ThresholdLevel>],
    append_health: &mut AppendHealth,
) {
    // Threshold delivery and tstore may await I/O. Make the whole tick
    // visible first and release the cache lock before either can run.
    ctx.current.publish_group(
        ptime_ms,
        group.period_ms,
        next_fire.map(Instant::into_std),
        group
            .tags
            .iter()
            .zip(ticks)
            .map(|(tag, tick)| CurrentUpdate {
                key: &tag.key,
                value: tick.shown,
                quality: tick.quality,
                source_time_ms: tick.source_time_ms,
            }),
    );
    let mut values: Vec<Option<f64>> = Vec::with_capacity(group.tags.len());

    for (idx, (tag, tick)) in group.tags.iter().zip(ticks).enumerate() {
        values.push(tick.recorded);

        // Judged on a Good value only - a Stale (external) value is not a new
        // reading, and a Bad one has none.
        if !tag.thresholds.is_empty() && tick.quality == Quality::Good {
            if let Some(v) = tick.shown {
                let new_level = classify_threshold(v, tag);
                let prev = threshold_state[idx];
                if prev != new_level {
                    if let Some(old) = prev {
                        ctx.events
                            .emit(CollectEvent::threshold(
                                ptime_ms,
                                EventKind::ThresholdCleared,
                                conn_key,
                                &tag.key,
                                old,
                                v,
                                tag.thresholds.limit_for(old),
                            ))
                            .await;
                    }
                    if let Some(level) = new_level {
                        ctx.events
                            .emit(CollectEvent::threshold(
                                ptime_ms,
                                EventKind::ThresholdEntered,
                                conn_key,
                                &tag.key,
                                level,
                                v,
                                tag.thresholds.limit_for(level),
                            ))
                            .await;
                    }
                    threshold_state[idx] = new_level;
                }
            }
        }
    }

    // Simulation values remain live in the current cache and continue to
    // drive threshold/event processing above, but they are not a record of
    // the physical PLC and must never be appended to the real tstore. Keep
    // append-health untouched so suppression cannot create a false failure or
    // recovery edge. (An external connection is never `simulation`; where a
    // source's value came from is not interpreted, so its simulated values
    // are recorded like any Good value - 2026-10-11.)
    if ctx.simulation {
        return;
    }

    // An append failure never tears the loop down - a 24/365 recorder keeps
    // collecting through a transient storage hiccup (the in-memory cache and
    // live events still flow). A persistent failure (e.g. disk full) is an
    // operational condition surfaced elsewhere, not a reason to kill this
    // connection's collection. H4 (2026-08-08 owner decision,
    // docs/improvement-plan.md): unlike before, the failure itself is no
    // longer silently discarded - `eprintln!` gives every failure immediate
    // operator-visible log output, and `append_health` (this module's doc
    // comment) turns the failing-streak start/end into a recorded
    // `collect_events` row via the same edge-only pattern the threshold
    // events above use.
    //
    // Re-borrowed fresh on every call (T7-1: `apply_config` may have rotated
    // the writer since the last tick) - the `Ref` guard from `borrow()` is
    // dropped at the end of this statement, before the `.await`, so it never
    // needs to be `Send` across an await point.
    let writer = ctx.writer_rx.borrow().clone();
    let append_result = writer.append(&group.key, ptime_ms, &values).await;
    // `record` first (its own `streak` counter is the single source of
    // truth), then the eprintln below reads the just-updated `streak`.
    let transition = append_health.record(append_result.is_ok());

    if let Err(err) = &append_result {
        eprintln!(
            "banto-collect: 接続 {conn_key} グループ {} の書き込みに失敗しました \
             (ptime={ptime_ms}, 連続{}回目): {err}",
            group.key, append_health.streak
        );
    }

    match transition {
        Some(AppendTransition::Entered { .. }) => {
            // `record` only ever reports `Entered` when this call's append
            // failed, so `append_result` is `Err` here - the fallback text
            // is unreachable in practice, kept only so this can never panic.
            let reason = append_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "不明なエラー".to_string());
            ctx.events
                .emit(CollectEvent::connection(
                    ptime_ms,
                    EventKind::AppendFailureEntered,
                    conn_key,
                    Some(format!(
                        "グループ {} の書き込みが失敗し始めました: {reason}",
                        group.key
                    )),
                ))
                .await;
        }
        Some(AppendTransition::Recovered { streak }) => {
            ctx.events
                .emit(CollectEvent::connection(
                    ptime_ms,
                    EventKind::AppendFailureCleared,
                    conn_key,
                    Some(format!(
                        "グループ {} の書き込みが{streak}回の失敗から復旧しました",
                        group.key
                    )),
                ))
                .await;
        }
        None => {}
    }
}

/// #383 段階3 P3: run one external (`"push"`) connection until `stop_rx` flips
/// to `true` - see this module's doc ("External connections"). Same
/// scheduler, trackers and row step as [`run_connection`]; the values come
/// from `source` instead of a socket, so there is no connect / backoff state
/// at all (reconnecting the subscription is the source's job).
pub(crate) async fn run_external_connection(
    plan: ConnectionPlan,
    ctx: TaskContext,
    source: Arc<dyn ExternalSource>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let conn_key = plan.key.clone();
    let group_count = plan.groups.len();
    let mut timer = GroupTimer::new(&ctx, &conn_key, &plan.groups);
    let mut threshold_state: Vec<Vec<Option<ThresholdLevel>>> = plan
        .groups
        .iter()
        .map(|g| vec![None; g.tags.len()])
        .collect();
    let mut append_health: Vec<AppendHealth> = vec![AppendHealth::default(); group_count];
    let mut link = LinkTracker::default();
    set_status(
        &ctx,
        &conn_key,
        ConnectionStatus::Reconnecting {
            attempt: EXTERNAL_RECONNECT_ATTEMPT,
        },
    );

    loop {
        let wait = timer.next_wait().await;

        tokio::select! {
            biased;

            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }

            _ = precise_sleep(wait) => {
                // One snapshot per tick, taken when the first group turns out
                // to be due: groups firing for the same tick see the same link
                // state and values (`crate::external`'s module doc). An earlier
                // group's storage can run into the next tick, and a view from
                // before it must not be recorded as that tick's. A newer tick
                // takes it again, and so do ticks chosen anew after a clock
                // jump (a new generation of the grid), where the numbers do
                // not compare. After a step back, event times go back too.
                let mut taken: Option<(u64, i64, ExternalSnapshot)> = None;
                for i in 0..group_count {
                    let Some(due) = timer.take_due(i).await else {
                        continue;
                    };
                    // Read after `take_due`, which looks at the clock again.
                    let generation = timer.grid.generation();
                    let snapshot = match &mut taken {
                        Some((taken_in, tick_ms, snapshot))
                            if *taken_in == generation && due.tick_ms <= *tick_ms =>
                        {
                            snapshot
                        }
                        _ => {
                            let snapshot = source.snapshot(&conn_key);
                            observe_link(&ctx, &conn_key, &snapshot, &mut link, due.tick_ms).await;
                            &mut taken.insert((generation, due.tick_ms, snapshot)).2
                        }
                    };
                    record_external_group(
                        &plan.groups[i],
                        snapshot,
                        due.tick_ms,
                        &ctx,
                        &conn_key,
                        &mut threshold_state[i],
                        &mut append_health[i],
                    )
                    .await;
                    timer.note_lateness(i, &due).await;
                }
            }
        }
    }

    timer.finish().await;
    set_status(&ctx, &conn_key, ConnectionStatus::Stopped);
}

/// Turn a snapshot's link state into the connection's status and, on an edge,
/// its connect / disconnect event at `tick_ms`.
async fn observe_link(
    ctx: &TaskContext,
    conn_key: &str,
    snapshot: &ExternalSnapshot,
    link: &mut LinkTracker,
    tick_ms: i64,
) {
    let live = snapshot.is_live();
    set_status(
        ctx,
        conn_key,
        if live {
            ConnectionStatus::Connected
        } else {
            // The subscription reconnects itself; the ticks of this loop are
            // not retries, so there is no attempt counter to report
            // (EXTERNAL_RECONNECT_ATTEMPT).
            ConnectionStatus::Reconnecting {
                attempt: EXTERNAL_RECONNECT_ATTEMPT,
            }
        },
    );
    let Some(edge) = link.observe(live) else {
        return;
    };
    let (kind, detail) = match edge {
        LinkEdge::Connected => (EventKind::PlcConnected, None),
        LinkEdge::Reconnected => (EventKind::PlcReconnected, None),
        LinkEdge::Disconnected => (
            EventKind::PlcDisconnected,
            match &snapshot.link {
                ExternalLink::Down { detail } => detail.clone(),
                ExternalLink::Live => None,
            },
        ),
    };
    ctx.events
        .emit(CollectEvent::connection(tick_ms, kind, conn_key, detail))
        .await;
}

/// Emit the clock-regression edge [`ClockRegressionTracker::observe`]
/// reported. The event carries the clock value itself, not a tick.
async fn emit_clock_transition(ctx: &TaskContext, conn_key: &str, transition: ClockTransition) {
    let (now_ms, kind, detail) = match transition {
        ClockTransition::Entered {
            high_water_ms,
            now_ms,
        } => (
            now_ms,
            EventKind::ClockRegressionEntered,
            format!(
                "収集PCの時計が逆行しました: {high_water_ms}ms → {now_ms}ms \
                 (Δ{}ms)",
                now_ms - high_water_ms
            ),
        ),
        ClockTransition::Recovered { now_ms } => (
            now_ms,
            EventKind::ClockRegressionCleared,
            format!("収集PCの時計逆行から復旧しました: {now_ms}ms"),
        ),
    };
    ctx.events
        .emit(CollectEvent::connection(
            now_ms,
            kind,
            conn_key.to_string(),
            Some(detail),
        ))
        .await;
}

/// Classify a scaled value against a tag's H/HH/L/LL limits. High bands take
/// precedence over low (a value cannot satisfy both given the enforced
/// `ll <= l <= h <= hh` ordering), and HH/LL over H/L.
fn classify_threshold(value: f64, tag: &crate::config::TagPlan) -> Option<ThresholdLevel> {
    let t = &tag.thresholds;
    if let Some(hh) = t.hh {
        if value >= hh {
            return Some(ThresholdLevel::Hh);
        }
    }
    if let Some(h) = t.h {
        if value >= h {
            return Some(ThresholdLevel::H);
        }
    }
    if let Some(ll) = t.ll {
        if value <= ll {
            return Some(ThresholdLevel::Ll);
        }
    }
    if let Some(l) = t.l {
        if value <= l {
            return Some(ThresholdLevel::L);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Thresholds;
    use banto_tstore::{GroupConfig, ManualClock, StoreConfig, TagColumn, TstoreError};

    /// 2026-07-12T00:00:00Z - a fixed anchor for the append-health tests.
    const T0_MS: i64 = 20_646 * 86_400_000;

    fn cfg() -> BackoffConfig {
        BackoffConfig {
            base: Duration::from_secs(1),
            max: Duration::from_secs(30),
        }
    }

    #[test]
    fn backoff_attempt_zero_is_immediate() {
        assert_eq!(backoff_delay(0, cfg()), Duration::ZERO);
    }

    #[test]
    fn backoff_doubles_each_attempt() {
        assert_eq!(backoff_delay(1, cfg()), Duration::from_secs(1));
        assert_eq!(backoff_delay(2, cfg()), Duration::from_secs(2));
        assert_eq!(backoff_delay(3, cfg()), Duration::from_secs(4));
        assert_eq!(backoff_delay(4, cfg()), Duration::from_secs(8));
        assert_eq!(backoff_delay(5, cfg()), Duration::from_secs(16));
    }

    #[test]
    fn backoff_caps_at_max() {
        assert_eq!(backoff_delay(6, cfg()), Duration::from_secs(30)); // 32 -> capped
        assert_eq!(backoff_delay(100, cfg()), Duration::from_secs(30)); // no overflow
    }

    /// Virtual-time proof (tokio::time::pause) that waiting out the whole
    /// 1s -> 30s backoff ladder is driven purely by tokio's timer - the same
    /// `sleep_until` mechanism `next_conn_event`'s Backoff arm uses - and
    /// sums to the expected deterministic total. The socket-facing reconnect
    /// behaviour itself is exercised end-to-end (real time, real simulator)
    /// in tests/integration.rs; virtual time cannot drive a real TCP peer.
    #[tokio::test(start_paused = true)]
    async fn backoff_ladder_advances_virtual_time_deterministically() {
        let start = Instant::now();
        for attempt in 1..=7 {
            let at = Instant::now() + backoff_delay(attempt, cfg());
            tokio::time::sleep_until(at).await;
        }
        // 1 + 2 + 4 + 8 + 16 + 30 + 30 = 91s of virtual time, instantly.
        assert_eq!(start.elapsed(), Duration::from_secs(91));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn precise_sleep_never_ends_early() {
        for ms in [0, 1, 7, 29, 31, 80] {
            let wait = Duration::from_millis(ms);
            let started = Instant::now();
            precise_sleep(wait).await;
            assert!(started.elapsed() >= wait, "{ms} ms");
        }
    }

    fn tag_with(thresholds: Thresholds) -> crate::config::TagPlan {
        crate::config::TagPlan {
            key: "tag:1".to_string(),
            scaling: None,
            thresholds,
        }
    }

    #[test]
    fn classify_high_bands() {
        let tag = tag_with(Thresholds {
            hh: Some(100.0),
            h: Some(80.0),
            l: Some(20.0),
            ll: Some(0.0),
        });
        assert_eq!(classify_threshold(50.0, &tag), None);
        assert_eq!(classify_threshold(80.0, &tag), Some(ThresholdLevel::H));
        assert_eq!(classify_threshold(99.0, &tag), Some(ThresholdLevel::H));
        assert_eq!(classify_threshold(100.0, &tag), Some(ThresholdLevel::Hh));
        assert_eq!(classify_threshold(20.0, &tag), Some(ThresholdLevel::L));
        assert_eq!(classify_threshold(0.0, &tag), Some(ThresholdLevel::Ll));
    }

    #[test]
    fn classify_with_only_some_limits_set() {
        let tag = tag_with(Thresholds {
            hh: None,
            h: Some(80.0),
            l: None,
            ll: None,
        });
        assert_eq!(classify_threshold(90.0, &tag), Some(ThresholdLevel::H));
        assert_eq!(classify_threshold(10.0, &tag), None);
    }

    // --- H4: append-failure tracker (pure logic) ---------------------------

    #[test]
    fn append_health_success_while_healthy_is_never_a_transition() {
        let mut health = AppendHealth::default();
        assert_eq!(health.record(true), None);
        assert_eq!(health.record(true), None);
    }

    #[test]
    fn append_health_reports_entered_once_then_stays_silent_while_still_failing() {
        let mut health = AppendHealth::default();
        assert_eq!(
            health.record(false),
            Some(AppendTransition::Entered { streak: 1 })
        );
        assert_eq!(
            health.record(false),
            None,
            "still failing - no repeat event"
        );
        assert_eq!(health.record(false), None);
        assert_eq!(
            health.streak, 3,
            "the streak keeps counting even while silent"
        );
    }

    #[test]
    fn append_health_reports_recovered_with_the_streak_length_that_just_ended() {
        let mut health = AppendHealth::default();
        health.record(false);
        health.record(false);
        health.record(false);
        assert_eq!(
            health.record(true),
            Some(AppendTransition::Recovered { streak: 3 })
        );
        assert_eq!(health.streak, 0, "the streak resets once recovered");
        assert_eq!(
            health.record(true),
            None,
            "back to healthy - no repeat event"
        );
    }

    #[test]
    fn append_health_detects_a_second_independent_failure_streak() {
        let mut health = AppendHealth::default();
        health.record(false);
        assert_eq!(
            health.record(true),
            Some(AppendTransition::Recovered { streak: 1 })
        );
        assert_eq!(
            health.record(false),
            Some(AppendTransition::Entered { streak: 1 }),
            "a fresh streak must be detected again, not suppressed by the earlier one"
        );
    }

    /// #532: every `threshold_*` event carries the limit it was judged
    /// against - on the live channel and in the `collect_events` row. A move
    /// from H to HH clears H (limit = H's value) and enters HH (limit = HH's
    /// value); leaving HH back to normal clears HH with HH's value.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn threshold_events_record_the_limit_they_were_judged_against() {
        let dir = tempfile::tempdir().expect("tempdir");
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(T0_MS, 9 * 3_600_000));
        let config = StoreConfig {
            groups: vec![GroupConfig {
                key: "g".to_string(),
                name: "G".to_string(),
                period_ms: 100,
                tags: vec![TagColumn {
                    key: "tag:1".to_string(),
                    name: "T1".to_string(),
                    data_type: "f32".to_string(),
                    unit: None,
                    decimals: 0,
                }],
            }],
        };
        let writer = Arc::new(
            TsWriter::open(dir.path(), config, clock.clone())
                .await
                .expect("writer should open"),
        );
        let (_writer_tx, writer_rx) = watch::channel(writer);
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("sqlite memory pool");
        crate::migrate(&pool).await.expect("collect_events");
        let events = EventSink::new(pool.clone());
        let mut live = events.subscribe();
        let ctx = TaskContext {
            writer_rx,
            clock: clock.clone(),
            current: CurrentValuesHandle::new(clock.clone()),
            events,
            status: Arc::new(RwLock::new(HashMap::new())),
            timing: TimingMap::default(),
            backoff: BackoffConfig::default(),
            simulation: false,
            factory: crate::client::broker_client_factory(Arc::new(HashMap::new())),
        };
        let group = GroupPlan {
            key: "g".to_string(),
            period: Duration::from_millis(100),
            period_ms: 100,
            requests: vec![],
            external_names: vec![],
            tags: vec![tag_with(Thresholds {
                hh: Some(100.0),
                h: Some(80.0),
                l: None,
                ll: None,
            })],
        };
        let mut threshold_state = vec![None];
        let mut append_health = AppendHealth::default();

        for (offset, value) in [(100, 50.0), (200, 85.0), (300, 105.0), (400, 50.0)] {
            let reading = [Ok(Reading::good(Value::F64(value)))];
            record_group(
                &group,
                Some(&reading),
                (T0_MS + offset, None),
                &ctx,
                "conn:1",
                &mut threshold_state,
                &mut append_health,
            )
            .await;
        }

        let mut seen = Vec::new();
        while let Ok(evt) = live.try_recv() {
            seen.push((evt.kind, evt.level, evt.value, evt.limit_value));
        }
        let expected = vec![
            (
                EventKind::ThresholdEntered,
                Some(ThresholdLevel::H),
                Some(85.0),
                Some(80.0),
            ),
            (
                EventKind::ThresholdCleared,
                Some(ThresholdLevel::H),
                Some(105.0),
                Some(80.0),
            ),
            (
                EventKind::ThresholdEntered,
                Some(ThresholdLevel::Hh),
                Some(105.0),
                Some(100.0),
            ),
            (
                EventKind::ThresholdCleared,
                Some(ThresholdLevel::Hh),
                Some(50.0),
                Some(100.0),
            ),
        ];
        assert_eq!(seen, expected);

        let rows: Vec<(String, Option<String>, Option<f64>)> =
            sqlx::query_as("SELECT kind, level, limit_value FROM collect_events ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            vec![
                ("threshold_entered".into(), Some("H".into()), Some(80.0)),
                ("threshold_cleared".into(), Some("H".into()), Some(80.0)),
                ("threshold_entered".into(), Some("HH".into()), Some(100.0)),
                ("threshold_cleared".into(), Some("HH".into()), Some(100.0)),
            ]
        );
    }

    // --- H4: a real (non-mocked) append-failure seam -----------------------
    //
    // `TsWriter::append` genuinely fails with `TstoreError::UnknownGroup`
    // when asked to write a group key its `StoreConfig` does not know about -
    // exactly the race `collector.rs`'s module doc describes for a writer
    // rotation in flight (T7-1, step 4: "a newly spawned task reading a
    // brand-new group must never see the *old* writer"). Driving that real
    // failure - and its real recovery, once the writer "rotates" to a
    // `StoreConfig` that does know the group, exactly as `apply_config`
    // distributes a new writer over the same `watch` channel - through the
    // actual `record_group` proves the event wiring end to end without
    // inventing a mock/fake `TsWriter`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn record_group_surfaces_a_real_append_failure_and_its_recovery() {
        let dir = tempfile::tempdir().expect("tempdir");
        // #424: a fixed clock, with every `ptime` below taken relative to it -
        // `TsWriter::append` rejects a `ptime` far from the file's date, so
        // the bare `900`/`1_000`/... this test used to pass (1970, against a
        // file dated by the real clock) would now fail for that reason
        // instead of the one under test.
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(T0_MS, 9 * 3_600_000));

        // Writer #1 knows only "other-group" - every append for
        // "target-group" against it must genuinely fail with UnknownGroup.
        let other_group_config = StoreConfig {
            groups: vec![GroupConfig {
                key: "other-group".to_string(),
                name: "Other".to_string(),
                period_ms: 100,
                tags: vec![TagColumn {
                    key: "t0".to_string(),
                    name: "T0".to_string(),
                    data_type: "i16".to_string(),
                    unit: None,
                    decimals: 0,
                }],
            }],
        };
        let writer1 = Arc::new(
            TsWriter::open(dir.path(), other_group_config, clock.clone())
                .await
                .expect("writer1 should open"),
        );
        let (writer_tx, writer_rx) = watch::channel(writer1);

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("sqlite memory pool");
        let events = EventSink::new(pool);
        let mut live = events.subscribe();

        let mut ctx = TaskContext {
            writer_rx,
            clock: clock.clone(),
            current: CurrentValuesHandle::new(clock.clone()),
            events,
            status: Arc::new(RwLock::new(HashMap::new())),
            timing: TimingMap::default(),
            backoff: BackoffConfig::default(),
            simulation: false,
            factory: crate::client::broker_client_factory(Arc::new(HashMap::new())),
        };

        let group = GroupPlan {
            key: "target-group".to_string(),
            period: Duration::from_millis(100),
            period_ms: 100,
            requests: vec![],
            external_names: vec![],
            tags: vec![crate::config::TagPlan {
                key: "tag:1".to_string(),
                scaling: None,
                thresholds: Thresholds::default(),
            }],
        };
        let mut threshold_state = vec![None];
        let mut append_health = AppendHealth::default();
        let good = [Ok(Reading::good(Value::F64(1.0)))];

        // A simulation tick updates the in-memory path above but must not call
        // append. The writer intentionally does not know target-group, so an
        // accidental append would surface as UnknownGroup here.
        ctx.simulation = true;
        record_group(
            &group,
            Some(&good),
            (T0_MS + 900, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        assert!(
            live.try_recv().is_err(),
            "simulation suppression must not emit append-health events"
        );
        assert_eq!(append_health.streak, 0);

        // Tick 1: physical collection genuinely fails (UnknownGroup) - the
        // entering edge.
        ctx.simulation = false;
        record_group(
            &group,
            Some(&good),
            (T0_MS + 1_000, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        let evt = live.try_recv().expect("an event should have been emitted");
        assert_eq!(evt.kind, EventKind::AppendFailureEntered);
        assert_eq!(evt.connection_key.as_deref(), Some("conn:1"));
        assert!(evt.detail.is_some());
        assert!(
            live.try_recv().is_err(),
            "only the entering edge should emit, nothing else"
        );

        // Tick 2: still fails against the same (unrotated) writer - no
        // repeat event, this is not a per-tick emission.
        record_group(
            &group,
            Some(&good),
            (T0_MS + 1_100, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        assert!(
            live.try_recv().is_err(),
            "a second consecutive failure must not re-emit AppendFailureEntered"
        );
        assert_eq!(append_health.streak, 2);

        // "Rotate" the writer (T7-1-style, over the same watch channel
        // `apply_config` uses) to one that knows "target-group".
        let target_group_config = StoreConfig {
            groups: vec![GroupConfig {
                key: "target-group".to_string(),
                name: "Target".to_string(),
                period_ms: 100,
                tags: vec![TagColumn {
                    key: "t1".to_string(),
                    name: "T1".to_string(),
                    data_type: "i16".to_string(),
                    unit: None,
                    decimals: 0,
                }],
            }],
        };
        let writer2 = Arc::new(
            TsWriter::open(dir.path(), target_group_config, clock.clone())
                .await
                .expect("writer2 should open"),
        );
        writer_tx
            .send(writer2)
            .expect("the watch channel still has a live receiver in ctx");

        // Tick 3: now genuinely succeeds - the recovery edge.
        record_group(
            &group,
            Some(&good),
            (T0_MS + 1_200, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        let evt = live
            .try_recv()
            .expect("a recovery event should have been emitted");
        assert_eq!(evt.kind, EventKind::AppendFailureCleared);
        assert!(
            evt.detail.as_deref().is_some_and(|d| d.contains('2')),
            "the recovery detail should mention the 2-failure streak that just ended: {:?}",
            evt.detail
        );
        assert_eq!(append_health.streak, 0);

        // Tick 4: healthy - no repeat event.
        record_group(
            &group,
            Some(&good),
            (T0_MS + 1_300, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        assert!(live.try_recv().is_err());
    }

    /// #424 (owner decision 2026-09-24): a wall-clock jump of a day or more
    /// between reading a tick's `ptime` and the `append` call makes
    /// `TsWriter::append` reject that one sample
    /// (`TstoreError::PtimeOutsideFileDate` - the writer has already rotated
    /// to the new date's file, which the old `ptime` cannot be found in).
    /// The sample is dropped, the rejection goes through the ordinary
    /// append-failure path (`eprintln!` + `AppendFailureEntered` on the edge),
    /// and the very next tick - whose `ptime` comes from the jumped clock -
    /// is written normally and emits `AppendFailureCleared`. No retry of the
    /// dropped sample, and nothing stops.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clock_jump_of_a_day_drops_one_sample_as_an_append_failure_and_recovers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manual = Arc::new(ManualClock::new(T0_MS, 9 * 3_600_000));
        let clock: Arc<dyn Clock> = manual.clone();
        let config = StoreConfig {
            groups: vec![GroupConfig {
                key: "g".to_string(),
                name: "G".to_string(),
                period_ms: 100,
                tags: vec![TagColumn {
                    key: "t1".to_string(),
                    name: "T1".to_string(),
                    data_type: "f64".to_string(),
                    unit: None,
                    decimals: 0,
                }],
            }],
        };
        let writer = Arc::new(
            TsWriter::open(dir.path(), config, clock.clone())
                .await
                .expect("writer should open"),
        );
        let (writer_tx, writer_rx) = watch::channel(writer.clone());

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("sqlite memory pool");
        let events = EventSink::new(pool);
        let mut live = events.subscribe();
        let ctx = TaskContext {
            writer_rx,
            clock: clock.clone(),
            current: CurrentValuesHandle::new(clock.clone()),
            events,
            status: Arc::new(RwLock::new(HashMap::new())),
            timing: TimingMap::default(),
            backoff: BackoffConfig::default(),
            simulation: false,
            factory: crate::client::broker_client_factory(Arc::new(HashMap::new())),
        };
        let group = GroupPlan {
            key: "g".to_string(),
            period: Duration::from_millis(100),
            period_ms: 100,
            requests: vec![],
            external_names: vec![],
            tags: vec![crate::config::TagPlan {
                key: "t1".to_string(),
                scaling: None,
                thresholds: Thresholds::default(),
            }],
        };
        let mut threshold_state = vec![None];
        let mut append_health = AppendHealth::default();
        let value = |v: f64| [Ok(Reading::good(Value::F64(v)))];

        // Tick 1: normal.
        record_group(
            &group,
            Some(&value(1.0)),
            (manual.now_ms(), None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        assert!(live.try_recv().is_err());

        // Tick 2: `ptime` read, then the clock jumps 3 days forward before
        // the append (the writer rotates to the new date's file).
        let stale_ptime = manual.now_ms() + 100;
        manual.advance_ms(72 * 3_600_000);
        record_group(
            &group,
            Some(&value(2.0)),
            (stale_ptime, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        let evt = live.try_recv().expect("the failure edge should be emitted");
        assert_eq!(evt.kind, EventKind::AppendFailureEntered);
        let detail = evt.detail.expect("detail");
        assert!(
            detail.contains("書き込めません"),
            "the reason should be the #424 rejection: {detail}"
        );
        assert!(live.try_recv().is_err());
        assert_eq!(append_health.streak, 1);

        // Confirm the reason directly, too: the same append is rejected
        // with the #424 error (and is still not written).
        let err = writer
            .append("g", stale_ptime, &[Some(2.0)])
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::PtimeOutsideFileDate { .. }));

        // Tick 3: `ptime` from the jumped clock - written, recovery edge.
        let fresh_ptime = manual.now_ms();
        record_group(
            &group,
            Some(&value(3.0)),
            (fresh_ptime, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        let evt = live
            .try_recv()
            .expect("the recovery edge should be emitted");
        assert_eq!(evt.kind, EventKind::AppendFailureCleared);
        assert!(live.try_recv().is_err());
        assert_eq!(append_health.streak, 0);

        // Tick 4: healthy, no event.
        record_group(
            &group,
            Some(&value(4.0)),
            (fresh_ptime + 100, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        assert!(live.try_recv().is_err());

        // On disk: ticks 1, 3, 4 - the dropped sample is nowhere.
        drop(ctx);
        drop(writer_tx);
        let writer = Arc::try_unwrap(writer).unwrap_or_else(|_| panic!("sole owner"));
        writer.close().await.unwrap();
        let mut stored = Vec::new();
        for file in banto_tstore::list_data_files(dir.path()).unwrap() {
            let reader = banto_tstore::TsReader::open(&file.path).await.unwrap();
            for sample in reader.read_range("g", i64::MIN, i64::MAX).await.unwrap() {
                stored.push((sample.ptime_ms, sample.values[0]));
            }
        }
        stored.sort_by_key(|(p, _)| *p);
        assert_eq!(
            stored,
            vec![
                (T0_MS, Some(1.0)),
                (fresh_ptime, Some(3.0)),
                (fresh_ptime + 100, Some(4.0)),
            ]
        );
    }

    /// What two 100 ms external groups on one connection left behind.
    struct TwoGroupRun {
        /// (group, ptime) -> the row's value.
        rows: std::collections::BTreeMap<(&'static str, i64), Option<f64>>,
        events: Vec<(EventKind, i64)>,
    }

    /// Run two external groups through one tick, the source Live at first.
    /// Every event write calls `meanwhile` with the number of events written
    /// before it: what happens while the first group's storage takes its time.
    async fn run_two_external_groups(
        meanwhile: impl Fn(usize, &ManualClock, &std::sync::Mutex<ExternalSnapshot>)
            + Send
            + Sync
            + 'static,
    ) -> TwoGroupRun {
        use crate::external::{ExternalQuality, ExternalReading};
        use std::sync::Mutex;

        struct Source(Arc<Mutex<ExternalSnapshot>>);
        impl ExternalSource for Source {
            fn snapshot(&self, _: &str) -> ExternalSnapshot {
                self.0.lock().unwrap().clone()
            }
        }
        type Meanwhile = dyn Fn(usize, &ManualClock, &Mutex<ExternalSnapshot>) + Send + Sync;
        struct SlowWrite {
            clock: Arc<ManualClock>,
            source: Arc<Mutex<ExternalSnapshot>>,
            written: Arc<Mutex<Vec<(EventKind, i64)>>>,
            meanwhile: Box<Meanwhile>,
        }
        impl crate::event::EventDestination for SlowWrite {
            fn submit(
                &self,
                event: CollectEvent,
                _: &tokio::sync::broadcast::Sender<CollectEvent>,
            ) {
                let mut written = self.written.lock().unwrap();
                (self.meanwhile)(written.len(), &self.clock, &self.source);
                written.push((event.kind, event.ts_ms));
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let manual = Arc::new(ManualClock::new(T0_MS, 9 * 3_600_000));
        let clock: Arc<dyn Clock> = manual.clone();
        let config = StoreConfig {
            groups: ["g1", "g2"]
                .map(|key| GroupConfig {
                    key: key.to_string(),
                    name: key.to_string(),
                    period_ms: 100,
                    tags: vec![TagColumn {
                        key: format!("{key}:t"),
                        name: "T".to_string(),
                        data_type: "f64".to_string(),
                        unit: None,
                        decimals: 0,
                    }],
                })
                .to_vec(),
        };
        let writer = Arc::new(
            TsWriter::open(dir.path(), config, clock.clone())
                .await
                .expect("writer should open"),
        );
        let (writer_tx, writer_rx) = watch::channel(writer.clone());
        let reading = ExternalReading {
            value: Some(1.0),
            quality: ExternalQuality::Good,
        };
        let source = Arc::new(Mutex::new(ExternalSnapshot::live(HashMap::from([(
            "n".to_string(),
            reading,
        )]))));
        let written = Arc::new(Mutex::new(Vec::new()));
        let status: StatusMap = Arc::new(RwLock::new(HashMap::new()));
        let timing = TimingMap::default();
        let ctx = TaskContext {
            writer_rx,
            clock: clock.clone(),
            current: CurrentValuesHandle::new(clock.clone()),
            events: EventSink::with_destination(Arc::new(SlowWrite {
                clock: manual.clone(),
                source: source.clone(),
                written: written.clone(),
                meanwhile: Box::new(meanwhile),
            })),
            status: status.clone(),
            timing: timing.clone(),
            backoff: BackoffConfig::default(),
            simulation: false,
            factory: crate::client::broker_client_factory(Arc::new(HashMap::new())),
        };
        let group = |key: &str| GroupPlan {
            key: key.to_string(),
            period: Duration::from_millis(100),
            period_ms: 100,
            requests: vec![],
            external_names: vec!["n".to_string()],
            tags: vec![crate::config::TagPlan {
                key: format!("{key}:t"),
                scaling: None,
                thresholds: Thresholds::default(),
            }],
        };
        let plan = ConnectionPlan {
            key: "conn:1".to_string(),
            config: crate::config::ProtocolConfig::External,
            simulation: false,
            groups: vec![group("g1"), group("g2")],
        };
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run_external_connection(
            plan,
            ctx,
            Arc::new(Source(source)),
            stop_rx,
        ));
        // The status appears once the ticks are chosen; only then move on.
        let wait_for = |done: Box<dyn Fn() -> bool + Send>| async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !done() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("timed out");
        };
        let seen = status.clone();
        wait_for(Box::new(move || {
            seen.read().unwrap().contains_key("conn:1")
        }))
        .await;
        manual.advance_ms(100);
        let seen = timing.clone();
        wait_for(Box::new(move || seen.read().unwrap().contains_key("g2"))).await;
        stop_tx.send(true).unwrap();
        task.await.unwrap();

        // The rows, not the current values: g1 may already have gone round
        // again for the new tick when the stop arrives.
        drop(writer_tx);
        let writer = Arc::try_unwrap(writer).unwrap_or_else(|_| panic!("sole owner"));
        writer.close().await.unwrap();
        let mut rows = std::collections::BTreeMap::new();
        for file in banto_tstore::list_data_files(dir.path()).unwrap() {
            let reader = banto_tstore::TsReader::open(&file.path).await.unwrap();
            for key in ["g1", "g2"] {
                for sample in reader.read_range(key, i64::MIN, i64::MAX).await.unwrap() {
                    rows.insert((key, sample.ptime_ms), sample.values[0]);
                }
            }
        }
        let events = written.lock().unwrap().clone();
        TwoGroupRun { rows, events }
    }

    /// The first group's storage (here: the link event) runs into the next
    /// tick while the link drops: the second group must not record the view
    /// taken before that tick.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_external_group_on_a_newer_tick_takes_a_new_snapshot() {
        let run = run_two_external_groups(|written, clock, source| {
            if written == 0 {
                clock.advance_ms(100);
                *source.lock().unwrap() = ExternalSnapshot::down(None);
            }
        })
        .await;
        let rows = &run.rows;
        assert_eq!(rows.get(&("g1", T0_MS + 100)), Some(&Some(1.0)));
        assert_eq!(rows.get(&("g2", T0_MS + 200)), Some(&None), "{rows:?}");
        assert_eq!(
            run.events,
            vec![
                (EventKind::PlcConnected, T0_MS + 100),
                (EventKind::PlcDisconnected, T0_MS + 200),
            ]
        );
    }

    /// The clock goes back 2 s during the first group's storage and the link
    /// drops: the second group's tick is chosen anew and is *older* than the
    /// view taken before, which must not be recorded as that tick's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_external_group_after_a_clock_step_back_takes_a_new_snapshot() {
        let run = run_two_external_groups(|written, clock, source| match written {
            0 => {
                clock.advance_ms(-2_000);
                *source.lock().unwrap() = ExternalSnapshot::down(None);
            }
            // The regression event, written while the second group is being
            // decided on: its next tick comes within the same wake-up.
            1 => clock.advance_ms(100),
            _ => {}
        })
        .await;
        let rows = &run.rows;
        assert_eq!(rows.get(&("g1", T0_MS + 100)), Some(&Some(1.0)));
        assert_eq!(rows.get(&("g2", T0_MS - 1_800)), Some(&None), "{rows:?}");
        assert!(
            rows.iter()
                .all(|(&(_, ptime), value)| ptime >= T0_MS || value.is_none()),
            "{rows:?}"
        );
        assert_eq!(
            run.events,
            vec![
                (EventKind::PlcConnected, T0_MS + 100),
                (EventKind::ClockRegressionEntered, T0_MS - 1_900),
                (EventKind::PlcDisconnected, T0_MS - 1_800),
            ]
        );
    }

    fn reading_of(value: Value, quality: ReadQuality) -> Result<Reading, ItemError> {
        Ok(Reading::new(value, quality, None))
    }

    #[test]
    fn classify_plc_maps_good_uncertain_and_the_rest() {
        let scaling = banto_tags::Scaling {
            raw_lo: 0.0,
            raw_hi: 10.0,
            eng_lo: 0.0,
            eng_hi: 100.0,
        };
        let good = reading_of(Value::F64(5.0), ReadQuality::Good);
        assert_eq!(
            classify_plc(Some(&good), None),
            TagTick {
                shown: Some(5.0),
                quality: Quality::Good,
                recorded: Some(5.0),
                source_time_ms: None
            }
        );
        let good_bit = reading_of(Value::Bit(true), ReadQuality::Good);
        assert_eq!(classify_plc(Some(&good_bit), None).recorded, Some(1.0));

        // Uncertain: shown (scaled), Stale, nothing recorded.
        let unc = reading_of(Value::F64(5.0), ReadQuality::Uncertain);
        assert_eq!(
            classify_plc(Some(&unc), Some(&scaling)),
            TagTick {
                shown: Some(50.0),
                quality: Quality::Stale,
                recorded: None,
                source_time_ms: None
            }
        );
        let unc_bit = reading_of(Value::Bit(false), ReadQuality::Uncertain);
        assert_eq!(
            classify_plc(Some(&unc_bit), None),
            TagTick {
                shown: Some(0.0),
                quality: Quality::Stale,
                recorded: None,
                source_time_ms: None
            }
        );
        // A non-finite Uncertain value is Bad, never a shown Stale.
        let nan = reading_of(Value::F64(f64::NAN), ReadQuality::Uncertain);
        assert_eq!(classify_plc(Some(&nan), None).quality, Quality::Bad);

        // Str / per-item error / no reading -> Bad.
        let s = reading_of(Value::Str("x".into()), ReadQuality::Good);
        assert_eq!(classify_plc(Some(&s), None).quality, Quality::Bad);
        let err: Result<Reading, ItemError> = Err(ItemError::Device(
            banto_driver_api::DeviceError::new(1, "boom"),
        ));
        let tick = classify_plc(Some(&err), None);
        assert_eq!(
            (tick.shown, tick.quality, tick.recorded),
            (None, Quality::Bad, None)
        );
        assert_eq!(classify_plc(None, None).quality, Quality::Bad);
    }

    /// Uncertain is a stored Stale: shown with its value, recorded as no
    /// value, no threshold judgement, `last_good_ms` kept; the next Good tick
    /// is Good again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_uncertain_reading_is_a_stored_stale_not_judged_and_not_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(T0_MS, 9 * 3_600_000));
        let column = |key: &str| TagColumn {
            key: key.to_string(),
            name: key.to_string(),
            data_type: "f32".to_string(),
            unit: None,
            decimals: 0,
        };
        let config = StoreConfig {
            groups: vec![GroupConfig {
                key: "g".to_string(),
                name: "G".to_string(),
                period_ms: 100,
                tags: vec![column("u"), column("g")],
            }],
        };
        let writer = Arc::new(
            TsWriter::open(dir.path(), config, clock.clone())
                .await
                .expect("writer should open"),
        );
        let (writer_tx, writer_rx) = watch::channel(writer.clone());
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("sqlite memory pool");
        crate::migrate(&pool).await.expect("collect_events");
        let events = EventSink::new(pool);
        let mut live = events.subscribe();
        let ctx = TaskContext {
            writer_rx,
            clock: clock.clone(),
            current: CurrentValuesHandle::new(clock.clone()),
            events,
            status: Arc::new(RwLock::new(HashMap::new())),
            timing: TimingMap::default(),
            backoff: BackoffConfig::default(),
            simulation: false,
            factory: crate::client::broker_client_factory(Arc::new(HashMap::new())),
        };
        let plan = |key: &str| crate::config::TagPlan {
            key: key.to_string(),
            scaling: None,
            thresholds: Thresholds {
                hh: None,
                h: Some(80.0),
                l: None,
                ll: None,
            },
        };
        let group = GroupPlan {
            key: "g".to_string(),
            period: Duration::from_millis(100),
            period_ms: 100,
            requests: vec![],
            external_names: vec![],
            tags: vec![plan("u"), plan("g")],
        };
        let mut threshold_state = vec![None, None];
        let mut append_health = AppendHealth::default();
        let batch_of = |q: ReadQuality, v: f64| {
            vec![
                reading_of(Value::F64(v), q),
                reading_of(Value::F64(1.0), ReadQuality::Good),
            ]
        };

        // 100: Good below H. 200: Uncertain above H. 300: Good above H.
        for (q, v, at) in [
            (ReadQuality::Good, 50.0, 100),
            (ReadQuality::Uncertain, 90.0, 200),
        ] {
            record_group(
                &group,
                Some(&batch_of(q, v)),
                (T0_MS + at, None),
                &ctx,
                "conn:1",
                &mut threshold_state,
                &mut append_health,
            )
            .await;
        }
        let r = ctx.current.snapshot_readings();
        assert_eq!(r["u"].sample.quality, Quality::Stale);
        assert_eq!(r["u"].sample.value, Some(90.0));
        assert_eq!(r["u"].last_good_ms, Some(T0_MS + 100));
        assert_eq!(r["g"].sample.quality, Quality::Good);
        assert!(live.try_recv().is_err(), "Uncertain above H must not fire");

        // Observe the cache synchronously from the first tag's threshold
        // event. A per-tag publisher still exposes g's old timestamp here.
        struct Observe(CurrentValuesHandle);
        impl crate::event::EventDestination for Observe {
            fn submit(
                &self,
                event: CollectEvent,
                live: &tokio::sync::broadcast::Sender<CollectEvent>,
            ) {
                let snapshot = self.0.samples_at(&["u", "g"], event.ts_ms);
                assert_eq!(snapshot[0].unwrap().ptime_ms, event.ts_ms);
                assert_eq!(snapshot[1].unwrap().ptime_ms, event.ts_ms);
                live.send(event).unwrap();
            }
        }
        let events = EventSink::with_destination(Arc::new(Observe(ctx.current.clone())));
        let mut live = events.subscribe();
        let ctx = TaskContext { events, ..ctx };
        record_group(
            &group,
            Some(&batch_of(ReadQuality::Good, 90.0)),
            (T0_MS + 300, None),
            &ctx,
            "conn:1",
            &mut threshold_state,
            &mut append_health,
        )
        .await;
        let r = ctx.current.snapshot_readings();
        assert_eq!(r["u"].sample.quality, Quality::Good);
        assert_eq!(r["u"].last_good_ms, Some(T0_MS + 300));
        let evt = live.try_recv().expect("Good above H enters H");
        assert_eq!(evt.kind, EventKind::ThresholdEntered);

        drop(ctx);
        drop(writer_tx);
        let writer = Arc::try_unwrap(writer).unwrap_or_else(|_| panic!("sole owner"));
        writer.close().await.unwrap();
        let mut stored = Vec::new();
        for file in banto_tstore::list_data_files(dir.path()).unwrap() {
            let reader = banto_tstore::TsReader::open(&file.path).await.unwrap();
            for sample in reader.read_range("g", i64::MIN, i64::MAX).await.unwrap() {
                stored.push((sample.ptime_ms, sample.values.clone()));
            }
        }
        stored.sort_by_key(|(p, _)| *p);
        assert_eq!(
            stored,
            vec![
                (T0_MS + 100, vec![Some(50.0), Some(1.0)]),
                (T0_MS + 200, vec![None, Some(1.0)]),
                (T0_MS + 300, vec![Some(90.0), Some(1.0)]),
            ]
        );
    }

    /// The owner's ordering case: no answer -> Uncertain -> Good -> Uncertain ->
    /// Good on one tag. The device's time (`source_time_ms`) and `last_good_ms`
    /// move only on a Good sample and are held through Uncertain; Uncertain is
    /// shown but never recorded; a Good tag beside it is unaffected.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn source_time_follows_good_and_is_held_through_no_answer_and_uncertain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let clock: Arc<dyn Clock> = Arc::new(ManualClock::new(T0_MS, 9 * 3_600_000));
        let column = |key: &str| TagColumn {
            key: key.to_string(),
            name: key.to_string(),
            data_type: "f32".to_string(),
            unit: None,
            decimals: 0,
        };
        let config = StoreConfig {
            groups: vec![GroupConfig {
                key: "g".to_string(),
                name: "G".to_string(),
                period_ms: 100,
                tags: vec![column("u"), column("g")],
            }],
        };
        let writer = Arc::new(
            TsWriter::open(dir.path(), config, clock.clone())
                .await
                .expect("writer should open"),
        );
        let (writer_tx, writer_rx) = watch::channel(writer.clone());
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("sqlite memory pool");
        crate::migrate(&pool).await.expect("collect_events");
        let ctx = TaskContext {
            writer_rx,
            clock: clock.clone(),
            current: CurrentValuesHandle::new(clock.clone()),
            events: EventSink::new(pool),
            status: Arc::new(RwLock::new(HashMap::new())),
            timing: TimingMap::default(),
            backoff: BackoffConfig::default(),
            simulation: false,
            factory: crate::client::broker_client_factory(Arc::new(HashMap::new())),
        };
        let plan = |key: &str| crate::config::TagPlan {
            key: key.to_string(),
            scaling: None,
            thresholds: Thresholds {
                hh: None,
                h: None,
                l: None,
                ll: None,
            },
        };
        let group = GroupPlan {
            key: "g".to_string(),
            period: Duration::from_millis(100),
            period_ms: 100,
            requests: vec![],
            external_names: vec![],
            tags: vec![plan("u"), plan("g")],
        };
        let mut threshold_state = vec![None, None];
        let mut append_health = AppendHealth::default();
        let err: Result<Reading, ItemError> = Err(ItemError::Device(
            banto_driver_api::DeviceError::new(1, "no answer"),
        ));
        let at = |q: ReadQuality, v: f64, st: i64| -> Result<Reading, ItemError> {
            Ok(Reading::new(Value::F64(v), q, Some(T0_MS + st)))
        };
        // (offset, the u outcome, shown, quality, last_good, source_time)
        type Case = (
            i64,
            Result<Reading, ItemError>,
            Option<f64>,
            Quality,
            Option<i64>,
            Option<i64>,
        );
        let cases: Vec<Case> = vec![
            (100, err, None, Quality::Bad, None, None),
            (
                200,
                at(ReadQuality::Uncertain, 90.0, 150),
                Some(90.0),
                Quality::Stale,
                None,
                None,
            ),
            (
                300,
                at(ReadQuality::Good, 80.0, 260),
                Some(80.0),
                Quality::Good,
                Some(T0_MS + 300),
                Some(T0_MS + 260),
            ),
            (
                400,
                at(ReadQuality::Uncertain, 70.0, 390),
                Some(70.0),
                Quality::Stale,
                Some(T0_MS + 300),
                Some(T0_MS + 260),
            ),
            (
                500,
                at(ReadQuality::Good, 60.0, 480),
                Some(60.0),
                Quality::Good,
                Some(T0_MS + 500),
                Some(T0_MS + 480),
            ),
        ];
        // `quality_since_ms` is the tick that last changed the quality.
        let since = [100, 200, 300, 400, 500];
        for ((off, u, shown, quality, last_good, source), since) in cases.into_iter().zip(since) {
            let batch = vec![u, reading_of(Value::F64(1.0), ReadQuality::Good)];
            record_group(
                &group,
                Some(&batch),
                (T0_MS + off, None),
                &ctx,
                "conn:1",
                &mut threshold_state,
                &mut append_health,
            )
            .await;
            let r = ctx.current.snapshot_readings();
            assert_eq!(r["u"].sample.value, shown, "value at {off}");
            assert_eq!(r["u"].sample.quality, quality, "quality at {off}");
            assert_eq!(r["u"].last_good_ms, last_good, "last_good_ms at {off}");
            assert_eq!(r["u"].source_time_ms, source, "source_time_ms at {off}");
            assert_eq!(
                r["u"].quality_since_ms,
                Some(T0_MS + since),
                "quality_since_ms at {off}"
            );
            // The neighbour: Good, 1.0, receive time = this tick, no device time.
            assert_eq!(r["g"].sample.quality, Quality::Good);
            assert_eq!(r["g"].sample.value, Some(1.0));
            assert_eq!(r["g"].last_good_ms, Some(T0_MS + off));
            assert_eq!(r["g"].source_time_ms, Some(T0_MS + off));
        }

        drop(ctx);
        drop(writer_tx);
        let writer = Arc::try_unwrap(writer).unwrap_or_else(|_| panic!("sole owner"));
        writer.close().await.unwrap();
        let mut stored = Vec::new();
        for file in banto_tstore::list_data_files(dir.path()).unwrap() {
            let reader = banto_tstore::TsReader::open(&file.path).await.unwrap();
            for sample in reader.read_range("g", i64::MIN, i64::MAX).await.unwrap() {
                stored.push((sample.ptime_ms, sample.values.clone()));
            }
        }
        stored.sort_by_key(|(p, _)| *p);
        // Recorded at the period time; the device time never shows up, and
        // neither the no-answer nor the Uncertain ticks record a value.
        assert_eq!(
            stored,
            vec![
                (T0_MS + 100, vec![None, Some(1.0)]),
                (T0_MS + 200, vec![None, Some(1.0)]),
                (T0_MS + 300, vec![Some(80.0), Some(1.0)]),
                (T0_MS + 400, vec![None, Some(1.0)]),
                (T0_MS + 500, vec![Some(60.0), Some(1.0)]),
            ]
        );
    }
}
