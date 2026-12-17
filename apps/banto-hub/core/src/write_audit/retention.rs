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
//! - **止め方は合図**（[`RetentionTask`]）。`abort` はしない（DB を触る背景タスク。sqlx が接続を
//!   開く途中で future を落とすと、その接続が pool の外で生き残る）。合図は周期の待ち・DB 操作と
//!   操作の間・束の間の休みで見る。DB 操作の future は途中で落とさず、走っている 1 文は終わるまで待つ。
//!   止まったときは、それまでに消した行数を普通に返す。
//! - 失敗はログに 1 行出して次の回へ（Hub は止めない）。設定を読めない回は消さない。
//!   消した行が 0 より多い回は 1 行ログに出す。

use std::time::Duration;

use banto_core::BantoError;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use super::WriteAuditService;
use crate::hub_log::{log_err_line, log_line};
use crate::settings::{
    HubSettingsExt, SettingsService, MAX_WRITE_AUDIT_RETENTION_DAYS, MAX_WRITE_AUDIT_RETENTION_ROWS,
};

/// 剪定の周期。
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// 1 文で消す行数。
pub const BATCH_ROWS: i64 = 1_000;
/// 束の間の休み（書込みの挿入が割り込めるように）。
pub const BATCH_PAUSE: Duration = Duration::from_millis(20);

/// 行を選ぶ副問い合わせの中の除外: `change_seq` が最大の行（行が無ければ何も除かない）。
/// `sqlx::query` は静的な文字列だけを受けるので、`concat!` で組むためのマクロにしている。
macro_rules! keep_max_change_seq {
    () => {
        "id <> COALESCE((SELECT id FROM hub_write_audit ORDER BY change_seq DESC LIMIT 1), -1)"
    };
}

/// 行数の軸: `?1` = 残す側で最も古い id（これより小さい id が溢れ）、`?2` = guard、`?3` = 束の行数。
/// 主キーの順に選ぶ（先頭から束が満ちるので、消す行が無いときも走査が短い）。
const DELETE_OVERFLOW_BY_ROWS: &str = concat!(
    "DELETE FROM hub_write_audit WHERE id IN (",
    "SELECT id FROM hub_write_audit WHERE id < ?1 AND id <= ?2 AND ",
    keep_max_change_seq!(),
    " ORDER BY id LIMIT ?3)"
);

/// 日数の軸: `?1` = `datetime('now', ?1)` の修飾子（`-90 days`）、`?2` = guard、`?3` = 束の行数。
/// `ts` の索引（`idx_hub_write_audit_ts`）の順に選ぶ。
const DELETE_EXPIRED_BY_DAYS: &str = concat!(
    "DELETE FROM hub_write_audit WHERE id IN (",
    "SELECT id FROM hub_write_audit WHERE ts < datetime('now', ?1) AND id <= ?2 AND ",
    keep_max_change_seq!(),
    " ORDER BY ts LIMIT ?3)"
);

impl WriteAuditService {
    /// `hub_write_audit` の最大の `id`（行が無ければ `None`）。剪定の guard の元になる。
    pub async fn max_id(&self) -> Result<Option<i64>, BantoError> {
        sqlx::query_scalar("SELECT MAX(id) FROM hub_write_audit")
            .fetch_one(&self.pool)
            .await
            .map_err(banto_storage::storage_error)
    }

    /// 保持の設定に従って、`id <= guard` の行だけを消す。消した行数を返す。
    ///
    /// `days`・`rows` が `None`・0 以下・範囲外（[`MAX_WRITE_AUDIT_RETENTION_DAYS`]・
    /// [`MAX_WRITE_AUDIT_RETENTION_ROWS`] を超える）の軸は無制限として扱う（範囲外で
    /// 日付の計算が壊れて、黙って全部消える／全部残る結果にならないように、消さない側に倒す）。
    /// `change_seq` が最大の行は、guard 以下でも消さない。
    pub async fn prune_retention(
        &self,
        days: Option<i64>,
        rows: Option<i64>,
        guard: i64,
    ) -> Result<u64, BantoError> {
        self.prune_retention_until(days, rows, guard, None).await
    }

