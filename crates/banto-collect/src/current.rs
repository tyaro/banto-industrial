//! [`CurrentValuesHandle`]: the live "latest value per tag" cache the R1
//! digital/bar/gauge widgets and health display read
//! (recorder-requirements.md §3.2). One shared, cheaply-cloneable handle that
//! the collection tasks write and the UI reads.
//!
//! ## Quality: Good/Bad stored, Stale derived (plus two stored Stale)
//!
//! Each write records [`Quality::Good`] (the last read of this tag
//! succeeded) or [`Quality::Bad`] (it failed - a PLC exception, an
//! unsupported address/type combo, or a whole-connection drop). [`Quality::Stale`]
//! is **not** stored: it is computed at read time as "the last update for
//! this tag is older than its collection period x [`STALE_PERIOD_FACTOR`]"
//! (recorder-requirements.md §3.2). This split matters for the PLC-down case:
//! a disconnected connection keeps appending Bad samples every tick, so those
//! tags stay *fresh in time* but *Bad in quality* (correctly "通信エラー", not
//! "更新停止"); Stale only appears when updates genuinely stop arriving - e.g.
//! a collection task that is no longer ticking at all.
//!
//! **Stored Stale, case 1: an external source's own label** (#383 段階3 P3,
//! 2026-10-10 オーナー決定 H4). A Hub-sourced tag whose value the Hub itself
//! labels `stale` is written here as [`Quality::Stale`] (with the Hub's last
//! value) on every tick - the Hub, not this cache, is the one that knows its
//! value stopped updating. It reads back as Stale regardless of age (the
//! time-based derivation above never turns it back into Good) and does not
//! move `last_good_ms`. See `crate::external`.
//!
//! **Stored Stale, case 2: an OPC UA Uncertain reading** (a PLC tag whose
//! driver read it with `ReadQuality::Uncertain`, 2026-11 オーナー決定). The
//! value is shown, never becomes Good, is not judged against thresholds, is
//! recorded as no value, and does not move `last_good_ms` - exactly the
//! external case's handling (`task.rs::classify_plc`).
//!
//! ## Last successful receive time (`last_good_ms`)
//!
//! [`CurrentSample::ptime_ms`] is the time of the **latest attempt**, whatever
//! its quality: a Bad sample carries the time of the read that failed (a
//! PLC-down feed writes a fresh Bad sample every tick, so this keeps
//! advancing). To answer "when did this tag last deliver a usable value?"
//! the cache also keeps, per tag, the `ptime_ms` of the last **Good sample
//! with a finite value** ([`CurrentReading::last_good_ms`]). It is updated
//! only by such samples, kept unchanged across Bad samples (and across Stale,
//! which is a read-time derivation and never written), and is `None` when the
//! tag has not delivered a usable value since this cache was created (i.e.
//! since collection started - a restart builds a fresh collector and a fresh
//! cache). A non-finite Good value (NaN/±∞ from a float register) does not
//! count: the display layers publish it as Bad (no usable value).
//! Alongside it the entry keeps [`CurrentReading::source_time_ms`]: the
//! device's time (an OPC UA SourceTimestamp) of that same last usable Good
//! sample, or its `ptime_ms` when the device gave none. It moves and is held
//! exactly like `last_good_ms`; `last_good_ms` itself stays the receive time.
//! Records never use it (they keep the period time).
//! Exposed through [`CurrentValuesHandle::snapshot_readings`]; the plain
//! [`CurrentValuesHandle::get`]/[`CurrentValuesHandle::snapshot`] and
//! [`CurrentSample`] are unchanged. banto-hub's server tag store tracks
//! equivalent metadata for computed, internal and DB tags.
//!
//! ## Received-good history ([`GoodHistory`]) - a separate lifetime
//!
//! `last_good_ms` lives in the cache entry, so it goes with the entry:
//! [`CurrentValuesHandle::retain`] drops it when a tag leaves the config (a
//! disabled tag, too), and a restarted collector starts a fresh cache. Some
//! callers need "has this tag *ever* delivered a usable value" to outlive
//! both (banto-hub's 「未確認」: kept for the whole Hub process, 2026-11-18
//! オーナー決定). [`GoodHistory`] is that record: the set of `tag_key`s that
//! ever got a usable sample (the same condition that advances
//! `last_good_ms`). The cache adds to it in the same [`CurrentValuesHandle`]
//! write that advances `last_good_ms`, `retain` never touches it, and a
//! caller that passes one history to every collector start
//! ([`crate::Collector::start_in_with_history`]) keeps it across restarts.
//! Values keep their own (shorter) lifetime. It only grows; its size is
//! bounded by the number of tags ever configured. Lock order: a cache write
//! holds the cache's map lock, then takes the history's lock; nothing takes
//! them the other way round, and readers ([`GoodHistory::contains`]) take
//! only the history's lock.
//!
//! `std::sync::RwLock` (not `tokio::sync::RwLock`): reads come from the
//! synchronous UI/render path and writes are short, non-`await` critical
//! sections inside the collection tasks - an async lock would buy nothing and
//! force every reader to be async.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use banto_tstore::Clock;

