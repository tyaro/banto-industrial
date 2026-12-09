//! TLS の証明書の期限の見張り（P7b-3 のオーナーレビュー）。
//!
//! 起動のときの警告（[`crate::server::RunningServer::started_lines`]）だけでは、動き続けている間に
//! 30 日以内に入った・期限に達したことが誰にも伝わらない（期限が切れると新しい TLS 接続ができない
//! 端末は status も読めない）。そこで `tls_listen` があるときだけ、周期で時計を見て、更新が要ると
//! 分かるログの行を段階ごとに 1 回だけ残す。**警報の判定・記録・待ち受けは止めない**（行を出すだけ）。
//!
//! 判定の本体は純関数 [`step`]（前に知らせた段階と今の時刻から、出す行と次の段階）。時計は
//! 差し替えられる（試験が注入する）。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::tls_identity::{renewal_guidance, utc_text, validity_at, TlsOrigin, Validity};

/// 見張りの周期。
pub const CHECK_INTERVAL: Duration = Duration::from_secs(3600);

/// 知らせ済みの段階（順序あり。後ろへ進んだときだけ行を出す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// まだ知らせることが無い。
    Ok,
    /// 30 日以内に入った。
    Soon,
    /// 期限に達した。
    Expired,
}

/// `now_unix` の時点の段階（まだ有効でない証明書は `Ok`。起動では断っているので稀）。
pub fn level_at(now_unix: i64, not_before: i64, not_after: i64) -> Level {
    match validity_at(now_unix, not_before, not_after) {
        Validity::Valid | Validity::NotYetValid => Level::Ok,
        Validity::ExpiresSoon { .. } => Level::Soon,
        Validity::Expired => Level::Expired,
    }
}

/// 前に知らせた段階 `prev` と今の時刻から、出す行（段階が進んだときだけ）と次の段階を返す。
pub fn step(
    origin: TlsOrigin,
    prev: Level,
    now_unix: i64,
    not_before: i64,
    not_after: i64,
) -> (Option<String>, Level) {
    let now = level_at(now_unix, not_before, not_after);
    if now <= prev {
        return (None, prev);
    }
    let until = utc_text(not_after);
    let how = renewal_guidance(origin);
    let line = match now {
        Level::Soon => format!(
            "警告: TLS の証明書の期限が 30 日以内になりました（{until}）。{how}"
        ),
        Level::Expired => format!(
            "警告: TLS の証明書の期限が切れました（{until}）。新しい TLS 接続はできません（判定と記録・\
             平文の待ち受けは続けています）。{how}"
        ),
        Level::Ok => unreachable!("now > prev なので Ok ではない"),
    };
    (Some(line), now)
}