    /// [`Self::prune_retention`] の、止める合図を見る版。合図は DB 操作と操作の間と束の間の休みで
    /// 見て、走っている 1 文は途中で落とさない。止まったときは、それまでに消した行数を返す。
    pub async fn prune_retention_until(
        &self,
        days: Option<i64>,
        rows: Option<i64>,
        guard: i64,
        stop: Option<&watch::Receiver<bool>>,
    ) -> Result<u64, BantoError> {
        let days = days.filter(|d| (1..=MAX_WRITE_AUDIT_RETENTION_DAYS).contains(d));
        let rows = rows.filter(|r| (1..=MAX_WRITE_AUDIT_RETENTION_ROWS).contains(r));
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
                    .delete_batches(Axis::Rows { keep_from }, guard, stop)
                    .await?;
            }
        }
        // 日数の軸: `ts` は UTC の `YYYY-MM-DD HH:MM:SS`。
        if let Some(days) = days {
            if is_stopped(stop) {
                return Ok(deleted);
            }
            deleted += self
                .delete_batches(
                    Axis::Days {
                        modifier: format!("-{days} days"),
                    },
                    guard,
                    stop,
                )
                .await?;
        }
        Ok(deleted)
    }

    /// 軸の条件に合う行（`id <= guard`、`change_seq` 最大の行を除く）を、[`BATCH_ROWS`] 行ずつ
    /// 1 文（自動コミット）で消す。束が満たなければ終わり。
    async fn delete_batches(
        &self,
        axis: Axis,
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
                Axis::Days { modifier } => query.bind(modifier.as_str()),
            };
            let result = query
                .bind(guard)
                .bind(BATCH_ROWS)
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

