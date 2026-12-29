//! When each group of a connection is read, and which tick a read stands for
//! (docs/crates/banto-collect-clock-grid-design.md).
//!
//! A group is read on the **ticks** of the collection PC's wall clock - the
//! multiples of its period counted from the UTC epoch - and the row it writes
//! carries the tick itself (`08:02:06.000`), never the moment the read really
//! started. How late the read started is kept separately ([`LatenessTracker`],
//! [`GroupTiming`]).
//!
//! Everything here is free of I/O and of any clock of its own: the caller
//! passes the wall clock (epoch ms) and the monotonic clock (`Instant`) in,
//! so every rule below is unit-testable with made-up times.
//!
//! ## The two clocks
//!
//! The wall clock alone decides *which* tick is due. The monotonic clock only
//! measures *how late* a read is, so setting the PC's clock is never mistaken
//! for lateness. [`ClockGrid::observe`] ties the two together: for a tick
//! that is still ahead it re-derives the monotonic deadline from the current
//! wall clock; for one that is already due the deadline is history and stays.
//!
//! ## When the wall clock moves (owner decision 2026-12-25)
//!
//! | Change | What happens |
//! | --- | --- |
//! | back by at most [`CLOCK_TOLERANCE_MS`] | the next tick stays; no tick is recorded twice |
//! | back by more | the next ticks are chosen anew from the new time; colliding rows are overwritten (H4) |
//! | forward by more than [`CLOCK_TOLERANCE_MS`] | every group of the connection chooses its next tick anew; ticks jumped over are not recorded |
//!
//! "Back" is measured against the highest *clock value* seen, not the last
//! tick, so small steps back add up until they count as a big one.
//!
//! "Forward" is the step between two consecutive [`ClockGrid::observe`]s: how
//! much more the wall clock advanced than the monotonic one. It does not
//! depend on any group's deadline, so all periods judge it alike. The steps
//! are deliberately not summed: a slow correction (NTP slewing) adds a few ms
//! at a time and, added up over hours, would look like a jump.

use std::time::Duration;

use tokio::time::Instant;

/// How far the wall clock may step before the ticks are chosen anew.
pub(crate) const CLOCK_TOLERANCE_MS: i64 = 1_000;

/// The longest single wait. A 60 s group still notices a changed clock
/// within this time.
const MAX_WAIT_MS: i64 = 1_000;

/// How long a group must go without a late read before the lateness episode
/// is closed (monotonic).
const LATENESS_QUIET: Duration = Duration::from_secs(60);

/// The first tick strictly after `wall_ms`.
fn tick_after(wall_ms: i64, period_ms: i64) -> i64 {
    tick_at(wall_ms, period_ms).saturating_add(period_ms)
}

/// The newest tick at or before `wall_ms`.
fn tick_at(wall_ms: i64, period_ms: i64) -> i64 {
    wall_ms.div_euclid(period_ms).saturating_mul(period_ms)
}

/// `at` on the monotonic clock, given that the wall clock reads `wall_ms` at
/// `mono`. A time already past maps to `mono`.
fn deadline_of(at_ms: i64, wall_ms: i64, mono: Instant) -> Instant {
    let ahead = u64::try_from(at_ms.saturating_sub(wall_ms)).unwrap_or(0);
    mono + Duration::from_millis(ahead)
}

#[derive(Debug, Clone, Copy)]
struct GridGroup {
    period_ms: i64,
    /// The tick this group records next.
    next_ms: i64,
    /// When `next_ms` was due on the monotonic clock.
    deadline: Instant,
}

impl GridGroup {
    fn restart(&mut self, wall_ms: i64, mono: Instant) {
        self.next_ms = tick_after(wall_ms, self.period_ms);
        self.deadline = deadline_of(self.next_ms, wall_ms, mono);
    }
}

/// A tick that is to be recorded now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DueTick {
    /// The row's time: a multiple of the period.
    pub tick_ms: i64,
    /// Monotonic time from when the planned tick was due until now.
    pub late_ms: u64,
    /// Ticks between the planned one and this one that nobody recorded
    /// *because of the lateness* (a clock set forward does not count).
    pub skipped: u64,
}

/// The next tick of every group on one connection. See the module doc.
#[derive(Debug)]
pub(crate) struct ClockGrid {
    groups: Vec<GridGroup>,
    /// The highest wall clock value since the ticks were last chosen anew.
    /// Deliberately not [`ClockRegressionTracker`]'s: after a big step back
    /// this one restarts from the new time, so a second one is noticed too.
    high_water_ms: i64,
    /// Both clocks at the latest [`Self::observe`] (or at the start).
    last_wall_ms: i64,
    last_mono: Instant,
    /// How often the ticks have been chosen anew (see [`Self::generation`]).
    generation: u64,
}

impl ClockGrid {
    /// Every group starts at its first tick after now; the starting moment
    /// itself is never recorded, even when it falls on a tick.
    pub fn new(periods_ms: impl IntoIterator<Item = u32>, wall_ms: i64, mono: Instant) -> Self {
        let groups = periods_ms
            .into_iter()
            .map(|period| {
                // A zero period is refused by the registry; `max` only keeps
                // the division total.
                let mut group = GridGroup {
                    period_ms: i64::from(period.max(1)),
                    next_ms: 0,
                    deadline: mono,
                };
                group.restart(wall_ms, mono);
                group
            })
            .collect();
        Self {
            groups,
            high_water_ms: wall_ms,
            last_wall_ms: wall_ms,
            last_mono: mono,
            generation: 0,
        }
    }

