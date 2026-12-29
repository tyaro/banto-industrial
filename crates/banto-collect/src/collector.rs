//! [`Collector`]: the running engine. Opens the time-series store, spawns one
//! task per connection, and exposes the three things the UI consumes - the
//! current-value cache, per-connection status, and the live event stream -
//! plus a clean [`Collector::stop`] that drains every task and flushes the
//! writer so no buffered row is lost.
//!
//! ## T7-1: online partial reconfiguration (docs/hub/tag-server-design.md §4.3)
//!
//! > 実現の土台は現行アーキテクチャに既にある: `banto-collect` は**接続毎に
//! > 1タスク**なので、(c) の「接続単位の入れ替え」は自然な粒度。必要なのは
//! > Collector 全体でなく**接続単位の部分再構成 API**... 適用は**編集
//! > トランザクション単位の all-or-nothing**: 検証を通った変更だけが
//! > revision を進める。中途半端な構成が外部へ見える瞬間を作らない。
//!
//! [`Collector::apply_config`] is that API. Its contract is "the influence
//! radius of a config change is exactly the connections that changed" - an
//! unchanged connection's task is never stopped, never respawned, and its
//! collection never so much as blips, no matter what else in the config
//! changed. Three structural changes make that possible, each mirroring a
//! constraint discovered while auditing the pre-T7-1 code (see this task's
//! completion report for the full derivation):
//!
//! 1. **Per-connection stop, not a shared one.** `Collector::tasks`
//!    is keyed by connection key, each entry owning its own
//!    `watch::Sender<bool>` - stopping connection B can never touch A's
//!    channel. [`Collector::stop`] simply signals and joins every entry -
//!    **every entry is signalled before the first join** (#588, see
//!    "Stopping several tasks at once" below).
//! 2. **The writer's save queue is a `watch` channel, not a bare `Arc`.**
//!    Every task holds a `watch::Receiver` of the current writer's queue (via
//!    `TaskContext::queue_rx`, see "Reading and saving are separate" below) and
//!    re-borrows it fresh for every row (`task.rs::record_ticks`) instead
//!    of caching the `Arc` for its lifetime. This is what lets `apply_config`
//!    rotate the writer - which it must do whenever the *aggregate* collected
//!    tag/group set changes, because `banto-tstore`'s frozen-schema design
//!    means any such change needs a new file - **without stopping a single
//!    task**: every live task (changed or not) simply starts queueing for the
//!    new file on its very next tick.
//! 3. **`Collector` retains the [`CollectorConfig`] it is currently running**,
//!    so a later `apply_config` call has something to diff the caller's new
//!    snapshot against - exactly as the caller passed it in (R2b-3a-3: the
//!    collector no longer bakes timeout overrides or a simulator's address
//!    into the plan a task runs with; the broker owns both, see the "T9-1
//!    addendum" below).
//!
//! ## Reading and saving are separate (2026-12-28)
//!
//! docs/crates/banto-collect-save-queue-design.md. A connection task never
//! waits for storage: it puts each row in the current writer's queue and goes
//! back to its next tick. One saver per writer (`crate::save`) takes the rows
//! out in order and appends them, so a stalled disk, a date rotation or a
//! retention prune holding the writer delays the records but costs no tick.
//! The orderings this module keeps:
//!
//! - **Stopping**: every connection task has ended -> the queue is closed and
//!   emptied -> the writer is closed (final flush) -> `collection_stopped`.
//! - **Rotating the writer**: distribute the new writer's queue -> close the
//!   old queue -> empty it -> close the old writer. A task pushes inside the
//!   `watch` borrow, so once `send_replace` has returned no row can enter the
//!   old queue. The new writer has its own queue and saver: however long the
//!   old one is stuck, reading and the new writer's saving go on. Only
//!   `apply_config` itself waits for the old writer, as it always did.
//! - **Pruning, archiving, closing days**: a date is held by the queue until
//!   its rows are in the writer's buffer, and the writer asks for the dates
//!   held by *every* queue of this collector
//!   ([`TsWriter::with_held_dates`]), so whoever prunes through
//!   [`Collector::writer_handle`] cannot miss them.
//! - **Dropping the collector without `stop`**: the connection tasks notice
//!   their stop channel closing and end - after the read they are in, whose
//!   row is still queued. When the last of them is gone, so is the `watch`
//!   value (`crate::save::SaveInput`), which closes the queue: the saver saves
//!   what is queued, closes the writer and ends too (nothing waits for it, and
//!   there is no `collection_stopped`).
//!
//! What is on disk is answered by [`Collector::save_status`], never by the
//! outcome of an append.
//!
//! ### Why the steps inside `apply_config` run in this exact order
//!
//! 1. **Diff first** (pure, no side effects) - classifies every connection
//!    key into added/removed/replaced/unchanged by comparing
//!    `crate::config::ConnectionPlan` equality (now `PartialEq` end to end
//!    - see `config.rs`).
//! 2. **Open the new writer, if needed, before touching anything else.**
//!    This is the all-or-nothing anchor: `TsWriter::open_with_options` either
//!    succeeds (and every later step proceeds) or fails and returns `Err`
//!    immediately, with not one task stopped and `self.config` untouched -
//!    the caller sees the collector in exactly the state it was in before
//!    calling. Every step after this point is expected to succeed (stopping
//!    an already-running task, spawning a new one) and is not wrapped in the
//!    same "roll everything back on failure" discipline; the design's
//!    all-or-nothing guarantee is specifically about the storage-schema
//!    commit point, not the whole operation being transactional in the
//!    database-ACID sense.
//! 3. **Stop and join removed/replaced connections' tasks.** Done before the
//!    writer is redistributed so that a connection whose *plan* changed
//!    never gets a chance to read stale data with its old task.
//! 4. **Distribute the new writer** (the old one is retired later, in step
//!    5b). Must happen *before* step 5 (spawning new tasks): `TsWriter::append`'s
//!    unknown-group error never stops the hot loop
//!    (`save.rs`; H4, 2026-08-08 owner decision,
//!    docs/improvement-plan.md - the failure itself is now recorded, an
//!    `eprintln!` plus an `append_failure_entered`/`append_failure_cleared`
//!    `collect_events` pair, but is still never fatal, by design), so a
//!    newly spawned task reading a brand-new group must never see the *old*
//!    writer, which has no schema for that group at all - every row it tried
//!    to write would still be permanently lost (no retry, no backfill),
//!    merely no longer silently so. **Distributed with `send_replace`, not
//!    `send`** - see step 4's own comment in the code (#341: `send` silently
//!    keeps the old value when the channel momentarily has no receivers,
//!    which happens whenever the only connection is `replaced`).
//! 5. **Spawn tasks for added/replaced connections** - now guaranteed to
//!    subscribe to a writer that already knows about every group they read.
//!    **Step 5b - retire the old writer, non-fatally** (#341 レビュー対応,
//!    2026-09-14). The same `SaveWorker::close` that `stop` uses: the rows
//!    still queued for the old file are saved, then the writer is closed
//!    (`save.rs::retire_writer` has the `Arc::try_unwrap`-or-flush fallback).
//!    **It runs after the spawn (not before) and its
//!    failure is logged rather than returned**: when it sat before step 5 and
//!    propagated with `?`, a failing final flush of the *old* file left the
//!    collector with the new writer distributed, `self.config` still the old
//!    one, and **no task at all** for every added/replaced connection - the
//!    caller (`banto-hub`'s `CollectorManager`) would report failure while
//!    the run silently collected nothing. The rows at risk are the old
//!    file's last unflushed buffer (counted as dropped, with a
//!    `save_dropped_*` pair), which no longer affects whether the new
//!    configuration is running.
//! 6. **`retain` the current-value cache, status and timing maps** down to the
//!    new config's live tag/connection/group keys, so a removed one does
//!    not linger forever with a slowly-staling last-known value.
//! 7. **Adopt `new_config` as `self.config`** - the point of no return, done
//!    last so every earlier step could still consult the *old* config.
//!
//! Deliberately unchanged connections are never touched by any of steps
//! 2-6 above other than the writer broadcast in step 4, which they observe
//! passively (re-borrowing on their own next tick) - this is the whole
//! mechanism that keeps their collection running without interruption.
//!
//! ### T9-1 addendum: simulated connections (docs/archive/ux-plan.md §1)
//!
//! Until R2b-3a-3 a connection whose [`crate::config::ConnectionPlan::simulation`]
//! was `true` got an in-process simulator started here, in lockstep with its
//! task, and the task dialed the simulator instead of the real host. Since
//! R2b-3a-3 every PLC connection is read through a broker session the host
//! ensured before calling this collector, so the simulator's address has to
//! be known before that - the host's [`crate::BrokerSimRegistry`] starts the
//! simulator and substitutes its address in the session's settings
//! (docs/hub/driver/banto-hub-driver-io-design.md §8; [`crate::BrokerSessions`] does it for
//! ChronoGazer). `simulation` still participates in the plan's `PartialEq` and
//! still decides whether the connection's ticks are recorded.
//!
//! ### #383 段階3 P3 addendum: external connections
//!
//! A `"push"` connection's plan ([`crate::config::ProtocolConfig::External`])
//! gets `crate::task::run_external_connection` instead of `run_connection`,
//! sampling the [`ExternalSource`] handed to
//! [`Collector::start_with_sources`] - the one place a source enters the
//! engine, kept for the collector's life so `apply_config` can spawn an
//! added/replaced external connection with it too. It is otherwise an
//! ordinary connection task in every step above (its own stop channel, the
//! shared writer `watch`, the same cache/status/events), and never has a
//! simulator. A config with external connections and no source is refused
//! ([`CollectError::Config`]) rather than left reading "not Live" forever -
//! at start, and also by `apply_config` on a collector started without a
//! source (checked first, before anything is touched: the collector stays
//! exactly as it was, PR #578 review).
//!
//! ### Stopping several tasks at once (#588)
//!
//! A connection task only notices its stop signal between reads
//! (`task.rs::run_connection` awaits `read_batch` inside the select arm), so
//! a task blocked on a PLC that does not answer stops only when that read
//! gives up (the response timeout, 1 s by default). Signalling and joining
//! one task at a time therefore made a stop take roughly *N times* that
//! wait: 20 unresponsive connections took 4.7 s, 80 took 12.4 s on real
//! hardware - longer than banto-hub's shell exit budget (5 s on OS
//! shutdown, 15 s from the tray) and ChronoGazer's (5 s), which then cut the
//! final flush and `collection_stopped` off.
//!
//! [`Collector::stop`] and `apply_config`'s step 3 therefore go through
//! `stop_tasks`: **send every stop signal first, then join**. The joins are
//! still awaited one after another, but every task is already winding down
//! concurrently, so the whole stop takes about one task's worth of waiting.
//! What is deliberately *not* changed:
//!
//! - **The ordering promises.** The final flush (the single writer) and
//!   `collection_stopped` still happen once, after *every* task has been
//!   joined - i.e. after the last row has entered the queue.
//! - **A failed task does not block the rest.** A task that panicked yields
//!   a `JoinError` that is ignored exactly as before; every other task has
//!   already been signalled and is still joined, and the flush still runs.
//! - **No per-task timeout or `abort`.** Aborting a task mid-append would
//!   weaken the "no buffered row is lost" guarantee; the wait is bounded by
//!   the broker's own bound on a read instead (design §5.5).
//!
//! ### Why no `collection_started`/`collection_stopped` event
//!
//! Those two [`EventKind`] variants mean "the whole engine started/stopped"
//! (docs/chronogazer/recorder-requirements.md §3.5) - `apply_config` is neither; it is a
//! reconfiguration of a collector that is already running and remains
//! running. Emitting either would mislead a UI/audit log into thinking
//! collection paused. The connection-scoped lifecycle events
//! (`plc_connected`/`plc_disconnected`/`plc_reconnected`) still flow
//! naturally from whichever tasks actually get spawned/stopped - those are a
//! true per-connection fact, not a synthetic signal this method needs to
//! fabricate.
//!
//! ### The empty-config case
//!
//! `apply_config` never rejects `new_config.connections.is_empty()` as an
//! error the way [`Collector::start_with_client_factory`] does - a running
//! collector must be able to shrink to nothing without the caller having to
//! special-case "was this the last connection, so call `stop()` instead".
//! Every existing task is classified `removed` and stopped/joined normally;
//! no new writer is opened (there is nothing to open one *for* - a
//! `StoreConfig` with zero groups fails `TsWriter`'s own validation, and
//! rightly so), and the still-open writer is flushed once its queue is empty (not closed - the
//! collector may still be `apply_config`'d back to a non-empty state later)
//! once no task remains to trigger a flush on its own.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use banto_tstore::{Clock, DataPlace, TsWriter, WriterOptions};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

use crate::client::ClientFactory;
use crate::config::{CollectorConfig, ConnectionPlan, ProtocolConfig};
use crate::current::{CurrentValuesHandle, GoodHistory};
use crate::error::CollectError;
use crate::event::{CollectEvent, EventKind, EventSink, LIFECYCLE_SAVE_WAIT};
use crate::external::ExternalSource;
use crate::save::{
    SaveBoard, SaveInput, SaveStatus, SaveStatusHandle, SaveWorker, MAX_QUEUED_CELLS,
};
use crate::schedule::GroupTiming;
use crate::stall::StallWatch;
use crate::task::{
    reset_timing, retain_status, retain_timing, run_connection, run_external_connection,
    BackoffConfig, ConnectionStatus, StatusMap, TaskContext, TimingMap,
};

/// Tunables for [`Collector::start_with_client_factory`]. `Default` matches
/// the product defaults (recorder-requirements.md / plan.md I2 §2): 1s/30s
/// backoff, 3s connect / 1s response timeouts, and `banto-tstore`'s default
/// buffering. Tests shrink these for fast, deterministic runs.
#[derive(Debug, Clone, Copy)]
pub struct CollectorOptions {
    /// The connection tasks' own retry interval (how often to try reading
    /// again while the broker session is down).
    pub backoff: BackoffConfig,
    /// The broker sessions' connect timeout. Since R2b-3a-3 the collector
    /// itself never dials: [`crate::BrokerSessions::new`] hands this and
    /// [`Self::response_timeout`] to the drivers (`BrokerOptions::timeouts`,
    /// see [`Self::broker_options`]); banto-hub's broker has its own.
    pub connect_timeout: Duration,
    /// The broker sessions' response timeout (see [`Self::connect_timeout`]).
    pub response_timeout: Duration,
    pub writer_options: WriterOptions,
}