/// 合図が出る（または送り手が無くなる）まで待つ。キャンセルしても安全。
async fn stop_requested(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// 束の間の休み。合図で切り上げる（止まったなら `true`）。
async fn pause_or_stop(stop: Option<&watch::Receiver<bool>>) -> bool {
    let Some(rx) = stop else {
        tokio::time::sleep(BATCH_PAUSE).await;
        return false;
    };
    let mut rx = rx.clone();
    tokio::select! {
        biased;
        () = stop_requested(&mut rx) => true,
        () = tokio::time::sleep(BATCH_PAUSE) => false,
    }
}

/// 剪定の軸。
enum Axis {
    /// 行数: `id < keep_from` の行が溢れ。
    Rows { keep_from: i64 },
    /// 日数: `datetime('now', modifier)` より古い `ts`。
    Days { modifier: String },
}

/// 周期ごとの剪定の状態（guard の持ち回り）。
pub struct RetentionPruner {
    service: WriteAuditService,
    settings: SettingsService,
    /// 今回の剪定で使える guard（前の回に観測した `MAX(id)`）。まだ観測が無ければ `None`
    /// （行が無かったときも `None`: 消す行が無い）。
    guard: Guard,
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
        Self {
            service,
            settings,
            guard,
        }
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
        let config = match self.settings.write_audit_retention().await {
            Ok(config) => config,
            Err(err) => {
                log_err_line(&format!(
                    "banto-hub: 書込み監査の保持設定の読み取りに失敗しました: {err}"
                ));
                return 0;
            }
        };
        match self
            .service
            .prune_retention_until(config.retention_days, config.retention_rows, guard, stop)
            .await
        {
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

/// 動いている剪定のタスク（[`spawn`]）。止めるのは合図（[`Self::signal_stop`]）で、`abort` しない
/// （DB を触る背景タスク、docs/implementation-checklist.md §5）。`Drop` も合図を送るだけで、
/// 待たない（終わりを待つなら [`Self::stop_and_join`]）。
pub struct RetentionTask {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl RetentionTask {
    /// 止める合図を出す（待たない）。
    pub fn signal_stop(&self) {
        let _ = self.stop.send(true);
    }

    /// 合図を出し、タスクの終わりを `limit` まで待つ。待ちきれなければ `false`
    /// （タスクは `abort` せず、handle はこの値に残す。呼び出し側はログに残すだけでよい）。
    pub async fn stop_and_join(&mut self, limit: Duration) -> bool {
        self.signal_stop();
        tokio::time::timeout(limit, &mut self.task).await.is_ok()
    }
}

impl Drop for RetentionTask {
    fn drop(&mut self) {
        self.signal_stop();
    }
}

/// 専用の周期タスク。最初の回は起動直後にこのタスクの中で走る。止めるのは
/// [`RetentionTask`] の合図（`abort` しない）。
pub fn spawn(pruner: RetentionPruner) -> RetentionTask {
    let mut pruner = pruner;
    let (stop, mut stop_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(PRUNE_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = stop_requested(&mut stop_rx) => return,
                _ = interval.tick() => {}
            }
            pruner.run_once_until(Some(&stop_rx)).await;
        }
    });
    RetentionTask { stop, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrate_memory;
    use crate::db::Db;
    use crate::write_audit::{
        AuditPrincipal, ExternalChannel, WriteAuditAction, WriteAuditResult, WriteAuditRow,
    };
    use sqlx::SqlitePool;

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

    /// 日数の軸。期限（90 日 = 2,160 時間）の前後 1 時間の行で判定する（「ちょうど」を秒で比べると、行を
    /// 入れた時刻と剪定の時刻のずれで揺れるため、`ts` の比較が `<` であることは SQL の
    /// 形（`ts < datetime('now', '-N days')`）で固定する）。最新の行は `change_seq` 最大で残る。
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

    /// 剪定と並行した `insert_pending`/`set_result` は失敗しない（実ファイルの SQLite）。
    /// 時間の絶対値では判定しない。
    #[tokio::test]
    async fn concurrent_writes_do_not_fail_during_a_prune() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::init_db(dir.path().join("hub.sqlite3"))
            .await
            .expect("init_db");
        let svc = WriteAuditService::new(pool.clone());
        sqlx::query(
            "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 5000) \
             INSERT INTO hub_write_audit \
               (ts, channel, api_key_id, tag_id, external_name_snapshot, action, result) \
             SELECT datetime('now', '-200 days'), 'rest', 1, 1, 'x', 'write', 'ok' FROM c",
        )
        .execute(&pool)
        .await
        .unwrap();
        let guard = svc.max_id().await.unwrap().unwrap();

        let writer = {
            let svc = svc.clone();
            tokio::spawn(async move {
                for _ in 0..200 {
                    let id = svc.insert_pending(&row()).await.expect("insert_pending");
                    svc.set_result(id, WriteAuditResult::Ok, None)
                        .await
                        .expect("set_result");
                }
            })
        };
        let pruned = svc.prune_retention(Some(90), None, guard).await.unwrap();
        writer.await.unwrap();

        // 5,000 行のうち `change_seq` 最大の行は書込みの挿入で動くので、全部が消える。
        assert_eq!(pruned, 5000);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 200);
        pool.close().await;
    }

    async fn pruner(
        svc: &WriteAuditService,
        pool: &SqlitePool,
        initial: Result<Option<i64>, BantoError>,
    ) -> RetentionPruner {
        RetentionPruner::new(
            svc.clone(),
            SettingsService::new(Db::Sqlite(pool.clone())),
            initial,
        )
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
            .prune_retention_until(Some(90), Some(1), guard, Some(&rx))
            .await
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(ids(&pool).await.len(), 3);
    }

    /// `Drop` も止める合図を送る（タスクは自分で終わる。abort はしない）。
    #[tokio::test]
    async fn dropping_the_task_handle_sends_the_stop_signal() {
        let (svc, pool) = service().await;
        let mut task = spawn(pruner(&svc, &pool, Ok(None)).await);
        let inner = std::mem::replace(&mut task.task, tokio::spawn(async {}));
        drop(task);
        tokio::time::timeout(Duration::from_secs(10), inner)
            .await
            .expect("the task ends after the drop")
            .expect("not aborted, not panicked");
    }
}
