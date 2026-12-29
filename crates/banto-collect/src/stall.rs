//! 収集のプロセスが、PC かプロセスの側の都合で動けなかった時間の見張り
//! （2026-12-29 追加、docs/crates/banto-collect-save-queue-design.md §4）。
//!
//! 遅れの内訳の「PLC の応答待ち」は、読取りを頼んでから答えを受け取るまでの時間なので、その間に
//! PC やプロセスが止まっていた分も入る。それを見分ける目印として、何もしない見張りを 2 つ動かす。
//!
//! - **PC**: 普通の OS スレッド。[`TICK`] ごとに眠り、起きるのが遅れた時間を残す。
//! - **収集の処理**: 収集と同じ tokio のランタイムのタスク。同じことをする。ワーカーが塞がっていて
//!   も遅れるので、PC の見張りが正常でこちらだけ遅れていれば、プロセスの中が詰まっている。
//!
//! 遅れた刻みには、同じ時間帯に見張りが遅れた最大を付ける（[`StallWatch::longest`]）。眠っている
//! 途中に始まった停止は、起きる予定の時刻からしか数えられないので、最大 [`TICK`] だけ短く出る。
//! [`GRACE`] 未満の遅れは、タイマーの粗さ（Windows で約 15 ms）と区別できないので数えない。
//!
//! PC の見張りのスレッドを起動できなければ、収集は止めずに、PC の側は「測れなかった」（`None`）
//! にする。止まっていたとも、止まりが無かった（0）とも数えない。
//!
//! 見張りは収集（[`crate::Collector`]）ごとに 1 組で、[`StallWatch`] が手放されたら、次に起きた
//! ところで終わる。使うのは 1 秒に 20 回ずつの短い目覚めだけで、ほかの収集とは何も共有しない。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// 見張りが眠る長さ。
const TICK: Duration = Duration::from_millis(50);

/// これ未満の遅れは、タイマーの粗さとみなす。
const GRACE: Duration = Duration::from_millis(30);

/// 遅れを覚えておく長さと数。
const KEEP: Duration = Duration::from_secs(60);
const MAX_KEPT: usize = 1_024;

/// 見張り 1 つの記録。時刻は外から渡すので、作った時刻で試験できる。
#[derive(Debug)]
struct StallLog(Mutex<LogState>);

#[derive(Debug)]
struct LogState {
    /// 次に起きる予定。
    due: Instant,
    /// 起きる予定の時刻と、実際に起きた時刻。古い順。
    stalls: VecDeque<(Instant, Instant)>,
}