impl Default for CollectorOptions {
    fn default() -> Self {
        Self {
            backoff: BackoffConfig::default(),
            connect_timeout: Duration::from_secs(3),
            response_timeout: Duration::from_secs(1),
            writer_options: WriterOptions::default(),
        }
    }
}

impl CollectorOptions {
    /// The broker options for [`crate::BrokerSessions::new`] that match these
    /// tunables: the same backoff ladder and the two timeouts.
    pub fn broker_options(&self) -> banto_broker::BrokerOptions {
        banto_broker::BrokerOptions {
            backoff: banto_broker::BackoffConfig {
                base: self.backoff.base,
                cap: self.backoff.max,
                ..banto_broker::BackoffConfig::default()
            },
            timeouts: banto_broker::SessionTimeouts {
                connect: self.connect_timeout,
                response: self.response_timeout,
            },
            ..banto_broker::BrokerOptions::default()
        }
    }
}

/// One running connection's task handle plus the stop channel that only it
/// listens to (T7-1: replaces the old single collector-wide `stop_tx`, which
/// made a connection-scoped stop structurally impossible).
struct ConnectionTask {
    handle: JoinHandle<()>,
    stop_tx: watch::Sender<bool>,
}

/// What changed in one [`Collector::apply_config`] call - connection keys
/// grouped by how they were classified, plus whether the tstore writer
/// rotated to a new file. Every `Vec<String>` is sorted for deterministic
/// assertions in tests and stable logging.
#[derive(Debug, Clone, Default)]
pub struct ApplyReport {
    /// Connection keys present in the new config but not the old one - a new
    /// task was spawned for each.
    pub added: Vec<String>,
    /// Connection keys present in the old config but not the new one - each
    /// had its task stopped and joined.
    pub removed: Vec<String>,
    /// Connection keys present in both, but whose `crate::config::ConnectionPlan`
    /// differs (protocol config and/or groups/tags) - each had its old task
    /// stopped and joined, then a fresh task spawned from the new plan.
    pub replaced: Vec<String>,
    /// Connection keys present in both configs with byte-for-byte identical
    /// plans - their tasks were never touched.
    pub unchanged: Vec<String>,
    /// Whether the collected tag/group set changed enough to require a fresh
    /// `banto-tstore` file (a new `TsWriter` was opened and distributed via
    /// [`Collector`]'s writer `watch` channel). Independent of the
    /// added/removed/replaced/unchanged classification above - see
    /// `apply_config`'s doc comment (settings-only connection edits, e.g. a
    /// host/port change, replace the connection but never rotate the
    /// writer).
    pub writer_rotated: bool,
}

/// Shared read access to a [`Collector`]'s punctuality counters
/// ([`Collector::timing_handle`]).
#[derive(Debug, Clone)]
pub struct TimingHandle {
    map: TimingMap,
    save: SaveStatusHandle,
}

impl TimingHandle {
    /// The counters by group key, at this moment.
    pub fn snapshot(&self) -> HashMap<String, GroupTiming> {
        self.map.read().expect("timing map lock poisoned").clone()
    }

    /// The other half of "is collection keeping up": how saving is going, for
    /// the collector as a whole ([`Collector::save_status`]).
    pub fn save_status(&self) -> SaveStatus {
        self.save.snapshot()
    }
}

/// A running collection engine. Self-driving after [`Collector::start_with_client_factory`]
/// (recorder-requirements.md §4: runs independently of the UI); hold it for
/// the process lifetime and call [`Collector::stop`] to shut down cleanly.
pub struct Collector {
    /// The live writer, for the host app ([`Collector::writer_handle`]). The
    /// connection tasks never see it. Dropped before `saver` closes, so that
    /// the saver ends up with the only reference.
    writer_tx: watch::Sender<Arc<TsWriter>>,
    /// The live writer's save queue, broadcast to every connection task (T7-1:
    /// see this module's doc comment for why a `watch` channel rather than a
    /// bare `Arc` field). The channel holds the only [`SaveInput`]: dropping
    /// it closes the queue, so it is never stored anywhere else.
    queue_tx: watch::Sender<Arc<SaveInput>>,
    /// The live writer's saver.
    saver: SaveWorker,
    /// Every queue of this collector, for the status and the held dates.
    board: Arc<SaveBoard>,
    current: CurrentValuesHandle,
    status: StatusMap,
    timing: TimingMap,
    /// Ends by itself once this collector and its tasks are gone.
    stall: Arc<StallWatch>,
    events: EventSink,
    clock: Arc<dyn Clock>,
    /// Needed by [`Collector::apply_config`] to reopen a rotated writer at
    /// the same location `start_with_client_factory` originally used.
    /// #623 PR4: パスか握ったフォルダ（[`DataPlace`]）。再 open も同じ置き場で開く。
    place: DataPlace,
    /// Retained so `apply_config` can spawn added/replaced connections with
    /// the exact same backoff/buffering tuning the collector was started
    /// with, without the caller having to pass it again on every call.
    options: CollectorOptions,
    /// The pristine [`CollectorConfig`] currently applied - `apply_config`'s
    /// diff base. "Pristine" matters: see this module's doc comment point 3.
    config: CollectorConfig,
    tasks: HashMap<String, ConnectionTask>,
    /// #383 段階3 P3: the source external (`"push"`) connections sample, if
    /// the caller supplied one (this module's doc, "external connections").
    external: Option<Arc<dyn ExternalSource>>,
}

impl Collector {
    /// Open the store under `data_dir` (schema frozen from `config`), then
    /// spawn a task per connection and start collecting. Emits
    /// `collection_started`.
    ///
    /// `clock` is shared with the store (rotation) and the cache (staleness)
    /// so every "now" agrees; in production pass `Arc::new(SystemClock)`, in
    /// tests a `RunningClock` (a `ManualClock` that nobody moves never reaches
    /// the next tick, so nothing is ever collected). Fails with [`CollectError::Config`] if `config`
    /// has no connections (nothing to collect) or [`CollectError::Tstore`] if
    /// the store cannot be opened.
    ///
    /// Every PLC connection task reads through the client `factory` hands out
    /// for its key (R2b-3a-3: a broker read client,
    /// [`crate::broker_client_factory`]; banto-hub builds the handles from its
    /// own sessions, ChronoGazer from [`crate::BrokerSessions::sync`]). See
    /// [`crate::ClientFactory`]'s doc comment for the seam's contract.
    pub async fn start_with_client_factory(
        config: CollectorConfig,
        data_dir: &Path,
        clock: Arc<dyn Clock>,
        events: EventSink,
        options: CollectorOptions,
        factory: ClientFactory,
    ) -> Result<Self, CollectError> {
        Self::start_with_sources(config, data_dir, clock, events, options, factory, None).await
    }

    /// #383 段階3 P3: [`Self::start_with_client_factory`] plus the
    /// [`ExternalSource`] that external (`"push"`) connections sample. A
    /// config with external connections
    /// ([`CollectorConfig::has_external_connections`]) and `external = None`
    /// is refused with [`CollectError::Config`] before anything is opened.
    pub async fn start_with_sources(
        config: CollectorConfig,
        data_dir: &Path,
        clock: Arc<dyn Clock>,
        events: EventSink,
        options: CollectorOptions,
        factory: ClientFactory,
        external: Option<Arc<dyn ExternalSource>>,
    ) -> Result<Self, CollectError> {
        Self::start_in(
            config,
            DataPlace::Path(data_dir.to_path_buf()),
            clock,
            events,
            options,
            factory,
            external,
        )
        .await
    }

    /// [`Self::start_with_sources`] の置き場を [`DataPlace`] で受ける版（#623 PR4）。
    /// [`DataPlace::Managed`] なら書き手は日付ファイルを握ったフォルダの中で握ったまま開き
    /// （[`TsWriter::open_in`]）、[`Self::apply_config`] の再 open も同じ置き場を使う。
    pub async fn start_in(
        config: CollectorConfig,
        place: DataPlace,
        clock: Arc<dyn Clock>,
        events: EventSink,
        options: CollectorOptions,
        factory: ClientFactory,
        external: Option<Arc<dyn ExternalSource>>,
    ) -> Result<Self, CollectError> {
        Self::start_in_with_history(
            config,
            place,
            clock,
            events,
            options,
            factory,
            external,
            GoodHistory::new(),
        )
        .await
    }

