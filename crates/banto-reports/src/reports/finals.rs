//! 帳票の完成版（#1232 段 4b、report-design.md §5.5・§7）。
//!
//! 1 回の操作で 1 帳票・1 期間を判定する。締める巡回側が自動作成と元の見直しを呼ぶ。
//! 計算中は DB の書き込みを占有せず、保存時に定義と完成版の両方の版を検査する。
//! 2 段目は DB と同時にロックできない。固定直前と以降の巡回で同じ比較を行う。

pub mod actions;
pub mod storage;
#[cfg(test)]
mod tests;
pub mod xlsx;

use std::collections::BTreeSet;

use banto_core::BantoError;
use banto_historian::events::EventStore;
use banto_tsquery::{ChangeReason, SourceChange, SourceRead, TsQuery, UsedSources, UsedWindow};
use sqlx::SqlitePool;

use super::compute::{self, local_to_utc_ms, LocalZone, ReportComputeError, DAY_MS, HOUR_MS};
use super::day_start::DayStarts;
use super::{field_error, Report, ReportService};
use crate::revision::{is_revision_conflict, revision_conflict_error};
use banto_admin_services::users::Role;
use storage::{FinalKey, FinalSnapshot};

/// 操作者と権限は呼び出し側の認証結果から渡す。初回は 0、作り直しは確認した完成版の番号。
pub struct ManualCompletion<'a> {
    pub actor: &'a str,
    pub role: Role,
    pub reason: &'a str,
    pub expected_revision: i64,
    pub expected_definition_revision: i64,
    pub kind: &'a str,
    pub accept_missing: bool,
    pub confirmation_id: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionOutcome {
    Created { revision: i64 },
    AlreadyComplete,
    Ineligible,
    Pending(PendingReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingReason {
    BeforeClose,
    Unreadable,
    Unsealed,
    MissingDay,
    NoRecord,
    Unusable,
    SourceChanged,
    DayStartChanged,
}

impl PendingReason {
    pub fn message(self) -> &'static str {
        match self {
            Self::BeforeClose => {
                "締めの時刻に達していません。対象期間が終わる日（0 時に終わるときはその前の日）の翌日 1 時から完成できます。"
            }
            Self::Unreadable => "帳票の元を読み取れません。元を復旧してください。",
            Self::Unsealed => "締めていない元があります。締め直してください。",
            Self::MissingDay => {
                "締めた元を確認できない日があります。保持期間と元を確認してください。"
            }
            Self::NoRecord => {
                "記録のない行があります。内容を確認し、理由を付けて完成させてください。"
            }
            Self::Unusable => "未確定または計算できない項目があります。",
            Self::SourceChanged => "計算中に元が変わりました。もう一度計算してください。",
            Self::DayStartChanged => {
                "計算中に 1 日の始まりの設定が変わりました。もう一度計算してください。"
            }
        }
    }
}

// 確認時と保存時に同じ順序で集計する。1 日の始まりの設定の版も含め、確認の後に設定が変われば、
// 表が同じでも再確認にする。時刻や操作者は含めず、元ファイル名は外へ出さない。
fn confirmation_id(completed: &compute::Completion) -> Result<String, BantoError> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let bytes = serde_json::to_vec(&(
        &completed.table,
        &completed.used,
        &completed.missing_fields,
        completed.day_start_version,
    ))
    .map_err(|_| BantoError::Storage("確認用の集計結果を取得できません。".into()))?;
    let mut id = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(id, "{byte:02x}").expect("String write");
    }
    Ok(id)
}

fn invalid(field: &str, message: &str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![field_error(field, message)],
    }
}

