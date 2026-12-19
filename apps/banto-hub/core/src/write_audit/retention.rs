//! 書込み監査（`hub_write_audit`）の保持（#1546、2026-12-17 オーナー決定）。
//!
//! 既定は 90 日・2,000,000 行（`crate::settings::WriteAuditRetention`）。日数と行数は独立した
//! 2 軸で、先に当たったほうで消す。`audit_log` の保持とは別の設定で、種類（ok・failed・手動など）
//! による差は付けない。VACUUM はしないので、消してもファイルは縮まない（空いた領域は再利用される）。
//!
//! ## 剪定の作り
//!
//! - **専用の 1 時間周期のタスク**（[`spawn`]）。`audit_log` の 24 時間のループとは別で、起動時の
//!   1 回目もこのタスクの中で行う（Hub の起動を待たせない）。
//! - **1,000 行ずつ、1 文ごとに自動コミット**で消し、文の間に [`BATCH_PAUSE`] を置く。書込みは
//!   「監査行の挿入 → PLC」の順なので、剪定が書込みロックを長く持つと実際の書込みが待つ。
//! - **結果待ちの行を消さない**。`insert_pending` の暫定行は `result = 'failed'` で、本当の失敗と
//!   区別できない。時計は飛びうるので `ts` ではなく **id の境界（guard）**で守る: 剪定は
//!   `id <= guard` の行だけを対象にし、guard は「1 つ前の回（約 1 時間前）に観測した `MAX(id)`」。
//!   起動直後の初回は、Hub がこのプロセスで書込みを受け付け始める前に読んだ `MAX(id)`
//!   （前のプロセスの行なので結果待ちは無い。`HubRuntime::start` が `WriteAuditService::new` の
//!   直後、複製を渡す前に読む）。このため、結果待ちのために保持の上限を最大で 2 回分（約 2 時間）ほど超えうる。
//!   `MAX(id)` を読めない回は、剪定せずログに出して次の回へ回す。
//! - **`change_seq` が最大の行は必ず残す**。0112・0115 のトリガは `MAX(change_seq) + 1` で番号を
//!   振るので、最大の行を消すと番号が巻き戻り、`GET /api/log-feed` の続きの位置が新しい行を
//!   取りこぼす。除外は DELETE の外側ではなく**行を選ぶ副問い合わせの中**に入れる（外側だと、
//!   残る行だけの束で 0 行になって早く止まる）。
//! - 日数の軸は `idx_hub_write_audit_ts` を、行数の軸は主キーの範囲を使う。行数は「新しい順に N 行を
//!   残す境界の id」を回の初めに 1 回だけ引き、`COUNT(*)` を束ごとに走らせない。
//! - **止め方は合図**（[`RetentionTask`]、実体は `crate::background_task::SignalledTask`）。
//!   `abort` はしない（DB を触る背景タスク。sqlx が接続を
//!   開く途中で future を落とすと、その接続が pool の外で生き残る）。合図は周期の待ち・DB 操作と
//!   操作の間・束の間の休みで見る。DB 操作の future は途中で落とさず、走っている 1 文は終わるまで待つ。
//!   止まったときは、それまでに消した行数を普通に返す。
//! - **設定を変えたら、古い設定ではもう消さない**。回の初めに読んだ保存値（2 軸を 1 つの SELECT で
//!   読む）が今も同じことを、DELETE 文の中で確かめる。保存の成功より後の文は 0 行になり、その回は
//!   終わる。新しい設定での剪定は次の回。
//! - 失敗はログに 1 行出して次の回へ（Hub は止めない）。設定を読めない回は消さない。
//!   消した行が 0 より多い回は 1 行ログに出す。
//!
//! ## 時計が未来へ飛んだとき（日数の軸だけ）
//!
//! 時計が急に進むと、期限内の行まで日数の軸で消える。最後に正常と見た時刻（`trusted_at`）を
//! `settings`（[`PruneClockRecord`]）に残し、そこから動いていた時間と許容（プロセスの最初の判定は
//! 止まっていた時間が分からないので [`TOLERANCE_AFTER_START`]、一度正常と見た後は
//! [`TOLERANCE_WHILE_RUNNING`]）を超えて進んでいたら、日数の軸を保留する（[`judge_clock`]）。
//! 行数の軸は時計を使わないので、保留中も動く。
//!
//! - 時計が範囲に戻れば次の回から再開する。戻らなくても、保留のまま [`ACCEPT_AFTER`] 動き続けたら
//!   今の時刻を受け入れる（7 日より長く止めていた Hub や、正しい時刻への前進でも、いずれ動く）。
//!   時計が狂ったままなら、ここで期限内の行も消える。管理者の確認を待つ形にはしない
//!   （2026-12-17 オーナー決定）。
//!   動いていた時間は回ごとに保存し、再起動をまたいで積む。
//! - 記録が無い（更新後の初回・壊れている）ときは、起点の guard 以下で最新の行の `ts` を起点にする。
//! - 判定の結果は DELETE より前に保存する。記録を読めない・保存できない回は日数の軸を見送る。
//! - 期限は判定に使った時刻から回の初めに 1 回だけ計算し、回の途中で時計が動いても変わらない。

use std::sync::Arc;
use std::time::{Duration, Instant};

use banto_core::BantoError;
use banto_tstore::Clock;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use super::WriteAuditService;
use crate::background_task::{next_tick_or_stop, sleep_or_stop, SignalledTask};
use crate::hub_log::{log_err_line, log_line};
use crate::settings::{
    SettingsService, StoredWriteAuditRetention, WriteAuditRetention, KEY_WRITE_AUDIT_PRUNE_CLOCK,
    KEY_WRITE_AUDIT_RETENTION_DAYS, KEY_WRITE_AUDIT_RETENTION_ROWS, MAX_WRITE_AUDIT_RETENTION_DAYS,
    MAX_WRITE_AUDIT_RETENTION_ROWS,
};

/// 剪定の周期。
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// 1 文で消す行数。
pub const BATCH_ROWS: i64 = 1_000;
/// 束の間の休み（書込みの挿入が割り込めるように）。
pub const BATCH_PAUSE: Duration = Duration::from_millis(20);

/// 時計の進みの許容（プロセスの最初の判定から、一度正常と見るまで）。
pub const TOLERANCE_AFTER_START: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// 時計の進みの許容（同じプロセスで一度正常と見た後）。
pub const TOLERANCE_WHILE_RUNNING: Duration = Duration::from_secs(10 * 60);
/// 保留のままこの時間だけ動き続けたら、今の時刻を受け入れる。
pub const ACCEPT_AFTER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// 未完了の範囲書込みは削除防止トリガで束全体が失敗するため、両軸とも候補から外す。
/// 同じく `change_seq` が最大の行も残す。
/// `sqlx::query` は静的な文字列だけを受けるので、`concat!` で組むためのマクロにしている。
macro_rules! deletable_rows {
    () => {
        "word_pending = 0 AND id <> COALESCE((SELECT id FROM hub_write_audit ORDER BY change_seq DESC LIMIT 1), -1)"
    };
}

/// 束の行数（`?3`）。保持設定の 2 つの保存値（キー `?4`・`?6`）が、回の初めに読んだ値（`?5`・`?7`、
/// 未設定は NULL なので `IS` で比べる）から変わっていれば 0 行。`WHERE` ではなく `LIMIT` に置くのは、
/// 変わっていたときに、書込みロックを持ったまま対象の範囲を最後まで走査させないため。
macro_rules! limit_if_setting_unchanged {
    () => {
        " LIMIT CASE WHEN (SELECT value FROM settings WHERE key = ?4) IS ?5 \
         AND (SELECT value FROM settings WHERE key = ?6) IS ?7 THEN ?3 ELSE 0 END)"
    };
}

/// 行数の軸: `?1` = 残す側で最も古い id（これより小さい id が溢れ）、`?2` = guard。
/// 主キーの順に選ぶ（先頭から束が満ちるので、消す行が無いときも走査が短い）。
const DELETE_OVERFLOW_BY_ROWS: &str = concat!(
    "DELETE FROM hub_write_audit WHERE id IN (",
    "SELECT id FROM hub_write_audit WHERE id < ?1 AND id <= ?2 AND ",
    deletable_rows!(),
    " ORDER BY id",
    limit_if_setting_unchanged!()
);

