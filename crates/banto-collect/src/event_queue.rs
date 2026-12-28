//! The queue between emitting an event and inserting its `collect_events` row
//! (docs/crates/banto-collect-save-queue-design.md §9).
//!
//! [`EventQueue::push`] only appends to a queue, so a settings database locked
//! by another writer never delays a PLC read. One worker task takes the events
//! out in order and inserts them, so `id` order is the order they happened in.
//!
//! ## Locking
//!
//! `Shared::state` is held only to move, count or broadcast entries
//! (`broadcast::Sender::send` neither waits nor does I/O) - never across an
//! insert, a log line or an `.await`.
//!
//! ## Live feed
//!
//! Each event is broadcast exactly once, in order, whatever becomes of its row:
//! the published events are always a prefix of the queue. Normally that happens
//! right after the commit. It happens without the row when the first attempt
//! failed, or when the event has waited [`PUBLISH_AFTER`] for storage.
//!
//! ## What can be lost
//!
//! A busy database is retried for as long as it takes. Events are given up only
//! when another kind of error persists over [`ATTEMPTS`] attempts, when the pool
//! was closed, or when the queue is full (the oldest goes first). They are
//! counted, and one [`EventKind::EventsDropped`] row with the count and the time
//! range is inserted **in the same transaction as, and before, the next events
//! that can be saved**. So a stored `collection_stopped` proves that nothing
//! before it was lost silently, which `scripts/soak_report` relies on. The row
//! is not broadcast: live subscribers did get the events. A power cut or a
//! killed process loses what is in the queue, without a row.
//!
//! ## Lifetime
//!
//! The worker starts with the first event (a sink may be built outside a
//! runtime) and ends once the last [`EventQueue`] is gone and the rest has been
//! written. If the runtime it ran on goes away, the next event starts another.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sqlx::{SqliteConnection, SqlitePool};
use tokio::sync::{broadcast, watch, Notify};
use tokio::time::Instant;

use crate::event::{CollectEvent, EventKind};

/// How many events may wait. Far above any burst (the limits of a large
/// configuration crossed in one tick, every connection dropping at once), about 5 MB when full.
const MAX_QUEUED_EVENTS: usize = 16_384;
/// Events per transaction, and per uninterrupted run of broadcasts (well below
/// [`crate::event::DEFAULT_EVENT_CHANNEL_CAPACITY`], so subscribers keep up).
const BATCH: usize = 128;
/// Live subscribers do not wait longer than this for storage.
const PUBLISH_AFTER: Duration = Duration::from_secs(1);
/// Pause before trying a failed insert again.
const RETRY_DELAY: Duration = Duration::from_millis(200);
/// Attempts before an error other than "busy" is taken as final.
const ATTEMPTS: u32 = 3;
/// Pause before trying again to record a loss while no new event arrives.
const LOSS_RETRY: Duration = Duration::from_secs(10);
/// How long a busy database is still retried after the last sink is gone.
const CLOSED_RETRY: Duration = Duration::from_secs(30);

struct Entry {
    seq: u64,
    event: Arc<CollectEvent>,
    queued_at: Instant,
}

/// Events that were given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Loss {
    count: u64,
    from_ms: i64,
    to_ms: i64,
}

impl Loss {
    fn merge(into: &mut Option<Loss>, other: Loss) {
        *into = Some(match *into {
            None => other,
            Some(loss) => Loss {
                count: loss.count + other.count,
                from_ms: loss.from_ms.min(other.from_ms),
                to_ms: loss.to_ms.max(other.to_ms),
            },
        });
    }

    fn of(event: &CollectEvent) -> Self {
        Loss {
            count: 1,
            from_ms: event.ts_ms,
            to_ms: event.ts_ms,
        }
    }