/// 期間 `[_, to_ms)` を完成できるようになるローカルの時刻（ローカルの ms）。期間に掛かる最後の
/// ローカルの日付の、翌日の 1 時（その日付の元を締める巡回の時刻）。巡回もこれで期間を選ぶ。
pub(super) fn local_close(zone: &dyn LocalZone, to_ms: i64) -> i64 {
    let last = to_ms - 1;
    ((last + zone.offset_at_ms(last)).div_euclid(DAY_MS) + 1) * DAY_MS + HOUR_MS
}

/// [`local_close`] の UTC の時刻。
pub(super) fn close_ms(zone: &dyn LocalZone, to_ms: i64) -> i64 {
    local_to_utc_ms(zone, local_close(zone, to_ms))
}

/// 期間に掛かる窓（リングカウンタのさかのぼりの窓は入らない）。
pub(super) fn period_windows(
    used: &UsedSources,
    from: i64,
    to: i64,
) -> impl Iterator<Item = &UsedWindow> {
    used.windows
        .iter()
        .filter(move |w| w.start_ms < to && w.end_ms > from)
}

/// 期間に掛かる窓に元が出た日付（YYYYMMDD）。
pub(super) fn covered_days(used: &UsedSources, from: i64, to: i64) -> BTreeSet<&str> {
    period_windows(used, from, to)
        .flat_map(|w| &w.sources)
        .filter_map(|s| s.name.split_once('-').map(|(day, _)| day))
        .collect()
}

// 期間に掛かる読みだけで毎日の元を確認する。積算で前の値だけ読めた場合や、元が 0 件で
// all_from_archive が真になる場合を「正常に読んだが件数がない」と取り違えない。
// 表の「元は締め済み」（`sourcesSealed`）もこの判定を使う。
pub(super) fn archive_gate(
    used: &UsedSources,
    days: &[String],
    from: i64,
    to: i64,
) -> Result<(), PendingReason> {
    if used
        .windows
        .iter()
        .flat_map(|w| &w.sources)
        .any(|s| matches!(s.read, SourceRead::Unreadable))
    {
        return Err(PendingReason::Unreadable);
    }
    let covered = covered_days(used, from, to);
    if days.is_empty() || days.iter().any(|day| !covered.contains(day.as_str())) {
        return Err(PendingReason::MissingDay);
    }
    if !used.all_from_archive() {
        return Err(PendingReason::Unsealed);
    }
    Ok(())
}

pub struct FinalService<'a> {
    pub pool: &'a SqlitePool,
    pub query: &'a TsQuery,
    pub zone: &'a dyn LocalZone,
    /// H2 を開けなかったときも通知を設定 DB に予約し、次の起動で送る。
    pub events: Option<&'a EventStore>,
}

