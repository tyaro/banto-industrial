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
//! - **書込み先の世代**（§6.1、PR #1524 のレビュー P2）: 状態は書いたときの書込み先
//!   （[`HeartbeatTargetId`]: #1280 の管理 UI と同じ識別子と送り先の種類、それに
//!   `crate::hub::CollectorManager::write_target_epoch` の世代）にひも付ける。世代は catalog の
//!   commit・運転の適用・モードの選び直しのたびに**その場で**進むので、設定を A → B → A と
//!   戻しても（識別子のハッシュは A に戻る）世代は違い、前の A の状態は見えない。
//!   書込みは**始めたとき**の世代を持ち（`crate::write_path::execute_write` の入口で読む）、
//!   結果を入れるとき、状態の世代より古ければ何もしない（節目も回数も動かさない。古い世代で
//!   始まった書込みが、切り替えの後の状態を書き換えない）。新しい世代か違う識別子なら、同じ
//!   ロックの中で状態を空にして新しい世代を始め、次の成功を `reason=first`・
//!   `target_changed: true` の節目にする。読むとき（[`HeartbeatRegistry::snapshot_for`]）は今の
//!   書込み先・今の世代と同じ状態だけを返す（シミュレータで書いた成功を、実機に戻した後に
//!   実機の成功として見せない）。世代は向き先が変わらない設定の変更（別のタグの編集）や
//!   収集の再開始でも進むので、そのときも状態は空から始まり直す（安全側）。上限の窓は
//!   書込み先・世代によらずタグごと。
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

/// 生存信号の状態をひも付ける書込み先（このモジュールの doc「書込み先の世代」）。
/// `key` は #1280 の書込み先の識別子（`crate::write_target::target_identifier`。接続の行・
/// タグの行・送り先の種類・全部シミュレーションの運転から作る）、`kind` は送り先の種類
/// （`plc` / `simulator`、internal タグは `None`）、`generation` は書込み先の世代
/// （`crate::hub::CollectorManager::write_target_epoch`。書込みなら始めたときの値）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatTargetId {
    pub kind: Option<&'static str>,
    pub key: String,
    pub generation: u64,
}

/// 成功で監査の行を残すときの理由（§4.1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeartbeatMilestone {
    /// Hub の起動後（または書込み先・世代が変わった後）、そのタグの最初の成功。
    /// `target_changed` は前の状態を捨てて始めた世代の最初の成功か（監査の `detail` の
    /// `target_changed: true`）。
    First { target_changed: bool },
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
            HeartbeatMilestone::First { .. } => "first".to_string(),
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
    /// 専用の上限の窓（枠を取った時刻）。書込み先が変わっても続ける。
    window: VecDeque<Instant>,
    /// 下の状態がどの書込み先・世代のものか（まだ書かれていなければ `None`）。
    target: Option<HeartbeatTargetId>,
    /// 書込み先が変わって状態を空にした後、まだ成功が無い（次の成功に `target_changed`）。
    target_changed: bool,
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
    /// 状態がどの送り先のものか（`plc` / `simulator`。今の書込み先の種類と同じ）。
    pub target: Option<&'static str>,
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
    /// `current_generation` は結果を入れる時点の今の世代。`target.generation` がそれか状態の
    /// 世代より古ければ（切り替えの前に始まった書込み）何もせずに `None`（行も残さない）。
    pub fn record_success(
        &self,
        tag_id: i64,
        target: &HeartbeatTargetId,
        current_generation: u64,
        writer: HeartbeatWriter,
        value: Option<f64>,
    ) -> Option<HeartbeatMilestone> {
        let now = self.clock.now();
        let at = now_rfc3339();
        let mut slots = self.lock();
        let slot = slots.entry(tag_id).or_default();
        if !slot.admit(target, current_generation) {
            return None;
        }
        let milestone = if slot.first_ok_at.is_none() {
            Some(HeartbeatMilestone::First {
                target_changed: slot.target_changed,
            })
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
        slot.target_changed = false;
        milestone
    }

    /// 書込みの失敗・不確かを状態に入れる（監査の行は必ず残す、§4.1）。`target.generation` が
    /// 今の世代か状態の世代より古ければ状態は変えない（実際に失敗した書込みなので、行は呼び手が残す）。
    pub fn record_failure(
        &self,
        tag_id: i64,
        target: &HeartbeatTargetId,
        current_generation: u64,
        result: &str,
        detail: Option<String>,
    ) {
        let at = now_rfc3339();
        let mut slots = self.lock();
        let slot = slots.entry(tag_id).or_default();
        if !slot.admit(target, current_generation) {
            return;
        }
        slot.last_failure = Some(HeartbeatFailure {
            at,
            result: result.to_string(),
            detail,
        });
        slot.consecutive_failures += 1;
    }

    /// タグの状態のうち、今の書込み先 `current`（識別子と世代）と同じもの（`GET /api/heartbeats`）。
    /// まだ書かれていない、または書込み先が変わってからまだ書かれていなければ、空の状態に
    /// 今の送り先の種類だけを入れて返す。`current` が分からなければ（`None`）空の状態。
    pub fn snapshot_for(
        &self,
        tag_id: i64,
        current: Option<&HeartbeatTargetId>,
    ) -> HeartbeatSnapshot {
        let empty = HeartbeatSnapshot {
            target: current.and_then(|current| current.kind),
            ..HeartbeatSnapshot::default()
        };
        let Some(current) = current else {
            return empty;
        };
        let now = self.clock.now();
        let slots = self.lock();
        match slots.get(&tag_id) {
            Some(slot) if slot.target.as_ref() == Some(current) => slot.snapshot(now),
            _ => empty,
        }
    }

    /// タグの状態を書込み先によらずに返す（試験用。まだ書かれていなければ空の状態）。
    pub fn snapshot(&self, tag_id: i64) -> HeartbeatSnapshot {
        let now = self.clock.now();
        let slots = self.lock();
        slots
            .get(&tag_id)
            .map(|slot| slot.snapshot(now))
            .unwrap_or_default()
    }
}