    /// The row. `scripts/soak_report/sources.py` and
    /// `scripts/kt_soak/Export-Soak.ps1` parse this exact text.
    fn event(self) -> CollectEvent {
        CollectEvent::collector(
            self.to_ms,
            EventKind::EventsDropped,
            format!(
                "保存できなかった出来事があります（件数 {}、最初 {}ms、最後 {}ms）",
                self.count, self.from_ms, self.to_ms
            ),
        )
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<Entry>,
    /// How many entries at the front the worker is inserting right now.
    in_flight: usize,
    /// How many entries at the front were broadcast already.
    published: usize,
    /// The seq of the newest event; seqs start at 1.
    last_seq: u64,
    /// Lost, and not yet part of the transaction being tried.
    loss: Option<Loss>,
    /// The loss row in the transaction being tried.
    in_flight_loss: Option<Loss>,
    /// The queue started to overflow, and the worker has not logged it yet.
    overflowed: bool,
    running: bool,
    closed_at: Option<Instant>,
}

impl State {
    /// Broadcast everything up to (not including) entry `end`.
    fn publish(&mut self, end: usize, live: &broadcast::Sender<CollectEvent>) {
        while self.published < end {
            let _ = live.send((*self.queue[self.published].event).clone());
            self.published += 1;
        }
    }

    fn settled(&self) -> u64 {
        self.queue
            .front()
            .map_or(self.last_seq, |entry| entry.seq - 1)
    }
}

struct Shared {
    pool: SqlitePool,
    live: broadcast::Sender<CollectEvent>,
    capacity: usize,
    state: Mutex<State>,
    wake: Notify,
    /// Every event up to this seq was saved or given up.
    settled: watch::Sender<u64>,
}

/// The emitting side. Dropping it lets the worker finish.
pub(crate) struct EventQueue {
    shared: Arc<Shared>,
}

impl EventQueue {
    pub fn new(pool: SqlitePool, live: broadcast::Sender<CollectEvent>) -> Self {
        Self::with_limit(pool, live, MAX_QUEUED_EVENTS)
    }

    pub fn with_limit(
        pool: SqlitePool,
        live: broadcast::Sender<CollectEvent>,
        capacity: usize,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                pool,
                live,
                capacity,
                state: Mutex::default(),
                wake: Notify::new(),
                settled: watch::Sender::new(0),
            }),
        }
    }

    /// Queue one event. Never waits.
    pub fn push(&self, event: CollectEvent) {
        let shared = &self.shared;
        {
            let mut guard = shared.state();
            let state = &mut *guard;
            // The entries being inserted stay: their transaction may commit.
            if state.queue.len() >= shared.capacity.max(state.in_flight + 1) {
                let oldest = state.in_flight;
                state.publish(oldest + 1, &shared.live);
                if let Some(entry) = state.queue.remove(oldest) {
                    state.published -= 1;
                    // Log the start of a loss only.
                    state.overflowed |= state.loss.is_none();
                    Loss::merge(&mut state.loss, Loss::of(&entry.event));
                }
            }
            state.last_seq += 1;
            state.queue.push_back(Entry {
                seq: state.last_seq,
                event: Arc::new(event),
                queued_at: Instant::now(),
            });
        }
        self.ensure_worker();
        shared.wake.notify_one();
    }

    /// Wait until everything queued so far was saved or given up, at most
    /// `limit`. `false` if the limit came first; the worker goes on.
    pub async fn wait_settled(&self, limit: Duration) -> bool {
        let target = self.shared.state().last_seq;
        self.ensure_worker();
        let mut settled = self.shared.settled.subscribe();
        let wait = async { settled.wait_for(|seq| *seq >= target).await.is_ok() };
        tokio::time::timeout(limit, wait).await.unwrap_or(false)
    }

    fn ensure_worker(&self) {
        // Without a runtime the events wait for the next call that has one.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        {
            let mut state = self.shared.state();
            if state.running || state.queue.is_empty() {
                return;
            }
            state.running = true;
        }
        let guard = Running(self.shared.clone());
        runtime.spawn(async move { guard.0.run().await });
    }
}

