//! 帳票の 1 日の始まり（#1628、docs/chronogazer/report-day-boundary-design.md §2・§3）。
//!
//! - D 日 = `[D 日の始まり, D+1 日の始まり)`。始まりは、ローカルの日付にその日に有効な時刻を
//!   足し、[`local_to_utc_ms`] で UTC にしたもの。終わりに次の日の始まりを使うので、時刻を
//!   途中で変えても、日と日の間に隙間も重なりもできない。
//! - 設定は `report_day_starts`（適用開始日と時刻）と、変えるたびに 1 増える
//!   `report_day_start_version`。どの行の適用開始日よりも前の日は 00:00。
//! - 1 回の計算は始めに [`DayStarts::load`] で読み、終わりまで同じ値を使う。版と並びは 1 つの
//!   SQL 文で読む（= 同じスナップショット）ので、版と違う並びを組にしない。
//! - 読めない値（日付の形・時刻の範囲・版の行が無い）は誤りにする。00:00 とみなすと、違う区切りの
//!   表を正しい表として返してしまうため。
//!
//! - 完成版の保存は、計算に使った版を書き込みのトランザクションの中で照合する（§3.3）。
//! - 設定を読む・足す・時刻を変える・取り消す口は [`settings`]。

use banto_core::BantoError;
use banto_tstore::LocalDate;
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};

use super::compute::{local_to_utc_ms, parse_report_date, LocalZone, DAY_MS};

pub mod settings;

const MINUTE_MS: i64 = 60_000;
/// 1 日の始まりに使える時刻の上限（23:59）。
const MAX_MINUTE: i64 = 24 * 60 - 1;

/// 1 日の始まりの設定の写し（版と、適用開始日の昇順の並び）。既定は設定なし（どの日も 00:00）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DayStarts {
    version: i64,
    /// `(適用開始日, 0 時からの分)`。
    starts: Vec<(LocalDate, u32)>,
}

/// 期間の途中で 1 日の始まりが変わった日。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DayStartChange {
    /// 新しい時刻になる最初の日（ローカルの `YYYY-MM-DD`）。
    pub date: String,
    /// その日からの 1 日の始まり（`HH:MM`）。
    pub time: String,
}

impl DayStarts {
    /// 設定 DB から版と並びを読む。
    pub async fn load(pool: &SqlitePool) -> Result<Self, BantoError> {
        Self::load_on(&mut *pool.acquire().await.map_err(super::storage)?).await
    }

    /// [`DayStarts::load`] を、呼び出し側のトランザクションの中で行う。
    async fn load_on(conn: &mut SqliteConnection) -> Result<Self, BantoError> {
        let rows: Vec<(i64, Option<String>, Option<i64>)> = sqlx::query_as(
            "SELECT v.version, s.apply_from, s.start_minute
             FROM report_day_start_version v LEFT JOIN report_day_starts s ON 1
             ORDER BY s.apply_from",
        )
        .fetch_all(conn)
        .await
        .map_err(super::storage)?;
        let broken = |what: &str| BantoError::Storage(format!("1 日の始まりの設定が不正: {what}"));
        let version = rows.first().ok_or_else(|| broken("版の行が無い"))?.0;
        let mut starts = Vec::new();
        for (_, date, minute) in rows {
            let Some(date) = date else { continue };
            let from = parse_date(&date).ok_or_else(|| broken(&format!("適用開始日 {date}")))?;
            let minute = minute
                .filter(|m| (0..=MAX_MINUTE).contains(m))
                .ok_or_else(|| broken(&format!("{date} の時刻 {minute:?}")))?;
            starts.push((from, minute as u32));
        }
        Ok(Self { version, starts })
    }

    /// 設定の版。変えるたびに 1 増える。
    pub fn version(&self) -> i64 {
        self.version
    }

    /// `date` を適用開始日とする行があるか。
    fn has(&self, date: LocalDate) -> bool {
        self.starts.iter().any(|(from, _)| *from == date)
    }

    /// `date` に有効な時刻（0 時からの分）。
    pub fn minute_on(&self, date: LocalDate) -> u32 {
        self.starts
            .iter()
            .rfind(|(from, _)| *from <= date)
            .map_or(0, |(_, minute)| *minute)
    }

    /// `date` の 1 日の始まり（UTC）。
    pub fn start_ms(&self, zone: &dyn LocalZone, date: LocalDate) -> i64 {
        let minute = i64::from(self.minute_on(date));
        local_to_utc_ms(
            zone,
            date.to_days_since_epoch() * DAY_MS + minute * MINUTE_MS,
        )
    }

    /// `date` の 1 日 `[始まり, 次の日の始まり)`（UTC）。
    pub fn day_bounds(&self, zone: &dyn LocalZone, date: LocalDate) -> (i64, i64) {
        let next = LocalDate::from_epoch_ms((date.to_days_since_epoch() + 1) * DAY_MS, 0);
        (self.start_ms(zone, date), self.start_ms(zone, next))
    }

    /// `at_ms` の属する日（1 日の始まりで区切った日）。
    pub fn date_at(&self, zone: &dyn LocalZone, at_ms: i64) -> LocalDate {
        let date = |day: i64| LocalDate::from_epoch_ms(day * DAY_MS, 0);
        let mut day =
            LocalDate::from_epoch_ms(at_ms, zone.offset_at_ms(at_ms)).to_days_since_epoch();
        while at_ms < self.start_ms(zone, date(day)) {
            day -= 1;
        }
        while at_ms >= self.start_ms(zone, date(day + 1)) {
            day += 1;
        }
        date(day)
    }

    /// `date` の時刻の表示（`HH:MM`）。
    pub fn label_on(&self, date: LocalDate) -> String {
        hhmm(self.minute_on(date))
    }

    /// `first` の日から `last` の日までの期間の、始まりと終わり（`YYYY-MM-DD HH:MM`）。終わりは
    /// `last` の翌日とその日の始まりの時刻。UTC を経ないので、夏時間でずれる日も設定した時刻のまま。
    pub fn period_labels(&self, first: LocalDate, last: LocalDate) -> (String, String) {
        let next = LocalDate::from_epoch_ms((last.to_days_since_epoch() + 1) * DAY_MS, 0);
        let label = |date| format!("{} {}", iso_date(date), self.label_on(date));
        (label(first), label(next))
    }

    /// `first` の後から `last` までに時刻が変わる日。同じ時刻の行は変更に数えない。
    pub fn changes_within(&self, first: LocalDate, last: LocalDate) -> Vec<DayStartChange> {
        let mut current = self.minute_on(first);
        let mut changes = Vec::new();
        for &(from, minute) in &self.starts {
            if from > first && from <= last && minute != current {
                changes.push(DayStartChange {
                    date: iso_date(from),
                    time: hhmm(minute),
                });
                current = minute;
            }
        }
        changes
    }
}

/// `YYYY-MM-DD` を読む。`parse_report_date` は形だけを見るので、暦に無い日（2 月 30 日など）は
/// 往復で確かめる。
fn parse_date(raw: &str) -> Option<LocalDate> {
    parse_report_date(raw)
        .ok()
        .filter(|d| LocalDate::from_epoch_ms(d.to_days_since_epoch() * DAY_MS, 0) == *d)
}

/// 0 時からの分を `HH:MM` にする。
pub(super) fn hhmm(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

pub(super) fn iso_date(date: LocalDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

#[cfg(test)]
mod tests;
