//! 帳票定義を使った日報・月報・年報と完成版の読み出し。
//! 履歴・期間 CSV と同じ長い読み出しの絞りを通す。

use banto_core::BantoError;
use banto_tsquery::TsQuery;
use banto_tstore::LocalDate;

use crate::reports::compute::{
    daily, monthly, yearly, DailyReportTable, LocalZone, MonthlyReportTable, ReportComputeError,
    SystemZone, YearlyReportTable,
};
use crate::reports::day_start::settings::{
    self as day_start_settings, DayStartEdit, ReportDayStartPayload, ReportDayStartSettings,
    ReportDayStartTimePayload,
};
use crate::reports::finals::{
    actions::{self, CompleteRequest, FinalRow, FinalStatus, FinalTarget},
    FinalService, ManualCompletion,
};
use crate::reports::{KIND_MONTHLY, KIND_YEARLY};
use banto_historian::archive::archive_root;

use sqlx::SqlitePool;

use super::history::{run_long_read, LongReadStop, HISTORY_LONG_READ_TIMEOUT};
use super::CollectorService;

/// 日報・月報・年報の読み出しの誤り。REST が締めた日の元を読めない 422 を型で見分けて
/// 本文に印を足すためのもの（#1628、設計書 §7）。画面の口（Tauri）は [`BantoError`] へ
/// 変えて返すので、形は変わらない。
#[derive(Debug)]
pub enum ReportReadError {
    /// 締めた日の元（2 段目）を読めない。中身は利用者へ返す 422。
    SourceUnreadable(BantoError),
    /// そのほかの誤り。
    Other(BantoError),
}

impl From<ReportReadError> for BantoError {
    fn from(err: ReportReadError) -> Self {
        match err {
            ReportReadError::SourceUnreadable(err) | ReportReadError::Other(err) => err,
        }
    }
}

impl CollectorService {
    /// 帳票の計算に渡す今（UTC ms）とタイムゾーン。本番は [`super::server_now_ms`] と
    /// [`SystemZone`]。試験は [`Self::with_report_clock_for_test`] で固定する。
    fn report_clock(&self) -> (i64, std::sync::Arc<dyn LocalZone>) {
        #[cfg(test)]
        if let Some(&(now_ms, offset_ms)) = self.inner.report_clock.get() {
            return (
                now_ms,
                std::sync::Arc::new(crate::reports::compute::FixedZone(offset_ms)),
            );
        }
        (super::server_now_ms(), std::sync::Arc::new(SystemZone))
    }

    /// **テスト専用**: REST の試験が使う固定の今（2026-12-08 12:00 JST = 03:00Z）とずれ（JST）で
    /// 固定する。
    #[cfg(test)]
    pub(crate) fn with_fixed_report_clock_for_test(self) -> Self {
        self.with_report_clock_for_test((20_788 + 7) * 86_400_000 + 3 * 3_600_000, 9 * 3_600_000)
    }

    /// **テスト専用**: 帳票の「今」とずれを固定する（実時計・OS のタイムゾーンに依らせない）。
    #[cfg(test)]
    pub(crate) fn with_report_clock_for_test(self, now_ms: i64, offset_ms: i64) -> Self {
        let _ = self.inner.report_clock.set((now_ms, offset_ms));
        self
    }

    /// **帳票の日報の計算**（`GET /api/reports/{id}/daily` / `reports_daily`、#1232 段 2c-1）。
    /// 2 段目つきの `TsQuery` で [`crate::reports::compute::daily`] を呼ぶ。ずれは OS の
    /// タイムゾーン（[`SystemZone`]）、now は今の時刻。
    ///
    /// **常に**長い読み出しの絞り（[`run_long_read`]）を通す。誤りの対応: 定義が無い（404）・
    /// 日報でない・日付の誤り（422）・読めない元（422、[`ReportComputeError::unreadable_error`]）・
    /// レジストリ／データファイルが読めない・時間切れ・タスクの中断（`Storage`、理由はログだけ）。
    pub async fn report_daily(
        &self,
        report_id: i64,
        date: LocalDate,
    ) -> Result<DailyReportTable, ReportReadError> {
        let (now_ms, zone) = self.report_clock();
        self.run_report(
            "帳票の日報",
            ReportComputeError::unreadable_error,
            move |pool, query| async move {
                daily(&pool, &query, &*zone, report_id, date, now_ms).await
            },
        )
        .await
    }

