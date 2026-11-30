//! 判断だけの純関数（接続の見張りの状態遷移・無操作での全画面への復帰）。
//! 窓・時計・OS に触れないので、表で試験できる。

use std::time::Duration;

/// 窓がいま出している画面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// 起動直後（内蔵の「接続を確認しています」の画面）。
    Initial,
    /// 設定の URL。
    Target,
    /// 内蔵の「接続できません」の画面。
    Offline,
}

/// 見張りの状態。`fails` は連続した失敗の数（成功で 0 に戻る）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchState {
    pub shown: Shown,
    pub fails: u32,
}

impl WatchState {
    pub const fn initial() -> Self {
        Self {
            shown: Shown::Initial,
            fails: 0,
        }
    }
}

/// 窓へ行うこと。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// 何もしない。
    None,
    /// 「接続できません」の画面へ切り替える。
    ShowOffline,
    /// 「接続できません」の画面の「最後に試した時刻」だけを更新する（再読み込みしない）。
    UpdateOffline,
    /// 設定の URL へ戻す（操作は要らない）。
    ShowTarget,
}

/// 連続でこの回数失敗したら「接続できません」にする（1 回だけの失敗で画面を
/// 切り替えない）。
pub const OFFLINE_AFTER: u32 = 2;

/// 到達の確認 1 回分の結果から、次の状態と窓の動作を決める。
///
/// - 成功 → 設定の URL を出していなければ出す（Offline・Initial から）。
/// - 失敗 → 連続 `threshold` 回で Offline へ。Offline の間は時刻だけ更新。
///   `threshold` が 0 のときは 1 として扱う。
pub fn decide(state: WatchState, ok: bool, threshold: u32) -> (WatchState, Action) {
    let threshold = threshold.max(1);
    if ok {
        let next = WatchState {
            shown: Shown::Target,
            fails: 0,
        };
        let action = if state.shown == Shown::Target {
            Action::None
        } else {
            Action::ShowTarget
        };
        return (next, action);
    }
    let fails = state.fails.saturating_add(1);
    match state.shown {
        Shown::Offline => (WatchState { fails, ..state }, Action::UpdateOffline),
        Shown::Target | Shown::Initial if fails >= threshold => (
            WatchState {
                shown: Shown::Offline,
                fails,
            },
            Action::ShowOffline,
        ),
        _ => (WatchState { fails, ..state }, Action::None),
    }
}

/// `decide` の結果を窓へ適用し、**切り替えの要求が通ったときだけ**表示の状態を進める。
///
/// `apply` は動作を窓へ行い、成功なら true を返す。`ShowOffline`・`ShowTarget` の
/// 要求が失敗したら、表示（`shown`）は今のまま据え置き、連続失敗の数だけ進める。
/// これで次の周期に同じ切り替えをもう一度試す（失敗を挟んでも、サーバーが戻れば
/// 内蔵の画面が残らない）。`None`・`UpdateOffline` は結果に関わらず `decide` の次の状態。
///
/// 「通った」は切り替えの要求（`navigate`）の成功で、ページの表示の成功ではない
/// （WebView2 での確かめは実機の受入の項目）。
pub fn step(
    state: WatchState,
    ok: bool,
    threshold: u32,
    apply: impl FnOnce(Action) -> bool,
) -> WatchState {
    let (next, action) = decide(state, ok, threshold);
    match action {
        Action::ShowOffline | Action::ShowTarget => {
            if apply(action) {
                next
            } else {
                WatchState {
                    shown: state.shown,
                    fails: next.fails,
                }
            }
        }
        Action::None | Action::UpdateOffline => {
            let _ = apply(action);
            next
        }
    }
}