    /// Goes up every time a clock jump, back or forward, makes every group's
    /// ticks be chosen anew. Ticks of different generations do not compare: a
    /// smaller one is not an earlier moment.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Take the current time into account. Call it whenever the clocks were
    /// read: at the top of the loop, and before deciding on a group.
    pub fn observe(&mut self, wall_ms: i64, mono: Instant) {
        // How much more the wall clock moved than real time did, since the
        // previous look only (see the module doc).
        let real_ms = mono.saturating_duration_since(self.last_mono).as_millis();
        let jumped_ms = wall_ms
            .saturating_sub(self.last_wall_ms)
            .saturating_sub(i64::try_from(real_ms).unwrap_or(i64::MAX));
        self.last_wall_ms = wall_ms;
        self.last_mono = mono;

        let back = wall_ms < self.high_water_ms.saturating_sub(CLOCK_TOLERANCE_MS);
        self.high_water_ms = if back {
            wall_ms
        } else {
            self.high_water_ms.max(wall_ms)
        };
        if back || jumped_ms > CLOCK_TOLERANCE_MS {
            self.generation += 1;
            for group in &mut self.groups {
                group.restart(wall_ms, mono);
            }
            return;
        }

        for group in &mut self.groups {
            if wall_ms < group.next_ms {
                group.deadline = deadline_of(group.next_ms, wall_ms, mono);
            }
        }
    }

    /// The tick group `index` has to record now, if its next one has come;
    /// the group then moves on. Several missed ticks give the newest one only
    /// (a missed sample is a gap, not something to catch up on).
    pub fn take_due(&mut self, index: usize, wall_ms: i64, mono: Instant) -> Option<DueTick> {
        self.observe(wall_ms, mono);
        let group = &mut self.groups[index];
        if wall_ms < group.next_ms {
            return None;
        }
        let period = group.period_ms.unsigned_abs();
        let tick_ms = tick_at(wall_ms, group.period_ms);
        let late_ms = late_ms(group.deadline, mono);
        let passed = tick_ms.saturating_sub(group.next_ms).unsigned_abs() / period;
        // `+ 1`: the wall clock is truncated to ms, so a deadline derived from
        // it can lie just under 1 ms late, and `late_ms` be 1 ms short.
        let skipped = passed.min((late_ms + 1) / period);

        group.next_ms = tick_ms.saturating_add(group.period_ms);
        group.deadline = deadline_of(group.next_ms, wall_ms, mono);
        Some(DueTick {
            tick_ms,
            late_ms,
            skipped,
        })
    }

    /// When group `index`'s next tick is due on the monotonic clock.
    pub fn deadline(&self, index: usize) -> Instant {
        self.groups[index].deadline
    }

    /// How long to wait for the earliest next tick, at most 1 s (so that a
    /// changed clock is noticed). Zero when one is already due.
    pub fn next_wait(&self, wall_ms: i64) -> Duration {
        let ahead = self
            .groups
            .iter()
            .map(|group| group.next_ms.saturating_sub(wall_ms))
            .min()
            .unwrap_or(MAX_WAIT_MS)
            .clamp(0, MAX_WAIT_MS);
        Duration::from_millis(ahead.unsigned_abs())
    }
}

fn late_ms(deadline: Instant, mono: Instant) -> u64 {
    u64::try_from(mono.saturating_duration_since(deadline).as_millis()).unwrap_or(u64::MAX)
}

/// The transition [`ClockRegressionTracker::observe`] reports - `None` on
/// every ordinary observation, which is most of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClockTransition {
    /// The clock is more than [`CLOCK_TOLERANCE_MS`] behind the highest value
    /// seen - a regression episode just started.
    Entered { high_water_ms: i64, now_ms: i64 },
    /// The clock is back at (or past) the highest value from before the
    /// regression - the episode just ended.
    Recovered { now_ms: i64 },
}

/// One connection's clock-regression episode detector (H4, `task.rs`'s module
/// doc). It watches the raw clock value, not the ticks.
///
/// The peak stays remembered *through* the whole episode, so "recovered" (at
/// the old peak again) is told apart from "still behind, but less so"; a
/// further step back inside an episode is not a second event. Choosing the
/// ticks anew is [`ClockGrid`]'s job and does happen again.
#[derive(Debug, Default)]
pub(crate) struct ClockRegressionTracker {
    high_water_ms: Option<i64>,
    regressed: bool,
}

impl ClockRegressionTracker {
    /// Record one reading of the clock and return the edge, if this is one.
    pub fn observe(&mut self, now_ms: i64) -> Option<ClockTransition> {
        let Some(high_water_ms) = self.high_water_ms else {
            self.high_water_ms = Some(now_ms);
            return None;
        };
        if now_ms >= high_water_ms {
            self.high_water_ms = Some(now_ms);
            return std::mem::take(&mut self.regressed)
                .then_some(ClockTransition::Recovered { now_ms });
        }
        if !self.regressed && now_ms < high_water_ms.saturating_sub(CLOCK_TOLERANCE_MS) {
            self.regressed = true;
            return Some(ClockTransition::Entered {
                high_water_ms,
                now_ms,
            });
        }
        None
    }
}