/// How many collection periods a tag may go without a fresh update before a
/// stored-Good sample reads back as [`Quality::Stale`]. 2.5 (design decision)
/// is loose enough that a single skipped tick (see `task.rs`) does not flap a healthy tag into Stale, but tight
/// enough that a stalled feed is flagged within a few periods.
pub const STALE_PERIOD_FACTOR: f64 = 2.5;

/// Sample quality (recorder-requirements.md §2 "品質").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    /// The most recent read of this tag succeeded.
    Good,
    /// The most recent read failed (PLC exception, unsupported address/type,
    /// or the whole connection is down).
    Bad,
    /// No fresh update within period x [`STALE_PERIOD_FACTOR`] - derived at
    /// read time, never stored.
    Stale,
}

/// The latest known state of one tag. `quality` here is the *effective*
/// quality as returned by [`CurrentValuesHandle::get`]/[`CurrentValuesHandle::snapshot`]
/// (i.e. already upgraded to [`Quality::Stale`] where applicable); the value
/// stored internally only ever carries Good/Bad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurrentSample {
    /// The scaled engineering value, or `None` for a missing/failed reading.
    pub value: Option<f64>,
    /// UTC epoch milliseconds of this sample: the tick of the collection PC's
    /// clock it was read for (a multiple of the group's period) -
    /// the time of the latest **attempt**, also for a Bad sample (a failed
    /// read). Not "when a value was last received": see
    /// [`CurrentReading::last_good_ms`].
    pub ptime_ms: i64,
    pub quality: Quality,
}

/// A [`CurrentSample`] plus the time of the tag's last usable value (module
/// doc "Last successful receive time").
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurrentReading {
    pub sample: CurrentSample,
    /// `ptime_ms` of the last Good sample with a finite value; `None` = none
    /// since this cache was created. Never advanced by Bad samples.
    pub last_good_ms: Option<i64>,
    /// The device's time of the last usable Good sample (an OPC UA
    /// SourceTimestamp), or that sample's `ptime_ms` when the device gave no
    /// time. Moves together with `last_good_ms` (Good with a finite value
    /// only) and is kept through Bad and Stale (Uncertain included). `None`
    /// until the first such sample. Records never use it (they keep the
    /// period time).
    pub source_time_ms: Option<i64>,
    /// First timestamp of the current effective quality; derived Stale uses
    /// the deterministic threshold crossing rather than the read time.
    /// Missing/non-finite Good values count as Bad for this metadata, as
    /// they do in the display layers; sample quality remains unchanged.
    pub quality_since_ms: Option<i64>,
}

/// What the collection tasks store (before Stale derivation) plus the period
/// needed to derive Stale on read.
#[derive(Debug, Clone, Copy)]
struct Entry {
    /// 最新の採取が正常だった場合だけ、受け取った単調時計の時刻を残す。
    received_good: Option<std::time::Instant>,
    /// PLC タスクの次の刻みの予定時刻。受信が遅れても先送りしない。
    next_fire: Option<std::time::Instant>,
    value: Option<f64>,
    ptime_ms: i64,
    /// Good or Bad for a PLC tag (its Stale is a read-time derivation) except
    /// an Uncertain reading; Stale for an external-source tag the source
    /// labelled stale, or a PLC tag read as Uncertain (module doc).
    stored_quality: Quality,
    period_ms: u32,
    /// See [`CurrentReading::last_good_ms`].
    last_good_ms: Option<i64>,
    /// See [`CurrentReading::source_time_ms`].
    source_time_ms: Option<i64>,
    quality_since_ms: i64,
}

/// The set of `tag_key`s that have delivered a usable value (module doc
/// "Received-good history"). Cheaply cloneable; clones share one set. Its
/// lifetime is the owner's, not a cache entry's: [`CurrentValuesHandle::retain`]
/// and a collector restart leave it untouched.
#[derive(Debug, Clone, Default)]
pub struct GoodHistory {
    keys: Arc<RwLock<HashSet<String>>>,
}

impl GoodHistory {
    /// An empty history.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `tag_key` has ever delivered a usable value into a cache
    /// that records into this history.
    pub fn contains(&self, tag_key: &str) -> bool {
        self.keys
            .read()
            .expect("good-history lock poisoned (a writer panicked)")
            .contains(tag_key)
    }

    /// Add `tag_key`. A hot path (every Good sample): an already-recorded
    /// key costs only a read lock.
    pub(crate) fn record(&self, tag_key: &str) {
        if self.contains(tag_key) {
            return;
        }
        self.keys
            .write()
            .expect("good-history lock poisoned (a writer panicked)")
            .insert(tag_key.to_string());
    }
}

/// Cheaply-cloneable shared handle onto the current-value cache. Clones share
/// the same underlying map (recorder-requirements.md §3.2: the collection
/// engine writes, the display layer reads).
#[derive(Clone)]
pub struct CurrentValuesHandle {
    map: Arc<RwLock<HashMap<String, Entry>>>,
    clock: Arc<dyn Clock>,
    /// Module doc "Received-good history". A cache built by [`Self::new`]
    /// has its own; [`Self::with_good_history`] shares the caller's.
    good_history: GoodHistory,
}