impl TagSlot {
    /// 書込みの結果を入れてよいか。`target` の世代が今の世代 `current_generation` か状態の
    /// 世代より古ければ `false`（何も変えない）。書込み先か世代が前の状態と違えば、状態を空にして新しい世代を始め（窓は
    /// 残す）、`true`。前の状態があったときだけ `target_changed` を立てる（起動後の最初の
    /// 書込みは変化ではない）。
    fn admit(&mut self, target: &HeartbeatTargetId, current_generation: u64) -> bool {
        if target.generation < current_generation {
            return false;
        }
        if let Some(current) = &self.target {
            if target.generation < current.generation {
                return false;
            }
            if current == target {
                return true;
            }
        }
        let had_state = self.target.is_some();
        let window = std::mem::take(&mut self.window);
        *self = TagSlot {
            window,
            target: Some(target.clone()),
            target_changed: had_state,
            ..TagSlot::default()
        };
        true
    }

    fn snapshot(&self, now: Instant) -> HeartbeatSnapshot {
        let slot = self;
        HeartbeatSnapshot {
            target: slot.target.as_ref().and_then(|target| target.kind),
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

    fn target(kind: &'static str, key: &str) -> HeartbeatTargetId {
        target_in(kind, key, 0)
    }

    fn target_in(kind: &'static str, key: &str, generation: u64) -> HeartbeatTargetId {
        HeartbeatTargetId {
            kind: Some(kind),
            key: key.to_string(),
            generation,
        }
    }

    fn plc() -> HeartbeatTargetId {
        target("plc", "a")
    }

    /// 書込み先が変わったら状態を空にして新しい世代を始め、次の成功は `first` と
    /// `target_changed`。読むときは今の書込み先と同じ世代だけを返す。窓は続く。
    #[test]
    fn heartbeat_state_is_bound_to_the_write_target() {
        let clock = Arc::new(ManualClock::default());
        let reg = HeartbeatRegistry::with_clock(clock.clone());
        let sim = target("simulator", "b");
        assert!(reg.try_reserve(1));
        reg.record_success(1, &sim, 0, writer(1), Some(1.0));
        reg.record_failure(1, &sim, 0, "failed", None);
        assert_eq!(reg.snapshot_for(1, Some(&sim)).ok_count, 1);
        assert_eq!(reg.snapshot_for(1, Some(&sim)).target, Some("simulator"));
        // 実機に戻した(まだ書いていない): 前の世代を見せない。
        let empty = reg.snapshot_for(1, Some(&plc()));
        assert_eq!(empty.target, Some("plc"));
        assert_eq!((empty.last_ok_at, empty.ok_count), (None, 0));
        assert_eq!(empty.consecutive_failures, 0);
        assert_eq!(reg.snapshot_for(1, None), HeartbeatSnapshot::default());
        // 窓は書込み先によらない。
        assert!(reg.try_reserve(1));
        assert!(!reg.try_reserve(1));
        // 実機への最初の失敗で世代が変わり、次の成功が first + target_changed。
        reg.record_failure(1, &plc(), 0, "failed", None);
        let snap = reg.snapshot_for(1, Some(&plc()));
        assert_eq!((snap.ok_count, snap.consecutive_failures), (0, 1));
        assert!(snap.writer.is_none());
        assert_eq!(
            reg.record_success(1, &plc(), 0, writer(2), Some(2.0)),
            Some(HeartbeatMilestone::First {
                target_changed: true
            })
        );
        assert_eq!(reg.record_success(1, &plc(), 0, writer(2), Some(3.0)), None);
        let snap = reg.snapshot_for(1, Some(&plc()));
        assert_eq!((snap.ok_count, snap.last_value), (2, Some(3.0)));
        assert_eq!(snap.target, Some("plc"));
        assert_eq!(reg.snapshot_for(1, Some(&sim)).ok_count, 0);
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
            reg.record_success(1, &plc(), 0, writer(1), Some(1.0)),
            Some(HeartbeatMilestone::First {
                target_changed: false
            })
        );
        assert_eq!(reg.record_success(1, &plc(), 0, writer(1), Some(2.0)), None);
        reg.record_failure(1, &plc(), 0, "failed", Some("x".into()));
        let m = reg
            .record_success(1, &plc(), 0, writer(1), Some(3.0))
            .unwrap();
        assert_eq!(m.reason(), "recovered");
        let m = reg
            .record_success(1, &plc(), 0, writer(2), Some(4.0))
            .unwrap();
        assert_eq!(m.reason(), "writer_changed");
        reg.record_failure(1, &plc(), 0, "uncertain", None);
        let m = reg
            .record_success(1, &plc(), 0, writer(1), Some(5.0))
            .unwrap();
        assert_eq!(m.reason(), "recovered,writer_changed");
        let snap = reg.snapshot(1);
        assert_eq!(snap.ok_count, 5);
        assert_eq!(snap.consecutive_failures, 0);
        assert_eq!(snap.last_value, Some(5.0));
        assert_eq!(snap.last_failure.unwrap().result, "uncertain");
        assert_eq!(reg.snapshot(9), HeartbeatSnapshot::default());
    }

    /// PR #1524 のレビュー P2: 世代が進んだら(識別子が同じ A に戻っても)前の状態は見せず、
    /// 次の結果で空から始める。古い世代で始まった書込みの結果は、成功も失敗も状態を動かさない。
    #[test]
    fn heartbeat_generation_bump_clears_and_stale_results_are_ignored() {
        let reg = HeartbeatRegistry::new();
        let a0 = target_in("plc", "a", 0);
        assert!(reg.try_reserve(1));
        reg.record_success(1, &a0, 0, writer(1), Some(1.0));
        assert_eq!(reg.snapshot_for(1, Some(&a0)).ok_count, 1);
        // A -> B -> A と切り替えて(世代 2)、まだ書いていない: 空。
        let a2 = target_in("plc", "a", 2);
        let empty = reg.snapshot_for(1, Some(&a2));
        assert_eq!((empty.last_ok_at, empty.ok_count), (None, 0));
        assert_eq!(empty.target, Some("plc"));
        // 世代 2 の最初の成功は first + target_changed。
        assert_eq!(
            reg.record_success(1, &a2, 2, writer(1), Some(2.0)),
            Some(HeartbeatMilestone::First {
                target_changed: true
            })
        );
        // 切り替えの前(世代 0・1)に始まった書込みの結果は何もしない。
        assert_eq!(reg.record_success(1, &a0, 2, writer(9), Some(9.0)), None);
        reg.record_failure(1, &target_in("simulator", "b", 1), 2, "failed", None);
        let snap = reg.snapshot_for(1, Some(&a2));
        assert_eq!((snap.ok_count, snap.last_value), (1, Some(2.0)));
        assert_eq!(snap.consecutive_failures, 0);
        assert!(snap.last_failure.is_none());
        assert_eq!(snap.writer.unwrap().api_key_id, 1);
        assert_eq!(reg.snapshot_for(1, Some(&a0)).ok_count, 0);
        // 状態がまだ古い世代でも、今の世代より古い書込みの結果は入れない。
        let reg2 = HeartbeatRegistry::new();
        reg2.record_success(1, &a0, 0, writer(1), Some(1.0));
        assert_eq!(reg2.record_success(1, &a0, 1, writer(1), Some(5.0)), None);
        reg2.record_failure(1, &a0, 1, "failed", None);
        let old = reg2.snapshot(1);
        assert_eq!((old.ok_count, old.last_value), (1, Some(1.0)));
        assert_eq!(old.consecutive_failures, 0);
        assert!(reg2
            .snapshot_for(1, Some(&target_in("plc", "a", 1)))
            .last_ok_at
            .is_none());
    }
}