/// Where the time between a tick and the start of its read went
/// (docs/crates/banto-collect-save-queue-design.md §4). `plc_ms`, `wake_ms` and
/// `other_ms` do not overlap and add up to exactly how late the read was.
///
/// `pc_stall_ms` and `runtime_stall_ms` are *not* part of that sum: they say
/// whether an idle watch in the same process was late at the same time
/// (`crate::stall`), which is the case when the PC or the process stood still
/// while the PLC's answer was being waited for.
///
/// The default (nothing measured, `pc_stall_ms` = `None`) is only a placeholder:
/// the watches are asked for every read that started late at all, and only a
/// late read's breakdown is ever shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LateBreakdown {
    /// Waiting for the answer to an earlier read on the same connection, any
    /// group's; only the part after this tick was due.
    pub plc_ms: u64,
    /// Waking up later than planned.
    pub wake_ms: u64,
    /// The rest, including what rounding to ms leaves over.
    pub other_ms: u64,
    /// The longest time an ordinary OS thread overslept, from the start of the
    /// read that ran past the tick (or from the tick) to the start of this one.
    /// `None`: not measured, because that thread could not be started. Not the
    /// same as `Some(0)`, a watch that saw no delay.
    pub pc_stall_ms: Option<u64>,
    /// The same for a task on the collection's `tokio` runtime.
    pub runtime_stall_ms: u64,
}

impl std::fmt::Display for LateBreakdown {
    /// The fixed text in the `collection_late_*` details, which
    /// `scripts/soak_report` and `scripts/kt_soak` read back.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PLC の応答待ち {}ms、起きるのが遅れた {}ms、そのほか {}ms。\
             同じ時間帯の見張りの遅れ: PC ",
            self.plc_ms, self.wake_ms, self.other_ms
        )?;
        match self.pc_stall_ms {
            Some(ms) => write!(f, "{ms}ms")?,
            None => f.write_str("測れず")?,
        }
        write!(f, "、収集の処理 {}ms", self.runtime_stall_ms)
    }
}

/// What a connection's loop spent time on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpentOn {
    Plc,
    Wake,
}

/// What a connection's loop spent its time on lately: consecutive stretches
/// that do not overlap, from which [`Self::split`] explains a late read.
#[derive(Debug, Default)]
pub(crate) struct TimeSpent {
    spans: Vec<(SpentOn, Instant, Instant)>,
}

impl TimeSpent {
    pub fn add(&mut self, on: SpentOn, from: Instant, to: Instant) {
        if from < to {
            self.spans.push((on, from, to));
        }
    }

    /// Forget what ended by `deadline`, the earliest one still to come: it can
    /// no longer explain anything. Keeps the list to about one round of reads.
    pub fn forget_until(&mut self, deadline: Instant) {
        self.spans.retain(|(_, _, to)| *to > deadline);
    }

    /// Split the time from `deadline` to `start` (`late_ms` of it). Also
    /// returns the moment from which the watches' delays matter: the start of
    /// the read that ran past the deadline, else the deadline.
    pub fn split(
        &self,
        deadline: Instant,
        start: Instant,
        late_ms: u64,
    ) -> (LateBreakdown, Instant) {
        let (mut plc, mut wake) = (Duration::ZERO, Duration::ZERO);
        let mut since = deadline;
        for &(on, from, to) in &self.spans {
            let part = to.min(start).saturating_duration_since(from.max(deadline));
            if part.is_zero() {
                continue;
            }
            match on {
                SpentOn::Plc => {
                    plc += part;
                    since = since.min(from);
                }
                SpentOn::Wake => wake += part,
            }
        }
        let ms = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let plc_ms = ms(plc).min(late_ms);
        let wake_ms = ms(wake).min(late_ms - plc_ms);
        let breakdown = LateBreakdown {
            plc_ms,
            wake_ms,
            other_ms: late_ms - plc_ms - wake_ms,
            ..LateBreakdown::default()
        };
        (breakdown, since)
    }
}

/// What a closed lateness episode amounted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LatenessSummary {
    /// Reads that started later than the limit.
    pub over_count: u64,
    pub max_late_ms: u64,
    pub skipped: u64,
    /// Of the latest read (`max_late_ms`).
    pub worst: LateBreakdown,
}

#[derive(Debug, Clone, Copy)]
struct LatenessEpisode {
    summary: LatenessSummary,
    /// Ticks the latest read skipped.
    worst_skipped: u64,
    last_over: Instant,
    /// A read within the limit has been seen since `last_over`.
    on_time_since: bool,
}

/// A read that started later than this is "late": half the period or 500 ms,
/// whichever is shorter.
fn late_limit_ms(period_ms: u64) -> u64 {
    (period_ms / 2).min(500)
}

/// One group's lateness episodes: the first read over the limit opens one,
/// a minute without another closes it, so a group that is late all the time
/// leaves two events, not one per read.
#[derive(Debug)]
pub(crate) struct LatenessTracker {
    limit_ms: u64,
    episode: Option<LatenessEpisode>,
}

impl LatenessTracker {
    /// The limit is [`late_limit_ms`].
    pub fn new(period_ms: u32) -> Self {
        Self {
            limit_ms: late_limit_ms(u64::from(period_ms)),
            episode: None,
        }
    }

    pub fn limit_ms(&self) -> u64 {
        self.limit_ms
    }

    pub fn is_over(&self, due: &DueTick) -> bool {
        due.late_ms > self.limit_ms
    }

    /// Record one read. `true` when it opened an episode.
    pub fn record(&mut self, due: &DueTick, breakdown: LateBreakdown, mono: Instant) -> bool {
        if !self.is_over(due) {
            if let Some(episode) = &mut self.episode {
                episode.on_time_since = true;
            }
            return false;
        }
        let opened = self.episode.is_none();
        let episode = self.episode.get_or_insert(LatenessEpisode {
            summary: LatenessSummary {
                over_count: 0,
                max_late_ms: 0,
                skipped: 0,
                worst: LateBreakdown::default(),
            },
            worst_skipped: 0,
            last_over: mono,
            on_time_since: false,
        });
        episode.summary.over_count += 1;
        // Ticks are skipped only by a read late by about a period or more, so
        // the latest read is one that skipped ticks if any did. Rounding can
        // make a read that skipped one and a read that did not equally late:
        // then the one that skipped counts.
        if (due.late_ms, due.skipped) > (episode.summary.max_late_ms, episode.worst_skipped) {
            episode.summary.max_late_ms = due.late_ms;
            episode.summary.worst = breakdown;
            episode.worst_skipped = due.skipped;
        }
        episode.summary.skipped += due.skipped;
        episode.last_over = mono;
        episode.on_time_since = false;
        opened
    }