impl FinalService<'_> {
    pub async fn automatic(
        &self,
        report_id: i64,
        period: &str,
        now_ms: i64,
    ) -> Result<CompletionOutcome, BantoError> {
        self.complete(report_id, period, now_ms).await
    }

    pub async fn manual(
        &self,
        report_id: i64,
        period: &str,
        now_ms: i64,
        request: ManualCompletion<'_>,
    ) -> Result<CompletionOutcome, BantoError> {
        let snapshot = self
            .manual_snapshot(report_id, period, now_ms, request)
            .await?;
        self.save(&snapshot, snapshot.revision - 1).await
    }

    pub async fn manual_snapshot(
        &self,
        report_id: i64,
        period: &str,
        now_ms: i64,
        request: ManualCompletion<'_>,
    ) -> Result<FinalSnapshot, BantoError> {
        if !request.role.at_least(Role::Editor) || request.actor.trim().is_empty() {
            return Err(BantoError::Forbidden);
        }
        if request.reason.trim().is_empty()
            || request.reason.contains('\0')
            || request.reason.chars().count() > 1000
        {
            return Err(invalid("reason", "理由は 1〜1000 文字で入力してください。"));
        }
        let report = ReportService::new(self.pool.clone()).get(report_id).await?;
        if report.revision != request.expected_definition_revision || report.kind != request.kind {
            return Err(revision_conflict_error(
                "帳票の定義が変わりました。読み直してください。",
            ));
        }
        let key = FinalKey {
            report_id,
            kind: report.kind.clone(),
            period: period.into(),
        };
        let previous = storage::latest(self.pool, &key).await?;
        if previous.as_ref().map_or(0, |p| p.revision) != request.expected_revision {
            return Err(revision_conflict_error(
                "完成版が変わりました。最新の番号を確認してください。",
            ));
        }
        let starts = DayStarts::load(self.pool).await?;
        let completed = self
            .assess(&starts, &report, period, now_ms, previous.as_ref(), true)
            .await?
            .map_err(|reason| invalid("period", reason.message()))?;
        if confirmation_id(&completed)? != request.confirmation_id {
            return Err(revision_conflict_error("確認後に元のデータ、集計結果または 1 日の始まりの設定が変わりました。記録なしの欄を含め、完成状況をもう一度確認してください。"));
        }
        if completed.missing && !request.accept_missing {
            return Err(invalid("acceptMissing", PendingReason::NoRecord.message()));
        }
        Self::snapshot(key, &report, completed, now_ms, Some(request))
    }

    async fn eligible(&self, report: &Report, to_ms: i64) -> Result<bool, BantoError> {
        let created: Option<i64> = sqlx::query_scalar("SELECT unixepoch(?) * 1000")
            .bind(&report.created_at)
            .fetch_one(self.pool)
            .await
            .map_err(super::storage)?;
        Ok(report.enabled && created.is_some_and(|t| t < to_ms))
    }

    fn bounds(
        &self,
        starts: &DayStarts,
        report: &Report,
        period: &str,
    ) -> Result<(i64, i64), BantoError> {
        compute::completion_bounds(self.zone, starts, report, period).map_err(|err| match err {
            ReportComputeError::Request(error) => error,
            _ => BantoError::Storage("帳票の対象期間を取得できません。".into()),
        })
    }

    // 画面の判定、手動保存、自動作成で締めの条件を共有する。DB への書き込みは行わない。
    // 1 日の始まりの設定は呼び出し側が 1 度だけ読み、期間の両端と計算に同じ写しを使う。
    async fn assess(
        &self,
        starts: &DayStarts,
        report: &Report,
        period: &str,
        now_ms: i64,
        previous: Option<&FinalSnapshot>,
        manual: bool,
    ) -> Result<Result<compute::Completion, PendingReason>, BantoError> {
        let bounds = self.bounds(starts, report, period)?;
        if now_ms < close_ms(self.zone, bounds.1) {
            return Ok(Err(PendingReason::BeforeClose));
        }
        self.prepare(starts, report, period, now_ms, previous, bounds, manual)
            .await
    }

    async fn complete(
        &self,
        report_id: i64,
        period: &str,
        now_ms: i64,
    ) -> Result<CompletionOutcome, BantoError> {
        let report = ReportService::new(self.pool.clone()).get(report_id).await?;
        let starts = DayStarts::load(self.pool).await?;
        let (_, to) = self.bounds(&starts, &report, period)?;
        if !self.eligible(&report, to).await? {
            return Ok(CompletionOutcome::Ineligible);
        }
        let key = FinalKey {
            report_id,
            kind: report.kind.clone(),
            period: period.into(),
        };
        if storage::latest(self.pool, &key).await?.is_some() {
            return Ok(CompletionOutcome::AlreadyComplete);
        }
        let completed = match self
            .assess(&starts, &report, period, now_ms, None, false)
            .await?
        {
            Ok(result) => result,
            Err(reason) => {
                if now_ms >= local_to_utc_ms(self.zone, local_close(self.zone, to) + 7 * DAY_MS) {
                    if storage::overdue(
                        self.pool,
                        &key,
                        report.revision,
                        to,
                        now_ms,
                        reason.message(),
                    )
                    .await?
                    {
                        eprintln!(
                            "banto: 帳票 {report_id} {period} を完成できません。{}",
                            reason.message()
                        );
                    }
                    self.retry_delivery().await;
                }
                return Ok(CompletionOutcome::Pending(reason));
            }
        };
        let snapshot = Self::snapshot(key, &report, completed, now_ms, None)?;
        self.save(&snapshot, 0).await
    }

    fn snapshot(
        key: FinalKey,
        report: &Report,
        completed: compute::Completion,
        now_ms: i64,
        manual: Option<ManualCompletion<'_>>,
    ) -> Result<FinalSnapshot, BantoError> {
        let expected = manual.as_ref().map_or(0, |r| r.expected_revision);
        let revision = expected
            .checked_add(1)
            .ok_or_else(|| invalid("expectedRevision", "完成版の番号が上限に達しました。"))?;
        let snapshot = FinalSnapshot {
            key,
            revision,
            definition_revision: report.revision,
            definition: serde_json::to_value(report)
                .map_err(|_| BantoError::Storage("帳票の定義を保存できません。".into()))?,
            table: completed.table,
            sources: completed.used,
            from_ms: completed.from_ms,
            to_ms: completed.to_ms,
            utc_offset_ms: completed.utc_offset_ms,
            created_at_ms: now_ms,
            actor: manual.as_ref().map_or("system", |m| m.actor).to_owned(),
            automatic: manual.is_none(),
            missing: completed.missing,
            reason: manual.map(|m| m.reason.trim().to_owned()),
            xlsx_filename: None,
            xlsx_error: None,
            changed_at_ms: None,
            changes: vec![],
            day_start_version: Some(completed.day_start_version),
        };
        Ok(snapshot)
    }

    // 同時に走った別の巡回が同じ期間を完成させていれば成功扱いにする。計算の後に 1 日の始まりの
    // 設定が変わっていれば、巡回は次の回で計算し直す。
    // 手動操作の競合は、確認した版が古くなったことを必ず操作者に返す。
    async fn save(
        &self,
        snapshot: &FinalSnapshot,
        expected: i64,
    ) -> Result<CompletionOutcome, BantoError> {
        let conflict = match storage::append(self.pool, snapshot, expected).await {
            Ok(()) => {
                return Ok(CompletionOutcome::Created {
                    revision: snapshot.revision,
                })
            }
            Err(BantoError::NotFound { .. }) if snapshot.automatic => {
                return Ok(CompletionOutcome::Ineligible);
            }
            Err(error) if snapshot.automatic && is_revision_conflict(&error) => error,
            Err(error) => return Err(error),
        };
        let key = &snapshot.key;
        let current = match ReportService::new(self.pool.clone())
            .get(key.report_id)
            .await
        {
            Ok(report) => report,
            Err(BantoError::NotFound { .. }) => return Ok(CompletionOutcome::Ineligible),
            Err(error) => return Err(error),
        };
        if current.kind != key.kind || !self.eligible(&current, snapshot.to_ms).await? {
            return Ok(CompletionOutcome::Ineligible);
        }
        let bounds = (snapshot.from_ms, snapshot.to_ms);
        let starts = DayStarts::load(self.pool).await.ok();
        if starts
            .as_ref()
            .and_then(|s| self.bounds(s, &current, &key.period).ok())
            == Some(bounds)
            && storage::latest(self.pool, key)
                .await?
                .is_some_and(|latest| {
                    (latest.from_ms, latest.to_ms) == bounds
                        && latest.utc_offset_ms == snapshot.utc_offset_ms
                })
        {
            return Ok(CompletionOutcome::AlreadyComplete);
        }
        if starts.is_some_and(|s| Some(s.version()) != snapshot.day_start_version) {
            return Ok(CompletionOutcome::Pending(PendingReason::DayStartChanged));
        }
        Err(conflict)
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare(
        &self,
        starts: &DayStarts,
        report: &Report,
        period: &str,
        now_ms: i64,
        previous: Option<&FinalSnapshot>,
        bounds: (i64, i64),
        manual: bool,
    ) -> Result<Result<compute::Completion, PendingReason>, BantoError> {
        if let Some(old) = previous {
            if (old.from_ms, old.to_ms) != bounds {
                return Err(invalid(
                    "period",
                    "前の完成版と期間が異なります。年度の始まりと時刻設定を確認してください。",
                ));
            }
            // 定義から項目を外した場合も、前の完成版の元が保持の削除などで消えていれば断る。
            let changes = self.changes(&old.sources).await?;
            if changes.iter().any(|c| {
                matches!(
                    c.reason,
                    ChangeReason::Vanished { .. }
                        | ChangeReason::Unreadable { .. }
                        | ChangeReason::NowTstore { .. }
                )
            }) {
                return Err(invalid(
                    "period",
                    "前の完成版の元を確認できません。保持期間と締めの状態を確認してください。",
                ));
            }
        }
        let c = match compute::completion_with(
            self.pool, self.query, self.zone, starts, report, period, now_ms,
        )
        .await
        {
            Ok(c) => c,
            Err(ReportComputeError::Request(error)) => return Err(error),
            Err(error) => {
                eprintln!(
                    "banto: 帳票 {} {period} の計算に失敗しました: {error}",
                    report.id
                );
                return Ok(Err(PendingReason::Unreadable));
            }
        };
        if (c.from_ms, c.to_ms) != bounds {
            return Ok(Err(PendingReason::SourceChanged));
        }
        if let Err(reason) = archive_gate(&c.used, &c.days, c.from_ms, c.to_ms) {
            return Ok(Err(reason));
        }
        if c.unusable {
            return Ok(Err(PendingReason::Unusable));
        }
        if c.missing && !manual {
            return Ok(Err(PendingReason::NoRecord));
        }
        if !self.changes(&c.used).await?.is_empty() {
            return Ok(Err(PendingReason::SourceChanged));
        }
        Ok(Ok(c))
    }

    async fn changes(&self, sources: &UsedSources) -> Result<Vec<SourceChange>, BantoError> {
        self.query.check_used_sources(sources).await.map_err(|err| {
            eprintln!("banto: 帳票の元の比較に失敗しました: {err}");
            BantoError::Storage("帳票の元を比較できません。".into())
        })
    }

    /// 一度付いた印を消さない。定義の変更ではなく、保存した読み分けの根拠を比べる。
    pub async fn recheck(
        &self,
        key: &FinalKey,
        revision: i64,
        now_ms: i64,
    ) -> Result<bool, BantoError> {
        let stored = storage::get(self.pool, key, revision)
            .await?
            .ok_or_else(|| BantoError::NotFound {
                resource: "report_finals".into(),
                id: format!("{}:{}:{revision}", key.report_id, key.period),
            })?;
        let mut marked = false;
        if stored.changed_at_ms.is_none() {
            let changes = self.changes(&stored.sources).await?;
            if !changes.is_empty() {
                marked = storage::mark_changed(self.pool, key, revision, now_ms, &changes).await?;
                if marked {
                    eprintln!(
                        "banto: 帳票 {} {} 第 {revision} 版の元が変わりました。",
                        key.report_id, key.period
                    );
                }
            }
        }
        self.retry_delivery().await;
        Ok(marked)
    }

    /// 完成版・印と通知予約のコミット後。配信失敗時は予約を残して次回に再送する。
    pub async fn dispatch(&self) -> Result<u64, BantoError> {
        match self.events {
            Some(store) => storage::dispatch(self.pool, store).await,
            None => Ok(0),
        }
    }

    async fn retry_delivery(&self) {
        if let Err(error) = self.dispatch().await {
            eprintln!("banto: 帳票の出来事を送信できませんでした。次回再送します: {error:?}");
        }
    }
}