/// 全画面でない間に、無操作が `timeout` を超えたら全画面へ戻す。
/// `timeout` が `None`（戻さない）・無操作を測れない（`idle` が `None`）・既に
/// 全画面のときは戻さない。ちょうど `timeout` は「超えた」に含める（以上）。
pub fn should_return_to_fullscreen(
    is_fullscreen: bool,
    idle: Option<Duration>,
    timeout: Option<Duration>,
) -> bool {
    if is_fullscreen {
        return false;
    }
    match (idle, timeout) {
        (Some(idle), Some(timeout)) => idle >= timeout,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(shown: Shown, fails: u32) -> WatchState {
        WatchState { shown, fails }
    }

    #[test]
    fn decide_table() {
        use Action::*;
        use Shown::*;
        // (開始の状態, 結果ok, しきい値, 次の状態, 動作)
        let cases = [
            (st(Initial, 0), true, 2, st(Target, 0), ShowTarget),
            (st(Initial, 0), false, 2, st(Initial, 1), None),
            (st(Initial, 1), false, 2, st(Offline, 2), ShowOffline),
            (st(Target, 0), true, 2, st(Target, 0), None),
            // 1 回だけの失敗ではばたつかない。
            (st(Target, 0), false, 2, st(Target, 1), None),
            // 失敗の後の成功で連続の数が戻る。
            (st(Target, 1), true, 2, st(Target, 0), None),
            (st(Target, 1), false, 2, st(Offline, 2), ShowOffline),
            (st(Target, 0), false, 1, st(Offline, 1), ShowOffline),
            // しきい値 0 は 1 扱い。
            (st(Target, 0), false, 0, st(Offline, 1), ShowOffline),
            (st(Offline, 2), false, 2, st(Offline, 3), UpdateOffline),
            (st(Offline, 5), true, 2, st(Target, 0), ShowTarget),
            // 数え上げは溢れない。
            (
                st(Offline, u32::MAX),
                false,
                2,
                st(Offline, u32::MAX),
                UpdateOffline,
            ),
        ];
        for (from, ok, th, next, action) in cases {
            assert_eq!(decide(from, ok, th), (next, action), "{from:?} ok={ok}");
        }
    }

    #[test]
    fn flap_sequence_recovers_without_extra_switch() {
        // 応答なし→応答→応答なし→応答なし→応答 の流れ。
        let mut s = WatchState::initial();
        let mut actions = Vec::new();
        for ok in [true, false, true, false, false, true] {
            let (n, a) = decide(s, ok, OFFLINE_AFTER);
            s = n;
            actions.push(a);
        }
        assert_eq!(
            actions,
            vec![
                Action::ShowTarget,
                Action::None,
                Action::None,
                Action::None,
                Action::ShowOffline,
                Action::ShowTarget
            ]
        );
    }

    #[test]
    fn fullscreen_return_table() {
        let s = Duration::from_secs;
        let cases = [
            // (全画面, 無操作, 設定, 戻すか)
            (true, Some(s(999)), Some(s(300)), false),
            (false, Some(s(299)), Some(s(300)), false),
            (false, Some(s(300)), Some(s(300)), true),
            (false, Some(s(301)), Some(s(300)), true),
            (false, Some(s(9999)), None, false),
            (false, None, Some(s(300)), false),
            (false, None, None, false),
        ];
        for (fs, idle, timeout, want) in cases {
            assert_eq!(
                should_return_to_fullscreen(fs, idle, timeout),
                want,
                "fs={fs} idle={idle:?} timeout={timeout:?}"
            );
        }
    }

    #[test]
    fn step_retries_switch_after_failed_request() {
        use Shown::*;
        // Offline -> 成功 -> ShowTarget が失敗 -> 状態は Offline のまま。
        let s = step(st(Offline, 3), true, 2, |a| {
            assert_eq!(a, Action::ShowTarget);
            false
        });
        assert_eq!(s, st(Offline, 0));
        // 次の成功でもう一度 ShowTarget。成功で Target。
        let mut called = None;
        let s = step(s, true, 2, |a| {
            called = Some(a);
            true
        });
        assert_eq!(called, Some(Action::ShowTarget));
        assert_eq!(s, st(Target, 0));
    }

    #[test]
    fn step_retries_offline_after_failed_request() {
        use Shown::*;
        // Target（失敗 1 回済み）-> 失敗 -> ShowOffline が失敗 -> Target のまま。
        let s = step(st(Target, 1), false, 2, |a| {
            assert_eq!(a, Action::ShowOffline);
            false
        });
        assert_eq!(s, st(Target, 2));
        // 次の失敗でもう一度 ShowOffline。成功で Offline。
        let mut called = None;
        let s = step(s, false, 2, |a| {
            called = Some(a);
            true
        });
        assert_eq!(called, Some(Action::ShowOffline));
        assert_eq!(s.shown, Offline);
    }

    #[test]
    fn step_none_and_update_offline_ignore_apply_failure() {
        use Shown::*;
        assert_eq!(step(st(Target, 0), true, 2, |_| false), st(Target, 0));
        assert_eq!(step(st(Target, 0), false, 2, |_| false), st(Target, 1));
        assert_eq!(step(st(Offline, 2), false, 2, |_| false), st(Offline, 3));
    }
}