impl Drop for EventQueue {
    fn drop(&mut self) {
        self.shared.state().closed_at = Some(Instant::now());
        self.shared.wake.notify_one();
    }
}

/// Puts the state back when the worker ends, however it ends: finished,
/// cancelled with its runtime (even before its first poll), or panicked.
struct Running(Arc<Shared>);

impl Drop for Running {
    fn drop(&mut self) {
        let left = {
            let mut state = self.0.state();
            state.running = false;
            state.in_flight = 0;
            if let Some(loss) = state.in_flight_loss.take() {
                Loss::merge(&mut state.loss, loss);
            }
            let lost = state.loss.map_or(0, |loss| loss.count);
            state
                .closed_at
                .map_or(0, |_| state.queue.len() as u64 + lost)
        };
        if left > 0 {
            eprintln!("banto-collect: 出来事 {left} 件を保存できないまま終わりました（欠けの記録も残っていません）");
        }
    }
}

/// One transaction: the loss row first, then the events.
struct Batch {
    loss: Option<Loss>,
    events: Vec<Arc<CollectEvent>>,
}

enum Next {
    Batch(Batch),
    /// Nothing to do before this time (`None`: before the next event).
    Wait(Option<Instant>),
    Done,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run(&self) {
        let mut loss_retry_at = Instant::now();
        loop {
            match self.next(loss_retry_at) {
                Next::Batch(batch) => {
                    if !self.save(&batch).await {
                        loss_retry_at = Instant::now() + LOSS_RETRY;
                        // The attempt after the last sink went was the last.
                        let state = self.state();
                        if state.closed_at.is_some() && state.queue.is_empty() {
                            return;
                        }
                    }
                }
                Next::Wait(None) => self.wake.notified().await,
                Next::Wait(Some(until)) => {
                    tokio::select! {
                        _ = self.wake.notified() => {}
                        _ = tokio::time::sleep_until(until) => {}
                    }
                }
                Next::Done => return,
            }
        }
    }

    fn next(&self, loss_retry_at: Instant) -> Next {
        let mut state = self.state();
        let closed = state.closed_at.is_some();
        if state.queue.is_empty() {
            match state.loss {
                None if closed => return Next::Done,
                None => return Next::Wait(None),
                Some(_) if !closed && Instant::now() < loss_retry_at => {
                    return Next::Wait(Some(loss_retry_at));
                }
                Some(_) => {}
            }
        }
        state.in_flight = state.queue.len().min(BATCH);
        state.in_flight_loss = state.loss.take();
        Next::Batch(Batch {
            loss: state.in_flight_loss,
            events: state
                .queue
                .iter()
                .take(state.in_flight)
                .map(|entry| entry.event.clone())
                .collect(),
        })
    }

    /// Insert `batch`, retrying as the module doc says. `false`: given up.
    async fn save(&self, batch: &Batch) -> bool {
        let mut failures = 0;
        let mut logged = false;
        loop {
            let error = match self.keep_live_going(insert_batch(&self.pool, batch)).await {
                Ok(()) => {
                    self.settle(true);
                    if let Some(loss) = batch.loss {
                        eprintln!(
                            "banto-collect: 出来事の保存が再開しました（失った出来事 {} 件）",
                            loss.count
                        );
                    }
                    return true;
                }
                Err(error) => error,
            };
            let give_up = if is_transient(&error) {
                let closed_at = self.state().closed_at;
                closed_at.is_some_and(|at| at.elapsed() >= CLOSED_RETRY)
            } else {
                failures += 1;
                failures >= ATTEMPTS || matches!(error, sqlx::Error::PoolClosed)
            };
            if give_up {
                // Log the start of a loss only; the row carries the total.
                if batch.loss.is_none() {
                    eprintln!(
                        "banto-collect: 出来事 {} 件を保存できませんでした: {error}",
                        batch.events.len()
                    );
                }
                self.settle(false);
                return false;
            }
            {
                let mut state = self.state();
                let end = state.in_flight;
                state.publish(end, &self.live);
            }
            if !logged {
                logged = true;
                eprintln!("banto-collect: 出来事の保存に失敗しました。やり直します: {error}");
            }
            self.keep_live_going(tokio::time::sleep(RETRY_DELAY)).await;
        }
    }