    /// [`Self::start_in`] whose cache records usable samples into the
    /// caller's `good_history` (`crate::current` module doc "Received-good
    /// history"). Pass the same history to every start to keep "has this tag
    /// ever delivered a usable value" across collector restarts and
    /// [`Self::apply_config`]'s cache `retain` (banto-hub's 「未確認」).
    /// [`Self::start_in`] passes a fresh one, private to this collector.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_in_with_history(
        config: CollectorConfig,
        place: DataPlace,
        clock: Arc<dyn Clock>,
        events: EventSink,
        options: CollectorOptions,
        factory: ClientFactory,
        external: Option<Arc<dyn ExternalSource>>,
        good_history: GoodHistory,
    ) -> Result<Self, CollectError> {
        if config.connections.is_empty() {
            return Err(CollectError::Config(
                "収集対象がありません（有効な接続・グループ・タグを設定してください）".to_string(),
            ));
        }
        if external.is_none() && config.has_external_connections() {
            return Err(CollectError::Config(MISSING_EXTERNAL_SOURCE.to_string()));
        }

        let board = SaveBoard::new(MAX_QUEUED_CELLS);
        let writer = Arc::new(
            TsWriter::open_in(
                place.clone(),
                config.store_config.clone(),
                clock.clone(),
                options.writer_options,
            )
            .await?
            .with_held_dates(board.held_dates()),
        );
        let (saver, input) =
            SaveWorker::start(writer.clone(), &board, clock.clone(), events.clone());
        let (queue_tx, _queue_rx) = watch::channel(input);
        let (writer_tx, _writer_rx) = watch::channel(writer);

        let current = CurrentValuesHandle::with_good_history(clock.clone(), good_history);
        let status: StatusMap = Arc::new(RwLock::new(HashMap::new()));
        let timing = TimingMap::default();
        let stall = StallWatch::start();

        events
            .emit_and_wait(CollectEvent::lifecycle(
                clock.now_ms(),
                EventKind::CollectionStarted,
            ))
            .await;

        let mut tasks = HashMap::with_capacity(config.connections.len());
        for plan in &config.connections {
            let ctx = TaskContext {
                queue_rx: queue_tx.subscribe(),
                clock: clock.clone(),
                current: current.clone(),
                events: events.clone(),
                status: status.clone(),
                timing: timing.clone(),
                stall: stall.clone(),
                backoff: options.backoff,
                simulation: plan.simulation,
                factory: factory.clone(),
            };
            let task = spawn_task(plan.clone(), ctx, external.as_ref());
            tasks.insert(plan.key.clone(), task);
        }

        Ok(Self {
            writer_tx,
            queue_tx,
            saver,
            board,
            current,
            status,
            timing,
            stall,
            events,
            clock,
            place,
            options,
            config,
            tasks,
            external,
        })
    }

    /// Apply a new configuration to an already-running collector, touching
    /// only what changed (T7-1, docs/hub/tag-server-design.md §4.3 - "変更の
    /// 影響半径 = 触ったものだけ"). See this module's doc comment for the full
    /// safety derivation; in short:
    ///
    /// - An unchanged connection's task is never stopped or respawned, and
    ///   never observes so much as a blip - not even if the tstore writer
    ///   rotates underneath it.
    /// - The tstore writer only rotates (a fresh file) when the *aggregate*
    ///   collected tag/group set actually changes - a connection whose only
    ///   edit is host/port (or any other setting that does not touch its
    ///   groups/tags) is replaced without a writer rotation.
    /// - Opening the new writer (when one is needed) is attempted *before*
    ///   any task is touched, so a failure here (e.g. an unwritable
    ///   `data_dir`) leaves the collector in exactly its prior state -
    ///   `self.config` unchanged, every task still running, `Err` returned.
    /// - `factory` is used only for tasks this call spawns (added/replaced
    ///   connections); already-running unchanged tasks keep whatever factory
    ///   they were originally spawned with.
    ///
    /// **`Err` の意味（#341 レビュー対応で正確に書き直した、2026-09-14）**:
    /// このメソッドが `Err` を返すのは、**新しい writer を開けなかったとき
    /// だけ**（ステップ2の all-or-nothing アンカー）。そのときは何一つ
    /// 触っていない - `self.config`・全タスク・writer とも呼び出し前の
    /// ままで、呼び出し元（banto-hub の `CollectorManager::apply_run`）が
    /// 走行中の収集をそのまま続けられる。逆に、そのアンカーを越えた後の
    /// 失敗はもう `Err` にしない: **旧 writer の最終 flush 失敗**
    /// （ステップ5b）はログに出すだけで `Ok` を返す。失われうるのは旧
    /// ファイルの最後の未フラッシュ分だけで、その時点で新構成のタスクは
    /// 既に全部立っており、ここで `Err` を返すと「タスクは新構成・
    /// `self.config` は旧構成・呼び出し元は失敗と判断」という、はるかに
    /// 悪い不整合が残るため（モジュール doc のステップ 5b 参照）。
    ///
    /// **もう 1 つの `Err`（#383 段階3 P3、PR #578 レビュー）**: 外部ソース無しで
    /// 起動した collector（[`Self::start_with_client_factory`]）に、
    /// 外部（`"push"`）接続を含む構成を渡すと [`CollectError::Config`] を返す。
    /// 判定は**何よりも先に**行う（差分も writer も触る前）ので、この `Err` の
    /// ときも collector は呼び出し前のまま（`self.config`・全タスク・writer とも
    /// 不変）。受け入れると、その接続は値の出どころが無いまま「Live でない」
    /// （Bad + null）を永久に記録し続けるため。
    pub async fn apply_config(
        &mut self,
        new_config: CollectorConfig,
        factory: ClientFactory,
    ) -> Result<ApplyReport, CollectError> {
        // --- 0. External connections need a source (before any side effect) -
        if self.external.is_none() && new_config.has_external_connections() {
            return Err(CollectError::Config(MISSING_EXTERNAL_SOURCE.to_string()));
        }

        // --- 1. Diff (pure - no side effects yet) ---------------------------
        let current_map: HashMap<&str, &ConnectionPlan> = self
            .config
            .connections
            .iter()
            .map(|c| (c.key.as_str(), c))
            .collect();
        let new_map: HashMap<&str, &ConnectionPlan> = new_config
            .connections
            .iter()
            .map(|c| (c.key.as_str(), c))
            .collect();

        let mut added: Vec<String> = Vec::new();
        let mut replaced: Vec<String> = Vec::new();
        let mut unchanged: Vec<String> = Vec::new();
        for (key, new_plan) in &new_map {
            match current_map.get(key) {
                None => added.push((*key).to_string()),
                Some(cur_plan) => {
                    if cur_plan == new_plan {
                        unchanged.push((*key).to_string());
                    } else {
                        replaced.push((*key).to_string());
                    }
                }
            }
        }
        let mut removed: Vec<String> = current_map
            .keys()
            .filter(|key| !new_map.contains_key(*key))
            .map(|key| (*key).to_string())
            .collect();
        added.sort();
        replaced.sort();
        unchanged.sort();
        removed.sort();

        // --- 2. Writer rotation gate (all-or-nothing anchor) ---------------
        // A `StoreConfig` with zero groups fails `TsWriter`'s own validation
        // (and rightly so - there is nothing to open a schema *for*), which
        // is exactly the empty-config case this method must accept rather
        // than error on (see this module's doc comment). Skip attempting to
        // open in that case; the still-open old writer is flushed near the
        // end of this method once no task remains to use it.
        let writer_rotated = !new_config.store_config.groups.is_empty()
            && new_config.store_config != self.config.store_config;
        let new_writer = if writer_rotated {
            Some(Arc::new(
                TsWriter::open_in(
                    self.place.clone(),
                    new_config.store_config.clone(),
                    self.clock.clone(),
                    self.options.writer_options,
                )
                .await?
                .with_held_dates(self.board.held_dates()),
            ))
        } else {
            None
        };

        // --- 3. Stop + join removed/replaced connections' tasks only -------
        // #588: every task is signalled before the first join (`stop_tasks`,
        // this module's doc comment "Stopping several tasks at once").
        let stopping: Vec<ConnectionTask> = removed
            .iter()
            .chain(replaced.iter())
            .filter_map(|key| self.tasks.remove(key))
            .collect();
        stop_tasks(stopping).await;

        // --- 4. Distribute the new writer (retired in 5b, below) -----------
        //
        // **`send_replace`, NOT `send`** (#341 で発覚、2026-09-14): step 3 が
        // 直前に「置き換え対象の接続タスク」を全部 join しており、それが
        // *唯一の*接続だった場合、この時点で `queue_tx` の受信者は 0 人に
        // なっている（`Collector` 自身は `watch::Receiver` を保持しない -
        // `start_in_with_history` の `_queue_rx` はその関数を抜けた
        // 時点で drop される）。`watch::Sender::send` は受信者が 0 だと
        // **値を更新せずに** `Err` を返す仕様なので、`let _ =` で握り潰すと
        // step 5 で spawn した新タスクが `subscribe()` から**古い writer の列**を
        // 受け取ってしまう。既存タグ1本のグループにタグを1本足した場合で
        // 言えば、新タスクは毎周期2値を append するのに writer のスキーマは
        // 1列のままなので、`TstoreError::ValueCountMismatch` で
        // **履歴が一切書けなくなる**（現在値キャッシュと live event は
        // 流れ続けるので、症状は「値は見えるのに履歴が残らない」）。
        // `send_replace` は受信者の有無に関わらず必ず値を差し替えるため、
        // この経路でも新タスクは確実に新しい writer の列を見る。
        //
        // 続ける接続のタスクは `watch` を借りている間に列へ入れるので、`queue_tx` の
        // `send_replace` が返った後に旧い列へ入る行は無い（だから 5b で閉じてよい）。
        //
        // 発覚が #341 まで遅れた理由: 既存の回帰テスト
        // （`tests/integration.rs` の
        // `apply_config_writer_rotation_preserves_old_and_new_data`）は
        // 「接続 B を*追加*する」形なので接続 A のタスクが生き残り、受信者が
        // 0 にならない。「唯一の接続が replaced になる」= 既存グループへの
        // タグ追加という、#341 で初めて本番から到達可能になった形でしか
        // 踏めなかった。
        let retired_saver = new_writer.map(|new_writer| {
            let (new_saver, new_input) = SaveWorker::start(
                new_writer.clone(),
                &self.board,
                self.clock.clone(),
                self.events.clone(),
            );
            // 返る前の入れる側の印はここで落ち、旧い列はこの時点で閉じる（5b の `close` と
            // 重なってもよい）。
            self.queue_tx.send_replace(new_input);
            // 返る旧い writer の参照はここで手放す（閉じるのは保存の処理）。
            self.writer_tx.send_replace(new_writer);
            std::mem::replace(&mut self.saver, new_saver)
        });

        // --- 5. Spawn tasks for added/replaced connections ------------------
        for key in added.iter().chain(replaced.iter()) {
            let plan = new_map[key.as_str()];
            // 同じタグを残す場合も、新タスクの最初の採取までは旧い予定を使わない。
            self.current.clear_schedule(
                plan.groups
                    .iter()
                    .flat_map(|g| g.tags.iter())
                    .map(|t| t.key.as_str()),
            );
            let ctx = TaskContext {
                queue_rx: self.queue_tx.subscribe(),
                clock: self.clock.clone(),
                current: self.current.clone(),
                events: self.events.clone(),
                status: self.status.clone(),
                timing: self.timing.clone(),
                stall: self.stall.clone(),
                backoff: self.options.backoff,
                simulation: plan.simulation,
                factory: factory.clone(),
            };
            let task = spawn_task(plan.clone(), ctx, self.external.as_ref());
            self.tasks.insert(key.clone(), task);
        }

        // --- 5b. Retire the old writer (non-fatal) -------------------------
        // #341 レビュー対応（2026-09-14）: この retire は step 5（新タスクの
        // spawn）の**後**に置き、失敗しても `Err` を返さない - このモジュール
        // doc の step 5b 参照。旧ファイルの最後の未フラッシュ分が失われうる
        // ことと、「新構成のタスクが1本も立っていないのに config は旧のまま」
        // という中途半端な状態を残すことを天秤にかけ、後者を避ける。
        // 旧い列に残った行を保存し終えて、旧 writer を閉じるまで待つ。その間も、続ける接続と
        // 新しいタスクの読取りと、新しい writer への保存は進む。
        if let Some(old_saver) = retired_saver {
            if let Err(err) = old_saver.close().await {
                eprintln!(
                    "banto-collect: 旧 writer の最終 flush に失敗しました（新しい構成の収集は継続します）: {err}"
                );
            }
        }

        // --- 6. Retain cache/status down to the new config's live keys ------
        let live_tag_keys: HashSet<String> = new_config
            .connections
            .iter()
            .flat_map(|c| c.groups.iter())
            .flat_map(|g| g.tags.iter())
            .map(|t| t.key.clone())
            .collect();
        self.current.retain(&live_tag_keys);
        let live_conn_keys: HashSet<String> = new_config
            .connections
            .iter()
            .map(|c| c.key.clone())
            .collect();
        retain_status(&self.status, &live_conn_keys);
        let live_group_keys: HashSet<String> = new_config
            .connections
            .iter()
            .flat_map(|c| c.groups.iter())
            .map(|g| g.key.clone())
            .collect();
        retain_timing(&self.timing, &live_group_keys);

        // Nothing left running to ever flush again on its own - push
        // whatever is buffered to disk now rather than leaving it stranded
        // (the empty-config case from this module's doc comment).
        if self.tasks.is_empty() {
            self.saver.wait_empty().await;
            let writer = self.writer_tx.borrow().clone();
            writer.flush().await?;
        }

        // --- 7. Adopt the new config (point of no return) -------------------
        self.config = new_config;

        Ok(ApplyReport {
            added,
            removed,
            replaced,
            unchanged,
            writer_rotated,
        })
    }

    /// A cloneable handle onto the live current-value cache
    /// (recorder-requirements.md §3.2's digital/bar/gauge + health display).
    pub fn current_values(&self) -> CurrentValuesHandle {
        self.current.clone()
    }

    /// A receiver for the live writer (it always yields the writer currently in
    /// use even after [`Collector::apply_config`] rotates it). Lets the
    /// host app coordinate with the writer - e.g. retention pruning that
    /// must not delete the file the writer still holds
    /// ([`banto_tstore::TsWriter::prune_files`], #538). The dates of rows
    /// still waiting in a save queue count as held by the writer
    /// ([`TsWriter::with_held_dates`]), so the caller needs nothing extra.
    pub fn writer_handle(&self) -> watch::Receiver<Arc<TsWriter>> {
        self.writer_tx.subscribe()
    }

    /// A point-in-time snapshot of every connection's status
    /// (recorder-requirements.md §5 health display).
    pub fn status(&self) -> HashMap<String, ConnectionStatus> {
        self.status
            .read()
            .expect("status map lock poisoned")
            .clone()
    }

    /// How punctually every group has been read, by group key: a point-in-time
    /// snapshot of the in-memory counters. They start from zero with the
    /// connection's task, i.e. at start and again when
    /// [`Collector::apply_config`] replaces the connection; a group no longer
    /// in the config is dropped.
    pub fn timing(&self) -> HashMap<String, GroupTiming> {
        self.timing_handle().snapshot()
    }

    /// A handle onto [`Self::timing`]'s counters that does not borrow the
    /// collector, for a reader that must not wait for `apply_config`. It stays
    /// the same across `apply_config`; after [`Collector::stop`] it keeps the
    /// last numbers.
    pub fn timing_handle(&self) -> TimingHandle {
        TimingHandle {
            map: Arc::clone(&self.timing),
            save: self.save_status_handle(),
        }
    }

    /// How much of what was read is not on disk yet, and how many rows were
    /// lost (docs/crates/banto-collect-save-queue-design.md §3.4). Never waits
    /// for storage: while a write is stuck, [`SaveStatus::oldest_wait`] grows.
    pub fn save_status(&self) -> SaveStatus {
        self.board.status()
    }

    /// A handle onto [`Self::save_status`] that does not borrow the collector
    /// (cf. [`Self::timing_handle`]). It stays the same across `apply_config`;
    /// after [`Collector::stop`] it keeps the last totals.
    pub fn save_status_handle(&self) -> SaveStatusHandle {
        self.board.status_handle()
    }

    /// Subscribe a live event consumer (UI feed). Each subscriber sees events
    /// emitted after it subscribes; the durable `collect_events` table holds
    /// the full history.
    pub fn subscribe_events(&self) -> broadcast::Receiver<CollectEvent> {
        self.events.subscribe()
    }

    /// Stop every connection task, then flush and close the store so no
    /// buffered row is lost (recorder-requirements.md: "stop() で writer が
    /// flush され行が失われない"). Emits `collection_stopped` last. Consumes
    /// `self`.
    ///
    /// **`collection_stopped` is emitted only when the final flush
    /// succeeded**: it is the record that no row was left unsaved at the stop
    /// (`scripts/soak_report`, "停止までの保存", relies on it). When it failed,
    /// `save_dropped_*` tells how many rows were lost, the error is returned
    /// and there is no `collection_stopped`.
    ///
    /// Returns once `collection_stopped` and every event before it are saved,
    /// or after [`crate::LIFECYCLE_SAVE_WAIT`] if the database stays locked
    /// that long (the events are still being saved in the background then).
    pub async fn stop(mut self) -> Result<(), CollectError> {
        // Signal every task, then drain them all (#588: all signals go out
        // before the first join - this module's doc comment, "Stopping
        // several tasks at once"). Each task closes its own socket and marks
        // itself Stopped on the way out.
        stop_tasks(self.tasks.drain().map(|(_key, task)| task)).await;

        // No task is left to queue a row. Let go of our writer reference first,
        // so that - barring an unexpected straggler, see
        // `save.rs::retire_writer` - the saver holds the only one and can close
        // it after saving what is still queued.
        drop(self.writer_tx);
        // Return before the event: see this method's doc comment. What was lost
        // is in the events the saver just emitted, so those are waited for too.
        if let Err(err) = self.saver.close().await {
            self.events.wait_saved(LIFECYCLE_SAVE_WAIT).await;
            return Err(err.into());
        }

        self.events
            .emit_and_wait(CollectEvent::lifecycle(
                self.clock.now_ms(),
                EventKind::CollectionStopped,
            ))
            .await;
        Ok(())
    }
}

/// Stop a set of connection tasks: send **every** stop signal first, then
/// join them (#588, this module's doc comment "Stopping several tasks at
/// once"). Sending is synchronous (`watch::Sender::send`), so by the time the
/// first join is awaited every task has been told to stop and they all wind
/// down concurrently - the total wait is about the slowest task's, not the
/// sum. A task that panicked (`JoinError`) is ignored, as it always was, and
/// never keeps the rest from being joined. Returns only once every task has
/// finished, so a caller may rely on no further row entering the save queue.
async fn stop_tasks(tasks: impl IntoIterator<Item = ConnectionTask>) {
    let tasks: Vec<ConnectionTask> = tasks.into_iter().collect();
    for task in &tasks {
        let _ = task.stop_tx.send(true);
    }
    for task in tasks {
        let _ = task.handle.await;
    }
}

/// The [`CollectError::Config`] text for a config with external (`"push"`)
/// connections handed to a collector that has no [`ExternalSource`] - shared
/// by [`Collector::start_with_sources`] and [`Collector::apply_config`].
const MISSING_EXTERNAL_SOURCE: &str = "外部の接続を収集するための値の取得元が渡されていません";

