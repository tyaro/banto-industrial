//! 生存信号の書込みの上限と状態（#1502 段 1b、docs/hub/hub-heartbeat-write-design.md §4〜§6）。
//!
//! 利用側のアプリは PLC との受け渡しの生存監視のために、決まったタグへ 1 秒ごとに書く。
//! タグの `write_kind` が `heartbeat` のとき、API キーの単発の書込み
//! （`crate::write_path::execute_write`）はこのモジュールの 2 つを使う:
//!
//! - **専用の上限**（§5）: タグごとに 1 秒の窓で 2 回まで。通常の窓
//!   （`crate::write_rate`、タグごと 10 回・全体 30 回）には数えない。
//!   **確かめと枠の確保は 1 つのロックの中で行う**（[`HeartbeatRegistry::try_reserve`]）。
//!   通常の上限の「peek → ロックを放す → 別のロックで record」の形を使うと、同時に来た
//!   要求が同じ空き枠を見て上限を超えて書込みへ進むため。取った枠は、後の関門で断っても
//!   返さない（1 秒の窓なのですぐ空く）。
//! - **状態**（§6.1）: タグごとの最後の成功・回数・最後の失敗など。Hub のメモリだけに持ち、
//!   再起動で空に戻る。監査の行を残すかどうか（最初の成功・回復・書き手の変化・失敗、§4.1）は
//!   状態の更新と**同じロックの中で**決める（[`HeartbeatRegistry::record_success`]・
//!   [`HeartbeatRegistry::record_failure`]）ので、同時に来た 2 つの成功が両方とも
//!   「最初」を名乗ることは無い。監査の行の書込み（DB）はロックの外で呼び手が行う。
//!
//! ロックは `std::sync::Mutex` 1 つで、中で `await` しない（短い区間だけ握る）。
//!
//! ## 時計
//!
//! 窓と `secondsSinceLastOk` は単調な時計（[`HeartbeatClock`]、既定は `Instant::now`）で測る。
//! 試験は [`HeartbeatRegistry::with_clock`] で差し替え、実時間を待たずに「1 秒ごとに 60 回」を
//! 組める。`firstOkAt` などの表示用の時刻は壁時計（UTC の RFC 3339）。
//!
//! 置き場所: 状態は書込み監査の代わりに持つものなので、`crate::write_audit::WriteAuditService`
//! が `Arc` で 1 つ持つ（REST・gRPC・MCP が同じ `WriteAuditService` の複製を共有しているので、
//! 新しい共有の配線を足さずに口をまたいで 1 つになる）。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use utoipa::ToSchema;

/// 生存信号の上限の窓（§5、固定）。
pub const HEARTBEAT_WINDOW: Duration = Duration::from_secs(1);
/// 窓の中で許す回数（§5、固定。1 秒周期の書込みに揺らぎがあっても当たらない幅）。
pub const HEARTBEAT_MAX_PER_WINDOW: usize = 2;

/// 単調な時計（試験で差し替える）。
pub trait HeartbeatClock: Send + Sync {
    fn now(&self) -> Instant;
}

/// 既定の時計（`Instant::now`）。
struct SystemClock;

impl HeartbeatClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// 書き手（最後に成功した API キー）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatWriter {
    pub api_key_id: i64,
    pub name: String,
    pub prefix: String,
}

/// 最後の失敗（§6.1 の `lastFailure`）。
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatFailure {
    /// 失敗した時刻（UTC の RFC 3339）。
    pub at: String,
    /// 監査の `result` と同じ語（`failed` か `uncertain`）。
    pub result: String,
    /// 監査の行の `detail` と同じ文（無ければ `null`）。
    pub detail: Option<String>,
}

/// 成功で監査の行を残すときの理由（§4.1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeartbeatMilestone {
    /// Hub の起動後、そのタグの最初の成功。
    First,
    /// 失敗の後の最初の成功（`recovered`）、前の成功と違う API キーからの成功
    /// （`writer_changed`、前のキー）のどちらか、または両方。
    Changed {
        recovered: bool,
        previous_writer: Option<HeartbeatWriter>,
    },
}