    /// Take the in-flight events off the queue, broadcast by now.
    fn settle(&self, saved: bool) {
        let settled = {
            let mut guard = self.state();
            let state = &mut *guard;
            let count = std::mem::take(&mut state.in_flight);
            state.publish(count, &self.live);
            state.published -= count;
            let loss = state.in_flight_loss.take();
            let taken = state.queue.drain(..count);
            if saved {
                drop(taken);
            } else {
                let mut lost = loss;
                for entry in taken {
                    Loss::merge(&mut lost, Loss::of(&entry.event));
                }
                if let Some(lost) = lost {
                    Loss::merge(&mut state.loss, lost);
                }
            }
            state.settled()
        };
        self.settled.send_replace(settled);
    }

    /// Run `work` (an insert, a pause) while broadcasting the events that have
    /// waited too long.
    async fn keep_live_going<F: Future>(&self, work: F) -> F::Output {
        let mut work = pin!(work);
        loop {
            let next = self.publish_overdue();
            tokio::select! {
                biased;
                output = &mut work => return output,
                _ = tokio::time::sleep_until(next) => {}
            }
        }
    }

    /// Returns when to look again.
    fn publish_overdue(&self) -> Instant {
        let now = Instant::now();
        let (next, overflowed) = {
            let mut guard = self.state();
            let state = &mut *guard;
            let overdue = state
                .queue
                .iter()
                .skip(state.published)
                .take(BATCH)
                .take_while(|entry| entry.queued_at + PUBLISH_AFTER <= now)
                .count();
            state.publish(state.published + overdue, &self.live);
            let next = state.queue.get(state.published);
            (
                next.map_or(now, |entry| entry.queued_at) + PUBLISH_AFTER,
                std::mem::take(&mut state.overflowed),
            )
        };
        if overflowed {
            eprintln!(
                "banto-collect: 保存を待つ出来事が上限（{} 件）を超えたため、古いものから捨てています",
                self.capacity
            );
        }
        // Give the subscribers a moment between two runs of broadcasts.
        next.max(now + Duration::from_millis(1))
    }
}

/// Nothing was committed, and the same insert can succeed later.
fn is_transient(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::PoolTimedOut => true,
        // The extended code; its low byte is SQLITE_BUSY (5) / SQLITE_LOCKED (6).
        sqlx::Error::Database(error) => error
            .code()
            .and_then(|code| code.parse::<i32>().ok())
            .is_some_and(|code| matches!(code & 0xff, 5 | 6)),
        _ => false,
    }
}

async fn insert_batch(pool: &SqlitePool, batch: &Batch) -> Result<(), sqlx::Error> {
    // IMMEDIATE: wait for the lock (`busy_timeout`) once, at the start.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if let Some(loss) = batch.loss {
        insert(&mut tx, &loss.event()).await?;
    }
    for event in &batch.events {
        insert(&mut tx, event).await?;
    }
    tx.commit().await
}

async fn insert(conn: &mut SqliteConnection, event: &CollectEvent) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO collect_events \
         (ts, kind, connection_key, tag_key, level, value, limit_value, detail) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(event.ts_ms)
    .bind(event.kind.as_str())
    .bind(&event.connection_key)
    .bind(&event.tag_key)
    .bind(event.level.map(|l| l.as_str()))
    .bind(event.value)
    .bind(event.limit_value)
    .bind(&event.detail)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
#[path = "event_queue_tests.rs"]
mod tests;