    /// Close the episode if it has been quiet for a minute. Quiet needs at
    /// least one read within the limit: a 60 s group has at most one read a
    /// minute, and one that is late every time would otherwise be closed and
    /// reopened at every read.
    pub fn poll(&mut self, mono: Instant) -> Option<LatenessSummary> {
        let episode = self.episode.as_ref()?;
        let quiet = mono.saturating_duration_since(episode.last_over) >= LATENESS_QUIET;
        if quiet && episode.on_time_since {
            self.finish()
        } else {
            None
        }
    }

    /// Close whatever is open (collection is stopping).
    pub fn finish(&mut self) -> Option<LatenessSummary> {
        self.episode.take().map(|episode| episode.summary)
    }
}

/// How punctually one group has been read since its connection's task
/// started ([`crate::Collector::timing`]). In memory only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupTiming {
    /// The connection (`conn:<id>`) the running configuration reads the group
    /// from; the registry may already say otherwise.
    pub connection_key: String,
    /// The period of the running configuration, in ms.
    pub period_ms: u64,
    /// Ticks handled. A tick without a value (disconnected) counts, and so
    /// does one that is not stored (simulation, a failed write).
    pub recorded: u64,
    /// How late the latest read started, in ms.
    pub last_late_ms: u64,
    /// The latest start of all, in ms.
    pub max_late_ms: u64,
    /// Reads that started later than half the period or 500 ms, whichever is
    /// shorter.
    pub over_count: u64,
    /// Ticks nobody recorded because an earlier read or the wake-up was late.
    pub skipped: u64,
    /// Why the latest start (`max_late_ms`) was late. `None` while no read has
    /// been late at all.
    pub max_late_breakdown: Option<LateBreakdown>,
    /// How long the PLC took to answer the latest read (or to fail), in ms.
    /// `None` before the first read and for a push connection, which has none.
    pub last_read_ms: Option<u64>,
    /// The longest of those, in ms.
    pub max_read_ms: Option<u64>,
}

impl GroupTiming {
    /// The limit [`Self::over_count`] counts against, in ms.
    pub fn late_threshold_ms(&self) -> u64 {
        late_limit_ms(self.period_ms)
    }

    /// The latest read took `took` to be answered.
    pub(crate) fn record_read(&mut self, took: Duration) {
        let took_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        self.last_read_ms = Some(took_ms);
        self.max_read_ms = self.max_read_ms.max(Some(took_ms));
    }