/// One tag in a group tick. Time and sampling period are shared by the group.
pub(crate) struct CurrentUpdate<'a> {
    pub key: &'a str,
    pub value: Option<f64>,
    pub quality: Quality,
    pub source_time_ms: Option<i64>,
}

impl CurrentValuesHandle {
    /// Build an empty cache. `clock` is the same clock the rest of the
    /// engine uses, so Stale derivation and the sample timestamps agree on
    /// "now". Its [`GoodHistory`] is its own (tests; the collector uses
    /// [`Self::with_good_history`]).
    #[cfg(test)]
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self::with_good_history(clock, GoodHistory::new())
    }

    /// [`Self::new`], recording usable samples into `good_history` (module
    /// doc "Received-good history").
    pub(crate) fn with_good_history(clock: Arc<dyn Clock>, good_history: GoodHistory) -> Self {
        Self {
            map: Arc::new(RwLock::new(HashMap::new())),
            clock,
            good_history,
        }
    }

    /// The history this cache records into (module doc "Received-good
    /// history").
    pub fn good_history(&self) -> GoodHistory {
        self.good_history.clone()
    }

    /// Invalidate a cached PLC value when a same-session diagnostic proves
    /// its address outside the device range. A diagnostic is not a read
    /// attempt, so keep the sample time and last-good time unchanged.
    pub fn mark_outside_bad(&self, tag_key: &str) {
        let now_ms = self.clock.now_ms();
        let mut map = self
            .map
            .write()
            .expect("current-value cache lock poisoned (a writer panicked)");
        if let Some(entry) = map.get_mut(tag_key) {
            let was_bad = entry.stored_quality == Quality::Bad;
            entry.value = None;
            entry.stored_quality = Quality::Bad;
            entry.received_good = None;
            if !was_bad {
                entry.quality_since_ms = now_ms;
            }
        }
    }

    /// Record a fresh sample for `tag_key`. Called once per tag per tick by
    /// the collection tasks. A PLC task passes Good or Bad (its Stale is
    /// derived on read), or [`Quality::Stale`] for an Uncertain reading; an
    /// external-source task (`crate::external`) may also pass
    /// [`Quality::Stale`] when the source itself labelled the value stale
    /// (module doc, "Stored Stale").
    #[cfg(test)]
    pub(crate) fn set(
        &self,
        tag_key: &str,
        value: Option<f64>,
        ptime_ms: i64,
        stored_quality: Quality,
        period_ms: u32,
    ) {
        self.set_with_source_time(tag_key, value, ptime_ms, stored_quality, period_ms, None);
    }

    /// [`Self::set`] with the device's time of a Good sample
    /// ([`CurrentReading::source_time_ms`]); `None` falls back to `ptime_ms`.
    /// Ignored unless the sample is usable (Good, finite).
    #[cfg(test)]
    pub(crate) fn set_with_source_time(
        &self,
        tag_key: &str,
        value: Option<f64>,
        ptime_ms: i64,
        stored_quality: Quality,
        period_ms: u32,
        source_time_ms: Option<i64>,
    ) {
        self.publish_group(
            ptime_ms,
            period_ms,
            None,
            [CurrentUpdate {
                key: tag_key,
                value,
                quality: stored_quality,
                source_time_ms,
            }],
        );
    }

    /// Publish all samples before any reader can see the new tick. The
    /// iterator only projects fields from the already classified readings.
    pub(crate) fn publish_group<'a>(
        &self,
        ptime_ms: i64,
        period_ms: u32,
        next_fire: Option<std::time::Instant>,
        updates: impl IntoIterator<Item = CurrentUpdate<'a>>,
    ) {
        let mut map = self
            .map
            .write()
            .expect("current-value cache lock poisoned (a writer panicked)");
        let now_ms = self.clock.now_ms();
        let received = std::time::Instant::now();
        for CurrentUpdate {
            key: tag_key,
            value,
            quality: stored_quality,
            source_time_ms,
        } in updates
        {
            let usable = stored_quality == Quality::Good && value.is_some_and(f64::is_finite);
            let (last_good_ms, source_time_ms) = if usable {
                // Lock order (module doc): map, then history.
                self.good_history.record(tag_key);
                (Some(ptime_ms), Some(source_time_ms.unwrap_or(ptime_ms)))
            } else {
                map.get(tag_key)
                    .map_or((None, None), |p| (p.last_good_ms, p.source_time_ms))
            };
            let effective_quality = if stored_quality == Quality::Good && !usable {
                Quality::Bad
            } else {
                stored_quality
            };
            let quality_since_ms = map.get(tag_key).map_or(ptime_ms, |previous| {
                let reading = Self::reading(previous, now_ms);
                let previous_quality = if previous.stored_quality == Quality::Good
                    && !previous.value.is_some_and(f64::is_finite)
                {
                    Quality::Bad
                } else {
                    reading.sample.quality
                };
                if previous_quality == effective_quality {
                    reading.quality_since_ms.unwrap_or(ptime_ms)
                } else {
                    ptime_ms
                }
            });
            map.insert(
                tag_key.to_string(),
                Entry {
                    received_good: usable.then_some(received),
                    next_fire,
                    value,
                    ptime_ms,
                    stored_quality,
                    period_ms,
                    last_good_ms,
                    source_time_ms,
                    quality_since_ms,
                },
            );
        }
    }

    /// Read only the requested keys at one clock instant under one lock.
    /// Preserve order, duplicates and missing samples. Different groups may
    /// legitimately have different attempt times in this snapshot.
    pub fn samples_at(&self, keys: &[&str], now_ms: i64) -> Vec<Option<CurrentSample>> {
        let mut samples = Vec::with_capacity(keys.len());
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        samples.extend(
            keys.iter()
                .map(|key| map.get(*key).map(|entry| Self::derive(entry, now_ms))),
        );
        samples
    }

    fn derive(entry: &Entry, now_ms: i64) -> CurrentSample {
        // Bad wins over Stale: a failed read is more specific/actionable than
        // "no recent update" (and a PLC-down feed keeps ptime fresh anyway,
        // so it would not be Stale regardless). Only a stored-Good sample can
        // age into Stale.
        let quality = match entry.stored_quality {
            Quality::Bad => Quality::Bad,
            // An external source's own `stale` label (module doc): a recent
            // ptime never turns it back into Good.
            Quality::Stale => Quality::Stale,
            Quality::Good => {
                let staleness_limit = (entry.period_ms as f64 * STALE_PERIOD_FACTOR) as i64;
                if now_ms.saturating_sub(entry.ptime_ms) > staleness_limit {
                    Quality::Stale
                } else {
                    Quality::Good
                }
            }
        };
        CurrentSample {
            value: entry.value,
            ptime_ms: entry.ptime_ms,
            quality,
        }
    }

    fn reading(entry: &Entry, now_ms: i64) -> CurrentReading {
        let sample = Self::derive(entry, now_ms);
        let quality_since_ms = if sample.quality == Quality::Stale
            && entry.stored_quality == Quality::Good
            && entry.value.is_some_and(f64::is_finite)
        {
            entry
                .ptime_ms
                .saturating_add((entry.period_ms as f64 * STALE_PERIOD_FACTOR) as i64)
                .saturating_add(1)
        } else {
            entry.quality_since_ms
        };
        CurrentReading {
            sample,
            last_good_ms: entry.last_good_ms,
            source_time_ms: entry.source_time_ms,
            quality_since_ms: Some(quality_since_ms),
        }
    }

    /// 最新の正常な採取の完了時刻。直近が異常・未受信なら過去の成功で代用しない。
    /// 周期の残り時間は呼び出し側が単調時計で計算する。
    pub fn received_good_at(&self, tag_key: &str) -> Option<std::time::Instant> {
        self.map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)")
            .get(tag_key)?
            .received_good
    }

    /// 同じ周期から得た正常受信と次回採取の予定を一緒に読む。周期が異なる場合や、
    /// タスクの置換直後・異常時・予定が不明な場合は空き時間を推定しない。
    pub fn collection_window(
        &self,
        tag_key: &str,
        period_ms: u32,
    ) -> Option<(std::time::Instant, std::time::Instant)> {
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        let entry = map.get(tag_key)?;
        if entry.period_ms != period_ms {
            return None;
        }
        Some((entry.received_good?, entry.next_fire?))
    }

    pub(crate) fn clear_schedule<'a>(&self, keys: impl Iterator<Item = &'a str>) {
        let mut map = self
            .map
            .write()
            .expect("current-value cache lock poisoned (a writer panicked)");
        for key in keys {
            if let Some(entry) = map.get_mut(key) {
                entry.next_fire = None;
            }
        }
    }

    /// Read a sample and its timestamps under one lock and one clock instant.
    pub fn get_reading(&self, tag_key: &str) -> Option<CurrentReading> {
        let now_ms = self.clock.now_ms();
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        map.get(tag_key).map(|entry| Self::reading(entry, now_ms))
    }

    /// The latest sample for `tag_key`, with quality already upgraded to
    /// [`Quality::Stale`] if it has aged out. `None` if the tag has never
    /// been sampled.
    pub fn get(&self, tag_key: &str) -> Option<CurrentSample> {
        let now_ms = self.clock.now_ms();
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        map.get(tag_key).map(|entry| Self::derive(entry, now_ms))
    }

    /// [`Self::get_reading`]'s reading together with the quality **as stored**
    /// (Good/Bad, or an external source's own Stale, before the read-time
    /// Stale derivation), both from one entry under one read lock and one
    /// clock instant. For test observation only (試験の観測のため。
    /// banto-industrial #946/#947: telling a stored Stale from a derived one
    /// without a gap between two reads, through the Hub's common read path
    /// `banto_hub_core::hub::read_current_view_with_stored`); display layers
    /// must use [`Self::get`] / [`Self::get_reading`].
    #[doc(hidden)]
    pub fn get_with_stored(&self, tag_key: &str) -> Option<(CurrentReading, Quality)> {
        let now_ms = self.clock.now_ms();
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        map.get(tag_key)
            .map(|entry| (Self::reading(entry, now_ms), entry.stored_quality))
    }

    /// A snapshot of every known tag's latest sample, quality derived as in
    /// [`Self::get`]. Taken against a single "now" so every entry's Stale
    /// derivation is consistent.
    pub fn snapshot(&self) -> HashMap<String, CurrentSample> {
        let now_ms = self.clock.now_ms();
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        map.iter()
            .map(|(k, entry)| (k.clone(), Self::derive(entry, now_ms)))
            .collect()
    }

    /// Like [`Self::snapshot`], with each tag's last usable-value time
    /// ([`CurrentReading::last_good_ms`]). Same single "now" and single read
    /// lock, so the sample and its `last_good_ms` are from the same instant.
    pub fn snapshot_readings(&self) -> HashMap<String, CurrentReading> {
        let now_ms = self.clock.now_ms();
        let map = self
            .map
            .read()
            .expect("current-value cache lock poisoned (a writer panicked)");
        map.iter()
            .map(|(k, entry)| (k.clone(), Self::reading(entry, now_ms)))
            .collect()
    }

    /// Drop every cached entry whose key is not in `keys` (T7-1,
    /// docs/hub/tag-server-design.md §4.3: after [`crate::collector::Collector::apply_config`]
    /// adopts a new config, a tag removed from the registry - or one whose
    /// owning connection was removed - must not linger in the snapshot
    /// forever with a slowly-staling last value). Keys are `tag_key`s
    /// (`"tag:<id>"`), the same identity `Self::set`/[`Self::get`] use.
    /// One write-lock pass, same cost class as a single `Self::set` call.
    /// Leaves [`GoodHistory`] untouched (module doc "Received-good history").
    pub fn retain(&self, keys: &HashSet<String>) {
        let mut map = self
            .map
            .write()
            .expect("current-value cache lock poisoned (a writer panicked)");
        map.retain(|k, _| keys.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use banto_tstore::ManualClock;

    fn handle_at(now_ms: i64) -> (CurrentValuesHandle, Arc<ManualClock>) {
        let clock = Arc::new(ManualClock::new(now_ms, 0));
        (CurrentValuesHandle::new(clock.clone()), clock)
    }

    #[test]
    fn selected_samples_keep_order_and_group_specific_age() {
        let (cache, _) = handle_at(1_000);
        cache.set("slow", Some(1.0), 900, Quality::Good, 1_000);
        cache.set("fast", Some(2.0), 1_000, Quality::Good, 100);
        let samples = cache.samples_at(&["fast", "missing", "slow", "fast"], 2_000);
        assert_eq!(samples[0], samples[3]);
        assert_eq!(samples[1], None);
        let fast = samples[0].unwrap();
        let slow = samples[2].unwrap();
        assert_eq!((fast.ptime_ms, fast.quality), (1_000, Quality::Stale));
        assert_eq!((slow.ptime_ms, slow.quality), (900, Quality::Good));
    }

    #[test]
    fn concurrent_group_snapshots_never_mix_ticks() {
        let (cache, _) = handle_at(1_000);
        let publish = |time| {
            cache.publish_group(
                time,
                100,
                None,
                ["a", "b"].into_iter().map(|key| CurrentUpdate {
                    key,
                    value: Some(time as f64),
                    quality: Quality::Good,
                    source_time_ms: None,
                }),
            );
        };
        publish(1_000);
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                barrier.wait();
                for time in 1_001..3_001 {
                    publish(time);
                }
            });
            barrier.wait();
            for _ in 0..2_000 {
                let samples = cache.samples_at(&["a", "b", "a"], 1_000);
                assert_eq!(samples[0], samples[1]);
                assert_eq!(samples[1], samples[2]);
            }
            writer.join().unwrap();
        });
    }

    #[test]
    fn unknown_tag_is_none() {
        let (handle, _clock) = handle_at(0);
        assert_eq!(handle.get("nope"), None);
    }

    #[test]
    fn collection_window_requires_a_good_tick_with_its_own_schedule() {
        let (cache, _) = handle_at(1000);
        let next = std::time::Instant::now() + std::time::Duration::from_millis(50);
        let publish = |quality| {
            cache.publish_group(
                1000,
                500,
                Some(next),
                [CurrentUpdate {
                    key: "tag",
                    value: Some(1.0),
                    quality,
                    source_time_ms: None,
                }],
            );
        };
        cache.set("tag", Some(1.0), 1000, Quality::Good, 500);
        assert!(cache.collection_window("tag", 500).is_none());
        publish(Quality::Good);
        assert_eq!(cache.collection_window("tag", 500).unwrap().1, next);
        assert!(cache.collection_window("tag", 100).is_none());
        cache.clear_schedule(["tag"].into_iter());
        assert!(cache.collection_window("tag", 500).is_none());
        publish(Quality::Good);
        cache.mark_outside_bad("tag");
        assert!(cache.collection_window("tag", 500).is_none());
        publish(Quality::Bad);
        assert!(cache.collection_window("tag", 500).is_none());
    }

    #[test]
    fn receipt_time_uses_only_latest_usable_sample() {
        let (handle, _) = handle_at(1_000);
        assert!(handle.received_good_at("tag").is_none());
        handle.set("tag", Some(1.0), 1000, Quality::Good, 1000);
        assert!(handle.received_good_at("tag").is_some());
        handle.set("tag", None, 900, Quality::Bad, 1000);
        assert!(handle.received_good_at("tag").is_none());
        handle.set("tag", Some(f64::NAN), 1100, Quality::Good, 1000);
        assert!(handle.received_good_at("tag").is_none());
    }

    #[test]
    fn good_sample_reads_back_good_when_fresh() {
        let (handle, _clock) = handle_at(1_000);
        handle.set("t1", Some(42.0), 1_000, Quality::Good, 1_000);
        let s = handle.get("t1").expect("present");
        assert_eq!(s.value, Some(42.0));
        assert_eq!(s.quality, Quality::Good);
        assert_eq!(s.ptime_ms, 1_000);
    }

    #[test]
    fn outside_diagnostic_invalidates_value_without_faking_a_read() {
        let (handle, clock) = handle_at(1_000);
        handle.set("t1", Some(42.0), 1_000, Quality::Good, 1_000);
        clock.set_now_ms(1_100);
        handle.mark_outside_bad("t1");
        let reading = handle.get_reading("t1").unwrap();
        assert_eq!(reading.sample.value, None);
        assert_eq!(reading.sample.quality, Quality::Bad);
        assert_eq!(reading.sample.ptime_ms, 1_000);
        assert_eq!(reading.last_good_ms, Some(1_000));
        assert_eq!(reading.quality_since_ms, Some(1_100));
    }

    #[test]
    fn bad_sample_reads_back_bad() {
        let (handle, _clock) = handle_at(1_000);
        handle.set("t1", None, 1_000, Quality::Bad, 1_000);
        assert_eq!(handle.get("t1").unwrap().quality, Quality::Bad);
    }

    #[test]
    fn good_sample_becomes_stale_after_period_times_factor() {
        let (handle, clock) = handle_at(1_000);
        handle.set("t1", Some(1.0), 1_000, Quality::Good, 1_000);
        // Just under 2.5 x period: still Good.
        clock.set_now_ms(1_000 + 2_400);
        assert_eq!(handle.get("t1").unwrap().quality, Quality::Good);
        // Past 2.5 x period: Stale.
        clock.set_now_ms(1_000 + 2_600);
        assert_eq!(handle.get("t1").unwrap().quality, Quality::Stale);
    }

    #[test]
    fn get_with_stored_returns_derived_and_stored_quality_together() {
        let (handle, clock) = handle_at(1_000);
        handle.set("good", Some(1.0), 1_000, Quality::Good, 1_000);
        handle.set("stale", Some(2.0), 1_000, Quality::Stale, 1_000);
        clock.set_now_ms(1_000 + 2_600);
        // Stored Good aged into a derived Stale.
        let (reading, stored) = handle.get_with_stored("good").unwrap();
        assert_eq!(
            (reading.sample, stored),
            (
                CurrentSample {
                    value: Some(1.0),
                    ptime_ms: 1_000,
                    quality: Quality::Stale,
                },
                Quality::Good
            )
        );
        // The reading is exactly what `get_reading` returns at the same instant.
        assert_eq!(reading, handle.get_reading("good").unwrap());
        assert_eq!(reading.sample, handle.get("good").unwrap());
        // Stored Stale stays Stale in both.
        let (derived, stored) = handle.get_with_stored("stale").unwrap();
        assert_eq!(
            (derived.sample.quality, stored),
            (Quality::Stale, Quality::Stale)
        );
        assert_eq!(handle.get_with_stored("missing"), None);
    }

    #[test]
    fn bad_sample_stays_bad_even_when_old() {
        // A PLC-down tag keeps updating ptime with Bad; it must read Bad, not
        // Stale, no matter how much wall-clock time passes.
        let (handle, clock) = handle_at(1_000);
        handle.set("t1", None, 1_000, Quality::Bad, 1_000);
        clock.set_now_ms(1_000_000);
        assert_eq!(handle.get("t1").unwrap().quality, Quality::Bad);
    }

    #[test]
    fn snapshot_returns_every_tag_with_derived_quality() {
        let (handle, clock) = handle_at(0);
        handle.set("fresh", Some(1.0), 0, Quality::Good, 1_000);
        handle.set("bad", None, 0, Quality::Bad, 1_000);
        handle.set("old", Some(2.0), 0, Quality::Good, 1_000);
        clock.set_now_ms(10_000); // ages "fresh"/"old" out
        let snap = handle.snapshot();
        assert_eq!(snap.len(), 3);
        assert_eq!(snap["fresh"].quality, Quality::Stale);
        assert_eq!(snap["old"].quality, Quality::Stale);
        assert_eq!(snap["bad"].quality, Quality::Bad);
    }

    #[test]
    fn retain_drops_entries_not_in_the_given_key_set() {
        let (handle, _clock) = handle_at(0);
        handle.set("keep", Some(1.0), 0, Quality::Good, 1_000);
        handle.set("drop", Some(2.0), 0, Quality::Good, 1_000);

        let keep: std::collections::HashSet<String> = ["keep".to_string()].into_iter().collect();
        handle.retain(&keep);

        assert!(handle.get("keep").is_some());
        assert!(handle.get("drop").is_none());
    }

    #[test]
    fn set_overwrites_previous_sample() {
        let (handle, _clock) = handle_at(0);
        handle.set("t1", Some(1.0), 0, Quality::Good, 1_000);
        handle.set("t1", Some(2.0), 500, Quality::Good, 1_000);
        let s = handle.get("t1").unwrap();
        assert_eq!(s.value, Some(2.0));
        assert_eq!(s.ptime_ms, 500);
    }

    #[test]
    fn timestamp_transitions_are_stable_and_stale_recovery_starts_good_again() {
        let (handle, clock) = handle_at(1_000);
        assert_eq!(handle.get_reading("missing"), None);
        handle.set("t", Some(1.0), 1_000, Quality::Good, 101);
        assert_eq!(
            handle.get_reading("t").unwrap().quality_since_ms,
            Some(1_000)
        );
        clock.set_now_ms(1_252);
        assert_eq!(
            handle.get_reading("t").unwrap().sample.quality,
            Quality::Good
        );
        clock.set_now_ms(1_253);
        let stale = handle.get_reading("t").unwrap();
        assert_eq!(stale.sample.quality, Quality::Stale);
        assert_eq!(stale.quality_since_ms, Some(1_253));
        clock.set_now_ms(2_000);
        assert_eq!(handle.get_reading("t"), Some(stale));
        handle.set("t", Some(2.0), 2_000, Quality::Good, 101);
        assert_eq!(
            handle.get_reading("t").unwrap().quality_since_ms,
            Some(2_000)
        );
        handle.set("t", None, 2_010, Quality::Bad, 101);
        handle.set("t", None, 2_020, Quality::Bad, 101);
        let bad = handle.get_reading("t").unwrap();
        assert_eq!(bad.quality_since_ms, Some(2_010));
        assert_eq!(bad.last_good_ms, Some(2_000));
        handle.set("t", Some(2.0), 2_030, Quality::Stale, 101);
        handle.set("t", Some(2.0), 2_040, Quality::Stale, 101);
        assert_eq!(
            handle.get_reading("t").unwrap().quality_since_ms,
            Some(2_030)
        );
        assert_eq!(
            handle.snapshot_readings()["t"],
            handle.get_reading("t").unwrap()
        );
    }

    #[test]
    fn stale_derivation_handles_extreme_timestamps_without_overflow() {
        let (handle, clock) = handle_at(i64::MIN);
        handle.set("t", Some(1.0), i64::MIN, Quality::Good, 1);
        clock.set_now_ms(i64::MAX);
        assert_eq!(
            handle.get_reading("t").unwrap().quality_since_ms,
            Some(i64::MIN + 3)
        );
    }

    fn last_good(handle: &CurrentValuesHandle, key: &str) -> Option<i64> {
        handle.snapshot_readings()[key].last_good_ms
    }

    #[test]
    fn last_good_ms_freezes_at_the_last_good_sample_while_bad() {
        // Good -> Bad -> Bad: ptime keeps advancing with every failed attempt,
        // last_good_ms stays at the last Good sample.
        let (handle, clock) = handle_at(1_000);
        handle.set("t1", Some(5.0), 1_000, Quality::Good, 1_000);
        assert_eq!(last_good(&handle, "t1"), Some(1_000));
        handle.set("t1", None, 2_000, Quality::Bad, 1_000);
        handle.set("t1", None, 3_000, Quality::Bad, 1_000);
        clock.set_now_ms(3_000);
        let reading = handle.snapshot_readings()["t1"];
        assert_eq!(reading.sample.ptime_ms, 3_000);
        assert_eq!(reading.sample.quality, Quality::Bad);
        assert_eq!(reading.last_good_ms, Some(1_000));
    }

    #[test]
    fn good_history_survives_retain_and_a_fresh_cache() {
        // Module doc "Received-good history": the value goes with retain,
        // the record that a usable value arrived does not; a new cache
        // sharing the history (a collector restart) still sees it.
        let clock = Arc::new(ManualClock::new(1_000, 0));
        let history = GoodHistory::new();
        let handle = CurrentValuesHandle::with_good_history(clock.clone(), history.clone());
        handle.set("t1", Some(1.0), 1_000, Quality::Good, 1_000);
        assert!(history.contains("t1"));
        assert!(handle.good_history().contains("t1"));

        handle.retain(&HashSet::new());
        assert!(handle.get("t1").is_none());
        assert!(history.contains("t1"));

        let restarted = CurrentValuesHandle::with_good_history(clock, history.clone());
        restarted.set("t1", None, 2_000, Quality::Bad, 1_000);
        assert_eq!(last_good(&restarted, "t1"), None);
        assert!(restarted.good_history().contains("t1"));
    }

    #[test]
    fn good_history_ignores_bad_and_unusable_good_samples() {
        let (handle, _clock) = handle_at(1_000);
        handle.set("bad", Some(1.0), 1_000, Quality::Bad, 1_000);
        handle.set("missing", None, 1_000, Quality::Good, 1_000);
        handle.set("nan", Some(f64::NAN), 1_000, Quality::Good, 1_000);
        handle.set("stale", Some(1.0), 1_000, Quality::Stale, 1_000);
        let history = handle.good_history();
        for key in ["bad", "missing", "nan", "stale"] {
            assert!(!history.contains(key), "{key} must not count as received");
        }
        // A cache built by `new` has its own history, not shared with others.
        let (other, _clock) = handle_at(1_000);
        handle.set("t1", Some(1.0), 1_000, Quality::Good, 1_000);
        assert!(handle.good_history().contains("t1"));
        assert!(!other.good_history().contains("t1"));
    }

    #[test]
    fn last_good_ms_is_none_when_bad_from_the_start() {
        let (handle, _clock) = handle_at(1_000);
        handle.set("t1", None, 1_000, Quality::Bad, 1_000);
        handle.set("t1", None, 2_000, Quality::Bad, 1_000);
        assert_eq!(last_good(&handle, "t1"), None);
    }

    #[test]
    fn last_good_ms_advances_again_once_good_returns() {
        let (handle, _clock) = handle_at(1_000);
        handle.set("t1", None, 1_000, Quality::Bad, 1_000);
        handle.set("t1", Some(1.0), 2_000, Quality::Good, 1_000);
        assert_eq!(last_good(&handle, "t1"), Some(2_000));
        handle.set("t1", None, 3_000, Quality::Bad, 1_000);
        handle.set("t1", Some(2.0), 4_000, Quality::Good, 1_000);
        assert_eq!(last_good(&handle, "t1"), Some(4_000));
    }

    #[test]
    fn last_good_ms_is_kept_while_stale() {
        // Stale is derived on read; it never touches last_good_ms.
        let (handle, clock) = handle_at(1_000);
        handle.set("t1", Some(1.0), 1_000, Quality::Good, 1_000);
        clock.set_now_ms(100_000);
        let reading = handle.snapshot_readings()["t1"];
        assert_eq!(reading.sample.quality, Quality::Stale);
        assert_eq!(reading.last_good_ms, Some(1_000));
    }

    #[test]
    fn source_time_is_the_device_time_else_the_receive_time_and_is_held() {
        let (handle, _clock) = handle_at(1_000);
        let src = |h: &CurrentValuesHandle| h.snapshot_readings()["t1"].source_time_ms;
        assert_eq!(handle.get_reading("t1"), None);
        // Good with a device time: the device time; last_good_ms stays the ptime.
        handle.set_with_source_time("t1", Some(1.0), 1_000, Quality::Good, 1_000, Some(950));
        let reading = handle.snapshot_readings()["t1"];
        assert_eq!(reading.source_time_ms, Some(950));
        assert_eq!(reading.last_good_ms, Some(1_000));
        // Bad and a stored Stale (Uncertain) hold the previous one, even if
        // they carry a time.
        handle.set("t1", None, 1_100, Quality::Bad, 1_000);
        assert_eq!(src(&handle), Some(950));
        handle.set_with_source_time("t1", Some(2.0), 1_200, Quality::Stale, 1_000, Some(1_190));
        assert_eq!(src(&handle), Some(950));
        // A non-finite Good is not usable: held too.
        handle.set_with_source_time(
            "t1",
            Some(f64::NAN),
            1_300,
            Quality::Good,
            1_000,
            Some(1_290),
        );
        assert_eq!(src(&handle), Some(950));
        // Good without a device time: the receive time.
        handle.set("t1", Some(3.0), 1_400, Quality::Good, 1_000);
        assert_eq!(src(&handle), Some(1_400));
        // Never a usable sample: none.
        handle.set("t2", None, 1_000, Quality::Bad, 1_000);
        assert_eq!(handle.snapshot_readings()["t2"].source_time_ms, None);
    }

    /// #383 段階3 P3: a stored Stale (an external source's own label) reads
    /// back Stale even when fresh, keeps its value, and does not move
    /// `last_good_ms`.
    #[test]
    fn a_stored_stale_sample_reads_back_stale_and_keeps_last_good() {
        let (handle, _clock) = handle_at(2_000);
        handle.set("t1", Some(1.0), 1_000, Quality::Good, 1_000);
        handle.set("t1", Some(1.0), 2_000, Quality::Stale, 1_000);
        let reading = handle.snapshot_readings()["t1"];
        assert_eq!(reading.sample.quality, Quality::Stale);
        assert_eq!(reading.sample.value, Some(1.0));
        assert_eq!(reading.sample.ptime_ms, 2_000);
        assert_eq!(reading.last_good_ms, Some(1_000));
    }

    #[test]
    fn a_non_finite_good_value_does_not_count_as_received() {
        let (handle, _clock) = handle_at(1_000);
        handle.set("t1", Some(1.0), 1_000, Quality::Good, 1_000);
        handle.set("t1", Some(f64::NAN), 2_000, Quality::Good, 1_000);
        assert_eq!(last_good(&handle, "t1"), Some(1_000));
    }
}