/// 日数の軸: `?1` = 期限（`ts` と同じ UTC の `YYYY-MM-DD HH:MM:SS`）、`?2` = guard。
/// `ts` の索引（`idx_hub_write_audit_ts`）の順に選ぶ。
const DELETE_EXPIRED_BY_DAYS: &str = concat!(
    "DELETE FROM hub_write_audit WHERE id IN (",
    "SELECT id FROM hub_write_audit WHERE ts < ?1 AND id <= ?2 AND ",
    deletable_rows!(),
    " ORDER BY ts",
    limit_if_setting_unchanged!()
);

impl WriteAuditService {
    /// `hub_write_audit` の最大の `id`（行が無ければ `None`）。剪定の guard の元になる。
    pub async fn max_id(&self) -> Result<Option<i64>, BantoError> {
        sqlx::query_scalar("SELECT MAX(id) FROM hub_write_audit")
            .fetch_one(&self.pool)
            .await
            .map_err(banto_storage::storage_error)
    }

    /// 保持の設定（2 軸を 1 つの SELECT で読む）。
    pub async fn retention(&self) -> Result<WriteAuditRetention, BantoError> {
        Ok(StoredWriteAuditRetention::read(&self.pool).await?.config())
    }

    /// `id <= guard` で `ts` を読める行のうち、最も新しい行の `ts`（UTC 秒）。
    async fn newest_ts_up_to(&self, guard: i64) -> Result<Option<i64>, BantoError> {
        sqlx::query_scalar(
            "SELECT CAST(strftime('%s', ts) AS INTEGER) FROM hub_write_audit \
             WHERE id <= ? AND strftime('%s', ts) IS NOT NULL ORDER BY id DESC LIMIT 1",
        )
        .bind(guard)
        .fetch_optional(&self.pool)
        .await
        .map_err(banto_storage::storage_error)
    }

    /// 試験用: 保存済みの設定とは別に、軸を直に渡して今の時刻で剪定する。
    #[cfg(test)]
    pub(crate) async fn prune_retention(
        &self,
        days: Option<i64>,
        rows: Option<i64>,
        guard: i64,
    ) -> Result<u64, BantoError> {
        let plan = PrunePlan {
            stored: StoredWriteAuditRetention::read(&self.pool).await?,
            cutoff: cutoff_text(banto_tstore::SystemClock.now_ms().div_euclid(1_000), days),
            rows,
        };
        self.prune(&plan, guard, None).await
    }

    /// `plan` に従って、`id <= guard` の行だけを消す。消した行数を返す。`change_seq` が最大の行は、
    /// guard 以下でも消さない。`rows` が `None`・0 以下・範囲外（[`MAX_WRITE_AUDIT_RETENTION_ROWS`]
    /// を超える）なら行数の軸は無制限として扱う（消さない側に倒す）。
    ///
    /// 止める合図は DB 操作と操作の間と束の間の休みで見て、走っている 1 文は途中で落とさない。
    /// 止まったとき・途中で設定が変わったときは、それまでに消した行数を返す。
    async fn prune(
        &self,
        plan: &PrunePlan,
        guard: i64,
        stop: Option<&watch::Receiver<bool>>,
    ) -> Result<u64, BantoError> {
        let rows = plan
            .rows
            .filter(|r| (1..=MAX_WRITE_AUDIT_RETENTION_ROWS).contains(r));
        let mut deleted = 0u64;

        // 行数の軸: 新しい順に N 行目の id が、残す側の最も古い id。それより小さい id を消す。
        if let Some(rows) = rows {
            if is_stopped(stop) {
                return Ok(deleted);
            }
            let keep_from: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM hub_write_audit ORDER BY id DESC LIMIT 1 OFFSET ?",
            )
            .bind(rows - 1)
            .fetch_optional(&self.pool)
            .await
            .map_err(banto_storage::storage_error)?;
            if let Some(keep_from) = keep_from {
                deleted += self
                    .delete_batches(Axis::Rows { keep_from }, &plan.stored, guard, stop)
                    .await?;
            }
        }
        if let Some(cutoff) = &plan.cutoff {
            deleted += self
                .delete_batches(Axis::Days { cutoff }, &plan.stored, guard, stop)
                .await?;
        }
        Ok(deleted)
    }

    /// 軸の条件に合う行（`id <= guard`、`change_seq` 最大の行を除く）を、[`BATCH_ROWS`] 行ずつ
    /// 1 文（自動コミット）で消す。束が満たなければ終わり（保持設定が `stored` から変わったときも、
    /// 0 行になって終わる）。
    async fn delete_batches(
        &self,
        axis: Axis<'_>,
        stored: &StoredWriteAuditRetention,
        guard: i64,
        stop: Option<&watch::Receiver<bool>>,
    ) -> Result<u64, BantoError> {
        let sql = match &axis {
            Axis::Rows { .. } => DELETE_OVERFLOW_BY_ROWS,
            Axis::Days { .. } => DELETE_EXPIRED_BY_DAYS,
        };
        let mut total = 0u64;
        loop {
            if is_stopped(stop) {
                return Ok(total);
            }
            let query = sqlx::query(sql);
            let query = match &axis {
                Axis::Rows { keep_from } => query.bind(*keep_from),
                Axis::Days { cutoff } => query.bind(*cutoff),
            };
            let result = query
                .bind(guard)
                .bind(BATCH_ROWS)
                .bind(KEY_WRITE_AUDIT_RETENTION_DAYS)
                .bind(stored.days.as_deref())
                .bind(KEY_WRITE_AUDIT_RETENTION_ROWS)
                .bind(stored.rows.as_deref())
                .execute(&self.pool)
                .await
                .map_err(banto_storage::storage_error)?;
            let n = result.rows_affected();
            total += n;
            if n < BATCH_ROWS as u64 {
                return Ok(total);
            }
            if pause_or_stop(stop).await {
                return Ok(total);
            }
        }
    }
}

/// 止める合図が出ているか（合図を渡されていなければ `false`）。
fn is_stopped(stop: Option<&watch::Receiver<bool>>) -> bool {
    stop.is_some_and(|rx| *rx.borrow())
}

/// 束の間の休み。合図で切り上げる（止まったなら `true`）。
async fn pause_or_stop(stop: Option<&watch::Receiver<bool>>) -> bool {
    let Some(rx) = stop else {
        tokio::time::sleep(BATCH_PAUSE).await;
        return false;
    };
    sleep_or_stop(rx, BATCH_PAUSE).await
}

/// 1 回の剪定の内容。回の初めに決め、途中で変えない。
struct PrunePlan {
    /// 回の初めに読んだ保持設定の保存値。
    stored: StoredWriteAuditRetention,
    /// 日数の軸の期限（[`cutoff_text`]）。`None` なら日数の軸は動かさない。
    cutoff: Option<String>,
    /// 行数の軸。
    rows: Option<i64>,
}

/// 日数の軸の期限（`ts` と同じ UTC の `YYYY-MM-DD HH:MM:SS`）。`days` が `None`・0 以下・範囲外
/// （[`MAX_WRITE_AUDIT_RETENTION_DAYS`] を超える）・日付にできないときは `None`（消さない側に倒す）。
fn cutoff_text(now_secs: i64, days: Option<i64>) -> Option<String> {
    let days = days.filter(|d| (1..=MAX_WRITE_AUDIT_RETENTION_DAYS).contains(d))?;
    let cutoff = now_secs.checked_sub(days * 24 * 60 * 60)?;
    let at = chrono::DateTime::from_timestamp(cutoff, 0)?;
    Some(at.format("%Y-%m-%d %H:%M:%S").to_string())
}

/// 剪定の軸。
enum Axis<'a> {
    /// 行数: `id < keep_from` の行が溢れ。
    Rows { keep_from: i64 },
    /// 日数: `cutoff` より古い `ts`。
    Days { cutoff: &'a str },
}

/// `settings` に残す、時計の判定の記録（JSON）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PruneClockRecord {
    /// 最後に正常と見た壁時計（UTC 秒）。
    trusted_at: i64,
    /// 保留に入ってから Hub が動いていた時間の累計（秒）。保留でなければ 0。
    held_secs: i64,
}

impl PruneClockRecord {
    /// 読めない JSON・負の値は「記録が無い」と同じ。
    fn parse(raw: &str) -> Option<Self> {
        serde_json::from_str::<Self>(raw)
            .ok()
            .filter(|r| r.trusted_at >= 0 && r.held_secs >= 0)
    }
}

/// 時計の判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClockVerdict {
    /// 正常（時計が戻ったときも含む。残す側に倒れるので消しすぎない）。
    Normal,
    /// 急な前進のまま [`ACCEPT_AFTER`] 動き続けたので、今の時刻を受け入れる。
    Accepted,
    /// 急な前進。日数の軸を保留する。
    Hold,
}