impl HeartbeatMilestone {
    /// 監査の `detail` の `reason`（両方なら `recovered,writer_changed`）。
    pub fn reason(&self) -> String {
        match self {
            HeartbeatMilestone::First => "first".to_string(),
            HeartbeatMilestone::Changed {
                recovered,
                previous_writer,
            } => {
                let mut parts = Vec::new();
                if *recovered {
                    parts.push("recovered");
                }
                if previous_writer.is_some() {
                    parts.push("writer_changed");
                }
                parts.join(",")
            }
        }
    }
}

/// タグごとの状態（窓と §6.1 の中身）。
#[derive(Default)]
struct TagSlot {
    /// 専用の上限の窓（枠を取った時刻）。
    window: VecDeque<Instant>,
    writer: Option<HeartbeatWriter>,
    first_ok_at: Option<String>,
    last_ok_at: Option<String>,
    last_ok_instant: Option<Instant>,
    ok_count: u64,
    last_value: Option<f64>,
    last_failure: Option<HeartbeatFailure>,
    consecutive_failures: u64,
}

/// `GET /api/heartbeats` の 1 行の状態部分（[`HeartbeatRegistry::snapshot`]）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeartbeatSnapshot {
    pub writer: Option<HeartbeatWriter>,
    pub first_ok_at: Option<String>,
    pub last_ok_at: Option<String>,
    pub ok_count: u64,
    pub last_value: Option<f64>,
    pub last_failure: Option<HeartbeatFailure>,
    pub consecutive_failures: u64,
    /// 最後の成功からの経過の秒数（単調な時計。成功が無ければ `None`）。
    pub seconds_since_last_ok: Option<f64>,
}

/// 生存信号の上限と状態（このモジュールの doc）。
pub struct HeartbeatRegistry {
    slots: Mutex<HashMap<i64, TagSlot>>,
    clock: Arc<dyn HeartbeatClock>,
}

impl Default for HeartbeatRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

impl HeartbeatRegistry {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    /// 時計を差し替えて作る（試験用）。
    pub fn with_clock(clock: Arc<dyn HeartbeatClock>) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            clock,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, TagSlot>> {
        // 中で panic する処理は無いが、毒されても状態は壊れない(数と時刻だけ)ので続ける。
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 関門 6（§5）: 1 秒の窓の中の回数を確かめ、空いていればその場で枠を取って `true`。
    /// 空いていなければ何も取らずに `false`（呼び手は 429・`trip`・`rate_limit_tripped`）。
    /// 確かめと確保は 1 つのロックの中。
    pub fn try_reserve(&self, tag_id: i64) -> bool {
        let now = self.clock.now();
        let mut slots = self.lock();
        let window = &mut slots.entry(tag_id).or_default().window;
        while let Some(&front) = window.front() {
            if now.saturating_duration_since(front) >= HEARTBEAT_WINDOW {
                window.pop_front();
            } else {
                break;
            }
        }
        if window.len() >= HEARTBEAT_MAX_PER_WINDOW {
            return false;
        }
        window.push_back(now);
        true
    }

    /// 書込みの成功を状態に入れ、監査の行を残すなら理由を返す（§4.1、同じロックの中で決める）。
    pub fn record_success(
        &self,
        tag_id: i64,
        writer: HeartbeatWriter,
        value: Option<f64>,
    ) -> Option<HeartbeatMilestone> {
        let now = self.clock.now();
        let at = now_rfc3339();
        let mut slots = self.lock();
        let slot = slots.entry(tag_id).or_default();
        let milestone = if slot.first_ok_at.is_none() {
            Some(HeartbeatMilestone::First)
        } else {
            let recovered = slot.consecutive_failures > 0;
            let previous_writer = slot
                .writer
                .as_ref()
                .filter(|prev| prev.api_key_id != writer.api_key_id)
                .cloned();
            (recovered || previous_writer.is_some()).then_some(HeartbeatMilestone::Changed {
                recovered,
                previous_writer,
            })
        };
        if slot.first_ok_at.is_none() {
            slot.first_ok_at = Some(at.clone());
        }
        slot.last_ok_at = Some(at);
        slot.last_ok_instant = Some(now);
        slot.ok_count += 1;
        slot.last_value = value;
        slot.writer = Some(writer);
        slot.consecutive_failures = 0;
        milestone
    }

    /// 書込みの失敗・不確かを状態に入れる（監査の行は必ず残す、§4.1）。
    pub fn record_failure(&self, tag_id: i64, result: &str, detail: Option<String>) {
        let at = now_rfc3339();
        let mut slots = self.lock();
        let slot = slots.entry(tag_id).or_default();
        slot.last_failure = Some(HeartbeatFailure {
            at,
            result: result.to_string(),
            detail,
        });
        slot.consecutive_failures += 1;
    }

    /// タグの今の状態（まだ書かれていなければ既定の空の状態）。
    pub fn snapshot(&self, tag_id: i64) -> HeartbeatSnapshot {
        let now = self.clock.now();
        let slots = self.lock();
        let Some(slot) = slots.get(&tag_id) else {
            return HeartbeatSnapshot::default();
        };
        HeartbeatSnapshot {
            writer: slot.writer.clone(),
            first_ok_at: slot.first_ok_at.clone(),
            last_ok_at: slot.last_ok_at.clone(),
            ok_count: slot.ok_count,
            last_value: slot.last_value,
            last_failure: slot.last_failure.clone(),
            consecutive_failures: slot.consecutive_failures,
            seconds_since_last_ok: slot
                .last_ok_instant
                .map(|at| now.saturating_duration_since(at).as_secs_f64()),
        }
    }
}

/// 試験用の手で進める時計。
#[cfg(test)]
pub struct ManualClock {
    now: Mutex<Instant>,
}

#[cfg(test)]
impl Default for ManualClock {
    fn default() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }
}

