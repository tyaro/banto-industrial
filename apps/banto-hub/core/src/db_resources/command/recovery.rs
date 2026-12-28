//! 監査の障害からの自動復帰（#1710、docs/hub/db-command-unattended-design.md §6）。
//!
//! 障害で止まった受付は、溜めた監査の更新を書き直せたときに、障害の直前が受付中で
//! 「自動で戻す」の印があり、人の確認が要るものが無い場合だけ戻す。書き直すのは同じ要求 ID の
//! 監査だけで、登録はやり直さない。
use super::control::{unfinished, CommandState};
use crate::{
    background_task::{sleep_or_stop, stop_requested, SignalledTask},
    db_resources::{audit, Error},
    hub::CollectorManager,
    hub_log::log_line,
};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::time::Instant;

const FIRST_DELAY: Duration = Duration::from_secs(5);
const MAX_DELAY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Recovery {
    /// することが無い。
    Idle,
    /// 監査か停止を書けた。受付は止めたまま、管理者の再開を待つ。
    Saved,
    /// 監査を書けて、受付を戻した。
    Resumed,
    /// 監査は書けたが、未確定の登録が残っていて受付を戻せない。
    Waiting {
        in_flight: bool,
    },
    Failed,
}

/// 1 回分の復帰。書けなければ停止のまま。`command_halted` は解かない（人の再開だけが解く）。
pub(super) async fn recover_acceptance(manager: &CollectorManager) -> Recovery {
    let mut state = manager.command_state.lock().await;
    if !state.audit_failed && !state.stop_unsaved {
        if !state.resume_after_failure {
            return Recovery::Idle;
        }
        if state.in_flight != 0 {
            return Recovery::Waiting { in_flight: true };
        }
    }
    let result = write(manager, &mut state).await;
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(_) => {
            // `failure()` は使わない（既に止まっていて、試すたびにログと epoch が増えるため）。
            state.audit_failed = true;
            state.note_failure_time();
            return Recovery::Failed;
        }
    };
    if state.audit_failed || state.stop_unsaved {
        log_line("banto-hub: DB 登録の監査・停止の記録を書き直しました");
    }
    state.retry.clear();
    state.audit_failed = false;
    state.stop_saved();
    if !matches!(outcome, Recovery::Waiting { .. }) {
        state.resume_after_failure = false;
    }
    if outcome == Recovery::Resumed {
        state.enabled = true;
        log_line("banto-hub: DB 登録の受付を自動で再開しました（監査の障害からの復帰）");
    }
    outcome
}

/// 1 つの取引で、溜めた監査・停止・再開を書く。メモリの受付は COMMIT の後に呼び出し側が変える
/// （人の確認が要ると分かったときだけは、書く前に止めて印を外す）。停止を書かないときは
/// DB の印を読み直し、COMMIT の後にメモリへ反映する。
async fn write(manager: &CollectorManager, state: &mut CommandState) -> Result<Recovery, Error> {
    let mut tx = manager.pool().begin_with("BEGIN IMMEDIATE").await?;
    for event in &state.retry {
        event.save(&mut tx).await?
    }
    let (pending, unresolved) = unfinished(&mut tx).await?;
    // 停止を書き残していなければ、DB の印は最後に保存できた値。起動時に読めなかった場合に
    // 備えて読み直す。今回戻すかどうか（`resume`）には使わない。
    let mut stored = None;
    if !state.stop_unsaved {
        stored = Some(
            sqlx::query_scalar("SELECT auto_resume FROM hub_db_command_control")
                .fetch_one(&mut *tx)
                .await?,
        );
    }
    let resume = state.resume_after_failure && state.auto_resume;
    // 起動時の判定と同じく、調査を閉じただけで戻らないように印も外す。
    if (state.auto_resume || stored == Some(true))
        && (unresolved != 0 || manager.command_halted.load(Ordering::SeqCst))
    {
        state.stop_for_review()
    }
    let outcome = if state.stop_unsaved {
        sqlx::query("UPDATE hub_db_command_control SET enabled=0,auto_resume=0")
            .execute(&mut *tx)
            .await?;
        audit(&mut tx, "hub", "command_stop", None, None, None, None).await?;
        Recovery::Saved
    } else if resume && pending == 0 && state.in_flight == 0 {
        sqlx::query("UPDATE hub_db_command_control SET enabled=1")
            .execute(&mut *tx)
            .await?;
        audit(&mut tx, "hub", "command_resume", None, None, None, None).await?;
        Recovery::Resumed
    } else {
        // DB の `auto_resume` は書き換えない。
        if state.audit_failed {
            // 直ったことは、監査の行を実際に足して COMMIT できることで確かめる。溜めた更新が
            // 無い（受付の INSERT が失敗した）ことがあり、更新は通っても追加が通らないことも、
            // 値の変わらない UPDATE が書込みを起こさないこともあるため。障害 1 回につき 1 行。
            audit(&mut tx, "hub", "audit_recovered", None, None, None, None).await?;
        }
        if resume {
            Recovery::Waiting {
                in_flight: state.in_flight != 0,
            }
        } else {
            Recovery::Saved
        }
    };
    tx.commit().await?;
    // 上で止めたときは、読み直した印（外す前の値）をメモリへ戻さない。
    if let Some(stored) = stored.filter(|_| !state.stop_unsaved) {
        state.auto_resume = stored;
    }
    Ok(outcome)
}