/// 時計の判定（純関数）。`running` は `trusted_at` を記録してから動いていた時間、`held` は保留に
/// 入ってから動いていた時間、`seen_normal` はこのプロセスで一度正常と見たか。
fn judge_clock(
    now: i64,
    trusted_at: i64,
    running: Duration,
    held: Duration,
    seen_normal: bool,
) -> ClockVerdict {
    let tolerance = if seen_normal {
        TOLERANCE_WHILE_RUNNING
    } else {
        TOLERANCE_AFTER_START
    };
    let limit = trusted_at
        .saturating_add(secs_i64(running))
        .saturating_add(secs_i64(tolerance));
    if now <= limit {
        ClockVerdict::Normal
    } else if held >= ACCEPT_AFTER {
        ClockVerdict::Accepted
    } else {
        ClockVerdict::Hold
    }
}

fn secs_i64(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

/// 時計の判定の、プロセスの中の状態。保存できた回だけ進める。
#[derive(Clone, Copy, Debug)]
struct ClockState {
    trusted_at: i64,
    /// `trusted_at` を記録してから動いていた時間（読み込んだ直後は、記録の `held_secs`）。
    running: Duration,
    held: Duration,
    /// このプロセスで保留に入っているか。
    holding: bool,
    seen_normal: bool,
    /// この状態にした時の [`Uptime`]。
    checked_at: Duration,
}

impl ClockState {
    fn load(record: PruneClockRecord, uptime: Duration) -> Self {
        let held = Duration::from_secs(record.held_secs.unsigned_abs());
        Self {
            trusted_at: record.trusted_at,
            running: held,
            held,
            holding: false,
            seen_normal: false,
            checked_at: uptime,
        }
    }

    /// 今の時刻で判定し、次の状態を返す。
    fn step(self, now: i64, uptime: Duration) -> (ClockVerdict, Self) {
        let delta = uptime.saturating_sub(self.checked_at);
        let running = self.running.saturating_add(delta);
        let held = if self.holding {
            self.held.saturating_add(delta)
        } else {
            self.held
        };
        let verdict = judge_clock(now, self.trusted_at, running, held, self.seen_normal);
        let next = match verdict {
            ClockVerdict::Normal | ClockVerdict::Accepted => Self {
                trusted_at: now,
                running: Duration::ZERO,
                held: Duration::ZERO,
                holding: false,
                seen_normal: true,
                checked_at: uptime,
            },
            ClockVerdict::Hold => Self {
                running,
                held,
                holding: true,
                checked_at: uptime,
                ..self
            },
        };
        (verdict, next)
    }

    fn record(&self) -> PruneClockRecord {
        PruneClockRecord {
            trusted_at: self.trusted_at,
            held_secs: secs_i64(self.held),
        }
    }
}

/// 単調な経過時間（起点は任意）。壁時計の変更の影響を受けない。
type Uptime = Box<dyn Fn() -> Duration + Send + Sync>;

/// 周期ごとの剪定の状態（guard の持ち回り）。
pub struct RetentionPruner {
    service: WriteAuditService,
    settings: SettingsService,
    /// 今回の剪定で使える guard（前の回に観測した `MAX(id)`）。まだ観測が無ければ `None`
    /// （行が無かったときも `None`: 消す行が無い）。
    guard: Guard,
    /// 最初に観測できた guard。時計の記録が無いときの起点の行を選ぶ。
    first_guard: Guard,
    clock: Arc<dyn Clock>,
    uptime: Uptime,
    /// 時計の判定の状態（記録をまだ読めていなければ `None`）。
    clock_state: Option<ClockState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guard {
    /// まだ観測できていない（読めなかった）。この回は剪定しない。
    Unknown,
    /// 観測した（行が無ければ `None`）。
    Known(Option<i64>),
}

impl RetentionPruner {
    /// `initial_guard`: Hub がこのプロセスで書込みを受け付け始める前に読んだ `MAX(id)`
    /// （読めなかったら `Err`）。
    pub fn new(
        service: WriteAuditService,
        settings: SettingsService,
        initial_guard: Result<Option<i64>, BantoError>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let guard = match initial_guard {
            Ok(max) => Guard::Known(max),
            Err(err) => {
                log_err_line(&format!(
                    "banto-hub: 書込み監査の剪定の起点（最大の id）を読めませんでした。最初の回は剪定しません: {err}"
                ));
                Guard::Unknown
            }
        };
        let started = Instant::now();
        Self {
            service,
            settings,
            guard,
            first_guard: guard,
            clock,
            uptime: Box::new(move || started.elapsed()),
            clock_state: None,
        }
    }

    /// 時計を判定して結果を保存する。日数の軸を動かしてよければ、期限の計算に使う今の時刻
    /// （UTC 秒）を返す。保留・記録を読めない・保存できないときは `None`。
    async fn trusted_now(&mut self, stop: Option<&watch::Receiver<bool>>) -> Option<i64> {
        let now = self.clock.now_ms().div_euclid(1_000).max(0);
        let uptime = (self.uptime)();
        let state = match self.clock_state {
            Some(state) => state,
            None => match self.load_clock_state(now, uptime).await {
                Ok(state) => state?,
                Err(err) => {
                    log_err_line(&format!(
                        "banto-hub: 書込み監査の剪定の時刻の記録を読めなかったので、この回は日数での剪定を見送ります: {err}"
                    ));
                    return None;
                }
            },
        };
        if is_stopped(stop) {
            return None;
        }
        let (verdict, next) = state.step(now, uptime);
        let saved = match serde_json::to_string(&next.record()) {
            Ok(json) => self.settings.set(KEY_WRITE_AUDIT_PRUNE_CLOCK, &json).await,
            Err(err) => Err(BantoError::Other(err.to_string())),
        };
        if let Err(err) = saved {
            log_err_line(&format!(
                "banto-hub: 書込み監査の剪定の時刻の記録を保存できなかったので、この回は日数での剪定を見送ります: {err}"
            ));
            return None;
        }
        self.clock_state = Some(next);
        match verdict {
            ClockVerdict::Normal => Some(now),
            ClockVerdict::Accepted => {
                log_line(&format!(
                    "banto-hub: 時計が進んだまま {} 日動き続けたので、今の時刻（{}）を正しいとみなし、書込み監査の日数での剪定を再開します",
                    ACCEPT_AFTER.as_secs() / (24 * 60 * 60),
                    crate::lan_tls::utc_text(now),
                ));
                Some(now)
            }
            ClockVerdict::Hold => {
                if !state.holding {
                    log_err_line(&format!(
                        "banto-hub: [WARN] 時計が急に進んでいるため、書込み監査の日数での剪定を保留します（最後に正常と見た時刻 {}、今の時刻 {}）。この PC の時計を確かめてください。行数での剪定は続けます",
                        crate::lan_tls::utc_text(state.trusted_at),
                        crate::lan_tls::utc_text(now),
                    ));
                }
                None
            }
        }
    }

    /// 保存済みの記録から状態を作る。記録が無ければ、最初の guard 以下で最新の行の `ts` を起点に
    /// する（行が無ければ今の時刻）。最初の guard がまだ分からなければ `None`。
    async fn load_clock_state(
        &self,
        now: i64,
        uptime: Duration,
    ) -> Result<Option<ClockState>, BantoError> {
        let stored = self.settings.get(KEY_WRITE_AUDIT_PRUNE_CLOCK).await?;
        let record = match stored.as_deref().and_then(PruneClockRecord::parse) {
            Some(record) => record,
            None => {
                let newest = match self.first_guard {
                    Guard::Unknown => return Ok(None),
                    Guard::Known(None) => None,
                    Guard::Known(Some(guard)) => self.service.newest_ts_up_to(guard).await?,
                };
                PruneClockRecord {
                    trusted_at: newest.unwrap_or(now).max(0),
                    held_secs: 0,
                }
            }
        };
        Ok(Some(ClockState::load(record, uptime)))
    }

    /// 1 回分。消した行数を返す（剪定しなかった回は 0）。失敗はログに出して返す。
    pub async fn run_once(&mut self) -> u64 {
        self.run_once_until(None).await
    }

    /// [`Self::run_once`] の、止める合図を見る版（DB 操作と操作の間で見る）。
    pub async fn run_once_until(&mut self, stop: Option<&watch::Receiver<bool>>) -> u64 {
        if is_stopped(stop) {
            return 0;
        }
        // 次の回の guard は、この回の初めの `MAX(id)`。読めなければ guard は進めず、剪定もしない。
        let next = match self.service.max_id().await {
            Ok(max) => max,
            Err(err) => {
                log_err_line(&format!(
                    "banto-hub: 書込み監査の最大の id を読めなかったので、この回の剪定を見送ります: {err}"
                ));
                return 0;
            }
        };
        if is_stopped(stop) {
            return 0;
        }
        // 時計は、剪定する行が無い回も判定する（動いている間の正常な時刻を残しておくため）。
        let trusted_now = self.trusted_now(stop).await;
        if self.first_guard == Guard::Unknown {
            self.first_guard = Guard::Known(next);
        }
        let current = std::mem::replace(&mut self.guard, Guard::Known(next));
        let Guard::Known(guard) = current else {
            return 0;
        };
        let Some(guard) = guard else {
            return 0;
        };
        if is_stopped(stop) {
            return 0;
        }
        let stored = match StoredWriteAuditRetention::read(&self.service.pool).await {
            Ok(stored) => stored,
            Err(err) => {
                log_err_line(&format!(
                    "banto-hub: 書込み監査の保持設定の読み取りに失敗しました: {err}"
                ));
                return 0;
            }
        };
        let config = stored.config();
        let plan = PrunePlan {
            stored,
            cutoff: trusted_now.and_then(|now| cutoff_text(now, config.retention_days)),
            rows: config.retention_rows,
        };
        match self.service.prune(&plan, guard, stop).await {
            Ok(deleted) => {
                if deleted > 0 {
                    log_line(&format!(
                        "banto-hub: 書込み監査の古い行を {deleted} 行削除しました（保持: {} 日・{} 行）",
                        config
                            .retention_days
                            .map_or_else(|| "無制限".to_owned(), |d| d.to_string()),
                        config
                            .retention_rows
                            .map_or_else(|| "無制限".to_owned(), |r| r.to_string()),
                    ));
                }
                deleted
            }
            Err(err) => {
                log_err_line(&format!("banto-hub: 書込み監査の剪定に失敗しました: {err}"));
                0
            }
        }
    }
}

/// 動いている剪定のタスク（[`spawn`]）。止めるのは合図で、`abort` しない
/// （DB を触る背景タスク、docs/implementation-checklist.md §5）。
pub type RetentionTask = SignalledTask;

/// 専用の周期タスク。最初の回は起動直後にこのタスクの中で走る。止めるのは
/// [`RetentionTask`] の合図（`abort` しない）。
pub fn spawn(pruner: RetentionPruner) -> RetentionTask {
    let mut pruner = pruner;
    SignalledTask::spawn(move |mut stop_rx| async move {
        let mut interval = tokio::time::interval(PRUNE_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        while next_tick_or_stop(&mut interval, &mut stop_rx).await {
            pruner.run_once_until(Some(&stop_rx)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrate_memory;
    use crate::db::Db;
    use crate::settings::HubSettingsExt;
    use crate::write_audit::{
        AuditPrincipal, ExternalChannel, WriteAuditAction, WriteAuditResult, WriteAuditRow,
    };
    use sqlx::SqlitePool;
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

    fn row() -> WriteAuditRow {
        WriteAuditRow::new(
            AuditPrincipal::api_key(ExternalChannel::Rest, 1, "key", "bh_x"),
            1,
            "line1.temp",
            WriteAuditAction::Write,
            WriteAuditResult::Ok,
        )
    }

    async fn service() -> (WriteAuditService, SqlitePool) {
        let pool = migrate_memory().await.expect("migrate_memory");
        (WriteAuditService::new(pool.clone()), pool)
    }

    /// 経過時間 `age`（SQLite の修飾子、例 `-100 days`）の `ts` で 1 行入れる。
    async fn insert_aged(svc: &WriteAuditService, age: &str) -> i64 {
        let id = svc.insert_row(&row()).await.unwrap();
        set_age(&svc.pool, id, age).await;
        id
    }

    /// `ts` の更新では `change_seq` は進まない（0112 のトリガは result・detail だけ）。
    async fn set_age(pool: &SqlitePool, id: i64, age: &str) {
        sqlx::query("UPDATE hub_write_audit SET ts = datetime('now', ?) WHERE id = ?")
            .bind(age)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn ids(pool: &SqlitePool) -> Vec<i64> {
        sqlx::query_scalar("SELECT id FROM hub_write_audit ORDER BY id")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn max_change_seq(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COALESCE(MAX(change_seq), 0) FROM hub_write_audit")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn both_axes_skip_pending_word_writes_and_prune_completed_neighbors() {
        for (days, rows) in [(Some(90), None), (None, Some(1))] {
            let (svc, pool) = service().await;
            insert_aged(&svc, "-110 days").await;
            let pending = insert_aged(&svc, "-105 days").await;
            sqlx::query("UPDATE hub_write_audit SET word_pending = 1 WHERE id = ?")
                .bind(pending)
                .execute(&pool)
                .await
                .unwrap();
            insert_aged(&svc, "-100 days").await;
            let latest = svc.insert_row(&row()).await.unwrap();
            assert_eq!(svc.prune_retention(days, rows, latest).await.unwrap(), 2);
            assert_eq!(ids(&pool).await, vec![pending, latest]);
            assert!(sqlx::query("DELETE FROM hub_write_audit WHERE id = ?")
                .bind(pending)
                .execute(&pool)
                .await
                .is_err());
        }
    }

    /// 日数の軸。期限（90 日 = 2,160 時間）の前後 1 時間の行で判定する（「ちょうど」を秒で比べると、行を
    /// 入れた時刻と剪定の時刻のずれで揺れる。「ちょうど」は、時計を差し替えた
    /// `rows_exactly_at_the_cutoff_survive` で見る）。最新の行は `change_seq` 最大で残る。
    #[tokio::test]
    async fn days_axis_deletes_only_rows_older_than_the_cutoff() {
        let (svc, pool) = service().await;
        let old = insert_aged(&svc, "-91 days").await;
        let just_old = insert_aged(&svc, "-2161 hours").await;
        let just_new = insert_aged(&svc, "-2159 hours").await;
        let fresh = insert_aged(&svc, "-1 hour").await;
        let guard = svc.max_id().await.unwrap().unwrap();

        let n = svc.prune_retention(Some(90), None, guard).await.unwrap();
        assert_eq!(n, 2);
        assert_eq!(ids(&pool).await, vec![just_new, fresh]);
        let _ = (old, just_old);
    }

    /// 行数の軸。ちょうど N 行なら消えず、N + 1 行目の 1 行だけが溢れる。
    #[tokio::test]
    async fn rows_axis_keeps_exactly_the_newest_n_rows() {
        let (svc, pool) = service().await;
        let mut all = Vec::new();
        for _ in 0..5 {
            all.push(svc.insert_row(&row()).await.unwrap());
        }
        let guard = svc.max_id().await.unwrap().unwrap();

        assert_eq!(svc.prune_retention(None, Some(5), guard).await.unwrap(), 0);
        assert_eq!(ids(&pool).await, all);
        assert_eq!(svc.prune_retention(None, Some(4), guard).await.unwrap(), 1);
        assert_eq!(ids(&pool).await, all[1..].to_vec());
        assert_eq!(svc.prune_retention(None, Some(1), guard).await.unwrap(), 3);
        assert_eq!(ids(&pool).await, vec![all[4]]);
    }

    /// 両方の軸: 先に当たったほうで消す（和集合）。
    #[tokio::test]
    async fn both_axes_delete_the_union() {
        let (svc, pool) = service().await;
        // 古い 2 行（日数で消える）+ 新しい 6 行（行数 4 で古い 2 行が溢れる）。
        let a = insert_aged(&svc, "-100 days").await;
        let b = insert_aged(&svc, "-100 days").await;
        let mut fresh = Vec::new();
        for _ in 0..6 {
            fresh.push(insert_aged(&svc, "-1 hour").await);
        }
        let guard = svc.max_id().await.unwrap().unwrap();

        let n = svc.prune_retention(Some(90), Some(4), guard).await.unwrap();
        assert_eq!(n, 4);
        assert_eq!(ids(&pool).await, fresh[2..].to_vec());
        let _ = (a, b);
    }

    /// 無制限（`None`・0 以下・範囲外）は何も消さない。範囲外は黙って全部消える結果にしない。
    #[tokio::test]
    async fn unlimited_and_out_of_range_axes_delete_nothing() {
        let (svc, pool) = service().await;
        for _ in 0..3 {
            insert_aged(&svc, "-400 days").await;
        }
        insert_aged(&svc, "-1 hour").await;
        let guard = svc.max_id().await.unwrap().unwrap();

        for (days, rows) in [
            (None, None),
            (Some(0), Some(0)),
            (Some(-1), Some(-1)),
            (Some(i64::MAX), Some(i64::MAX)),
            (Some(MAX_WRITE_AUDIT_RETENTION_DAYS + 1), None),
            (None, Some(MAX_WRITE_AUDIT_RETENTION_ROWS + 1)),
        ] {
            assert_eq!(
                svc.prune_retention(days, rows, guard).await.unwrap(),
                0,
                "{days:?} {rows:?}"
            );
        }
        assert_eq!(ids(&pool).await.len(), 4);
        // 上限ちょうどの日数は有効（400 日前の行は 36,500 日より新しいので残る）。
        assert_eq!(
            svc.prune_retention(Some(MAX_WRITE_AUDIT_RETENTION_DAYS), None, guard)
                .await
                .unwrap(),
            0
        );
    }

    /// 1,000 行を超える量が複数の束で全部消える（日数の軸・行数の軸の両方）。
    #[tokio::test]
    async fn more_than_one_batch_is_deleted_in_full() {
        let (svc, pool) = service().await;
        for modifier in ["-200 days", "-1 hour"] {
            sqlx::query(
                "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 2500) \
                 INSERT INTO hub_write_audit \
                   (ts, channel, api_key_id, tag_id, external_name_snapshot, action, result) \
                 SELECT datetime('now', ?), 'rest', 1, 1, 'x', 'write', 'ok' FROM c",
            )
            .bind(modifier)
            .execute(&pool)
            .await
            .unwrap();
        }
        let guard = svc.max_id().await.unwrap().unwrap();

        // 日数: 古い 2,500 行。新しい 2,500 行は残る。
        assert_eq!(
            svc.prune_retention(Some(90), None, guard).await.unwrap(),
            2500
        );
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 2500);
        // 行数: 2,500 行のうち 100 行を残す。
        assert_eq!(
            svc.prune_retention(None, Some(100), guard).await.unwrap(),
            2400
        );
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 100);
    }

    /// guard より新しい行は、`ts` が古くても消えない。guard の後でも `set_result` は効く。
    #[tokio::test]
    async fn rows_newer_than_the_guard_survive_and_set_result_still_lands() {
        let (svc, pool) = service().await;
        let before = insert_aged(&svc, "-100 days").await;
        let guard = svc.max_id().await.unwrap().unwrap();
        // 結果待ちの暫定行（時計が飛んで `ts` が古く見える）と、その後の行。
        let pending = svc.insert_pending(&row()).await.unwrap();
        set_age(&pool, pending, "-100 days").await;
        let after = insert_aged(&svc, "-100 days").await;
        assert!(pending > guard && after > pending);

        // 日数でも行数でも、guard より新しい行は消えない。
        let n = svc.prune_retention(Some(90), Some(1), guard).await.unwrap();
        // `before` は guard 以下だが `change_seq` 最大の行ではないので消える。
        assert_eq!(n, 1);
        assert_eq!(ids(&pool).await, vec![pending, after]);
        let _ = before;

        svc.set_result(pending, WriteAuditResult::Ok, None)
            .await
            .unwrap();
        let result: String = sqlx::query_scalar("SELECT result FROM hub_write_audit WHERE id = ?")
            .bind(pending)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(result, "ok");
    }

    /// 全行が期限切れでも `change_seq` 最大の行が残り、次の挿入の番号は巻き戻らない。
    #[tokio::test]
    async fn the_row_with_the_max_change_seq_survives_and_numbering_continues() {
        let (svc, pool) = service().await;
        for _ in 0..3 {
            insert_aged(&svc, "-100 days").await;
        }
        let guard = svc.max_id().await.unwrap().unwrap();
        let max_before = max_change_seq(&pool).await;

        let n = svc.prune_retention(Some(90), Some(1), guard).await.unwrap();
        assert_eq!(n, 2);
        assert_eq!(max_change_seq(&pool).await, max_before);

        let next = svc.insert_row(&row()).await.unwrap();
        let next_seq: i64 =
            sqlx::query_scalar("SELECT change_seq FROM hub_write_audit WHERE id = ?")
                .bind(next)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(next_seq, max_before + 1);
    }

    /// 最大の `change_seq` が id の小さい行（後から結果が更新された行）にある場合も、
    /// その行が残る。行数の軸でも日数の軸でも、残りの束の選び方で止まらず全部消える。
    #[tokio::test]
    async fn a_low_id_row_updated_last_is_the_one_kept() {
        let (svc, pool) = service().await;
        let first = svc.insert_pending(&row()).await.unwrap();
        set_age(&pool, first, "-100 days").await;
        for _ in 0..2500 {
            insert_aged(&svc, "-100 days").await;
        }
        // 最初の行の結果が最後に確定する: `change_seq` が全体の最大になる。
        svc.set_result(first, WriteAuditResult::Ok, None)
            .await
            .unwrap();
        let guard = svc.max_id().await.unwrap().unwrap();
        let max_before = max_change_seq(&pool).await;

        let n = svc.prune_retention(Some(90), None, guard).await.unwrap();
        assert_eq!(n, 2500);
        assert_eq!(ids(&pool).await, vec![first]);
        assert_eq!(max_change_seq(&pool).await, max_before);
        let next = svc.insert_row(&row()).await.unwrap();
        let next_seq: i64 =
            sqlx::query_scalar("SELECT change_seq FROM hub_write_audit WHERE id = ?")
                .bind(next)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(next_seq, max_before + 1);
        // 行数の軸: `next` が最大になったので、`first` は溢れとして消える。
        assert_eq!(svc.prune_retention(None, Some(1), next).await.unwrap(), 1);
        assert_eq!(ids(&pool).await, vec![next]);
    }

    /// 剪定と並行した `insert_pending`/`set_result` は失敗しない（実ファイルの SQLite）。書込みは
    /// 剪定が終わるまで続け、剪定の間に進んだことを確かめる。剪定の側は書込みに負けてロックを
    /// 取れないことがある（SQLite のロック待ちは先着順ではなく、遅いディスクでは `busy_timeout` を
    /// 過ぎる。製品では次の回に回す）ので、回数の上限つきでやり直す。
    #[tokio::test]
    async fn concurrent_writes_do_not_fail_during_a_prune() {
        const OLD_ROWS: i64 = 20_000;
        const PRUNE_ATTEMPTS: usize = 5;
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::init_db(dir.path().join("hub.sqlite3"))
            .await
            .expect("init_db");
        let svc = WriteAuditService::new(pool.clone());
        sqlx::query(
            "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < ?) \
             INSERT INTO hub_write_audit \
               (ts, channel, api_key_id, tag_id, external_name_snapshot, action, result) \
             SELECT datetime('now', '-200 days'), 'rest', 1, 1, 'x', 'write', 'ok' FROM c",
        )
        .bind(OLD_ROWS)
        .execute(&pool)
        .await
        .unwrap();
        let guard = svc.max_id().await.unwrap().unwrap();

        let (stop, stopped) = watch::channel(false);
        let (written_tx, mut written) = watch::channel(0i64);
        let writer = {
            let svc = svc.clone();
            tokio::spawn(async move {
                while !*stopped.borrow() {
                    let id = svc.insert_pending(&row()).await.expect("insert_pending");
                    svc.set_result(id, WriteAuditResult::Ok, None)
                        .await
                        .expect("set_result");
                    written_tx.send_modify(|n| *n += 1);
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
        };
        // 1 件書けてから始める（`change_seq` 最大が新しい行に移り、古い行は全部が対象になる）。
        written.wait_for(|n| *n > 0).await.expect("the writer runs");

        let before = *written.borrow();
        let mut last_error = None;
        for _ in 0..PRUNE_ATTEMPTS {
            last_error = match svc.prune_retention(Some(90), None, guard).await {
                Ok(_) => None,
                Err(err) if err.to_string().contains("database is locked") => Some(err),
                Err(err) => panic!("prune: {err}"),
            };
            if last_error.is_none() {
                break;
            }
        }
        let during = *written.borrow() - before;
        stop.send(true).unwrap();
        writer.await.expect("the writes do not fail");
        if let Some(err) = last_error {
            panic!("the prune got no lock in {PRUNE_ATTEMPTS} attempts: {err}");
        }
        assert!(during > 0, "no write finished while the prune was running");

        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, *written.borrow(), "only the new rows are left");
        pool.close().await;
    }

    /// 実際の時計で動く剪定。行はどれも古い `ts` なので、直前まで正常だった記録を置く
    /// （無いと、起点が古い行になって日数の軸が保留になる）。
    async fn pruner(
        svc: &WriteAuditService,
        pool: &SqlitePool,
        initial: Result<Option<i64>, BantoError>,
    ) -> RetentionPruner {
        let clock = Arc::new(banto_tstore::SystemClock);
        save_record(pool, clock.now_ms() / 1_000, 0).await;
        RetentionPruner::new(svc.clone(), settings(pool), initial, clock)
    }

    fn settings(pool: &SqlitePool) -> SettingsService {
        SettingsService::new(Db::Sqlite(pool.clone()))
    }

    async fn save_record(pool: &SqlitePool, trusted_at: i64, held_secs: i64) {
        let record = PruneClockRecord {
            trusted_at,
            held_secs,
        };
        settings(pool)
            .set(
                KEY_WRITE_AUDIT_PRUNE_CLOCK,
                &serde_json::to_string(&record).unwrap(),
            )
            .await
            .unwrap();
    }

    async fn saved_record(pool: &SqlitePool) -> Option<PruneClockRecord> {
        settings(pool)
            .get(KEY_WRITE_AUDIT_PRUNE_CLOCK)
            .await
            .unwrap()
            .as_deref()
            .and_then(PruneClockRecord::parse)
    }

    /// 1 回目は起動前に読んだ guard まで、2 回目は 1 回目の初めの `MAX(id)` まで消す。
    /// 回の間に入った行（結果待ちかもしれない）は、次の回まで消えない。
    #[tokio::test]
    async fn the_pruner_deletes_only_up_to_the_previous_observation() {
        let (svc, pool) = service().await;
        let a = insert_aged(&svc, "-100 days").await;
        let b = insert_aged(&svc, "-100 days").await;
        // `a` までを起動前の観測とする。`b` は起動後の行。
        let mut p = pruner(&svc, &pool, Ok(Some(a))).await;
        // `change_seq` 最大の行（`b`）を外して、guard の働きだけを見る。
        let c = insert_aged(&svc, "-100 days").await;

        assert_eq!(p.run_once().await, 1, "1 回目は a だけ");
        assert_eq!(ids(&pool).await, vec![b, c]);
        // 2 回目の guard は 1 回目の初めの `MAX(id)` = c。c は `change_seq` 最大で残る。
        assert_eq!(p.run_once().await, 1);
        assert_eq!(ids(&pool).await, vec![c]);
    }

    /// 起点を読めなかった最初の回は剪定せず、次の回から剪定する。行が無い起点も剪定しない。
    #[tokio::test]
    async fn the_pruner_skips_the_first_round_when_the_start_could_not_be_read() {
        let (svc, pool) = service().await;
        for _ in 0..3 {
            insert_aged(&svc, "-100 days").await;
        }
        let mut p = pruner(&svc, &pool, Err(BantoError::Other("boom".into()))).await;
        assert_eq!(p.run_once().await, 0);
        assert_eq!(ids(&pool).await.len(), 3);
        assert_eq!(p.run_once().await, 2);

        let (svc, pool) = service().await;
        let mut p = pruner(&svc, &pool, Ok(None)).await;
        insert_aged(&svc, "-100 days").await;
        insert_aged(&svc, "-100 days").await;
        assert_eq!(
            p.run_once().await,
            0,
            "起動前に行が無ければ 1 回目は対象なし"
        );
    }

    /// 設定が無制限なら何も消さない。保存した値に従う。設定を読めない回は消さない
    /// （`settings` の表が無い pool で読み取りが失敗する）。
    #[tokio::test]
    async fn the_pruner_follows_the_saved_setting() {
        let (svc, pool) = service().await;
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        for _ in 0..4 {
            insert_aged(&svc, "-100 days").await;
        }
        settings
            .set_write_audit_retention(&crate::settings::WriteAuditRetention {
                retention_days: None,
                retention_rows: None,
            })
            .await
            .unwrap();
        let guard = svc.max_id().await.unwrap();
        let mut p = pruner(&svc, &pool, Ok(guard)).await;
        assert_eq!(p.run_once().await, 0);

        settings
            .set_write_audit_retention(&crate::settings::WriteAuditRetention {
                retention_days: Some(90),
                retention_rows: None,
            })
            .await
            .unwrap();
        // `max_id` は変わらないので guard は前の回のまま 4 行目まで。最大の `change_seq` は残る。
        assert_eq!(p.run_once().await, 3);

        sqlx::query("DROP TABLE settings")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(p.run_once().await, 0);
    }

    /// 周期の待ちの間に合図すると、すぐ終わる（`Known(None)` の初回は消すものが無い）。
    #[tokio::test]
    async fn a_stop_signal_ends_the_task_while_it_waits_for_the_next_round() {
        let (svc, pool) = service().await;
        let mut task = spawn(pruner(&svc, &pool, Ok(None)).await);
        tokio::task::yield_now().await;
        assert!(task.stop_and_join(Duration::from_secs(10)).await);
    }

    /// 多数の束の途中で合図すると、残りを消し切らずに終わる。停止の後は pool を閉じられ、
    /// 行数はその後変わらない。時間の絶対値では判定しない。
    #[tokio::test]
    async fn a_stop_signal_in_the_middle_of_many_batches_leaves_the_rest() {
        let (svc, pool) = service().await;
        let total: i64 = 60_000;
        sqlx::query(
            "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < ?) \
             INSERT INTO hub_write_audit \
               (ts, channel, api_key_id, tag_id, external_name_snapshot, action, result) \
             SELECT datetime('now', '-200 days'), 'rest', 1, 1, 'x', 'write', 'ok' FROM c",
        )
        .bind(total)
        .execute(&pool)
        .await
        .unwrap();
        SettingsService::new(Db::Sqlite(pool.clone()))
            .set_write_audit_retention(&crate::settings::WriteAuditRetention {
                retention_days: Some(90),
                retention_rows: None,
            })
            .await
            .unwrap();
        let guard = svc.max_id().await;
        let mut task = spawn(pruner(&svc, &pool, guard).await);

        let count = |pool: SqlitePool| async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM hub_write_audit")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        // 少し消えたのを見てから合図する。
        tokio::time::timeout(Duration::from_secs(30), async {
            while count(pool.clone()).await == total {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("deleting should start");
        assert!(task.stop_and_join(Duration::from_secs(30)).await);

        let left = count(pool.clone()).await;
        assert!(left < total, "some rows were deleted");
        assert!(left > 1, "the rest was not deleted ({left} rows left)");
        pool.close().await;
        assert!(pool.is_closed());
    }

    /// 合図を渡した版は、合図が出ていれば何も消さずに 0 を返す（エラーにしない）。
    #[tokio::test]
    async fn prune_with_a_raised_signal_returns_without_deleting() {
        let (svc, pool) = service().await;
        for _ in 0..3 {
            insert_aged(&svc, "-100 days").await;
        }
        let guard = svc.max_id().await.unwrap().unwrap();
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let n = svc
            .prune(
                &PrunePlan {
                    stored: StoredWriteAuditRetention::read(&pool).await.unwrap(),
                    cutoff: Some("9000-01-01 00:00:00".to_owned()),
                    rows: Some(1),
                },
                guard,
                Some(&rx),
            )
            .await
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(ids(&pool).await.len(), 3);
    }

    // --- 設定の変更（束の間）---

    /// 多数の束の途中で設定を保存すると、保存が返った後は古い設定で 1 行も消えない。未設定
    /// （NULL）からの変更と、保存済みの値からの変更の両方。時間の絶対値では判定しない。
    #[tokio::test]
    async fn a_setting_saved_in_the_middle_of_a_round_stops_the_old_policy() {
        for before in [
            None,
            Some(WriteAuditRetention {
                retention_days: Some(90),
                retention_rows: None,
            }),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let pool = crate::db::init_db(dir.path().join("hub.sqlite3"))
                .await
                .expect("init_db");
            let svc = WriteAuditService::new(pool.clone());
            let total: i64 = 60_000;
            insert_many(&pool, total).await;
            if let Some(before) = &before {
                settings(&pool)
                    .set_write_audit_retention(before)
                    .await
                    .unwrap();
            }
            let guard = svc.max_id().await;
            let mut p = pruner(&svc, &pool, guard).await;
            let round = tokio::spawn(async move { p.run_once().await });

            tokio::time::timeout(Duration::from_secs(30), async {
                while count(&pool).await == total {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .expect("deleting should start");
            settings(&pool)
                .set_write_audit_retention(&WriteAuditRetention {
                    retention_days: Some(365),
                    retention_rows: None,
                })
                .await
                .unwrap();
            let at_save = count(&pool).await;
            let deleted = round.await.unwrap();

            assert!(at_save > 1, "the round was still running ({before:?})");
            assert_eq!(count(&pool).await, at_save, "{before:?}");
            assert_eq!(deleted, (total - at_save) as u64, "{before:?}");
            pool.close().await;
        }
    }

    /// 片方の軸の保存値だけが変わっても（未設定 → 設定あり、設定あり → 別の値）、どちらの軸も
    /// 消さない。
    #[tokio::test]
    async fn a_change_of_either_stored_value_stops_both_axes() {
        for key in [
            KEY_WRITE_AUDIT_RETENTION_DAYS,
            KEY_WRITE_AUDIT_RETENTION_ROWS,
        ] {
            let (svc, pool) = service().await;
            for _ in 0..4 {
                insert_aged(&svc, "-100 days").await;
            }
            for value in ["91", "92"] {
                let stored = StoredWriteAuditRetention::read(&pool).await.unwrap();
                settings(&pool).set(key, value).await.unwrap();
                let days = PrunePlan {
                    stored: stored.clone(),
                    cutoff: Some("9000-01-01 00:00:00".to_owned()),
                    rows: None,
                };
                assert_eq!(svc.prune(&days, i64::MAX, None).await.unwrap(), 0);
                let rows = PrunePlan {
                    stored,
                    cutoff: None,
                    rows: Some(1),
                };
                assert_eq!(svc.prune(&rows, i64::MAX, None).await.unwrap(), 0);
            }
            // 今の保存値で読み直せば消える。
            assert_eq!(
                svc.prune_retention(Some(90), None, i64::MAX).await.unwrap(),
                3
            );
        }
    }

    // --- 時計 ---

    const DAY: i64 = 24 * 60 * 60;
    const HOUR: i64 = 60 * 60;
    /// 2026-12-17 00:00:00 UTC。
    const T0: i64 = 1_797_465_600;

    /// 時計を差し替えた Hub。壁時計と単調な経過を別々に進める。
    struct Rig {
        svc: WriteAuditService,
        pool: SqlitePool,
        wall: Arc<banto_tstore::ManualClock>,
        mono: Arc<AtomicU64>,
        pruner: RetentionPruner,
    }

    impl Rig {
        async fn start(now: i64) -> Self {
            let (svc, pool) = service().await;
            Self::start_on(svc, pool, now).await
        }

        async fn start_on(svc: WriteAuditService, pool: SqlitePool, now: i64) -> Self {
            let wall = Arc::new(banto_tstore::ManualClock::new(now * 1_000, 0));
            let mono = Arc::new(AtomicU64::new(0));
            let mut pruner = RetentionPruner::new(
                svc.clone(),
                settings(&pool),
                svc.max_id().await,
                wall.clone(),
            );
            let uptime = mono.clone();
            pruner.uptime = Box::new(move || Duration::from_secs(uptime.load(Ordering::SeqCst)));
            Self {
                svc,
                pool,
                wall,
                mono,
                pruner,
            }
        }

        /// Hub を止めて、壁時計 `now` で起動し直す（単調な経過は 0 から）。
        async fn restart(self, now: i64) -> Self {
            Self::start_on(self.svc, self.pool, now).await
        }

        fn now(&self) -> i64 {
            self.wall.now_ms() / 1_000
        }

        /// `secs` 秒動かす（壁時計と単調な経過の両方が進む）。
        fn run(&self, secs: i64) {
            self.wall.advance_ms(secs * 1_000);
            self.mono.fetch_add(secs as u64, Ordering::SeqCst);
        }

        /// 壁時計だけを動かす。
        fn jump(&self, secs: i64) {
            self.wall.advance_ms(secs * 1_000);
        }

        async fn insert_at(&self, unix: i64) -> i64 {
            let id = self.svc.insert_row(&row()).await.unwrap();
            sqlx::query("UPDATE hub_write_audit SET ts = datetime(?, 'unixepoch') WHERE id = ?")
                .bind(unix)
                .bind(id)
                .execute(&self.pool)
                .await
                .unwrap();
            id
        }

        async fn round(&mut self) -> u64 {
            self.pruner.run_once().await
        }

        async fn set_rows(&self, rows: i64) {
            settings(&self.pool)
                .set_write_audit_retention(&WriteAuditRetention {
                    retention_days: Some(90),
                    retention_rows: Some(rows),
                })
                .await
                .unwrap();
        }
    }

    async fn count(pool: &SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// 200 日前の行を `n` 行入れる。
    async fn insert_many(pool: &SqlitePool, n: i64) {
        sqlx::query(
            "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < ?) \
             INSERT INTO hub_write_audit \
               (ts, channel, api_key_id, tag_id, external_name_snapshot, action, result) \
             SELECT datetime('now', '-200 days'), 'rest', 1, 1, 'x', 'write', 'ok' FROM c",
        )
        .bind(n)
        .execute(pool)
        .await
        .unwrap();
    }

    #[test]
    fn judge_clock_table() {
        use ClockVerdict::{Accepted, Hold, Normal};
        const YEAR: i64 = 365 * DAY;
        const WEEK: i64 = 7 * DAY;
        const MAX: i64 = i64::MAX;
        // (場面, now, trusted_at, running, held, seen_normal, 判定)
        for (name, now, trusted_at, running, held, seen, want) in [
            ("同じ時刻", T0, T0, 0, 0, false, Normal),
            ("戻った", T0 - YEAR, T0, 0, 0, true, Normal),
            ("起動時 7 日", T0 + WEEK, T0, 0, 0, false, Normal),
            ("起動時 7 日超", T0 + WEEK + 1, T0, 0, 0, false, Hold),
            ("稼働中 10 分", T0 + HOUR + 600, T0, HOUR, 0, true, Normal),
            ("稼働中 10 分超", T0 + HOUR + 601, T0, HOUR, 0, true, Hold),
            (
                "保留の累計を足す",
                T0 + 8 * DAY,
                T0,
                DAY,
                DAY,
                false,
                Normal,
            ),
            ("受け入れの手前", T0 + YEAR, T0, WEEK, WEEK - 1, true, Hold),
            ("受け入れ", T0 + YEAR, T0, WEEK, WEEK, true, Accepted),
            ("範囲内なら正常", T0, T0, WEEK, WEEK, true, Normal),
            ("あふれない", MAX, MAX, MAX, 0, false, Normal),
            ("最大の時刻", MAX, 0, 0, 0, false, Hold),
        ] {
            let got = judge_clock(
                now,
                trusted_at,
                Duration::from_secs(running as u64),
                Duration::from_secs(held as u64),
                seen,
            );
            assert_eq!(got, want, "{name}");
        }
    }

    #[test]
    fn a_broken_record_counts_as_missing_and_large_values_do_not_overflow() {
        for raw in [
            "",
            "{",
            "null",
            r#"{"trusted_at":1}"#,
            r#"{"trusted_at":-1,"held_secs":0}"#,
            r#"{"trusted_at":1,"held_secs":-1}"#,
            r#"{"trusted_at":99999999999999999999,"held_secs":0}"#,
        ] {
            assert_eq!(PruneClockRecord::parse(raw), None, "{raw}");
        }
        let raw = format!(r#"{{"trusted_at":{0},"held_secs":{0}}}"#, i64::MAX);
        let state = ClockState::load(PruneClockRecord::parse(&raw).unwrap(), Duration::ZERO);
        let (verdict, next) = state.step(T0, Duration::MAX);
        assert_eq!(verdict, ClockVerdict::Normal);
        assert_eq!(next.trusted_at, T0);
    }

    #[test]
    fn cutoff_text_matches_the_ts_format_and_refuses_bad_input() {
        assert_eq!(
            cutoff_text(T0, Some(90)).as_deref(),
            Some("2026-09-18 00:00:00")
        );
        for (now, days) in [
            (T0, None),
            (T0, Some(0)),
            (T0, Some(MAX_WRITE_AUDIT_RETENTION_DAYS + 1)),
            (i64::MAX, Some(1)),
            (i64::MIN, Some(1)),
        ] {
            assert_eq!(cutoff_text(now, days), None, "{now} {days:?}");
        }
    }

    /// 正常な時計なら期限で消え、正常と見た時刻が残る。期限ちょうどの行は残る（`<`）。
    #[tokio::test]
    async fn rows_exactly_at_the_cutoff_survive() {
        let rig = Rig::start(T0).await;
        rig.insert_at(T0 - 90 * DAY - 1).await;
        let edge = rig.insert_at(T0 - 90 * DAY).await;
        let last = rig.insert_at(T0 - DAY).await;
        let mut rig = rig.restart(T0).await;
        assert_eq!(rig.round().await, 1);
        assert_eq!(ids(&rig.pool).await, vec![edge, last]);
        assert_eq!(
            saved_record(&rig.pool).await,
            Some(PruneClockRecord {
                trusted_at: T0,
                held_secs: 0
            })
        );
    }

    /// 期限は回の初めに決めたまま: 読むたびに 1 年進む時計でも（回の中で 2 回読めば期限内の行が
    /// 消える）、最初に読んだ時刻の期限で消える。
    #[tokio::test]
    async fn the_cutoff_is_fixed_at_the_start_of_a_round() {
        struct Leaping(AtomicI64);
        impl Clock for Leaping {
            fn now_ms(&self) -> i64 {
                self.0.fetch_add(365 * DAY * 1_000, Ordering::SeqCst)
            }
            fn utc_offset_ms(&self) -> i64 {
                0
            }
        }
        let rig = Rig::start(T0).await;
        rig.insert_at(T0 - 100 * DAY).await;
        let kept = rig.insert_at(T0 - DAY).await;
        let last = rig.insert_at(T0 - DAY).await;
        let mut p = RetentionPruner::new(
            rig.svc.clone(),
            settings(&rig.pool),
            rig.svc.max_id().await,
            Arc::new(Leaping(AtomicI64::new(T0 * 1_000))),
        );
        assert_eq!(p.run_once().await, 1);
        assert_eq!(ids(&rig.pool).await, vec![kept, last]);
    }

    /// 起動時に時計が 1 年先なら日数の軸は保留。行数の軸は動く。
    #[tokio::test]
    async fn a_clock_one_year_ahead_at_start_holds_only_the_days_axis() {
        let rig = Rig::start(T0).await;
        for _ in 0..5 {
            rig.insert_at(T0 - DAY).await;
        }
        save_record(&rig.pool, T0, 0).await;
        let mut rig = rig.restart(T0 + 365 * DAY).await;
        assert_eq!(rig.round().await, 0);
        assert_eq!(count(&rig.pool).await, 5);
        assert_eq!(
            saved_record(&rig.pool).await.unwrap().trusted_at,
            T0,
            "保留中は進めない"
        );

        rig.set_rows(3).await;
        rig.run(HOUR);
        assert_eq!(rig.round().await, 2, "行数の軸は動く");
        assert_eq!(count(&rig.pool).await, 3);
    }

    /// 同じプロセスで 1 年先へ飛ぶと保留し、戻ると次の回から再開する。
    #[tokio::test]
    async fn a_jump_while_running_holds_until_the_clock_comes_back() {
        let rig = Rig::start(T0).await;
        let old = rig.insert_at(T0 - 90 * DAY + 2 * HOUR).await;
        let a = rig.insert_at(T0 - DAY).await;
        let b = rig.insert_at(T0 - DAY).await;
        let mut rig = rig.restart(T0).await;
        assert_eq!(rig.round().await, 0);

        rig.run(HOUR);
        rig.jump(365 * DAY);
        for _ in 0..3 {
            assert_eq!(rig.round().await, 0);
            rig.run(HOUR);
        }
        assert_eq!(ids(&rig.pool).await, vec![old, a, b]);
        assert_eq!(saved_record(&rig.pool).await.unwrap().held_secs, 2 * HOUR);

        rig.jump(-365 * DAY);
        assert_eq!(rig.round().await, 1, "戻ったので、期限を過ぎた行が消える");
        assert_eq!(ids(&rig.pool).await, vec![a, b]);
        assert_eq!(
            saved_record(&rig.pool).await,
            Some(PruneClockRecord {
                trusted_at: T0 + 4 * HOUR,
                held_secs: 0
            })
        );
    }

    /// 保留中に未来の `ts` の行が入り、再起動しても保留は続く（起点は記録で、行の `ts` ではない）。
    #[tokio::test]
    async fn a_hold_survives_a_restart_even_with_future_rows() {
        let rig = Rig::start(T0).await;
        for _ in 0..3 {
            rig.insert_at(T0 - DAY).await;
        }
        let mut rig = rig.restart(T0).await;
        assert_eq!(rig.round().await, 0);
        rig.run(HOUR);
        rig.jump(365 * DAY);
        assert_eq!(rig.round().await, 0);
        for _ in 0..2 {
            rig.insert_at(rig.now()).await;
        }
        let now = rig.now() + HOUR;
        let mut rig = rig.restart(now).await;
        for _ in 0..3 {
            assert_eq!(rig.round().await, 0);
            rig.run(HOUR);
        }
        assert_eq!(count(&rig.pool).await, 5);
    }

    /// 進んだまま合わせて 7 日動いたら受け入れる。累計は再起動をまたいで積む。
    #[tokio::test]
    async fn seven_days_of_running_accept_the_new_time_across_a_restart() {
        let rig = Rig::start(T0).await;
        for _ in 0..3 {
            rig.insert_at(T0 - DAY).await;
        }
        save_record(&rig.pool, T0, 0).await;
        let mut rig = rig.restart(T0 + 365 * DAY).await;
        assert_eq!(rig.round().await, 0);
        for _ in 0..4 {
            rig.run(DAY);
            assert_eq!(rig.round().await, 0);
        }
        assert_eq!(saved_record(&rig.pool).await.unwrap().held_secs, 4 * DAY);

        let now = rig.now();
        let mut rig = rig.restart(now).await;
        assert_eq!(rig.round().await, 0);
        for _ in 0..2 {
            rig.run(DAY);
            assert_eq!(rig.round().await, 0);
        }
        rig.run(DAY);
        assert_eq!(rig.round().await, 2, "7 日に達した（最大の行は残る）");
        assert_eq!(
            saved_record(&rig.pool).await,
            Some(PruneClockRecord {
                trusted_at: rig.now(),
                held_secs: 0
            })
        );
    }

    /// 6 日止めていた Hub は、最初の回から普通に動く。
    #[tokio::test]
    async fn a_hub_stopped_for_six_days_prunes_right_away() {
        let rig = Rig::start(T0).await;
        rig.insert_at(T0 - 85 * DAY).await;
        rig.insert_at(T0 - DAY).await;
        let mut rig = rig.restart(T0).await;
        assert_eq!(rig.round().await, 0);
        let mut rig = rig.restart(T0 + 6 * DAY).await;
        assert_eq!(rig.round().await, 1);
    }

    /// 記録が無い・壊れているとき: 最初の guard 以下で最新の行の `ts` が起点。起動後の行（未来の
    /// `ts`）は使わない。行が無ければ今の時刻を記録する。
    #[tokio::test]
    async fn without_a_record_the_newest_row_up_to_the_first_guard_is_the_origin() {
        for broken in [None, Some("{broken")] {
            let rig = Rig::start(T0).await;
            rig.insert_at(T0 - 100 * DAY).await;
            rig.insert_at(T0 - DAY).await;
            if let Some(raw) = broken {
                settings(&rig.pool)
                    .set(KEY_WRITE_AUDIT_PRUNE_CLOCK, raw)
                    .await
                    .unwrap();
            }
            let mut rig = rig.restart(T0 + 365 * DAY).await;
            rig.insert_at(rig.now()).await;
            assert_eq!(rig.round().await, 0, "{broken:?}");
            assert_eq!(
                saved_record(&rig.pool).await,
                Some(PruneClockRecord {
                    trusted_at: T0 - DAY,
                    held_secs: 0
                }),
                "{broken:?}"
            );
        }

        let mut rig = Rig::start(T0).await;
        assert_eq!(rig.round().await, 0);
        assert_eq!(saved_record(&rig.pool).await.unwrap().trusted_at, T0);
    }

    /// 記録を保存できない回は日数の軸を見送り、行数の軸は動かす。保存できるようになれば再開する。
    #[tokio::test]
    async fn a_round_that_cannot_save_the_record_skips_only_the_days_axis() {
        let rig = Rig::start(T0).await;
        for _ in 0..3 {
            rig.insert_at(T0 - 100 * DAY).await;
        }
        for _ in 0..3 {
            rig.insert_at(T0 - DAY).await;
        }
        rig.set_rows(5).await;
        sqlx::query(
            "CREATE TRIGGER refuse_clock BEFORE INSERT ON settings \
             WHEN NEW.key = 'write_audit.prune_clock' BEGIN SELECT RAISE(ABORT, 'no'); END",
        )
        .execute(&rig.pool)
        .await
        .unwrap();
        let mut rig = rig.restart(T0).await;
        assert_eq!(rig.round().await, 1, "行数の軸だけ");

        sqlx::query("DROP TRIGGER refuse_clock")
            .execute(&rig.pool)
            .await
            .unwrap();
        rig.run(HOUR);
        assert_eq!(rig.round().await, 2);
    }
}