#[cfg(test)]
impl ManualClock {
    pub fn advance(&self, by: Duration) {
        let mut now = self.now.lock().unwrap();
        *now += by;
    }
}

#[cfg(test)]
impl HeartbeatClock for ManualClock {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writer(id: i64) -> HeartbeatWriter {
        HeartbeatWriter {
            api_key_id: id,
            name: format!("k{id}"),
            prefix: format!("bh_{id}"),
        }
    }

    #[test]
    fn heartbeat_window_allows_two_per_second_and_slides() {
        let clock = Arc::new(ManualClock::default());
        let reg = HeartbeatRegistry::with_clock(clock.clone());
        assert!(reg.try_reserve(1));
        assert!(reg.try_reserve(1));
        assert!(!reg.try_reserve(1), "3rd within 1 s is refused");
        assert!(reg.try_reserve(2), "other tags are independent");
        clock.advance(Duration::from_millis(999));
        assert!(!reg.try_reserve(1));
        clock.advance(Duration::from_millis(1));
        assert!(reg.try_reserve(1), "exactly 1 s old slots age out");
    }

    #[test]
    fn heartbeat_milestones_first_recovered_writer_changed() {
        let reg = HeartbeatRegistry::new();
        assert_eq!(
            reg.record_success(1, writer(1), Some(1.0)),
            Some(HeartbeatMilestone::First)
        );
        assert_eq!(reg.record_success(1, writer(1), Some(2.0)), None);
        reg.record_failure(1, "failed", Some("x".into()));
        let m = reg.record_success(1, writer(1), Some(3.0)).unwrap();
        assert_eq!(m.reason(), "recovered");
        let m = reg.record_success(1, writer(2), Some(4.0)).unwrap();
        assert_eq!(m.reason(), "writer_changed");
        reg.record_failure(1, "uncertain", None);
        let m = reg.record_success(1, writer(1), Some(5.0)).unwrap();
        assert_eq!(m.reason(), "recovered,writer_changed");
        let snap = reg.snapshot(1);
        assert_eq!(snap.ok_count, 5);
        assert_eq!(snap.consecutive_failures, 0);
        assert_eq!(snap.last_value, Some(5.0));
        assert_eq!(snap.last_failure.unwrap().result, "uncertain");
        assert_eq!(reg.snapshot(9), HeartbeatSnapshot::default());
    }
}