    /// **帳票の月報の計算**（`GET /api/reports/{id}/monthly` / `reports_monthly`、#1232 段 3b）。
    /// [`crate::reports::compute::monthly`] を日報と同じ絞り・誤りの対応で呼ぶ（読めない元は
    /// `month` の 422、[`ReportComputeError::unreadable_period_error`]）。
    pub async fn report_monthly(
        &self,
        report_id: i64,
        year: i32,
        month: u32,
    ) -> Result<MonthlyReportTable, ReportReadError> {
        let (now_ms, zone) = self.report_clock();
        self.run_report(
            "帳票の月報",
            || ReportComputeError::unreadable_period_error(KIND_MONTHLY),
            move |pool, query| async move {
                monthly(&pool, &query, &*zone, report_id, year, month, now_ms).await
            },
        )
        .await
    }

    /// **帳票の年報の計算**（`GET /api/reports/{id}/yearly` / `reports_yearly`、#1232 段 3b）。
    /// 月報と同じ（読めない元は `year` の 422）。`fiscal_year` は始まりの月がある年。
    pub async fn report_yearly(
        &self,
        report_id: i64,
        fiscal_year: i32,
    ) -> Result<YearlyReportTable, ReportReadError> {
        let (now_ms, zone) = self.report_clock();
        self.run_report(
            "帳票の年報",
            || ReportComputeError::unreadable_period_error(KIND_YEARLY),
            move |pool, query| async move {
                yearly(&pool, &query, &*zone, report_id, fiscal_year, now_ms).await
            },
        )
        .await
    }

    /// 自動完成や通知予約を伴わない、手動操作の可否の確認。
    pub async fn report_final_status(
        &self,
        target: FinalTarget,
    ) -> Result<FinalStatus, BantoError> {
        let (now, zone) = self.report_clock();
        let status = self
            .run_report(
                "帳票の完成判定",
                ReportComputeError::unreadable_error,
                move |pool, query| async move {
                    FinalService {
                        pool: &pool,
                        query: &query,
                        events: None,
                        zone: &*zone,
                    }
                    .status(target, now)
                    .await
                    .map_err(ReportComputeError::Request)
                },
            )
            .await?;
        Ok(status)
    }

    /// 呼び出し側で editor 以上を確認し、認証結果から得た操作者を渡す。
    /// 時間制限を掛けるのは読み出しまで。中断した計算が後で完成版を書き込むことはない。
    pub(crate) async fn report_complete(
        &self,
        request: CompleteRequest,
        actor: String,
        role: crate::users::Role,
    ) -> Result<FinalRow, BantoError> {
        let (now, zone) = self.report_clock();
        let snapshot = self
            .run_report(
                "帳票の完成",
                ReportComputeError::unreadable_error,
                move |pool, query| async move {
                    FinalService {
                        pool: &pool,
                        query: &query,
                        events: None,
                        zone: &*zone,
                    }
                    .manual_snapshot(
                        request.report_id,
                        &request.period,
                        now,
                        ManualCompletion {
                            actor: &actor,
                            role,
                            reason: &request.reason,
                            expected_revision: request.expected_revision,
                            expected_definition_revision: request.expected_definition_revision,
                            kind: &request.kind,
                            accept_missing: request.accept_missing,
                            confirmation_id: &request.confirmation_id,
                        },
                    )
                    .await
                    .map_err(ReportComputeError::Request)
                },
            )
            .await?;
        actions::commit(&self.inner.ctx.pool, snapshot).await
    }

    /// 帳票の 1 日の始まりの設定（#1628）。記録は読まないので、長い読み出しの絞りは通さない。
    /// 変えた人の名前も含むので、外へは `rest::report_day_starts::list_as` を通して返す。
    pub(crate) async fn report_day_starts(&self) -> Result<ReportDayStartSettings, BantoError> {
        let (now_ms, zone) = self.report_clock();
        day_start_settings::read(&self.inner.ctx.pool, &*zone, now_ms).await
    }