/// Spawn one connection's task with its own stop channel: the socket loop
/// for a PLC plan, the sampling loop for an external one (#383 段階3 P3).
/// `external` is only read for an external plan; `start_with_sources`
/// guarantees it is `Some` whenever the config has one (a missing source
/// would otherwise only ever read "not Live").
fn spawn_task(
    plan: ConnectionPlan,
    ctx: TaskContext,
    external: Option<&Arc<dyn ExternalSource>>,
) -> ConnectionTask {
    let (stop_tx, stop_rx) = watch::channel(false);
    reset_timing(&ctx.timing, &plan);
    let handle = match (&plan.config, external) {
        (ProtocolConfig::External, Some(source)) => tokio::spawn(run_external_connection(
            plan,
            ctx,
            Arc::clone(source),
            stop_rx,
        )),
        (ProtocolConfig::External, None) => tokio::spawn(run_external_connection(
            plan,
            ctx,
            Arc::new(MissingSource),
            stop_rx,
        )),
        _ => tokio::spawn(run_connection(plan, ctx, stop_rx)),
    };
    ConnectionTask { handle, stop_tx }
}

/// Stands in for an absent [`ExternalSource`]. Unreachable:
/// [`Collector::start_with_sources`] and [`Collector::apply_config`] both
/// refuse a config with external connections when the collector has no
/// source ([`MISSING_EXTERNAL_SOURCE`]). Kept only so [`spawn_task`] is total -
/// the connection would read "not Live" (Bad + null) instead of panicking.
struct MissingSource;

impl ExternalSource for MissingSource {
    fn snapshot(&self, _connection_key: &str) -> crate::external::ExternalSnapshot {
        crate::external::ExternalSnapshot::down(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{CollectClient, ReadBatch};
    use crate::config::{BrokerPlan, ConnectionPlan, GroupPlan, TagPlan, Thresholds};
    use banto_driver_api::{
        BoxFuture, DataType, DriverAddress, DriverId, FatalError, Settings, TagKind, TagSpec, Value,
    };
    use banto_tstore::{GroupConfig, StoreConfig, SystemClock, TagColumn};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A retry-cleanup temp dir wrapper (2026-08-08 audit finding): every
    /// `Collector` a test here starts writes real, file-backed tstore data
    /// files into this directory (`EventSink`'s registry pool may be
    /// `:memory:`, but the writer's own data files never are), each opening
    /// its own WAL-mode `SqlitePool`. On Windows, closing such a pool does
    /// not synchronously release its file handles - even after
    /// `collector.stop().await` (which flushes/closes the writer) returns,
    /// the OS can hold the file "in use" for a short additional window - so
    /// plain `tempfile::TempDir`'s single, non-retrying `remove_dir_all`
    /// (which also silently swallows its error) left a directory behind on
    /// most runs. See `apps/banto-hub/core/tests/common/mod.rs`'s module
    /// doc for the fuller writeup and measurements (this crate's own
    /// `tests/integration.rs::TempEnv` had the identical issue - already
    /// fixed there; this is the same fix applied to this crate's unit
    /// tests). Requires a multi-thread tokio runtime with >= 2 workers,
    /// same reasoning as that module - already true for every test below.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir").keep();
            Self(dir)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    const TEMP_DIR_RETRY_DELAY: Duration = Duration::from_millis(50);
    const TEMP_DIR_MAX_ATTEMPTS: u32 = 40;

    impl Drop for TempDir {
        fn drop(&mut self) {
            for attempt in 1..=TEMP_DIR_MAX_ATTEMPTS {
                match std::fs::remove_dir_all(&self.0) {
                    Ok(()) => return,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                    Err(_) if attempt < TEMP_DIR_MAX_ATTEMPTS => {
                        std::thread::sleep(TEMP_DIR_RETRY_DELAY);
                    }
                    Err(err) => {
                        eprintln!(
                            "TempDir: giving up removing {:?} after {attempt} attempts: {err}",
                            self.0
                        );
                    }
                }
            }
        }
    }

    /// A fake [`CollectClient`] that connects instantly (no socket) and
    /// answers every spec with a fixed sentinel, counting how many times
    /// `read_batch` ran - proof a test can drive the collection loop
    /// end-to-end through [`Collector::start_with_client_factory`] without a
    /// real PLC or broker session.
    struct FakeClient {
        reads: Arc<AtomicUsize>,
    }

    impl CollectClient for FakeClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(specs.iter().map(|_| Ok(Value::F64(42.0))).collect()) })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// One `i16` read at Modbus `40001`, as the Modbus driver would report it
    /// (the fake clients never look inside).
    fn one_spec() -> TagSpec {
        let driver = DriverId::new("modbus-tcp").expect("driver id");
        TagSpec::new(
            DriverAddress::new(driver, "400001", "4x", true, 1),
            TagKind::numeric(DataType::I16),
        )
    }

    /// One connection, one group, one tag - just enough for
    /// `Collector::start_with_client_factory` to spawn a single task and open
    /// a store. Read through whatever client the test's factory hands out.
    fn one_tag_config() -> CollectorConfig {
        let requests = vec![one_spec()];
        let tags = vec![TagPlan {
            key: "tag:1".to_string(),
            scaling: None,
            thresholds: Thresholds::default(),
        }];
        let group = GroupPlan {
            key: "grp:1".to_string(),
            period: Duration::from_millis(20),
            period_ms: 20,
            requests,
            external_names: Vec::new(),
            tags,
        };
        let conn = ConnectionPlan {
            key: "conn:1".to_string(),
            config: ProtocolConfig::Broker(BrokerPlan {
                settings: Settings::new(),
                dial: None,
            }),
            groups: vec![group],
            simulation: false,
        };
        CollectorConfig {
            connections: vec![conn],
            store_config: StoreConfig {
                groups: vec![GroupConfig {
                    key: "grp:1".to_string(),
                    name: "G1".to_string(),
                    period_ms: 20,
                    tags: vec![TagColumn {
                        key: "tag:1".to_string(),
                        name: "t1".to_string(),
                        data_type: "i16".to_string(),
                        unit: None,
                        decimals: 0,
                    }],
                }],
            },
        }
    }

    /// Every row was saved: none left, none lost.
    fn assert_all_saved(status: &SaveStatus) {
        assert_eq!((status.queued_rows, status.unsaved_rows), (0, 0));
        assert_eq!((status.dropped_rows, status.rejected_rows), (0, 0));
        assert_eq!((status.oldest_wait(), status.current_wait()), (None, None));
        assert!(status.last_save.is_some());
    }

    /// The status handle answers without the writer: while another connection
    /// holds the day file's write lock, `oldest_wait` keeps growing and the
    /// current values keep moving. After `stop` nothing is left unsaved.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn save_status_is_readable_and_grows_while_a_write_is_stuck() {
        use sqlx::Connection;
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("sqlite memory pool");
        crate::migrate(&pool).await.expect("collect_events");
        let factory: crate::ClientFactory = Arc::new(|_: &str| {
            Box::new(FakeClient {
                reads: Arc::default(),
            }) as Box<dyn crate::CollectClient>
        });
        let collector = Collector::start_with_client_factory(
            one_tag_config(),
            dir.path(),
            Arc::new(SystemClock),
            EventSink::new(pool),
            CollectorOptions {
                writer_options: WriterOptions {
                    max_buffered_rows: 1,
                    flush_interval_ms: 0,
                },
                ..CollectorOptions::default()
            },
            factory,
        )
        .await
        .expect("start");
        let status = collector.save_status_handle();