/// 試す間隔。失敗のたびに倍にし、`max` で止める。
pub(super) struct Backoff {
    first: Duration,
    max: Duration,
    delay: Duration,
    recovered_at: Option<Instant>,
}

impl Backoff {
    pub(super) fn new(first: Duration, max: Duration) -> Self {
        Self {
            first,
            max,
            delay: first,
            recovered_at: None,
        }
    }

    /// 新しい障害・停止で起きた。前の復帰から `max` 以内なら延ばした間隔を保つ（直っては
    /// すぐ壊れるのを繰り返すときに、復帰の監査が増え続けないようにする）。
    pub(super) fn woken(&mut self, now: Instant) -> Duration {
        if self
            .recovered_at
            .is_none_or(|at| now.duration_since(at) >= self.max)
        {
            self.delay = self.first;
        }
        self.delay
    }

    /// 次に試すまでの待ち。`None` なら、次に起こされるまで何もしない。
    pub(super) fn after(&mut self, outcome: Recovery, now: Instant) -> Option<Duration> {
        match outcome {
            Recovery::Idle => return None,
            // 登録は期限の中で終わる。書込みは通っているので間隔は延ばさない。
            Recovery::Waiting { in_flight: true } => return Some(self.first),
            _ => self.delay = (self.delay * 2).min(self.max),
        }
        if matches!(outcome, Recovery::Saved | Recovery::Resumed) {
            self.recovered_at = Some(now);
            return None;
        }
        Some(self.delay)
    }
}

/// 起動時の判定（[`super::resume_commands_at_startup`]）の後に始める常駐の処理。
/// DB を触るので `abort` せず、合図で止めて終わりを待つ。
pub(crate) fn spawn_recovery(manager: Arc<CollectorManager>) -> SignalledTask {
    spawn_recovery_every(manager, Backoff::new(FIRST_DELAY, MAX_DELAY))
}

pub(super) fn spawn_recovery_every(
    manager: Arc<CollectorManager>,
    mut backoff: Backoff,
) -> SignalledTask {
    SignalledTask::spawn(move |mut stop| async move {
        let wake = manager.command_state.lock().await.wake.clone();
        loop {
            tokio::select! {
                biased;
                () = stop_requested(&mut stop) => return,
                () = wake.notified() => {}
            }
            let mut delay = Some(backoff.woken(Instant::now()));
            while let Some(wait) = delay {
                if sleep_or_stop(&stop, wait).await {
                    return;
                }
                let outcome = recover_acceptance(&manager).await;
                delay = backoff.after(outcome, Instant::now());
            }
        }
    })
}