impl StallLog {
    fn new(now: Instant) -> Self {
        Self(Mutex::new(LogState {
            due: now + TICK,
            stalls: VecDeque::new(),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, LogState> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn due(&self) -> Instant {
        self.lock().due
    }

    /// 見張りが起きた。遅れを残し、次に起きる予定を返す。
    fn woke(&self, now: Instant) -> Instant {
        let mut state = self.lock();
        let due = state.due;
        if now.saturating_duration_since(due) >= GRACE {
            state.stalls.push_back((due, now));
        }
        while state.stalls.len() > MAX_KEPT
            || state
                .stalls
                .front()
                .is_some_and(|(_, end)| now.saturating_duration_since(*end) > KEEP)
        {
            state.stalls.pop_front();
        }
        state.due = now + TICK;
        state.due
    }

    /// `from` から `to` までの間に、見張りが続けて動けなかった最大の時間。まだ起きていなければ、
    /// `to` まで動けていないものとして数える。
    fn longest(&self, from: Instant, to: Instant) -> Duration {
        let state = self.lock();
        let asleep = (to.saturating_duration_since(state.due) >= GRACE).then_some((state.due, to));
        state
            .stalls
            .iter()
            .copied()
            .chain(asleep)
            .map(|(start, end)| end.min(to).saturating_duration_since(start.max(from)))
            .max()
            .unwrap_or_default()
    }
}

/// 見張り 1 組。最後の `Arc` が落ちると、スレッドもタスクも [`TICK`] ほどで終わる。
#[derive(Debug)]
pub(crate) struct StallWatch {
    /// `None` はスレッドを起動できなかった（PC の側は測れない）。
    pc: Option<Arc<StallLog>>,
    runtime: Arc<StallLog>,
    /// 動いている見張りが 1 つずつ握る（試験用）。
    #[cfg(test)]
    pub running: Arc<()>,
}

impl StallWatch {
    /// 見張りを始める。tokio のランタイムの中で呼ぶ。
    pub fn start() -> Arc<Self> {
        Self::start_with(|body| {
            std::thread::Builder::new()
                .name("banto-collect-stall".to_string())
                .spawn(body)
                .map(drop)
        })
    }

    /// `spawn` は PC の見張りのスレッドの起動（試験で失敗させる）。
    fn start_with(
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    ) -> Arc<Self> {
        let now = Instant::now();
        let pc = Arc::new(StallLog::new(now));
        let runtime = Arc::new(StallLog::new(now));
        let running = Arc::new(());

        let (log, due, alive) = (Arc::downgrade(&pc), pc.due(), Arc::clone(&running));
        let spawned = spawn(Box::new(move || {
            let _alive = alive;
            let mut due = due;
            loop {
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                match next(&log) {
                    Some(next) => due = next,
                    None => return,
                }
            }
        }));
        let pc = match spawned {
            Ok(()) => Some(pc),
            Err(err) => {
                eprintln!(
                    "banto-collect: PC の遅れの見張りを始められませんでした\
                     （遅れの内訳の PC は「測れず」になります）: {err}"
                );
                None
            }
        };

        let (log, due, alive) = (
            Arc::downgrade(&runtime),
            runtime.due(),
            Arc::clone(&running),
        );
        tokio::spawn(async move {
            let _alive = alive;
            let mut due = due;
            loop {
                tokio::time::sleep(due.saturating_duration_since(Instant::now())).await;
                match next(&log) {
                    Some(next) => due = next,
                    None => return,
                }
            }
        });

        Arc::new(Self {
            pc,
            runtime,
            #[cfg(test)]
            running,
        })
    }

    /// `from` から `to` までの間に見張りが動けなかった最大の時間（PC、収集の処理）。PC の見張り
    /// が無ければ、PC は `None`。
    pub fn longest(&self, from: Instant, to: Instant) -> (Option<Duration>, Duration) {
        let pc = self.pc.as_ref().map(|log| log.longest(from, to));
        (pc, self.runtime.longest(from, to))
    }
}

/// 起きたことを残し、次の予定を返す。見張る相手（[`StallWatch`]）がいなければ `None`。
fn next(log: &Weak<StallLog>) -> Option<Instant> {
    Some(log.upgrade()?.woke(Instant::now()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// 起きるのが、予定の時刻から `late` 遅れる。
    fn wake_late(log: &StallLog, late: u64) -> Instant {
        let now = log.due() + ms(late);
        log.woke(now);
        now
    }

    #[test]
    fn the_coarse_timer_is_not_a_stall() {
        let start = Instant::now();
        let log = StallLog::new(start);
        let mut now = start;
        for late in [0, 1, 15, 16, 29] {
            now = wake_late(&log, late);
        }
        assert_eq!(log.longest(start, now + ms(50)), ms(0));
        // 眠っている途中でも、起きる予定をわずかに過ぎただけなら数えない。
        assert_eq!(log.longest(start, now + ms(50 + 29)), ms(0));
    }

    #[test]
    fn the_longest_stall_in_the_range_is_reported() {
        let start = Instant::now();
        let log = StallLog::new(start);
        wake_late(&log, 200);
        let second = wake_late(&log, 700);
        let third = wake_late(&log, 40);
        assert_eq!(log.longest(start, third), ms(700));
        // 範囲の外の分は含めない。
        assert_eq!(log.longest(second - ms(100), third), ms(100));
        assert_eq!(log.longest(second, third), ms(40));
        assert_eq!(log.longest(third, third + ms(10)), ms(0));
    }

    #[test]
    fn a_watch_that_has_not_woken_yet_counts_up_to_now() {
        let start = Instant::now();
        let log = StallLog::new(start);
        let due = log.due();
        assert_eq!(log.longest(start, due + ms(800)), ms(800));
        assert_eq!(log.longest(due + ms(500), due + ms(800)), ms(300));
    }

    #[test]
    fn old_stalls_are_forgotten() {
        let start = Instant::now();
        let log = StallLog::new(start);
        let end = wake_late(&log, 100);
        while log.due() <= end + KEEP {
            wake_late(&log, 0);
        }
        assert_eq!(log.lock().stalls.len(), 1);
        wake_late(&log, 0);
        assert_eq!(log.lock().stalls.len(), 0);
        for _ in 0..2 * MAX_KEPT {
            wake_late(&log, 30);
        }
        assert!(log.lock().stalls.len() <= MAX_KEPT);
    }

    /// PC の見張りを起動できないときは、PLC の応答を 2 秒待っても PC は止まっていたと数えず、
    /// 収集の処理の見張りはそのまま動く。
    #[tokio::test]
    async fn a_watch_that_could_not_start_measures_nothing() {
        let watch = StallWatch::start_with(|_| Err(std::io::Error::other("no threads")));
        assert_eq!(Arc::strong_count(&watch.running), 2, "動くのはタスクだけ");
        let from = Instant::now();
        tokio::time::sleep(ms(2_000)).await;
        let (pc, runtime) = watch.longest(from, Instant::now());
        assert_eq!(pc, None);
        assert!(runtime < ms(1_000), "{runtime:?}");
        // ランタイムを塞ぐと、収集の処理の見張りだけが数える。
        let from = Instant::now();
        std::thread::sleep(ms(500));
        let (pc, runtime) = watch.longest(from, Instant::now());
        assert_eq!(pc, None);
        assert!(runtime >= ms(300), "{runtime:?}");
    }

    /// 手放した後に、スレッドもタスクも残らない。何組あっても互いに関わらない。
    #[tokio::test]
    async fn the_watches_end_when_let_go() {
        let first = StallWatch::start();
        let second = StallWatch::start();
        let (a, b) = (first.running.clone(), second.running.clone());
        drop(first);
        wait_ended(&a).await;
        assert_eq!(Arc::strong_count(&b), 4, "もう 1 組は動いたまま");
        drop(second);
        wait_ended(&b).await;
    }

    async fn wait_ended(running: &Arc<()>) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Arc::strong_count(running) > 1 {
            assert!(Instant::now() < deadline, "見張りが残っている");
            tokio::time::sleep(ms(10)).await;
        }
    }
}