        let file = banto_tstore::list_data_files(dir.path()).expect("list")[0]
            .path
            .clone();
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(file);
        let mut other = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("connect");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut other)
            .await
            .expect("lock");
        tokio::time::sleep(Duration::from_millis(500)).await;
        let first = status.snapshot();
        let read_at = collector
            .current_values()
            .get("tag:1")
            .expect("read")
            .ptime_ms;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let second = status.snapshot();
        assert_eq!(first.oldest_queued_at, second.oldest_queued_at);
        assert!(second.oldest_wait().expect("unsaved") >= Duration::from_millis(500));
        assert!(second.unsaved_rows > first.unsaved_rows);
        let moved = collector
            .current_values()
            .get("tag:1")
            .expect("read")
            .ptime_ms;
        assert!(moved > read_at, "reading goes on: {read_at} -> {moved}");

        sqlx::query("COMMIT")
            .execute(&mut other)
            .await
            .expect("unlock");
        other.close().await.expect("close");
        collector.stop().await.expect("stop");
        assert_all_saved(&status.snapshot());
    }

    /// T2-2 (docs/hub/tag-server-design.md §6-5): a caller-supplied
    /// [`crate::ClientFactory`] is what the connection task actually
    /// reconnects with - proven by the cache filling with the injected
    /// [`FakeClient`]'s sentinel.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_with_client_factory_uses_the_injected_client() {
        let dir = TempDir::new();
        let reads = Arc::new(AtomicUsize::new(0));
        let reads_for_factory = reads.clone();
        let factory: ClientFactory = Arc::new(move |_key: &str| {
            Box::new(FakeClient {
                reads: reads_for_factory.clone(),
            }) as Box<dyn CollectClient>
        });

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect sqlite memory");
        let collector = Collector::start_with_client_factory(
            one_tag_config(),
            dir.path(),
            Arc::new(SystemClock),
            EventSink::new(pool),
            CollectorOptions {
                connect_timeout: Duration::from_millis(200),
                response_timeout: Duration::from_millis(200),
                ..CollectorOptions::default()
            },
            factory,
        )
        .await
        .expect("start_with_client_factory should succeed");

        let current = collector.current_values();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if current.get("tag:1").and_then(|s| s.value) == Some(42.0) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the injected FakeClient's sentinel value never showed up in the cache"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            reads.load(Ordering::SeqCst) > 0,
            "the factory's FakeClient should have served at least one read_batch call"
        );

        collector.stop().await.expect("stop should succeed");
    }

    /// A factory whose clients never connect (no broker session for any
    /// key) - for tests where no PLC read is supposed to happen.
    fn no_session_factory() -> ClientFactory {
        crate::client::broker_client_factory(Arc::new(HashMap::new()))
    }

    /// Same shape as [`one_tag_config`], but `simulation: true`.
    fn one_tag_config_simulated() -> CollectorConfig {
        let mut config = one_tag_config();
        config.connections[0].simulation = true;
        config
    }

    // --- #344 (2026-09-15): connection-event edges must not flap ----------
    //
    // These drive `crate::task::run_connection`'s state machine through a
    // client shaped exactly like the bug: `connect()` always succeeds while
    // `read_batch` keeps failing - which is precisely what banto-hub's
    // `BrokerReadClient` did before #344 whenever its broker session was
    // down. See `crate::task`'s module doc ("What `plc_reconnected` means")
    // for the rule these pin down.

    /// A fake [`CollectClient`] whose `connect()` always succeeds instantly (no
    /// socket) and whose `read_batch` fails for the first `fail_reads` calls
    /// and succeeds afterwards. The call counter is shared across every
    /// instance the factory hands out, so it keeps counting across the
    /// reconnects `run_connection` performs between ticks.
    struct FlappingClient {
        reads: Arc<AtomicUsize>,
        fail_reads: usize,
    }

    impl CollectClient for FlappingClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            let nth = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
            let fail = nth <= self.fail_reads;
            Box::pin(async move {
                if fail {
                    // The exact shape `BrokerReadClient` produces for a
                    // session that is down.
                    Err(FatalError::Io(
                        "PLC接続 1 は現在未接続です（再接続待機中…）".to_string(),
                    ))
                } else {
                    Ok(specs.iter().map(|_| Ok(Value::F64(7.0))).collect())
                }
            })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    fn flapping_factory(reads: Arc<AtomicUsize>, fail_reads: usize) -> ClientFactory {
        Arc::new(move |_key: &str| {
            Box::new(FlappingClient {
                reads: reads.clone(),
                fail_reads,
            }) as Box<dyn CollectClient>
        })
    }

    /// Start a collector on [`one_tag_config`] with the given client factory,
    /// plus a live event receiver subscribed *before* anything can emit.
    async fn start_flapping(
        dir: &TempDir,
        factory: ClientFactory,
    ) -> (
        Collector,
        tokio::sync::broadcast::Receiver<crate::event::CollectEvent>,
    ) {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect sqlite memory");
        let events = EventSink::new(pool);
        let rx = events.subscribe();
        let collector = Collector::start_with_client_factory(
            one_tag_config(),
            dir.path(),
            Arc::new(SystemClock),
            events,
            CollectorOptions {
                connect_timeout: Duration::from_millis(200),
                response_timeout: Duration::from_millis(200),
                ..CollectorOptions::default()
            },
            factory,
        )
        .await
        .expect("start_with_client_factory should succeed");
        (collector, rx)
    }

    /// Drain everything currently buffered on the live channel.
    fn drain_events(
        rx: &mut tokio::sync::broadcast::Receiver<crate::event::CollectEvent>,
    ) -> Vec<crate::event::CollectEvent> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }

    fn count_kind(events: &[crate::event::CollectEvent], kind: crate::event::EventKind) -> usize {
        events.iter().filter(|e| e.kind == kind).count()
    }

    /// Wait until the shared read counter reaches `target`, or panic.
    async fn wait_for_reads(reads: &Arc<AtomicUsize>, target: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while reads.load(Ordering::SeqCst) < target {
            assert!(
                tokio::time::Instant::now() < deadline,
                "only {} of the expected {target} read_batch calls happened",
                reads.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// **The #344 regression itself.** A client that connects successfully
    /// but can never read (the pre-fix `BrokerReadClient` against a down
    /// broker session) must produce exactly ONE `plc_disconnected` and NEVER
    /// a `plc_reconnected`, no matter how many collection periods elapse.
    /// Before the fix this emitted one `plc_reconnected`/`plc_disconnected`
    /// pair per tick - 13,000 rows/hour on real hardware.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_that_never_reads_reports_one_disconnect_and_no_reconnect() {
        let dir = TempDir::new();
        let reads = Arc::new(AtomicUsize::new(0));
        let (collector, mut rx) =
            start_flapping(&dir, flapping_factory(reads.clone(), usize::MAX)).await;

        // `one_tag_config`'s group period is 20ms, so 8 reads is well past
        // the point where the old code would have emitted 7 bogus pairs.
        wait_for_reads(&reads, 8).await;
        collector.stop().await.expect("stop should succeed");

        let events = drain_events(&mut rx);
        assert_eq!(
            count_kind(&events, crate::event::EventKind::PlcConnected),
            1,
            "the first connect is still announced exactly once: {events:?}"
        );
        assert_eq!(
            count_kind(&events, crate::event::EventKind::PlcDisconnected),
            1,
            "one outage must produce exactly one plc_disconnected, however many \
             ticks fail inside it: {events:?}"
        );
        assert_eq!(
            count_kind(&events, crate::event::EventKind::PlcReconnected),
            0,
            "nothing ever read successfully, so nothing reconnected: {events:?}"
        );
    }

    /// The companion edge: once reads start succeeding again, exactly one
    /// `plc_reconnected` is emitted - at the successful read, and only once
    /// however many further successful ticks follow.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_first_successful_read_after_an_outage_emits_one_reconnect() {
        let dir = TempDir::new();
        let reads = Arc::new(AtomicUsize::new(0));
        // Reads 1..=4 fail, everything from the 5th on succeeds.
        let (collector, mut rx) = start_flapping(&dir, flapping_factory(reads.clone(), 4)).await;

        let current = collector.current_values();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while current.get("tag:1").and_then(|s| s.value) != Some(7.0) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "reads never recovered"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Several more successful ticks, to prove the edge does not repeat.
        wait_for_reads(&reads, 12).await;
        collector.stop().await.expect("stop should succeed");

        let events = drain_events(&mut rx);
        assert_eq!(
            count_kind(&events, crate::event::EventKind::PlcConnected),
            1,
            "{events:?}"
        );
        assert_eq!(
            count_kind(&events, crate::event::EventKind::PlcDisconnected),
            1,
            "the 4 failing reads are one outage, not four: {events:?}"
        );
        assert_eq!(
            count_kind(&events, crate::event::EventKind::PlcReconnected),
            1,
            "recovery must be announced exactly once, at the first successful \
             read: {events:?}"
        );

        // Ordering: connected -> disconnected -> reconnected, in that order.
        let kinds: Vec<_> = events
            .iter()
            .map(|e| e.kind)
            .filter(|k| {
                matches!(
                    k,
                    crate::event::EventKind::PlcConnected
                        | crate::event::EventKind::PlcDisconnected
                        | crate::event::EventKind::PlcReconnected
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                crate::event::EventKind::PlcConnected,
                crate::event::EventKind::PlcDisconnected,
                crate::event::EventKind::PlcReconnected,
            ],
            "{events:?}"
        );
    }

    // --- Clock ticks (docs/crates/banto-collect-clock-grid-design.md) -----

    /// A fake [`CollectClient`] whose every read takes `delay`.
    struct SlowClient {
        delay: Duration,
    }

    impl CollectClient for SlowClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            Box::pin(async move {
                tokio::time::sleep(self.delay).await;
                Ok(specs.iter().map(|_| Ok(Value::F64(42.0))).collect())
            })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    async fn start_slow(
        dir: &TempDir,
        config: CollectorConfig,
        delay: Duration,
    ) -> (Collector, ClientFactory, broadcast::Receiver<CollectEvent>) {
        let factory: ClientFactory =
            Arc::new(move |_key: &str| Box::new(SlowClient { delay }) as Box<dyn CollectClient>);
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        crate::migrate(&pool).await.unwrap();
        let events = EventSink::new(pool);
        let live = events.subscribe();
        let collector = Collector::start_with_client_factory(
            config,
            dir.path(),
            Arc::new(SystemClock),
            events,
            CollectorOptions::default(),
            factory.clone(),
        )
        .await
        .expect("start");
        (collector, factory, live)
    }

    /// Reads that outlast the period: one `collection_late_entered` however
    /// many reads are late, one `collection_late_cleared` when the task stops,
    /// and counters that start over with a replaced connection and go away
    /// with a removed group.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_reads_leave_one_episode_and_counters() {
        let dir = TempDir::new();
        let (mut collector, factory, mut live) =
            start_slow(&dir, one_tag_config(), Duration::from_millis(70)).await;
        let one_tag_period_ms = u64::from(one_tag_config().connections[0].groups[0].period_ms);
        assert!(collector.timing().contains_key("grp:1"), "known from start");
        let handle = collector.timing_handle();
        assert_eq!(handle.snapshot()["grp:1"].period_ms, one_tag_period_ms);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while collector.timing()["grp:1"].over_count < 5 {
            assert!(tokio::time::Instant::now() < deadline, "never late");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let before = collector.timing()["grp:1"].clone();
        assert!(before.recorded >= before.over_count);
        assert!(before.max_late_ms > 10 && before.max_late_ms >= before.last_late_ms);
        assert!(before.skipped >= 5, "{before:?}");

        // Replaced: the old task closes its episode, the new one counts anew.
        let mut replaced = one_tag_config();
        replaced.connections[0].groups[0].period = Duration::from_secs(60);
        replaced.connections[0].groups[0].period_ms = 60_000;
        collector
            .apply_config(replaced, factory.clone())
            .await
            .expect("replace");
        assert!(collector.timing()["grp:1"].recorded <= 1);
        assert_eq!(handle.snapshot()["grp:1"].period_ms, 60_000);

        assert!(collector.events.wait_saved(Duration::from_secs(30)).await);
        let kinds: Vec<(EventKind, Option<String>)> = std::iter::from_fn(|| live.try_recv().ok())
            .filter(|e| {
                matches!(
                    e.kind,
                    EventKind::CollectionLateEntered | EventKind::CollectionLateCleared
                )
            })
            .inspect(|e| assert_eq!(e.connection_key.as_deref(), Some("conn:1")))
            .map(|e| (e.kind, e.detail))
            .collect();
        assert_eq!(
            kinds.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
            vec![
                EventKind::CollectionLateEntered,
                EventKind::CollectionLateCleared
            ],
            "{kinds:?}"
        );
        for (_, detail) in &kinds {
            let detail = detail.as_deref().unwrap();
            assert!(
                detail.contains("grp:1") && detail.contains("ms"),
                "{detail}"
            );
        }

        collector
            .apply_config(
                CollectorConfig {
                    connections: vec![],
                    store_config: StoreConfig { groups: vec![] },
                },
                factory,
            )
            .await
            .expect("empty");
        assert!(collector.timing().is_empty());
        assert!(handle.snapshot().is_empty());
        collector.stop().await.expect("stop");
        assert!(handle.snapshot().is_empty(), "readable after the stop");
    }

    /// The counters name the running connection: a group moved by
    /// `apply_config` is counted from zero under the new one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_moved_group_is_counted_anew_under_its_new_connection() {
        let dir = TempDir::new();
        let (mut collector, factory, _live) =
            start_slow(&dir, one_tag_config(), Duration::ZERO).await;
        let handle = collector.timing_handle();
        assert_eq!(handle.snapshot()["grp:1"].connection_key, "conn:1");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while handle.snapshot()["grp:1"].recorded < 50 {
            assert!(tokio::time::Instant::now() < deadline, "never recorded");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut moved = one_tag_config();
        moved.connections[0].key = "conn:2".to_string();
        collector.apply_config(moved, factory).await.expect("move");
        let after = handle.snapshot()["grp:1"].clone();
        assert_eq!(after.connection_key, "conn:2");
        assert!(after.recorded < 50, "{after:?}");
        collector.stop().await.expect("stop");
    }

    /// A stop does not wait for the next tick, however far away it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopping_does_not_wait_for_the_next_tick() {
        let dir = TempDir::new();
        let mut config = one_tag_config();
        config.connections[0].groups[0].period = Duration::from_secs(60);
        config.connections[0].groups[0].period_ms = 60_000;
        let (collector, _factory, _live) = start_slow(&dir, config, Duration::ZERO).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        collector.stop().await.expect("stop");
        // The longest single wait is 1 s; not even that is waited out.
        assert!(
            started.elapsed() < Duration::from_millis(700),
            "{:?}",
            started.elapsed()
        );
    }

    /// A fake [`CollectClient`] whose reads of the group with two requests take
    /// `delay`; the other group is answered at once.
    struct TwoGroupClient {
        delay: Duration,
    }

    impl CollectClient for TwoGroupClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            Box::pin(async move {
                if specs.len() == 2 {
                    tokio::time::sleep(self.delay).await;
                }
                Ok(specs.iter().map(|_| Ok(Value::F64(42.0))).collect())
            })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// `grp:1` (two tags, read first) and `grp:2` (one tag) on one connection,
    /// both every `period_ms`.
    fn two_group_config(period_ms: u32) -> CollectorConfig {
        let mut config = one_tag_config();
        let plan = &mut config.connections[0];
        plan.groups[0].period_ms = period_ms;
        plan.groups[0].period = Duration::from_millis(u64::from(period_ms));
        config.store_config.groups[0].period_ms = period_ms;
        let mut second = plan.groups[0].clone();
        second.key = "grp:2".to_string();
        second.tags[0].key = "tag:2".to_string();
        let mut stored = config.store_config.groups[0].clone();
        stored.key = "grp:2".to_string();
        stored.tags[0].key = "tag:2".to_string();
        plan.groups[0].requests.push(one_spec());
        let mut extra = plan.groups[0].tags[0].clone();
        extra.key = "tag:3".to_string();
        plan.groups[0].tags.push(extra);
        let mut extra = config.store_config.groups[0].tags[0].clone();
        extra.key = "tag:3".to_string();
        config.store_config.groups[0].tags.push(extra);
        plan.groups.push(second);
        config.store_config.groups.push(stored);
        config
    }

    async fn start_two_groups(
        dir: &TempDir,
        period_ms: u32,
        delay: Duration,
    ) -> (Collector, broadcast::Receiver<CollectEvent>) {
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        crate::migrate(&pool).await.unwrap();
        let events = EventSink::new(pool);
        let live = events.subscribe();
        let collector = Collector::start_with_client_factory(
            two_group_config(period_ms),
            dir.path(),
            Arc::new(SystemClock),
            events,
            CollectorOptions::default(),
            Arc::new(move |_| Box::new(TwoGroupClient { delay })),
        )
        .await
        .expect("start");
        (collector, live)
    }

    async fn wait_late(collector: &Collector, group: &str) -> GroupTiming {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let timing = collector.timing()[group].clone();
            if timing.over_count > 0 {
                return timing;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "never late: {timing:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn assert_adds_up(timing: &GroupTiming) -> crate::LateBreakdown {
        let why = timing.max_late_breakdown.expect("late");
        assert_eq!(
            why.plc_ms + why.wake_ms + why.other_ms,
            timing.max_late_ms,
            "{timing:?}"
        );
        why
    }

    /// One group's slow answer makes the next group of the connection late: the
    /// time is put down to the PLC, and the watches were not late with it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waiting_for_another_groups_answer_counts_as_the_plc() {
        let dir = TempDir::new();
        let (collector, mut live) = start_two_groups(&dir, 1_000, Duration::from_millis(900)).await;
        let timing = wait_late(&collector, "grp:2").await;
        let why = assert_adds_up(&timing);
        assert!(why.plc_ms * 2 > timing.max_late_ms, "{timing:?}");
        let pc = why.pc_stall_ms.expect("measured");
        assert!(pc * 2 < why.plc_ms, "{timing:?}");
        assert!(why.runtime_stall_ms * 2 < why.plc_ms, "{timing:?}");

        let slow = collector.timing()["grp:1"].clone();
        assert!(slow.last_read_ms >= Some(900), "{slow:?}");
        assert!(slow.max_read_ms >= slow.last_read_ms, "{slow:?}");
        let quick = &collector.timing()["grp:2"];
        assert!(quick.max_read_ms < slow.max_read_ms, "{quick:?}");

        collector.stop().await.expect("stop");
        let details: Vec<String> = std::iter::from_fn(|| live.try_recv().ok())
            .filter(|e| {
                matches!(
                    e.kind,
                    EventKind::CollectionLateEntered | EventKind::CollectionLateCleared
                )
            })
            .filter_map(|e| e.detail)
            .filter(|detail| detail.contains("grp:2"))
            .collect();
        assert_eq!(details.len(), 2, "{details:?}");
        for detail in details {
            assert!(detail.contains("内訳: PLC の応答待ち "), "{detail}");
        }
    }

    /// The runtime's only worker is blocked: the loop wakes up late, and the
    /// watch on the runtime was late with it while the one on the PC was not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn a_blocked_runtime_counts_as_waking_up_late() {
        let dir = TempDir::new();
        let (collector, _live) = start_two_groups(&dir, 500, Duration::ZERO).await;
        tokio::spawn(async { std::thread::sleep(Duration::from_millis(1_500)) })
            .await
            .unwrap();
        let timing = wait_late(&collector, "grp:1").await;
        let why = assert_adds_up(&timing);
        assert!(why.wake_ms * 2 > timing.max_late_ms, "{timing:?}");
        assert!(why.runtime_stall_ms * 2 > why.wake_ms, "{timing:?}");
        let pc = why.pc_stall_ms.expect("measured");
        assert!(pc < why.runtime_stall_ms, "{timing:?}");
        collector.stop().await.expect("stop");
    }

    /// The watches end with the collector, stopped or just dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_watch_outlives_its_collector() {
        for stopping in [true, false] {
            let dir = TempDir::new();
            let (collector, _live) = start_two_groups(&dir, 500, Duration::ZERO).await;
            let running = collector.stall.running.clone();
            assert!(Arc::strong_count(&running) >= 3);
            if stopping {
                collector.stop().await.expect("stop");
            } else {
                drop(collector);
            }
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while Arc::strong_count(&running) > 1 {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "still running (stopping: {stopping})"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    // --- #383 段階3 P3: external (R2a-1b `"push"`) connections ----------------
    //
    // These drive `crate::task::run_external_connection` end to end through a
    // real `Collector` built from a real registry (one PLC connection on the
    // `FakeClient` + one `"push"` connection), with a hand-set
    // `ExternalSource`. Waits are "poll a counter until it reaches N, with a
    // deadline" - no fixed sleeps decide the outcome.
    mod external_sources {
        use super::*;
        use crate::config::{build_config_from_with_registry, PushSource, RegistrySnapshot};
        use crate::current::Quality;
        use crate::event::EventKind;
        use crate::external::{ExternalQuality, ExternalReading, ExternalSnapshot, ExternalSource};
        use banto_tags::{
            CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
            TagInput, TagService,
        };
        use std::collections::HashMap;
        use std::sync::Mutex;

        /// The external keys registered on the push connection, in tag order.
        const MEASURED: &str = "PLC9.G.measured";
        /// Labelled `simulation` by a source in real life; the label is not
        /// interpreted any more (2026-10-11), so it is just another Good value.
        const SIMULATED: &str = "PLC9.G.simulated";
        const STALE: &str = "PLC9.G.stale";
        const BAD: &str = "PLC9.G.bad";
        const UNKNOWN_QUALITY: &str = "PLC9.G.unknown";
        /// Registered but never present in the source's snapshot.
        const ABSENT: &str = "PLC9.G.absent";
        const EXTERNAL_NAMES: [&str; 6] =
            [MEASURED, SIMULATED, STALE, BAD, UNKNOWN_QUALITY, ABSENT];

        /// A hand-set source: whatever `set` last stored, counting how many
        /// times the task sampled it (= wakes in which the push connection was due).
        struct MockSource {
            snapshot: Mutex<ExternalSnapshot>,
            samples: AtomicUsize,
            /// How long each sampling takes.
            delay_ms: std::sync::atomic::AtomicU64,
        }

        impl MockSource {
            fn new(snapshot: ExternalSnapshot) -> Arc<Self> {
                Arc::new(Self {
                    snapshot: Mutex::new(snapshot),
                    samples: AtomicUsize::new(0),
                    delay_ms: Default::default(),
                })
            }

            fn set(&self, snapshot: ExternalSnapshot) {
                *self.snapshot.lock().unwrap() = snapshot;
            }

            /// Wait until the task has sampled `more` further times.
            async fn wait_samples(&self, more: usize) {
                let target = self.samples.load(Ordering::SeqCst) + more;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                while self.samples.load(Ordering::SeqCst) < target {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "the external task sampled only {} of {target} times",
                        self.samples.load(Ordering::SeqCst)
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }

        impl ExternalSource for MockSource {
            fn snapshot(&self, _connection_key: &str) -> ExternalSnapshot {
                self.samples.fetch_add(1, Ordering::SeqCst);
                let delay = self.delay_ms.load(Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(delay));
                self.snapshot.lock().unwrap().clone()
            }
        }

        fn reading(value: f64, quality: ExternalQuality) -> ExternalReading {
            ExternalReading {
                value: Some(value),
                quality,
            }
        }

        /// Every held value, one per label the mapping cares about. `ABSENT`
        /// is deliberately missing.
        fn held_values() -> HashMap<String, ExternalReading> {
            use ExternalQuality as Q;
            HashMap::from([
                (MEASURED.to_string(), reading(7.0, Q::Good)),
                (SIMULATED.to_string(), reading(8.0, Q::Good)),
                (STALE.to_string(), reading(9.0, Q::Stale)),
                (BAD.to_string(), reading(10.0, Q::Bad)),
                (UNKNOWN_QUALITY.to_string(), reading(11.0, Q::Unknown)),
            ])
        }

        /// Keys of the registry rows [`start`] created.
        struct Keys {
            plc_tag: String,
            plc_group: String,
            ext_conn: String,
            ext_group: String,
            /// In [`EXTERNAL_NAMES`] order.
            ext_tags: Vec<String>,
        }

        impl Keys {
            fn ext_tag(&self, name: &str) -> &str {
                let idx = EXTERNAL_NAMES.iter().position(|n| *n == name).unwrap();
                &self.ext_tags[idx]
            }
        }

        /// Register a PLC connection (FakeClient, value 42) and a `"push"`
        /// connection with [`EXTERNAL_NAMES`], both on 100 ms groups, and start a
        /// collector on them with `source`.
        async fn start(
            dir: &TempDir,
            source: Arc<MockSource>,
        ) -> (
            Collector,
            tokio::sync::broadcast::Receiver<crate::event::CollectEvent>,
            Keys,
        ) {
            let pool = banto_storage::connect_sqlite_memory().await.unwrap();
            banto_tags::migrate(&pool).await.unwrap();
            let conns = PlcConnectionService::new(pool.clone());
            let groups = CollectionGroupService::new(pool.clone());
            let tags = TagService::new(pool.clone());
            let conn_input = |name: &str, protocol: &str| PlcConnectionInput {
                name: name.to_string(),
                protocol: protocol.to_string(),
                host: "127.0.0.1".to_string(),
                port: 1,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "high_low".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            };
            let group_input = |conn: i64| CollectionGroupInput {
                name: format!("G{conn}"),
                plc_connection_id: conn,
                period_ms: 100,
                enabled: true,
                default_writable: false,
                query_sql: None,
            };
            let tag_input = |name: &str, group: i64, address: &str, data_type: &str| TagInput {
                comment: None,
                name: name.to_string(),
                collection_group_id: group,
                address: address.to_string(),
                data_type: data_type.to_string(),
                string_length: None,
                string_encoding: "utf8".to_string(),
                raw_lo: None,
                raw_hi: None,
                eng_lo: None,
                eng_hi: None,
                unit: None,
                decimals: 0,
                enabled: true,
                writable: false,
                write_kind: None,
                tag_kind: "plc".to_string(),
                expression: None,
                retain: false,
                expected_revision: None,
            };

            let plc = conns
                .create(conn_input("PLC1", "modbus-tcp"))
                .await
                .unwrap();
            let plc_group = groups.create(group_input(plc.id)).await.unwrap();
            let plc_tag = tags
                .create(tag_input("plc", plc_group.id, "40001", "i16"))
                .await
                .unwrap();
            let ext = conns
                .create(conn_input("Bridge", banto_tags::PUSH_PROTOCOL))
                .await
                .unwrap();
            let ext_group = groups.create(group_input(ext.id)).await.unwrap();
            let mut ext_tags = Vec::new();
            for (i, name) in EXTERNAL_NAMES.iter().enumerate() {
                let tag = tags
                    .create(tag_input(&format!("h{i}"), ext_group.id, name, "f64"))
                    .await
                    .unwrap();
                ext_tags.push(format!("tag:{}", tag.id));
            }

            let snapshot = RegistrySnapshot::load(&pool).await.unwrap();
            let config = build_config_from_with_registry(
                &snapshot,
                PushSource::Available,
                crate::config::tests::push_drivers(),
            )
            .expect("the PLC and the push connection are both planned");

            let events_pool = banto_storage::connect_sqlite_memory().await.unwrap();
            let events = EventSink::new(events_pool);
            let rx = events.subscribe();
            let reads = Arc::new(AtomicUsize::new(0));
            let factory: ClientFactory = Arc::new(move |_key: &str| {
                Box::new(FakeClient {
                    reads: reads.clone(),
                }) as Box<dyn CollectClient>
            });
            let collector = Collector::start_with_sources(
                config,
                dir.path(),
                Arc::new(SystemClock),
                events,
                CollectorOptions::default(),
                factory,
                Some(source as Arc<dyn ExternalSource>),
            )
            .await
            .expect("start_with_sources");
            let keys = Keys {
                plc_tag: format!("tag:{}", plc_tag.id),
                plc_group: format!("grp:{}", plc_group.id),
                ext_conn: format!("conn:{}", ext.id),
                ext_group: format!("grp:{}", ext_group.id),
                ext_tags,
            };
            (collector, rx, keys)
        }

        /// Every stored row of `group_key` across the data files in `dir`
        /// (read after `stop()` flushed and closed the writer). Checks on the
        /// way that every row - with values or without - carries a tick of the
        /// group's period.
        async fn rows(dir: &TempDir, group_key: &str) -> Vec<Vec<Option<f64>>> {
            let mut rows = Vec::new();
            for file in banto_tstore::list_data_files(dir.path()).unwrap() {
                let reader = banto_tstore::TsReader::open(&file.path).await.unwrap();
                let period_ms = reader
                    .groups()
                    .iter()
                    .find(|g| g.key == group_key)
                    .map(|g| i64::from(g.period_ms))
                    .expect("the group is in the file");
                for sample in reader
                    .read_range(group_key, i64::MIN, i64::MAX)
                    .await
                    .unwrap()
                {
                    assert_eq!(sample.ptime_ms % period_ms, 0, "{group_key}");
                    rows.push(sample.values);
                }
            }
            rows
        }

        /// The PLC connection's rows: after the first tick that read (the
        /// first tick may come while its fake client is still connecting, an
        /// all-NULL row like any PLC connection's), every row carries the
        /// fake client's 42 - the push connection beside it changes nothing.
        fn assert_plc_rows_unaffected(plc_rows: &[Vec<Option<f64>>]) {
            let read: Vec<&Vec<Option<f64>>> = plc_rows
                .iter()
                .skip_while(|row| row.as_slice() == [None])
                .collect();
            assert!(!read.is_empty(), "{plc_rows:?}");
            assert!(
                read.iter().all(|row| row.as_slice() == [Some(42.0)]),
                "{plc_rows:?}"
            );
        }

        fn connection_kinds(
            events: &[crate::event::CollectEvent],
            conn_key: &str,
        ) -> Vec<EventKind> {
            events
                .iter()
                .filter(|e| e.connection_key.as_deref() == Some(conn_key))
                .map(|e| e.kind)
                .filter(|k| {
                    matches!(
                        k,
                        EventKind::PlcConnected
                            | EventKind::PlcDisconnected
                            | EventKind::PlcReconnected
                    )
                })
                .collect()
        }

        /// A push connection's sampling is a copy of values held here, not a
        /// PLC's answer: what a slow one delays counts as "the rest".
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_slow_sampling_does_not_count_as_waiting_for_the_plc() {
            let dir = TempDir::new();
            let source = MockSource::new(ExternalSnapshot::live(held_values()));
            source.delay_ms.store(800, Ordering::SeqCst);
            let (collector, _rx, keys) = start(&dir, source).await;
            let timing = wait_late(&collector, &keys.ext_group).await;
            let why = assert_adds_up(&timing);
            assert_eq!(why.plc_ms, 0, "{timing:?}");
            assert!(why.other_ms >= 500, "{timing:?}");
            collector.stop().await.expect("stop");
        }

        /// The mapping table end to end, and **a steady value stays Good and
        /// is recorded on every cycle** (H4: the subscription is on-change, so
        /// an unchanged value is never re-sent - the snapshot here never
        /// changes at all for the whole run). Stale, bad, unknown-quality
        /// and absent values are never written; the PLC
        /// connection beside it is untouched.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn live_values_are_recorded_every_cycle_and_mapped_by_quality() {
            let dir = TempDir::new();
            let source = MockSource::new(ExternalSnapshot::live(held_values()));
            let (collector, mut rx, keys) = start(&dir, source.clone()).await;

            // Well past the 2.5-period Stale horizon of the cache, with no
            // change at all in what the source holds.
            source.wait_samples(12).await;

            let current = collector.current_values();
            let get = |name: &str| current.get(keys.ext_tag(name)).expect("cached");
            assert_eq!(
                (get(MEASURED).value, get(MEASURED).quality),
                (Some(7.0), Quality::Good)
            );
            assert_eq!(
                (get(SIMULATED).value, get(SIMULATED).quality),
                (Some(8.0), Quality::Good),
                "a Good value is shown whatever the source labelled it (2026-10-11)"
            );
            assert_eq!(
                (get(STALE).value, get(STALE).quality),
                (Some(9.0), Quality::Stale)
            );
            for name in [BAD, UNKNOWN_QUALITY, ABSENT] {
                assert_eq!((get(name).value, get(name).quality), (None, Quality::Bad));
            }
            assert_eq!(
                collector.status().get(&keys.ext_conn),
                Some(&ConnectionStatus::Connected)
            );
            assert_eq!(
                current.get(&keys.plc_tag).map(|s| (s.value, s.quality)),
                Some((Some(42.0), Quality::Good))
            );

            collector.stop().await.expect("stop");

            let ext_rows = rows(&dir, &keys.ext_group).await;
            assert!(ext_rows.len() >= 10, "{} rows", ext_rows.len());
            for row in &ext_rows {
                assert_eq!(
                    row,
                    &vec![Some(7.0), Some(8.0), None, None, None, None],
                    "only the Good values are recorded, on every row"
                );
            }
            assert_plc_rows_unaffected(&rows(&dir, &keys.plc_group).await);

            let mut events = Vec::new();
            while let Ok(event) = rx.try_recv() {
                events.push(event);
            }
            assert_eq!(
                connection_kinds(&events, &keys.ext_conn),
                vec![EventKind::PlcConnected]
            );
        }

        /// H4: while the source link is not Live **every** external tag is Bad and
        /// recorded as null - even though the source still holds the last
        /// values - and the link's drop and return are exactly one
        /// `plc_disconnected` and one `plc_reconnected` under the push
        /// connection's key, however many cycles the outage lasts. The PLC
        /// connection keeps recording through it.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_source_outage_is_bad_and_null_with_one_disconnect_and_one_reconnect() {
            let dir = TempDir::new();
            let source = MockSource::new(ExternalSnapshot::live(held_values()));
            let (collector, mut rx, keys) = start(&dir, source.clone()).await;
            let current = collector.current_values();
            let measured = || current.get(keys.ext_tag(MEASURED)).expect("cached");

            source.wait_samples(3).await;
            assert_eq!(measured().quality, Quality::Good);

            // Down, but still *holding* the last values: a Down link must
            // never let them through.
            source.set(ExternalSnapshot {
                link: crate::external::ExternalLink::Down {
                    detail: Some("source: reconnecting".to_string()),
                },
                values: held_values(),
            });
            source.wait_samples(6).await;
            assert_eq!((measured().value, measured().quality), (None, Quality::Bad));
            for name in EXTERNAL_NAMES {
                assert_eq!(
                    current
                        .get(keys.ext_tag(name))
                        .map(|s| (s.value, s.quality)),
                    Some((None, Quality::Bad)),
                    "{name}"
                );
            }
            assert_eq!(
                collector.status().get(&keys.ext_conn),
                Some(&ConnectionStatus::Reconnecting {
                    attempt: crate::task::EXTERNAL_RECONNECT_ATTEMPT
                })
            );
            assert_eq!(
                current.get(&keys.plc_tag).map(|s| s.quality),
                Some(Quality::Good),
                "the PLC connection is unaffected"
            );

            source.set(ExternalSnapshot::live(held_values()));
            source.wait_samples(3).await;
            assert_eq!(
                (measured().value, measured().quality),
                (Some(7.0), Quality::Good)
            );

            collector.stop().await.expect("stop");

            let mut events = Vec::new();
            while let Ok(event) = rx.try_recv() {
                events.push(event);
            }
            assert_eq!(
                connection_kinds(&events, &keys.ext_conn),
                vec![
                    EventKind::PlcConnected,
                    EventKind::PlcDisconnected,
                    EventKind::PlcReconnected,
                ],
                "{events:?}"
            );
            let disconnect = events
                .iter()
                .find(|e| e.kind == EventKind::PlcDisconnected)
                .unwrap();
            assert_eq!(disconnect.detail.as_deref(), Some("source: reconnecting"));

            let ext_rows = rows(&dir, &keys.ext_group).await;
            let measured_column: Vec<Option<f64>> = ext_rows.iter().map(|row| row[0]).collect();
            let nulls = measured_column.iter().filter(|v| v.is_none()).count();
            assert!(
                nulls >= 5,
                "the outage is recorded as null rows: {measured_column:?}"
            );
            assert!(measured_column.contains(&Some(7.0)));
            assert!(
                measured_column
                    .iter()
                    .all(|v| v.is_none() || *v == Some(7.0)),
                "{measured_column:?}"
            );
            assert_plc_rows_unaffected(&rows(&dir, &keys.plc_group).await);
        }

        /// PR #578 review: a collector started **without** a source refuses
        /// an `apply_config` that brings in a push connection - before
        /// touching anything. Its config is unchanged, the PLC task keeps
        /// running and recording, and no external task appears.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn apply_config_refuses_an_external_connection_without_a_source() {
            // Build the PLC-only and the PLC + push configs from one registry.
            let src_dir = TempDir::new();
            let source = MockSource::new(ExternalSnapshot::down(None));
            let (with_ext, _rx, keys) = start(&src_dir, source).await;
            let ext_config = with_ext.config.clone();
            with_ext.stop().await.expect("stop");
            let mut plc_only = ext_config.clone();
            plc_only
                .connections
                .retain(|c| c.config != ProtocolConfig::External);
            plc_only
                .store_config
                .groups
                .retain(|g| g.key != keys.ext_group);
            assert!(!plc_only.has_external_connections());

            let dir = TempDir::new();
            let reads = Arc::new(AtomicUsize::new(0));
            let factory = {
                let reads = reads.clone();
                Arc::new(move |_key: &str| {
                    Box::new(FakeClient {
                        reads: reads.clone(),
                    }) as Box<dyn CollectClient>
                }) as ClientFactory
            };
            let pool = banto_storage::connect_sqlite_memory().await.unwrap();
            let mut collector = Collector::start_with_client_factory(
                plc_only.clone(),
                dir.path(),
                Arc::new(SystemClock),
                EventSink::new(pool),
                CollectorOptions::default(),
                factory.clone(),
            )
            .await
            .expect("start without sources");

            let result = collector.apply_config(ext_config, factory).await;
            assert!(
                matches!(&result, Err(CollectError::Config(m)) if m == MISSING_EXTERNAL_SOURCE),
                "{:?}",
                result.map(|r| r.added)
            );
            assert_eq!(collector.config, plc_only, "config unchanged");
            assert!(!collector.tasks.contains_key(&keys.ext_conn));
            assert_eq!(collector.status().get(&keys.ext_conn), None);

            // The PLC task is still running: its reads keep climbing.
            let before = reads.load(Ordering::SeqCst);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while reads.load(Ordering::SeqCst) < before + 3 {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the PLC task stopped reading after the refused apply_config"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            collector.stop().await.expect("stop");
            assert_plc_rows_unaffected(&rows(&dir, &keys.plc_group).await);
        }

        /// A config with a push connection is refused without a source (it
        /// could only ever read "not Live").
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_external_config_without_a_source_is_refused() {
            let dir = TempDir::new();
            let source = MockSource::new(ExternalSnapshot::down(None));
            let (collector, _rx, _keys) = start(&dir, source).await;
            let config = collector.config.clone();
            collector.stop().await.expect("stop");

            let pool = banto_storage::connect_sqlite_memory().await.unwrap();
            let result = Collector::start_with_client_factory(
                config,
                dir.path(),
                Arc::new(SystemClock),
                EventSink::new(pool),
                CollectorOptions::default(),
                no_session_factory(),
            )
            .await;
            assert!(
                matches!(result, Err(CollectError::Config(_))),
                "{:?}",
                result.err()
            );
        }

        /// R2a-1a: one source serves two external connections, asking with
        /// each connection's own key, and each task keeps its own link
        /// state. The source reports `conn:2` Down while `conn:1` stays Live:
        /// exactly `conn:2` emits `plc_disconnected` (and goes Bad + null),
        /// `conn:1` stays Good, and each connection's values are the ones
        /// held under its own key (the same external name carries 1.0 for
        /// `conn:1` and 2.0 for `conn:2`). A hand-built config.
        struct KeyedSource {
            by_key: Mutex<HashMap<String, ExternalSnapshot>>,
            samples: Mutex<HashMap<String, usize>>,
        }

        impl KeyedSource {
            fn samples_of(&self, key: &str) -> usize {
                self.samples.lock().unwrap().get(key).copied().unwrap_or(0)
            }

            async fn wait_samples(&self, key: &str, more: usize) {
                let target = self.samples_of(key) + more;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                while self.samples_of(key) < target {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "{key} was sampled only {} of {target} times",
                        self.samples_of(key)
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }

        impl ExternalSource for KeyedSource {
            fn snapshot(&self, connection_key: &str) -> ExternalSnapshot {
                *self
                    .samples
                    .lock()
                    .unwrap()
                    .entry(connection_key.to_string())
                    .or_insert(0) += 1;
                self.by_key
                    .lock()
                    .unwrap()
                    .get(connection_key)
                    .cloned()
                    .unwrap_or_else(|| ExternalSnapshot::down(None))
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn two_external_connections_have_independent_link_states() {
            const NAME: &str = "X.shared";
            let dir = TempDir::new();
            let live_with = |value: f64| {
                ExternalSnapshot::live(HashMap::from([(
                    NAME.to_string(),
                    reading(value, ExternalQuality::Good),
                )]))
            };
            let source = Arc::new(KeyedSource {
                by_key: Mutex::new(HashMap::from([
                    ("conn:1".to_string(), live_with(1.0)),
                    ("conn:2".to_string(), live_with(2.0)),
                ])),
                samples: Mutex::new(HashMap::new()),
            });

            let mut config = n_conn_config(2);
            for conn in &mut config.connections {
                conn.config = ProtocolConfig::External;
                conn.groups[0].requests.clear();
                conn.groups[0].external_names = vec![NAME.to_string()];
            }

            let events_pool = banto_storage::connect_sqlite_memory().await.unwrap();
            let events = EventSink::new(events_pool);
            let mut rx = events.subscribe();
            let collector = Collector::start_with_sources(
                config,
                dir.path(),
                Arc::new(SystemClock),
                events,
                CollectorOptions::default(),
                no_session_factory(),
                Some(source.clone() as Arc<dyn ExternalSource>),
            )
            .await
            .expect("start_with_sources");
            let current = collector.current_values();

            source.wait_samples("conn:1", 3).await;
            source.wait_samples("conn:2", 3).await;
            let good = |key: &str| current.get(key).map(|s| (s.value, s.quality));
            assert_eq!(good("tag:1"), Some((Some(1.0), Quality::Good)));
            assert_eq!(good("tag:2"), Some((Some(2.0), Quality::Good)));

            // Only conn:2's link drops (still holding its value).
            source.by_key.lock().unwrap().insert(
                "conn:2".to_string(),
                ExternalSnapshot {
                    link: crate::external::ExternalLink::Down {
                        detail: Some("conn:2 down".to_string()),
                    },
                    values: live_with(2.0).values,
                },
            );
            source.wait_samples("conn:2", 4).await;
            source.wait_samples("conn:1", 4).await;
            assert_eq!(good("tag:2"), Some((None, Quality::Bad)));
            assert_eq!(good("tag:1"), Some((Some(1.0), Quality::Good)));
            assert_eq!(
                collector.status().get("conn:2"),
                Some(&ConnectionStatus::Reconnecting {
                    attempt: crate::task::EXTERNAL_RECONNECT_ATTEMPT
                })
            );
            assert_eq!(
                collector.status().get("conn:1"),
                Some(&ConnectionStatus::Connected)
            );

            collector.stop().await.expect("stop");

            let mut all = Vec::new();
            while let Ok(event) = rx.try_recv() {
                all.push(event);
            }
            assert_eq!(
                connection_kinds(&all, "conn:1"),
                vec![EventKind::PlcConnected],
                "{all:?}"
            );
            assert_eq!(
                connection_kinds(&all, "conn:2"),
                vec![EventKind::PlcConnected, EventKind::PlcDisconnected],
                "{all:?}"
            );
            let disconnects: Vec<_> = all
                .iter()
                .filter(|e| e.kind == EventKind::PlcDisconnected)
                .collect();
            assert_eq!(disconnects.len(), 1, "{all:?}");
            assert_eq!(disconnects[0].detail.as_deref(), Some("conn:2 down"));

            let col = |rows: Vec<Vec<Option<f64>>>| -> Vec<Option<f64>> {
                rows.iter().map(|row| row[0]).collect()
            };
            let rows_1 = col(rows(&dir, "grp:1").await);
            let rows_2 = col(rows(&dir, "grp:2").await);
            assert!(
                rows_1.iter().all(|v| *v == Some(1.0)),
                "conn:1 only ever records its own 1.0: {rows_1:?}"
            );
            assert!(
                rows_2.contains(&Some(2.0)) && rows_2.contains(&None),
                "{rows_2:?}"
            );
            assert!(
                rows_2.iter().all(|v| v.is_none() || *v == Some(2.0)),
                "{rows_2:?}"
            );
        }
    }

    /// T9-1: toggling only `simulation` (everything else on the connection
    /// unchanged) must still make `apply_config`'s diff classify the
    /// connection "replaced", not "unchanged" - the new task decides from
    /// the flag whether its ticks are recorded.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn toggling_simulation_alone_is_classified_as_replaced() {
        let dir = TempDir::new();
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect sqlite memory");
        let options = CollectorOptions {
            connect_timeout: Duration::from_millis(200),
            response_timeout: Duration::from_millis(200),
            ..CollectorOptions::default()
        };

        let mut collector = Collector::start_with_client_factory(
            one_tag_config(),
            dir.path(),
            Arc::new(SystemClock),
            EventSink::new(pool),
            options,
            no_session_factory(),
        )
        .await
        .expect("start should succeed");

        let simulated = one_tag_config_simulated();
        let report = collector
            .apply_config(simulated, no_session_factory())
            .await
            .expect("apply_config should succeed");
        assert_eq!(report.added, Vec::<String>::new());
        assert_eq!(report.removed, Vec::<String>::new());
        assert_eq!(report.replaced, vec!["conn:1".to_string()]);
        assert_eq!(report.unchanged, Vec::<String>::new());

        collector.stop().await.expect("stop should succeed");
    }

    // --- #588: stopping several tasks signals all of them before any join --
    //
    // A connection task notices its stop signal only between reads, so a
    // task blocked on a PLC that never answers stops only when that read
    // gives up. These tests make "every task is signalled before the first
    // join" a hard precondition for finishing at all, independent of timing
    // and scheduling (see `GatedClient`); `tests/integration.rs` covers the
    // same thing against real unresponsive sockets, with a timing assertion.

    /// Counts how many of the given tasks' stop channels have been sent
    /// `true`, by watching receivers subscribed (in the test) to each
    /// [`ConnectionTask::stop_tx`] - the very channel `stop_tasks` sends on.
    /// Returns a receiver of that count.
    fn watch_stop_signals<'a>(
        tasks: impl IntoIterator<Item = &'a ConnectionTask>,
    ) -> watch::Receiver<usize> {
        let (count_tx, count_rx) = watch::channel(0usize);
        let count_tx = Arc::new(count_tx);
        for task in tasks {
            let mut stop_rx = task.stop_tx.subscribe();
            let count_tx = count_tx.clone();
            tokio::spawn(async move {
                if stop_rx.wait_for(|stop| *stop).await.is_ok() {
                    count_tx.send_modify(|count| *count += 1);
                }
            });
        }
        count_rx
    }

    /// A fake [`CollectClient`] for the #588 tests - a **barrier on the stop
    /// signals**. Its first `read_batch` blocks until `notified` (from
    /// [`watch_stop_signals`]) reaches `all`, i.e. until **every** task
    /// being stopped has been sent its stop signal, and then succeeds; every
    /// later `read_batch` never returns (a PLC that stopped answering).
    ///
    /// So no task can finish its read - and therefore no join can complete -
    /// before every task has been signalled. A stop that signals and joins
    /// one task at a time can never get past the first join (that task waits
    /// for signals the stop will only send after the join): it deadlocks,
    /// always, whatever the timing. A stop that signals everyone first lets
    /// every read finish; each task then sees its stop (the select in
    /// `run_connection` is `biased` towards it) before any second read.
    ///
    /// When `panic_on_read` is set the client panics in `read_batch`
    /// instead, so its task ends with a `JoinError`.
    struct GatedClient {
        nth_read: usize,
        in_first_read: Arc<AtomicUsize>,
        notified: Barrier,
        panic_on_read: bool,
    }

    impl CollectClient for GatedClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            assert!(
                !self.panic_on_read,
                "GatedClient: deliberate panic for the #588 JoinError test"
            );
            self.nth_read += 1;
            let first = self.nth_read == 1;
            let in_first_read = self.in_first_read.clone();
            let notified = self.notified.clone();
            Box::pin(async move {
                if !first {
                    std::future::pending::<()>().await;
                }
                in_first_read.fetch_add(1, Ordering::SeqCst);
                // The barrier is armed by the test once every task is in
                // here (it needs the tasks' stop channels, which exist only
                // after start); poll until then.
                let (mut count_rx, all) = loop {
                    if let Some(armed) = notified.lock().expect("barrier lock").clone() {
                        break armed;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                };
                let _ = count_rx.wait_for(|count| *count >= all).await;
                Ok(specs.iter().map(|_| Ok(Value::F64(5.0))).collect())
            })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    /// The shared, initially unarmed stop-signal barrier of [`GatedClient`].
    type Barrier = Arc<std::sync::Mutex<Option<(watch::Receiver<usize>, usize)>>>;

    /// A [`GatedClient`] factory sharing one barrier and one counter; the
    /// connections whose key is in `panicking` get a panicking client, and
    /// those in `ungated` a plain [`FakeClient`].
    fn gated_factory(
        in_first_read: &Arc<AtomicUsize>,
        barrier: &Barrier,
        panicking: &[&str],
        ungated: &[&str],
    ) -> ClientFactory {
        let in_first_read = in_first_read.clone();
        let barrier = barrier.clone();
        let panicking: HashSet<String> = panicking.iter().map(|k| (*k).to_string()).collect();
        let ungated: HashSet<String> = ungated.iter().map(|k| (*k).to_string()).collect();
        Arc::new(move |key: &str| {
            if ungated.contains(key) {
                return Box::new(FakeClient {
                    reads: Arc::new(AtomicUsize::new(0)),
                }) as Box<dyn CollectClient>;
            }
            Box::new(GatedClient {
                nth_read: 0,
                in_first_read: in_first_read.clone(),
                notified: barrier.clone(),
                panic_on_read: panicking.contains(key),
            }) as Box<dyn CollectClient>
        })
    }

    /// Wait until `target` tasks are blocked in their first (gated) read.
    async fn wait_in_first_read(in_first_read: &Arc<AtomicUsize>, target: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while in_first_read.load(Ordering::SeqCst) < target {
            assert!(
                tokio::time::Instant::now() < deadline,
                "only {} of {target} tasks reached their first read",
                in_first_read.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Arm `barrier` on the stop signals of the tasks under `keys`: from now
    /// on a gated read finishes only once all of them have been signalled.
    fn arm_barrier(collector: &Collector, barrier: &Barrier, keys: &[String]) {
        let count_rx = watch_stop_signals(keys.iter().map(|key| &collector.tasks[key]));
        *barrier.lock().expect("barrier lock") = Some((count_rx, keys.len()));
    }

    /// Give `fut` 10 s: past that it is deadlocked on the barrier.
    async fn within_barrier_deadline<F: std::future::Future>(fut: F, what: &str) -> F::Output {
        tokio::time::timeout(Duration::from_secs(10), fut)
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "{what} deadlocked: it awaited a join before signalling every task, \
                     and no task can finish before every task is signalled (#588)"
                )
            })
    }

    /// `n` connections `conn:1..=n`, each with its own one-tag group
    /// `grp:i` / `tag:i` - [`one_tag_config`] repeated.
    fn n_conn_config(n: usize) -> CollectorConfig {
        let mut connections = Vec::with_capacity(n);
        let mut groups = Vec::with_capacity(n);
        for i in 1..=n {
            let mut one = one_tag_config();
            let mut conn = one.connections.remove(0);
            conn.key = format!("conn:{i}");
            conn.groups[0].key = format!("grp:{i}");
            conn.groups[0].tags[0].key = format!("tag:{i}");
            connections.push(conn);
            let mut group = one.store_config.groups.remove(0);
            group.key = format!("grp:{i}");
            group.name = format!("G{i}");
            group.tags[0].key = format!("tag:{i}");
            groups.push(group);
        }
        CollectorConfig {
            connections,
            store_config: StoreConfig { groups },
        }
    }

    /// Writer options under which only `stop()`'s final flush can move rows
    /// to disk, so rows a post-stop reader sees prove that flush ran.
    fn flush_only_on_stop() -> CollectorOptions {
        CollectorOptions {
            writer_options: WriterOptions {
                max_buffered_rows: 100_000,
                flush_interval_ms: 3_600_000,
            },
            ..CollectorOptions::default()
        }
    }

    /// Start `n` gated connections (those in `panicking` panic instead),
    /// wait until every other one is blocked in its first read, arm the
    /// barrier on every task's stop signal (the panicked one's included),
    /// then `stop()`. Returns the live events seen.
    async fn stop_with_gated_reads(
        dir: &TempDir,
        n: usize,
        panicking: &[&str],
    ) -> Vec<crate::event::CollectEvent> {
        let in_first_read = Arc::new(AtomicUsize::new(0));
        let barrier: Barrier = Arc::default();
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect sqlite memory");
        let events = EventSink::new(pool);
        let mut rx = events.subscribe();
        let collector = Collector::start_with_client_factory(
            n_conn_config(n),
            dir.path(),
            Arc::new(SystemClock),
            events,
            flush_only_on_stop(),
            gated_factory(&in_first_read, &barrier, panicking, &[]),
        )
        .await
        .expect("start_with_client_factory should succeed");

        wait_in_first_read(&in_first_read, n - panicking.len()).await;
        let all: Vec<String> = collector.tasks.keys().cloned().collect();
        arm_barrier(&collector, &barrier, &all);
        within_barrier_deadline(collector.stop(), "stop()")
            .await
            .expect("stop should succeed");
        drain_events(&mut rx)
    }

    /// Per group in `data_dir` (read after `stop()`), how many rows carry
    /// [`GatedClient`]'s value - the one row its first read produced. (A
    /// group also gets all-null rows for ticks before its connection came
    /// up, which these tests do not count.)
    async fn value_rows_per_group(data_dir: &std::path::Path) -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for file in banto_tstore::list_data_files(data_dir).expect("list data files") {
            let reader = banto_tstore::TsReader::open(&file.path)
                .await
                .expect("open reader");
            let keys: Vec<String> = reader.groups().iter().map(|g| g.key.clone()).collect();
            for key in keys {
                let rows = reader
                    .read_range(&key, 0, i64::MAX)
                    .await
                    .expect("read range");
                let values = rows.iter().filter(|row| row.values[0] == Some(5.0)).count();
                *counts.entry(key).or_insert(0) += values;
            }
        }
        counts
    }

    /// Dropping the collector without `stop` while its connections are in the
    /// middle of a read: the rows those reads bring back later are still
    /// saved, and then the saver closes the writer and ends. Also with no
    /// connection left, and after `apply_config` replaced the writer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_collector_mid_read_still_saves_the_last_row() {
        for (first, last) in [(1, 0), (1, 1), (3, 3), (1, 2)] {
            let case = format!("{first} -> {last} connections");
            let dir = TempDir::new();
            let in_first_read = Arc::new(AtomicUsize::new(0));
            let barrier: Barrier = Arc::default();
            let pool = banto_storage::connect_sqlite_memory()
                .await
                .expect("connect sqlite memory");
            let factory = gated_factory(&in_first_read, &barrier, &[], &[]);
            let mut collector = Collector::start_with_client_factory(
                n_conn_config(first),
                dir.path(),
                Arc::new(SystemClock),
                EventSink::new(pool),
                flush_only_on_stop(),
                factory.clone(),
            )
            .await
            .expect("start");
            wait_in_first_read(&in_first_read, first).await;
            if last == 0 {
                // The removed connection may finish once it is told to stop.
                arm_barrier(&collector, &barrier, &["conn:1".to_string()]);
            }
            if last != first {
                let report = collector
                    .apply_config(n_conn_config(last), factory)
                    .await
                    .expect("apply");
                assert_eq!(report.writer_rotated, last > 0, "{case}");
                wait_in_first_read(&in_first_read, last).await;
            }
            let writer = Arc::downgrade(&collector.writer_handle().borrow());
            let status = collector.save_status_handle();

            drop(collector);
            tokio::time::sleep(Duration::from_millis(300)).await;
            // Let every read finish.
            let (_open, released) = watch::channel(1usize);
            *barrier.lock().expect("barrier lock") = Some((released, 1));

            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while status.live_savers() > 0 {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "{case}: still saving"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(writer.strong_count(), 0, "{case}: the writer is let go");
            // Windows refuses to rename a file SQLite still has open.
            for file in banto_tstore::list_data_files(dir.path()).expect("list data files") {
                let moved = file.path.with_extension("moved");
                std::fs::rename(&file.path, &moved).expect("the data file is closed");
                std::fs::rename(&moved, &file.path).expect("rename back");
            }
            // Only the final flush can put them on disk.
            let counts = value_rows_per_group(dir.path()).await;
            for i in 1..=last {
                let rows = counts.get(&format!("grp:{i}"));
                assert_eq!(rows, Some(&1), "{case}: the last read of grp:{i}");
            }
            assert_all_saved(&status.snapshot());
        }
    }

    /// `stop()` whose final flush fails returns the error, records the lost
    /// rows and does **not** record `collection_stopped` - the soak report
    /// takes that event as the proof that nothing was left unsaved.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_final_flush_leaves_no_collection_stopped() {
        use sqlx::Connection;
        let dir = TempDir::new();
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect sqlite memory");
        let events = EventSink::new(pool);
        let mut rx = events.subscribe();
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = reads.clone();
        let collector = Collector::start_with_client_factory(
            one_tag_config(),
            dir.path(),
            Arc::new(SystemClock),
            events,
            flush_only_on_stop(),
            Arc::new(move |_: &str| {
                Box::new(FakeClient {
                    reads: counted.clone(),
                }) as Box<dyn CollectClient>
            }),
        )
        .await
        .expect("start");
        let file = banto_tstore::list_data_files(dir.path()).expect("list")[0]
            .path
            .clone();
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(file);
        let mut other = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("connect");
        sqlx::query(
            "CREATE TRIGGER fail_insert BEFORE INSERT ON samples_1 \
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END",
        )
        .execute(&mut other)
        .await
        .expect("trigger");
        other.close().await.expect("close");
        wait_for_reads(&reads, 2).await;

        collector.stop().await.expect_err("the final flush fails");
        let events = drain_events(&mut rx);
        for (kind, expected) in [
            (crate::event::EventKind::SaveDroppedEntered, 1),
            (crate::event::EventKind::SaveDroppedCleared, 1),
            (crate::event::EventKind::CollectionStopped, 0),
        ] {
            assert_eq!(count_kind(&events, kind), expected, "{kind:?}: {events:?}");
        }
    }

    /// **#588 regression.** `stop()` must signal every task before it awaits
    /// the first join - with the old signal-then-join loop it deadlocks on
    /// [`GatedClient`]'s barrier. The final flush and `collection_stopped`
    /// still come after every task, exactly once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_signals_every_task_before_joining_any() {
        let dir = TempDir::new();
        let events = stop_with_gated_reads(&dir, 20, &[]).await;

        assert_eq!(
            count_kind(&events, crate::event::EventKind::CollectionStopped),
            1,
            "collection_stopped must be emitted exactly once: {events:?}"
        );
        assert_eq!(
            events.last().map(|e| e.kind),
            Some(crate::event::EventKind::CollectionStopped),
            "collection_stopped must come after every task's own events"
        );
        let counts = value_rows_per_group(dir.path()).await;
        for i in 1..=20 {
            let key = format!("grp:{i}");
            assert_eq!(
                counts.get(&key).copied(),
                Some(1),
                "{key}'s buffered value row must survive stop()'s final flush: {counts:?}"
            );
        }
    }

    /// #588: a task that panicked (its join yields a `JoinError`) must not
    /// keep the other tasks from being stopped, nor the final flush and
    /// `collection_stopped` from happening.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicked_task_does_not_block_stopping_the_rest() {
        let dir = TempDir::new();
        let events = stop_with_gated_reads(&dir, 5, &["conn:3"]).await;

        assert_eq!(
            count_kind(&events, crate::event::EventKind::CollectionStopped),
            1,
            "{events:?}"
        );
        let counts = value_rows_per_group(dir.path()).await;
        for i in [1, 2, 4, 5] {
            let key = format!("grp:{i}");
            assert_eq!(counts.get(&key).copied(), Some(1), "{key}: {counts:?}");
        }
        assert_eq!(
            counts.get("grp:3").copied().unwrap_or(0),
            0,
            "the panicked task never read a value: {counts:?}"
        );
    }

    /// #588: `apply_config`'s step 3 stops removed tasks the same way - all
    /// signalled before the first join, or it deadlocks on the barrier
    /// (armed on the removed tasks only).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_config_signals_every_removed_task_before_joining_any() {
        let dir = TempDir::new();
        let in_first_read = Arc::new(AtomicUsize::new(0));
        let barrier: Barrier = Arc::default();
        // conn:1 stays and is never stopped by apply_config, so it reads
        // normally (a gated one would wait on a barrier nobody completes).
        let factory = gated_factory(&in_first_read, &barrier, &[], &["conn:1"]);
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect sqlite memory");
        let mut collector = Collector::start_with_client_factory(
            n_conn_config(10),
            dir.path(),
            Arc::new(SystemClock),
            EventSink::new(pool),
            flush_only_on_stop(),
            factory.clone(),
        )
        .await
        .expect("start_with_client_factory should succeed");
        wait_in_first_read(&in_first_read, 9).await;
        let mut removed: Vec<String> = (2..=10).map(|i| format!("conn:{i}")).collect();
        removed.sort(); // ApplyReport sorts its keys (conn:10 before conn:2)
        arm_barrier(&collector, &barrier, &removed);

        // Keep conn:1 only (conn:2..=10 are removed), same store config.
        let mut keep_one = n_conn_config(1);
        keep_one.store_config = n_conn_config(10).store_config;
        let report =
            within_barrier_deadline(collector.apply_config(keep_one, factory), "apply_config")
                .await
                .expect("apply_config should succeed");
        assert_eq!(report.removed, removed, "{report:?}");
        assert_eq!(report.unchanged, vec!["conn:1".to_string()]);
        assert!(!report.writer_rotated);
        assert_eq!(collector.tasks.len(), 1);
        collector.stop().await.expect("stop should succeed");
    }
}