    pub(crate) fn record(&mut self, due: &DueTick, breakdown: LateBreakdown, over: bool) {
        self.recorded += 1;
        self.last_late_ms = due.late_ms;
        if due.late_ms > self.max_late_ms {
            self.max_late_ms = due.late_ms;
            self.max_late_breakdown = Some(breakdown);
        }
        self.over_count += u64::from(over);
        self.skipped += due.skipped;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-07-12T00:00:00Z, a multiple of every period.
    const T0: i64 = 20_646 * 86_400_000;
    const PERIODS: [u32; 8] = [100, 200, 500, 1_000, 2_000, 5_000, 10_000, 60_000];

    /// A wall clock and a monotonic clock that advance together unless told
    /// otherwise.
    struct Clocks {
        wall: i64,
        mono: Instant,
    }

    impl Clocks {
        fn at(wall: i64) -> Self {
            Self {
                wall,
                mono: Instant::now(),
            }
        }

        /// Real time passes.
        fn pass(&mut self, ms: i64) {
            self.wall += ms;
            self.mono += Duration::from_millis(ms as u64);
        }

        /// Somebody sets the wall clock.
        fn set(&mut self, delta_ms: i64) {
            self.wall += delta_ms;
        }

        fn grid(&self, periods: &[u32]) -> ClockGrid {
            ClockGrid::new(periods.iter().copied(), self.wall, self.mono)
        }

        fn observe(&self, grid: &mut ClockGrid) {
            grid.observe(self.wall, self.mono);
        }

        fn take(&self, grid: &mut ClockGrid, index: usize) -> Option<DueTick> {
            grid.take_due(index, self.wall, self.mono)
        }
    }

    fn on_time(tick_ms: i64) -> Option<DueTick> {
        Some(DueTick {
            tick_ms,
            late_ms: 0,
            skipped: 0,
        })
    }

    #[test]
    fn every_period_records_consecutive_multiples_from_an_odd_start() {
        for period in PERIODS {
            let p = i64::from(period);
            let mut clocks = Clocks::at(T0 + 37);
            let mut grid = clocks.grid(&[period]);
            for n in 1..=5 {
                while clocks.wall < T0 + n * p {
                    assert_eq!(clocks.take(&mut grid, 0), None, "period {period}");
                    let wait = grid.next_wait(clocks.wall);
                    assert!(wait > Duration::ZERO && wait <= Duration::from_secs(1));
                    clocks.pass(wait.as_millis() as i64);
                    clocks.observe(&mut grid);
                }
                assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + n * p));
                assert_eq!(clocks.take(&mut grid, 0), None, "one read per tick");
            }
        }
    }

    #[test]
    fn starting_exactly_on_a_tick_waits_for_the_next_one() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000]);
        assert_eq!(clocks.take(&mut grid, 0), None);
        assert_eq!(grid.next_wait(clocks.wall), Duration::from_secs(1));
        clocks.pass(1_000);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 1_000));
    }

    #[test]
    fn times_before_the_epoch_still_round_down() {
        assert_eq!(tick_at(-1, 1_000), -1_000);
        assert_eq!(tick_after(-1, 1_000), 0);
        assert_eq!(tick_after(-1_000, 1_000), 0);
    }

    #[test]
    fn a_few_ms_around_the_tick() {
        for early in [1, 2, 15] {
            let mut clocks = Clocks::at(T0 + 10);
            let mut grid = clocks.grid(&[1_000]);
            clocks.pass(990 - early);
            assert_eq!(clocks.take(&mut grid, 0), None, "{early} ms early");
            assert_eq!(
                grid.next_wait(clocks.wall),
                Duration::from_millis(early as u64),
                "the rest is waited for"
            );
            clocks.pass(early);
            assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 1_000));
        }
        for late in [1, 2, 15] {
            let mut clocks = Clocks::at(T0 + 10);
            let mut grid = clocks.grid(&[1_000]);
            clocks.pass(990 + late);
            let due = clocks.take(&mut grid, 0).expect("due");
            assert_eq!((due.tick_ms, due.late_ms), (T0 + 1_000, late as u64));
            // The next tick is not pushed back by the lateness.
            assert_eq!(
                grid.deadline(0) - clocks.mono,
                Duration::from_millis(1_000 - late as u64)
            );
        }
    }

    #[test]
    fn late_by_less_than_a_period_records_the_planned_tick() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000]);
        clocks.pass(1_999);
        assert_eq!(
            clocks.take(&mut grid, 0),
            Some(DueTick {
                tick_ms: T0 + 1_000,
                late_ms: 999,
                skipped: 0
            })
        );
        clocks.pass(1);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 2_000));
    }

    #[test]
    fn late_by_several_periods_records_the_newest_tick_once() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000]);
        clocks.pass(4_300);
        assert_eq!(
            clocks.take(&mut grid, 0),
            Some(DueTick {
                tick_ms: T0 + 4_000,
                late_ms: 3_300,
                skipped: 3
            })
        );
        assert_eq!(clocks.take(&mut grid, 0), None, "no catching up");
        clocks.pass(700);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 5_000));
    }

    #[test]
    fn a_deadline_rounded_up_by_the_ms_clock_does_not_lose_a_skipped_tick() {
        let start = Instant::now();
        let mut grid = ClockGrid::new([100], T0, start);
        // The true time was T0 + 0.9 ms when the clock read T0.
        let mono = start + Duration::from_micros(200_000 - 900);
        let due = grid.take_due(0, T0 + 200, mono).expect("due");
        assert_eq!((due.tick_ms, due.late_ms, due.skipped), (T0 + 200, 99, 1));
    }

    #[test]
    fn a_step_back_of_exactly_one_second_waits_and_repeats_nothing() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[100]);
        clocks.pass(100);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 100));

        clocks.set(-1_000);
        clocks.observe(&mut grid);
        assert_eq!(clocks.take(&mut grid, 0), None);
        assert_eq!(grid.next_wait(clocks.wall), Duration::from_secs(1));
        clocks.pass(1_000);
        clocks.observe(&mut grid);
        assert_eq!(clocks.take(&mut grid, 0), None, "T0 + 100 again: not twice");
        clocks.pass(100);
        assert_eq!(
            clocks.take(&mut grid, 0),
            on_time(T0 + 200),
            "the wait for the clock is not lateness"
        );
    }

    #[test]
    fn a_step_back_of_1001_ms_chooses_the_ticks_anew() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[100, 60_000]);
        clocks.pass(100);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 100));

        clocks.set(-1_001);
        clocks.observe(&mut grid);
        assert_eq!(grid.next_wait(clocks.wall), Duration::from_millis(1));
        clocks.pass(1);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 - 900));
        assert_eq!(clocks.take(&mut grid, 1), None);
        // ... and on through the tick that was recorded before.
        for n in -8..=1 {
            clocks.pass(100);
            assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + n * 100));
        }
    }

    #[test]
    fn small_steps_back_add_up_to_a_big_one() {
        let mut clocks = Clocks::at(T0 + 50);
        let mut grid = clocks.grid(&[100]);
        clocks.set(-600);
        clocks.observe(&mut grid);
        assert_eq!(grid.next_wait(clocks.wall), Duration::from_millis(650));
        clocks.set(-400);
        clocks.observe(&mut grid);
        assert_eq!(
            grid.next_wait(clocks.wall),
            Duration::from_secs(1),
            "1,000 ms together: still waiting"
        );
        clocks.set(-1);
        clocks.observe(&mut grid);
        assert_eq!(
            grid.next_wait(clocks.wall),
            Duration::from_millis(51),
            "1,001 ms together: chosen anew"
        );
    }

    #[test]
    fn a_second_big_step_back_is_honored_too() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000]);
        clocks.set(-10_000);
        clocks.pass(1_000);
        clocks.observe(&mut grid);
        clocks.pass(1_000);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 - 8_000));
        // Within one second of the *new* time: wait.
        clocks.set(-500);
        clocks.observe(&mut grid);
        assert_eq!(clocks.take(&mut grid, 0), None);
        assert_eq!(grid.next_wait(clocks.wall), Duration::from_secs(1));
        // Beyond it: anew, although still far below the first peak.
        clocks.set(-5_000);
        clocks.observe(&mut grid);
        clocks.pass(500);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 - 13_000));
    }

    #[test]
    fn only_a_big_jump_starts_a_new_generation() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[100]);
        clocks.pass(100);
        clocks.observe(&mut grid);
        // Small steps, either way.
        clocks.set(-1_000);
        clocks.observe(&mut grid);
        clocks.set(1_000);
        clocks.observe(&mut grid);
        assert_eq!(grid.generation(), 0);

        clocks.set(-1_001);
        clocks.observe(&mut grid);
        assert_eq!(grid.generation(), 1, "a big step back");
        clocks.observe(&mut grid);
        assert_eq!(grid.generation(), 1, "counted once");

        clocks.set(1_001);
        clocks.observe(&mut grid);
        assert_eq!(grid.generation(), 2, "a big step forward");
    }

    #[test]
    fn a_big_step_forward_records_nothing_until_the_next_tick() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000, 60_000]);
        clocks.pass(500);
        clocks.set(3_600_000);
        assert_eq!(clocks.take(&mut grid, 0), None);
        assert_eq!(clocks.take(&mut grid, 1), None);
        clocks.pass(500);
        assert_eq!(
            clocks.take(&mut grid, 0),
            on_time(T0 + 3_601_000),
            "neither late nor skipped"
        );
        clocks.pass(59_000);
        assert_eq!(clocks.take(&mut grid, 1), on_time(T0 + 3_660_000));
    }

    #[test]
    fn a_small_step_forward_is_not_counted_as_lateness() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[100]);
        clocks.set(950);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 900));
    }

    #[test]
    fn a_step_forward_on_top_of_a_late_read_is_still_noticed() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000]);
        clocks.pass(1_700); // 700 ms late ...
        clocks.set(1_001); // ... and the clock is set forward
        assert_eq!(clocks.take(&mut grid, 0), None);
        clocks.pass(299);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 3_000));
    }

    #[test]
    fn a_step_forward_before_a_60_second_deadline_is_noticed() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[60_000]);
        clocks.pass(58_000);
        clocks.observe(&mut grid);
        clocks.set(2_500);
        assert_eq!(clocks.take(&mut grid, 0), None, "60.000 is not recorded");
        assert_eq!(grid.next_wait(clocks.wall), Duration::from_secs(1));
        clocks.pass(59_500);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 120_000));
    }

    #[test]
    fn a_step_forward_is_judged_alike_for_every_period() {
        for (step, jumped) in [(1_000, false), (1_001, true)] {
            let mut clocks = Clocks::at(T0);
            let mut grid = clocks.grid(&[100, 60_000]);
            clocks.pass(59_500);
            clocks.take(&mut grid, 0).expect("due");
            clocks.set(step);
            // The wall clock is now past both groups' next tick.
            assert_eq!(clocks.take(&mut grid, 0).is_none(), jumped, "{step}");
            assert_eq!(clocks.take(&mut grid, 1).is_none(), jumped, "{step}");
        }
    }

    #[test]
    fn a_step_forward_during_a_long_read_is_noticed() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000, 60_000]);
        clocks.pass(1_000);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 1_000));
        clocks.pass(57_000); // group 0's read ...
        clocks.set(2_500); // ... during which the clock is set
        assert_eq!(clocks.take(&mut grid, 0), None);
        assert_eq!(clocks.take(&mut grid, 1), None);
    }

    #[test]
    fn being_2500_ms_late_without_a_step_is_recorded_as_lateness() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[60_000]);
        clocks.pass(58_000);
        clocks.observe(&mut grid);
        clocks.pass(4_500);
        assert_eq!(
            clocks.take(&mut grid, 0),
            Some(DueTick {
                tick_ms: T0 + 60_000,
                late_ms: 2_500,
                skipped: 0
            })
        );
    }

    #[test]
    fn a_slow_correction_never_adds_up_to_a_jump() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000]);
        let mut recorded = 0;
        // 5 ms gained in every second: 3,000 ms in all.
        for _ in 0..600 {
            clocks.pass(995);
            clocks.set(5);
            recorded += i32::from(clocks.take(&mut grid, 0).is_some());
        }
        assert_eq!(recorded, 600);
    }

    #[test]
    fn mixed_periods_each_keep_their_own_ticks() {
        let mut clocks = Clocks::at(T0 + 1);
        let mut grid = clocks.grid(&[100, 1_000, 60_000]);
        let mut seen = [0_i64; 3];
        while clocks.wall < T0 + 120_000 {
            clocks.pass(grid.next_wait(clocks.wall).as_millis() as i64);
            for (i, period) in [100, 1_000, 60_000].into_iter().enumerate() {
                if let Some(due) = clocks.take(&mut grid, i) {
                    seen[i] += 1;
                    assert_eq!(due.tick_ms, T0 + seen[i] * period);
                    assert_eq!((due.late_ms, due.skipped), (0, 0));
                }
            }
        }
        assert_eq!(seen, [1_200, 120, 2]);
    }

    #[test]
    fn a_long_read_before_this_group_moves_it_to_the_current_tick() {
        let mut clocks = Clocks::at(T0);
        let mut grid = clocks.grid(&[1_000, 1_000, 100]);
        clocks.pass(1_000);
        assert_eq!(clocks.take(&mut grid, 0), on_time(T0 + 1_000));
        clocks.pass(1_200); // group 0's read
        assert_eq!(
            clocks.take(&mut grid, 1),
            Some(DueTick {
                tick_ms: T0 + 2_000,
                late_ms: 1_200,
                skipped: 1
            })
        );
        // Group 2 was already due at T0 + 100.
        assert_eq!(
            clocks.take(&mut grid, 2),
            Some(DueTick {
                tick_ms: T0 + 2_200,
                late_ms: 2_100,
                skipped: 21
            })
        );
    }

    #[test]
    fn a_grid_without_groups_only_waits() {
        let clocks = Clocks::at(T0);
        assert_eq!(
            clocks.grid(&[]).next_wait(clocks.wall),
            Duration::from_secs(1)
        );
    }

    // --- ClockRegressionTracker --------------------------------------------

    #[test]
    fn regression_needs_more_than_one_second() {
        let mut tracker = ClockRegressionTracker::default();
        assert_eq!(tracker.observe(5_000), None, "nothing to compare with yet");
        assert_eq!(tracker.observe(5_000), None);
        assert_eq!(tracker.observe(4_000), None, "exactly 1,000 ms");
        assert_eq!(
            tracker.observe(3_999),
            Some(ClockTransition::Entered {
                high_water_ms: 5_000,
                now_ms: 3_999
            }),
            "measured from the highest value, not the previous one"
        );
    }

    #[test]
    fn regression_is_reported_once_until_the_old_peak_is_reached() {
        let mut tracker = ClockRegressionTracker::default();
        tracker.observe(50_000);
        assert!(matches!(
            tracker.observe(40_000),
            Some(ClockTransition::Entered { .. })
        ));
        assert_eq!(tracker.observe(45_000), None);
        assert_eq!(tracker.observe(20_000), None, "further back: same episode");
        assert_eq!(tracker.observe(49_999), None);
        assert_eq!(
            tracker.observe(50_000),
            Some(ClockTransition::Recovered { now_ms: 50_000 })
        );
        assert_eq!(tracker.observe(50_001), None);
        // A new episode is detected again.
        assert!(matches!(
            tracker.observe(49_000),
            Some(ClockTransition::Entered { .. })
        ));
    }

    // --- LatenessTracker ----------------------------------------------------

    fn late(late_ms: u64, skipped: u64) -> DueTick {
        DueTick {
            tick_ms: T0,
            late_ms,
            skipped,
        }
    }

    /// Any breakdown that is not the default.
    const WHY: LateBreakdown = LateBreakdown {
        plc_ms: 1,
        wake_ms: 2,
        other_ms: 3,
        pc_stall_ms: Some(4),
        runtime_stall_ms: 5,
    };

    fn after(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn the_limit_is_half_the_period_up_to_500_ms() {
        let limits = PERIODS.map(|p| LatenessTracker::new(p).limit_ms());
        assert_eq!(limits, [50, 100, 250, 500, 500, 500, 500, 500]);
        let tracker = LatenessTracker::new(1_000);
        assert!(!tracker.is_over(&late(500, 0)), "at the limit is not over");
        assert!(tracker.is_over(&late(501, 0)));
    }

    #[test]
    fn an_episode_is_one_entry_and_one_summary() {
        let start = Instant::now();
        let mut tracker = LatenessTracker::new(1_000);
        assert!(!tracker.record(&late(0, 0), WHY, start));
        assert_eq!(tracker.poll(after(start, 100_000)), None, "nothing open");

        assert!(tracker.record(&late(600, 0), WHY, start));
        assert!(!tracker.record(&late(2_300, 2), WHY, after(start, 3_000)));
        assert!(!tracker.record(&late(10, 0), WHY, after(start, 4_000)));
        assert!(!tracker.record(&late(700, 0), WHY, after(start, 30_000)));
        assert!(!tracker.record(&late(0, 0), WHY, after(start, 31_000)));
        assert_eq!(tracker.poll(after(start, 89_999)), None);
        assert_eq!(
            tracker.poll(after(start, 90_000)),
            Some(LatenessSummary {
                over_count: 3,
                max_late_ms: 2_300,
                skipped: 2,
                worst: WHY,
            })
        );
        assert_eq!(tracker.poll(after(start, 90_001)), None, "closed once");
        assert_eq!(tracker.finish(), None);
        assert!(tracker.record(&late(501, 0), WHY, after(start, 91_000)));
    }

    #[test]
    fn a_60_second_group_that_is_always_late_stays_in_one_episode() {
        let start = Instant::now();
        let mut tracker = LatenessTracker::new(60_000);
        assert!(tracker.record(&late(600, 0), WHY, start));
        for minute in 1..5 {
            let now = after(start, minute * 60_000 + minute);
            assert_eq!(tracker.poll(now), None);
            assert!(!tracker.record(&late(600 + minute, 0), WHY, now));
        }
        assert!(!tracker.record(&late(0, 0), WHY, after(start, 300_000)));
        assert_eq!(
            tracker.poll(after(start, 300_005)).map(|s| s.over_count),
            Some(5)
        );
    }

    #[test]
    fn stopping_closes_an_open_episode() {
        let mut tracker = LatenessTracker::new(100);
        tracker.record(&late(51, 0), WHY, Instant::now());
        assert_eq!(
            tracker.finish(),
            Some(LatenessSummary {
                over_count: 1,
                max_late_ms: 51,
                skipped: 0,
                worst: WHY,
            })
        );
        assert_eq!(tracker.finish(), None);
    }

    #[test]
    fn the_late_threshold_is_half_the_period_up_to_500_ms() {
        for (period_ms, limit) in [(100, 50), (500, 250), (1_000, 500), (60_000, 500)] {
            let timing = GroupTiming {
                period_ms,
                ..GroupTiming::default()
            };
            assert_eq!(timing.late_threshold_ms(), limit, "{period_ms} ms");
        }
    }

    #[test]
    fn timing_accumulates_every_tick() {
        let mut timing = GroupTiming::default();
        timing.record(&late(3, 0), LateBreakdown::default(), false);
        timing.record(&late(1_600, 1), WHY, true);
        timing.record(&late(2, 0), LateBreakdown::default(), false);
        timing.record_read(Duration::from_millis(900));
        timing.record_read(Duration::from_millis(20));
        assert_eq!(
            timing,
            GroupTiming {
                connection_key: String::new(),
                period_ms: 0,
                recorded: 3,
                last_late_ms: 2,
                max_late_ms: 1_600,
                over_count: 1,
                skipped: 1,
                max_late_breakdown: Some(WHY),
                last_read_ms: Some(20),
                max_read_ms: Some(900),
            }
        );
    }

    /// The summary explains the read it calls the latest, and that one skipped
    /// ticks if any read did, even when rounding makes two equally late.
    #[test]
    fn the_worst_read_is_the_one_that_skipped() {
        let why = |plc_ms| LateBreakdown {
            plc_ms,
            ..LateBreakdown::default()
        };
        let now = Instant::now();
        for reads in [
            [(600, 0), (999, 1), (999, 0), (800, 0)],
            [(999, 0), (999, 1), (600, 0), (999, 0)],
            [(600, 0), (700, 0), (2_300, 2), (1_100, 1)],
        ] {
            let mut tracker = LatenessTracker::new(1_000);
            for (n, &(late_ms, skipped)) in reads.iter().enumerate() {
                tracker.record(&late(late_ms, skipped), why(n as u64), now);
            }
            let summary = tracker.finish().expect("open");
            let (worst_ms, worst_skipped) = reads[summary.worst.plc_ms as usize];
            assert_eq!(worst_ms, summary.max_late_ms, "{reads:?}");
            assert!(worst_skipped > 0, "{reads:?}");
        }
    }

    // --- TimeSpent ----------------------------------------------------------

    /// `at` in ms after `start`; what the loop did, and what the split of the
    /// read due at `due` and started at `read` is: (plc, wake, other), and from
    /// when on the watches matter.
    fn split(did: &[(SpentOn, u64, u64)], due: u64, read: u64) -> ((u64, u64, u64), u64) {
        let start = Instant::now();
        let mut spent = TimeSpent::default();
        for &(on, from, to) in did {
            spent.add(on, after(start, from), after(start, to));
        }
        let (got, since) = spent.split(after(start, due), after(start, read), read - due);
        assert_eq!(got.plc_ms + got.wake_ms + got.other_ms, read - due);
        (
            (got.plc_ms, got.wake_ms, got.other_ms),
            (since - start).as_millis() as u64,
        )
    }

    #[test]
    fn a_late_read_is_split_without_overlap() {
        use SpentOn::{Plc, Wake};
        // The previous answer came 700 ms after the tick was due.
        assert_eq!(
            split(&[(Plc, 100, 1_700), (Wake, 1_700, 1_705)], 1_000, 1_710),
            ((700, 5, 5), 100)
        );
        // Answers from before the tick do not count, nor does waking late then.
        assert_eq!(
            split(
                &[(Wake, 0, 50), (Plc, 50, 900), (Wake, 1_000, 1_600)],
                1_000,
                1_602
            ),
            ((0, 600, 2), 1_000)
        );
        // The wait ended (capped at 1 s) before the tick was due.
        assert_eq!(
            split(&[(Wake, 900, 1_300)], 1_000, 1_300),
            ((0, 300, 0), 1_000)
        );
        // Several reads of other groups, one begun before the tick.
        assert_eq!(
            split(&[(Plc, 800, 1_200), (Plc, 1_210, 1_500)], 1_000, 1_520),
            ((490, 0, 30), 800)
        );
        assert_eq!(split(&[], 1_000, 1_400), ((0, 0, 400), 1_000));
        assert_eq!(split(&[(Plc, 0, 990)], 1_000, 1_000), ((0, 0, 0), 1_000));
    }

    /// The parts are rounded down; what that loses goes to `other_ms`.
    #[test]
    fn the_parts_add_up_to_the_lateness_despite_rounding() {
        let start = Instant::now();
        let at = |us: u64| start + Duration::from_micros(us);
        for (us, late_ms) in [(3_000, 3), (3_999, 3), (2_100, 2)] {
            let mut spent = TimeSpent::default();
            spent.add(SpentOn::Wake, at(0), at(us / 3));
            spent.add(SpentOn::Plc, at(us / 3), at(us));
            let (got, _) = spent.split(start, at(us), late_ms);
            assert_eq!(got.plc_ms + got.wake_ms + got.other_ms, late_ms, "{got:?}");
        }
    }

    #[test]
    fn what_ended_before_every_deadline_is_forgotten() {
        let start = Instant::now();
        let mut spent = TimeSpent::default();
        for n in 0..10 {
            spent.add(
                SpentOn::Plc,
                after(start, n * 100),
                after(start, n * 100 + 50),
            );
        }
        spent.forget_until(after(start, 850));
        assert_eq!(spent.spans.len(), 1);
    }

    #[test]
    fn the_text_of_a_breakdown_is_fixed() {
        assert_eq!(
            WHY.to_string(),
            "PLC の応答待ち 1ms、起きるのが遅れた 2ms、そのほか 3ms。\
             同じ時間帯の見張りの遅れ: PC 4ms、収集の処理 5ms"
        );
        let unmeasured = LateBreakdown {
            pc_stall_ms: None,
            ..WHY
        };
        assert!(unmeasured
            .to_string()
            .ends_with("PC 測れず、収集の処理 5ms"));
    }
}