    /// 適用開始日を足す。管理者かどうかは呼び出し側で確かめる。
    pub(crate) async fn add_report_day_start(
        &self,
        actor: &str,
        payload: &ReportDayStartPayload,
    ) -> Result<DayStartEdit, BantoError> {
        let (now_ms, zone) = self.report_clock();
        day_start_settings::add(&self.inner.ctx.pool, &*zone, now_ms, actor, payload).await
    }

    /// 既にある適用開始日の時刻を変える。管理者かどうかは呼び出し側で確かめる。
    pub(crate) async fn replace_report_day_start(
        &self,
        actor: &str,
        apply_from: &str,
        payload: &ReportDayStartTimePayload,
    ) -> Result<DayStartEdit, BantoError> {
        let (now_ms, zone) = self.report_clock();
        let pool = &self.inner.ctx.pool;
        day_start_settings::replace(pool, &*zone, now_ms, actor, apply_from, payload).await
    }

    /// 適用開始日を取り消す。管理者かどうかは呼び出し側で確かめる。
    pub(crate) async fn remove_report_day_start(
        &self,
        apply_from: &str,
        expected_revision: Option<i64>,
    ) -> Result<DayStartEdit, BantoError> {
        let (now_ms, zone) = self.report_clock();
        let pool = &self.inner.ctx.pool;
        day_start_settings::remove(pool, &*zone, now_ms, apply_from, expected_revision).await
    }

    /// 帳票の計算 3 種の共通の外側。長い読み出しの絞りを通し、[`ReportComputeError`] を
    /// 口の誤りへ写す（`label` はログの頭、`unreadable` は読めない元の 422。読めない元だけは
    /// [`ReportReadError::SourceUnreadable`] で区別を残す）。
    async fn run_report<T, F, Fut>(
        &self,
        label: &str,
        unreadable: fn() -> BantoError,
        build: F,
    ) -> Result<T, ReportReadError>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool, TsQuery) -> Fut,
        Fut: std::future::Future<Output = Result<T, ReportComputeError>> + Send + 'static,
    {
        let ctx = &self.inner.ctx;
        let place = ctx.data_place();
        let query = TsQuery::with_place(place.clone()).with_archive(archive_root(&place));
        let fut = build(ctx.pool.clone(), query);
        let outcome = run_long_read(
            &self.inner.history_long_reads,
            HISTORY_LONG_READ_TIMEOUT,
            fut,
        )
        .await;
        let unavailable =
            || ReportReadError::Other(BantoError::Storage(REPORT_UNAVAILABLE_MESSAGE.to_owned()));
        match outcome {
            Ok(Ok(table)) => Ok(table),
            Ok(Err(ReportComputeError::Request(err))) => Err(ReportReadError::Other(err)),
            Ok(Err(ReportComputeError::Unreadable(detail))) => {
                eprintln!("banto: {label}の元が読めません: {detail}");
                Err(ReportReadError::SourceUnreadable(unreadable()))
            }
            Ok(Err(ReportComputeError::Unavailable(detail))) => {
                eprintln!("banto: {label}を読み出せませんでした: {detail}");
                Err(unavailable())
            }
            Err(LongReadStop::TimedOut) => {
                eprintln!(
                    "banto: {label}の読み出しが{}秒以内に終わりませんでした",
                    HISTORY_LONG_READ_TIMEOUT.as_secs()
                );
                Err(unavailable())
            }
            Err(LongReadStop::Aborted) => {
                eprintln!("banto: {label}の読み出しのタスクが途中で終わりました");
                Err(unavailable())
            }
        }
    }
}

/// 帳票（日報・月報・年報）を読み出せなかった（理由はログだけ）ときの文言。
pub const REPORT_UNAVAILABLE_MESSAGE: &str =
    "帳票を読み出せませんでした。しばらくしてからもう一度試してください";
