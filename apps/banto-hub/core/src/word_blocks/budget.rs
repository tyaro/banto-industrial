//! 同じ接続の全定義で 1 件。HTTP 呼出し元の中断後も Broker が保持する
//! Reservation の最後の写しが落ちるまで、次の要求を通さない。
use super::{Error, Resolved, WordTiming};
use crate::{
    controller::CollectionController, hub::CollectorManager, write_audit::WriteAuditService,
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::time::Instant;

#[derive(Default)]
struct Slot {
    occupied: bool,
    released: Option<Instant>,
}

#[derive(Clone, Default)]
pub(crate) struct WordSlots(Arc<Mutex<HashMap<i64, Slot>>>);

struct Lease {
    slots: WordSlots,
    id: i64,
    previous: Option<Instant>,
    used: AtomicBool,
}

fn busy() -> Error {
    Error::Invalid("通常の収集・生存信号のための余裕がありません".into())
}

impl WordSlots {
    fn acquire(&self, id: i64) -> Result<Arc<Lease>, Error> {
        let mut slots = self.0.lock().map_err(|_| Error::Storage)?;
        let slot = slots.entry(id).or_default();
        if slot.occupied {
            return Err(busy());
        }
        slot.occupied = true;
        Ok(Arc::new(Lease {
            slots: self.clone(),
            id,
            previous: slot.released,
            used: AtomicBool::new(false),
        }))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Ok(mut slots) = self.slots.0.lock() else {
            return;
        };
        let slot = slots.entry(self.id).or_default();
        slot.occupied = false;
        if self.used.load(Ordering::Acquire) {
            slot.released = Some(Instant::now())
        }
    }
}

#[derive(Clone)]
pub(crate) struct Reservation {
    manager: Arc<CollectorManager>,
    controller: Option<Arc<CollectionController>>,
    audit: WriteAuditService,
    block: Resolved,
    lease: Arc<Lease>,
    epoch: u64,
    deadline: Instant,
}

fn ms(n: u32) -> Duration {
    Duration::from_millis(u64::from(n))
}

fn cutoff(
    last: Instant,
    interval: u32,
    t: WordTiming,
    previous: Option<Instant>,
) -> Result<Instant, Error> {
    if previous.is_some_and(|used| last <= used) {
        return Err(busy());
    }
    let allowance = interval
        .min(t.deadline_ms)
        .checked_sub(t.reserve_ms)
        .ok_or_else(busy)?;
    Ok(last + ms(allowance))
}

// 受信からの許容間隔とタスクの次回予定の早い方を守る。前回だけ遅れた場合も
// 次回の採取は元の位相で実行されるので、遅れた分を転送に使うことはできない。
fn collection_cutoff(
    (received, next_fire): (Instant, Instant),
    interval: u32,
    timing: WordTiming,
    previous: Option<Instant>,
) -> Result<Instant, Error> {
    let scheduled = next_fire
        .checked_sub(ms(timing.reserve_ms))
        .ok_or_else(busy)?;
    Ok(scheduled.min(cutoff(received, interval, timing, previous)?))
}

fn fits(
    now: Instant,
    deadline: Instant,
    timing: Option<WordTiming>,
    steps: u32,
) -> Result<(), Error> {
    let step = timing.map_or(0, |t| t.step_ms);
    let cost = ms(step.checked_mul(steps).ok_or_else(busy)?);
    if steps == 0 || now >= deadline || now + cost > deadline {
        return Err(busy());
    }
    Ok(())
}

pub(crate) async fn reserve(
    manager: &Arc<CollectorManager>,
    controller: Option<&Arc<CollectionController>>,
    audit: &WriteAuditService,
    block: &Resolved,
    steps: u32,
) -> Result<Reservation, Error> {
    reserve_until(manager, controller, audit, block, steps, Instant::now()).await
}

pub(crate) async fn reserve_until(
    manager: &Arc<CollectorManager>,
    controller: Option<&Arc<CollectionController>>,
    audit: &WriteAuditService,
    block: &Resolved,
    steps: u32,
    wait_until: Instant,
) -> Result<Reservation, Error> {
    let started = Instant::now();
    let lease = manager.word_slots.acquire(block.connection_id)?;
    let window = ms(block
        .block
        .timing
        .map_or(60_000, |t| t.deadline_ms.saturating_sub(t.reserve_ms)));
    let mut reservation = Reservation {
        manager: manager.clone(),
        controller: controller.cloned(),
        audit: audit.clone(),
        block: block.clone(),
        lease,
        epoch: manager.write_target_epoch(),
        // 次の周期を待つ時間も、接続を予約できる総時間に含める。
        deadline: (started + ms(60_000)).min(wait_until.max(started) + window),
    };
    reservation.deadline = reservation.available(steps, wait_until).await?;
    reservation.deadline = reservation.deadline.min(Instant::now() + window);
    if Instant::now() >= wait_until + ms(100) {
        return Err(busy());
    }
    Ok(reservation)
}

impl Reservation {
    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(crate) async fn check(&self, remaining_steps: u32) -> Result<(), Error> {
        self.available(remaining_steps, Instant::now()).await?;
        self.lease.used.store(true, Ordering::Release);
        Ok(())
    }

    async fn available(&self, steps: u32, wait_until: Instant) -> Result<Instant, Error> {
        let manager = &self.manager;
        let pool = manager.pool();
        let id = self.block.connection_id;
        super::recheck(&pool, &self.block).await?;
        let period = super::period_ms(&pool, id).await?;
        let (catalog, _) = manager.catalog_with_revision();
        let mut fastest = None;
        let mut sources = Vec::new();
        // 期限や設定の不備は次の採取でも改善しない。待機前に必ず検査する。
        // banto-collect と同じく文字列は周期採取しない。
        for tag in catalog.iter().filter(|tag| {
            tag.enabled && tag.ids.0 == id && tag.data_type != banto_tags::STRING_DATA_TYPE
        }) {
            let timing = self.block.block.timing.ok_or_else(busy)?;
            let interval = u32::try_from(tag.period_ms).map_err(|_| Error::Conflict)?;
            fastest = Some(fastest.map_or(interval, |n: u32| n.min(interval)));
            let now = Instant::now();
            fits(
                now,
                cutoff(now, interval, timing, None)?,
                Some(timing),
                steps,
            )?;
            let target = if tag.heartbeat {
                Some(
                    crate::write_path::heartbeat_current_target(
                        manager,
                        self.controller.as_deref(),
                        tag.ids.2,
                    )
                    .await
                    .ok_or(Error::Conflict)?,
                )
            } else {
                None
            };
            sources.push((tag, interval, timing, target));
        }
        if period != fastest {
            return Err(busy());
        }
        // 同じ予約のままメモリ上の成功時刻だけを再確認する。DB と Broker は保持しない。
        // 実行直前・各分割では check から再度 DB と送信先を照合し、そこでは待たない。
        let ready = || -> Result<Instant, Error> {
            let current = manager.current_values();
            let mut deadline = self.deadline;
            for (tag, interval, timing, target) in &sources {
                let (observed, next_fire) = current
                    .as_ref()
                    .and_then(|cache| cache.collection_window(&tag.tag_key, *interval))
                    .ok_or_else(busy)?;
                deadline = deadline.min(collection_cutoff(
                    (observed.into(), next_fire.into()),
                    *interval,
                    *timing,
                    self.lease.previous,
                )?);
                if let Some(target) = target {
                    let sampled = Instant::now();
                    let snapshot = self
                        .audit
                        .heartbeats()
                        .snapshot_for(tag.ids.2, Some(target));
                    if snapshot.consecutive_failures != 0 {
                        return Err(busy());
                    }
                    let age = Duration::try_from_secs_f64(
                        snapshot.seconds_since_last_ok.ok_or_else(busy)?,
                    )
                    .map_err(|_| busy())?;
                    let success = sampled.checked_sub(age).ok_or_else(busy)?;
                    deadline = deadline.min(cutoff(
                        success,
                        timing.deadline_ms,
                        *timing,
                        self.lease.previous,
                    )?);
                }
            }
            fits(Instant::now(), deadline, self.block.block.timing, steps)?;
            Ok(deadline)
        };
        loop {
            if manager.write_target_epoch() != self.epoch {
                return Err(Error::Conflict);
            }
            let result = ready();
            if result.is_ok() || sources.is_empty() || Instant::now() >= wait_until {
                return result;
            }
            tokio::time::sleep_until((Instant::now() + ms(15)).min(wait_until)).await;
            if Instant::now() >= wait_until {
                return Err(busy());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TIMING: WordTiming = WordTiming {
        deadline_ms: 1000,
        reserve_ms: 100,
        step_ms: 40,
    };

    #[test]
    fn delayed_poll_does_not_move_next_collection_deadline() {
        let phase = Instant::now();
        let received = phase + ms(320);
        let scheduled = phase + ms(500);
        assert!(fits(
            received,
            cutoff(received, 500, TIMING, None).unwrap(),
            Some(TIMING),
            5
        )
        .is_ok());
        let deadline = collection_cutoff((received, scheduled), 500, TIMING, None).unwrap();
        assert_eq!(deadline, phase + ms(400));
        assert!(fits(received, deadline, Some(TIMING), 2).is_ok());
        assert!(fits(received, deadline, Some(TIMING), 5).is_err());
        assert!(fits(scheduled, deadline, Some(TIMING), 1).is_err());
    }

    #[test]
    fn budget_keeps_reserve_and_checks_remaining_frames() {
        let start = Instant::now();
        let deadline = cutoff(start, 500, TIMING, None).unwrap();
        assert_eq!(deadline, start + ms(400));
        assert_eq!(cutoff(start, 2000, TIMING, None).unwrap(), start + ms(900));
        assert!(cutoff(start, 50, TIMING, None).is_err());
        assert!(fits(start, deadline, Some(TIMING), 10).is_ok());
        assert!(fits(start + ms(1), deadline, Some(TIMING), 10).is_err());
        assert!(fits(start + ms(360), deadline, Some(TIMING), 1).is_ok());
        assert!(fits(start + ms(361), deadline, Some(TIMING), 1).is_err());
    }

    #[test]
    fn broker_keeps_slot_after_caller_drops_and_next_request_needs_new_progress() {
        let slots = WordSlots::default();
        let caller = slots.acquire(1).unwrap();
        let broker = caller.clone();
        drop(caller);
        assert!(slots.acquire(1).is_err());
        assert!(slots.acquire(2).is_ok());
        let old = Instant::now();
        broker.used.store(true, Ordering::Release);
        drop(broker);
        let next = slots.acquire(1).unwrap();
        assert!(cutoff(old, 500, TIMING, next.previous).is_err());
        assert!(cutoff(next.previous.unwrap() + ms(1), 500, TIMING, next.previous).is_ok());
    }
}
