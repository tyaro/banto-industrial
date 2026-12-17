//! DB・ファイルを触る背景タスクを、合図で止めて終わりを待つための小さな部品（#1555 の
//! `RetentionTask` を共通にしたもの）。
//!
//! `JoinHandle::abort()` で止めない理由: sqlx が接続を開く途中で future を落とすと、その接続が
//! pool の外で生き残り、pool を閉じた後に WAL を書き戻しうる（docs/implementation-checklist.md §5）。
//! 止めるのは合図（watch）で、タスクは周期の待ちと処理の間で合図を見て自分で終わる。DB・ファイルを
//! 触る future は `select!` に入れず、走っている 1 回は終わるまで待つ。

use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Interval;

/// 合図で止める背景タスク。`Drop` は合図を送るだけで待たない（終わりを待つなら
/// [`Self::stop_and_join`]）。
pub struct SignalledTask {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    /// 終わりを見届けたか（終わった `JoinHandle` をもう一度 poll しないため）。
    joined: bool,
}

impl SignalledTask {
    /// `make` に止める合図の受け手を渡し、できた future を spawn する。
    pub fn spawn<F, Fut>(make: F) -> Self
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (stop, rx) = watch::channel(false);
        let task = tokio::spawn(make(rx));
        Self {
            stop,
            task,
            joined: false,
        }
    }

    /// 止める合図を出す（待たない）。
    pub fn signal_stop(&self) {
        let _ = self.stop.send(true);
    }

    /// 合図を出し、タスクの終わりを `limit` まで待つ。待ちきれなければ `false`
    /// （タスクは `abort` せず、handle はこの値に残すので、後でもう一度待てる）。
    pub async fn stop_and_join(&mut self, limit: Duration) -> bool {
        self.signal_stop();
        if self.joined {
            return true;
        }
        if tokio::time::timeout(limit, &mut self.task).await.is_ok() {
            self.joined = true;
        }
        self.joined
    }
}

impl Drop for SignalledTask {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

/// 合図が出る（または送り手が無くなる）まで待つ。キャンセルしても安全。
pub async fn stop_requested(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// `d` だけ待つ。合図で切り上げる（止まったなら `true`）。
pub async fn sleep_or_stop(rx: &watch::Receiver<bool>, d: Duration) -> bool {
    let mut rx = rx.clone();
    tokio::select! {
        biased;
        () = stop_requested(&mut rx) => true,
        () = tokio::time::sleep(d) => false,
    }
}

/// 周期の次の tick を待つ。合図が先に出ていたら（同時でも）`false`（次の回を始めない）。
pub async fn next_tick_or_stop(interval: &mut Interval, rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        biased;
        () = stop_requested(rx) => false,
        _ = interval.tick() => !*rx.borrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::oneshot;

    /// 待ちの間に合図すると、すぐ終わる。
    #[tokio::test]
    async fn a_signal_ends_the_task_while_it_waits() {
        let mut task = SignalledTask::spawn(|mut rx| async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3600));
            interval.tick().await;
            while next_tick_or_stop(&mut interval, &mut rx).await {}
        });
        assert!(task.stop_and_join(Duration::from_secs(10)).await);
        // 終わった後にもう一度呼んでも panic せず `true`。
        assert!(task.stop_and_join(Duration::from_millis(1)).await);
    }

    /// 合図の後も走っている処理は最後まで走り、`stop_and_join` はそれを待つ。
    /// 時間切れでは `false` で、タスクは生きていて後でもう一度待てる。
    #[tokio::test]
    async fn work_in_flight_runs_to_the_end_and_a_timeout_leaves_the_task_alive() {
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let finished = Arc::new(AtomicBool::new(false));
        let finished_in_task = finished.clone();
        let mut task = SignalledTask::spawn(|rx| async move {
            let _ = started_tx.send(());
            // 走っている 1 回（`select!` に入れない）。
            let _ = release_rx.await;
            finished_in_task.store(true, Ordering::SeqCst);
            assert!(*rx.borrow(), "the stop signal was already raised");
        });
        started_rx.await.unwrap();
        assert!(!task.stop_and_join(Duration::from_millis(50)).await);
        assert!(
            !finished.load(Ordering::SeqCst),
            "not aborted, still running"
        );
        release_tx.send(()).unwrap();
        assert!(task.stop_and_join(Duration::from_secs(10)).await);
        assert!(finished.load(Ordering::SeqCst), "ran to the end");
    }

    /// `Drop` も止める合図を送る（タスクは自分で終わる。abort はしない）。
    #[tokio::test]
    async fn dropping_the_task_sends_the_stop_signal() {
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let task = SignalledTask::spawn(|mut rx| async move {
            stop_requested(&mut rx).await;
            let _ = done_tx.send(());
        });
        drop(task);
        tokio::time::timeout(Duration::from_secs(10), done_rx)
            .await
            .expect("the task ends after the drop")
            .expect("not aborted");
    }

    /// 合図が先に出ていれば、次の tick を待たずに `false`。
    #[tokio::test(start_paused = true)]
    async fn a_raised_signal_wins_over_a_due_tick() {
        let (tx, mut rx) = watch::channel(false);
        let mut interval = tokio::time::interval(Duration::from_millis(10));
        interval.tick().await;
        tx.send(true).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!next_tick_or_stop(&mut interval, &mut rx).await);
        assert!(sleep_or_stop(&rx, Duration::from_secs(3600)).await);
    }
}