/// 動いている見張りの task。
pub(crate) struct TlsWatch {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl TlsWatch {
    /// `started_at` の時点で知らせ済みの段階から始め、`interval` ごとに `now` を見て、出す行を
    /// `emit` に渡す。
    pub(crate) fn spawn(
        origin: TlsOrigin,
        not_before: i64,
        not_after: i64,
        interval: Duration,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        emit: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        let (stop, mut stopped) = oneshot::channel::<()>();
        // 起動の時点で既に 30 日以内なら、起動の行の警告がその 1 回にあたる（重ねて出さない）。
        let mut level = level_at(now(), not_before, not_after);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await; // 最初の tick は即座に来る
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = ticker.tick() => {
                        let (line, next) = step(origin, level, now(), not_before, not_after);
                        level = next;
                        if let Some(line) = line {
                            emit(line);
                        }
                    }
                }
            }
        });
        Self { stop, task }
    }

    /// 止めて、終わるのを待つ。
    pub(crate) async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::Mutex;

    const DAY: i64 = 86_400;
    const NB: i64 = 1_000_000;
    const NA: i64 = NB + 365 * DAY;

    #[test]
    fn walks_valid_soon_expired_with_one_line_each() {
        let (l, s) = step(TlsOrigin::Place, Level::Ok, NA - 100 * DAY, NB, NA);
        assert!(l.is_none());
        assert_eq!(s, Level::Ok);
        let (l, s) = step(TlsOrigin::Place, s, NA - 29 * DAY, NB, NA);
        assert!(l.unwrap().contains("30 日以内"));
        assert_eq!(s, Level::Soon);
        // 同じ状態では重ねて出さない
        let (l, s) = step(TlsOrigin::Place, s, NA - 10 * DAY, NB, NA);
        assert!(l.is_none());
        assert_eq!(s, Level::Soon);
        let (l, s) = step(TlsOrigin::Place, s, NA + 1, NB, NA);
        let l = l.unwrap();
        assert!(l.contains("期限が切れました") && l.contains("prepare-tls --replace"));
        assert_eq!(s, Level::Expired);
        let (l, s) = step(TlsOrigin::Place, s, NA + 5 * DAY, NB, NA);
        assert!(l.is_none());
        assert_eq!(s, Level::Expired);
    }

    #[test]
    fn jumping_straight_to_expired_gives_only_the_expired_line() {
        let (l, s) = step(TlsOrigin::Place, Level::Ok, NA + 1, NB, NA);
        assert!(l.unwrap().contains("期限が切れました"));
        assert_eq!(s, Level::Expired);
    }

    #[test]
    fn a_clock_going_back_does_not_repeat_lines() {
        let (l, s) = step(TlsOrigin::Place, Level::Expired, NA - 100 * DAY, NB, NA);
        assert!(l.is_none());
        assert_eq!(s, Level::Expired);
    }

    #[test]
    fn guidance_differs_by_origin_in_every_line() {
        for (origin, has_prepare) in [(TlsOrigin::Place, true), (TlsOrigin::AdminPem, false)] {
            for now in [NA - 29 * DAY, NA + 1] {
                let line = step(origin, Level::Ok, now, NB, NA).0.unwrap();
                assert_eq!(
                    line.contains("prepare-tls --replace"),
                    has_prepare,
                    "{line}"
                );
                assert!(
                    line.contains("SCADA の固定") && line.contains("再起動"),
                    "{line}"
                );
                assert_eq!(line.contains("[tls]"), !has_prepare, "{line}");
            }
        }
    }

    /// 条件が成り立つまで短い間隔で見る（上限を越えたら失敗。固定の待ちに頼らない）。
    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(
                std::time::Instant::now() < deadline,
                "待ちきれません: {what}"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    #[tokio::test]
    async fn task_logs_each_stage_once_without_restart_and_not_twice_when_already_soon() {
        for (start, expect) in [(NA - 100 * DAY, 2usize), (NA - 10 * DAY, 1usize)] {
            let clock = Arc::new(AtomicI64::new(start));
            let calls = Arc::new(AtomicUsize::new(0));
            let lines = Arc::new(Mutex::new(Vec::<String>::new()));
            let (c, n) = (clock.clone(), calls.clone());
            let out = lines.clone();
            let watch = TlsWatch::spawn(
                TlsOrigin::Place,
                NB,
                NA,
                Duration::from_millis(5),
                Arc::new(move || {
                    n.fetch_add(1, Ordering::SeqCst);
                    c.load(Ordering::SeqCst)
                }),
                Arc::new(move |line| out.lock().unwrap().push(line)),
            );
            // 段階ごとに、期待した行が出る（または出ない）のを、周期が回ったことで確かめる。
            let mut want = 0usize;
            for (t, new_line) in [
                (NA - 20 * DAY, start < NA - 20 * DAY),
                (NA - 5 * DAY, false),
                (NA + 1, true),
                (NA + DAY, false),
            ] {
                clock.store(t, Ordering::SeqCst);
                want += usize::from(new_line);
                let l = lines.clone();
                wait_until("行", move || l.lock().unwrap().len() >= want).await;
                // さらに数周期回ってから行の数を見る（重ねて出ないこと）。
                let base = calls.load(Ordering::SeqCst);
                let n = calls.clone();
                wait_until("周期", move || n.load(Ordering::SeqCst) >= base + 4).await;
            }
            watch.shutdown().await; // 止めると終わる
            let lines = lines.lock().unwrap();
            assert_eq!(lines.len(), expect, "{lines:?}");
            assert!(lines.last().unwrap().contains("期限が切れました"));
            if expect == 2 {
                assert!(lines[0].contains("30 日以内"));
            }
        }
    }
}
