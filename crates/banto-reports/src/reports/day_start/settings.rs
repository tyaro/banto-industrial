//! 1 日の始まりの設定を読む・足す・時刻を変える・取り消す（#1628、設計書 §3.2・§3.3・§7）。REST と Tauri が共有する。
//!
//! - 変更は 1 つの `BEGIN IMMEDIATE` の中で、版の照合 → 完成版の検査 → 書き込み → 版を進める。完成版の
//!   保存も同じロックの中で版を照合するので、古い区切りの完成版は残らない。
//! - 適用開始日 A の行を足しても、時刻を変えても、取り消しても、変わるのは A の前の日（長さが変わる）から後。その範囲に
//!   掛かる完成版が 1 つでもあれば断る。消した帳票の完成版も、残っていて開けるので数える。
//! - まだ始まっていない行にも同じ検査を掛ける。前の日の完成版は A の始まりより後にしか作れないので、
//!   ふつうは必ず通る。時計を戻したときなどに、残っている完成版と設定が食い違うのを防ぐ。
//! - 追加（[`add`]）は、同じ適用開始日の行があれば断る。既にある行の時刻は [`replace`] で変える。取り消して
//!   から足すと、間に巡回が走ったとき、前の時刻の区切りで完成版ができ、足す方も断られることがある。

use banto_core::{BantoError, FieldError};
use banto_tstore::LocalDate;
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};

use super::super::compute::{parse_report_month, parse_report_year, LocalZone, DAY_MS};
use super::super::{
    field_error, storage, DEFAULT_FISCAL_YEAR_START_MONTH, KIND_DAILY, KIND_MONTHLY, KIND_YEARLY,
};
use super::{hhmm, iso_date, parse_date, DayStarts};
use crate::revision::revision_conflict_error;

/// 監査の `resource`（REST・Tauri 共通）。
pub const AUDIT_RESOURCE: &str = "report_day_starts";

/// 設定の 1 行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportDayStart {
    /// 適用開始日（ローカルの `YYYY-MM-DD`）。
    pub apply_from: String,
    /// その日からの 1 日の始まり（`HH:MM`）。
    pub time: String,
    /// 変えた人のユーザー名。管理者のログインだけに返す（ほかの相手には欄ごと省く）。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub changed_by: Option<String>,
    pub changed_at_ms: i64,
}

/// 1 日の始まりの設定の全体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportDayStartSettings {
    /// 設定全体の版。変えるときに `expectedRevision` として送り返す。
    pub revision: i64,
    /// 適用開始日の昇順。どの行よりも前の日は `00:00`。
    pub starts: Vec<ReportDayStart>,
    /// サーバーのローカルの今日（暦の日付、`YYYY-MM-DD`）。
    pub today: String,
    /// `today` の日報の 1 日の始まり（`HH:MM`）。
    pub today_time: String,
    /// 追加で選べる最も早い適用開始日。`null` は、完成版が無いので制限なし。
    pub earliest_apply_from: Option<String>,
}

impl ReportDayStartSettings {
    /// 変えた人の名前を除く。管理者のログインでない相手に返す前に通す（2026-12-23 オーナー決定）。
    pub fn without_changed_by(mut self) -> Self {
        for start in &mut self.starts {
            start.changed_by = None;
        }
        self
    }
}

/// 追加の本文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReportDayStartPayload {
    /// 適用開始日（`YYYY-MM-DD`）。
    pub apply_from: String,
    /// 1 日の始まり（`HH:MM`、00:00〜23:59）。
    pub time: String,
    /// 読んだときの `revision`。無ければ版の食い違いと同じく断る。
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

/// 時刻の変更の本文。適用開始日は口の引数（REST ではパス）で受ける。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReportDayStartTimePayload {
    /// 新しい 1 日の始まり（`HH:MM`、00:00〜23:59）。
    pub time: String,
    /// 読んだときの `revision`。無ければ版の食い違いと同じく断る。
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

/// 変更の結果。`before`・`after` は適用開始日に有効な時刻で、監査に残す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayStartEdit {
    pub settings: ReportDayStartSettings,
    pub before: String,
    pub after: String,
}

fn plus_days(date: LocalDate, days: i64) -> LocalDate {
    LocalDate::from_epoch_ms((date.to_days_since_epoch() + days) * DAY_MS, 0)
}

fn invalid(errors: Vec<FieldError>) -> BantoError {
    BantoError::Validation {
        field_errors: errors,
    }
}

fn apply_from_error(message: impl Into<String>) -> FieldError {
    field_error("applyFrom", message)
}

fn check_apply_from(raw: &str) -> Result<LocalDate, FieldError> {
    parse_date(raw).ok_or_else(|| {
        apply_from_error("適用開始日は、暦にある日付を YYYY-MM-DD で指定してください。")
    })
}

fn check_time(raw: &str) -> Result<u32, FieldError> {
    let parse = || {
        let (hour, minute) = raw.split_once(':')?;
        let two = |part: &str| {
            (part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse::<u32>().ok())
                .flatten()
        };
        let (hour, minute) = (two(hour)?, two(minute)?);
        (hour < 24 && minute < 60).then_some(hour * 60 + minute)
    };
    parse().ok_or_else(|| {
        field_error(
            "time",
            "1 日の始まりは、00:00 から 23:59 までの時刻を HH:MM で指定してください。",
        )
    })
}

fn check_input(apply_from: &str, time: &str) -> Result<(LocalDate, u32), BantoError> {
    match (check_apply_from(apply_from), check_time(time)) {
        (Ok(date), Ok(minute)) => Ok((date, minute)),
        (date, minute) => Err(invalid(
            [date.err(), minute.err()].into_iter().flatten().collect(),
        )),
    }
}

/// 完成版の期間の最後の日。`fiscal_month` は、完成版と一緒に保存した定義の年度の始まりの月。
fn last_day(kind: &str, period: &str, fiscal_month: Option<i64>) -> Option<LocalDate> {
    // その月の 1 日の前の日。
    let before = |year: i32, month: u32| plus_days(LocalDate::new(year, month, 1), -1);
    match kind {
        KIND_DAILY => parse_date(period),
        KIND_MONTHLY => {
            let (year, month) = parse_report_month(period).ok()?;
            Some(match month {
                12 => before(year + 1, 1),
                _ => before(year, month + 1),
            })
        }
        KIND_YEARLY => {
            let month = u32::try_from(fiscal_month.unwrap_or(DEFAULT_FISCAL_YEAR_START_MONTH))
                .ok()
                .filter(|m| (1..=12).contains(m))?;
            Some(before(parse_report_year(period).ok()? + 1, month))
        }
        _ => None,
    }
}

/// 全部の完成版の期間のうち、最も後の日。読めない期間は、無いものとみなさず誤りにする。
async fn last_final_day(conn: &mut SqliteConnection) -> Result<Option<LocalDate>, BantoError> {
    // 日報・月報は期間の文字の順が日付の順と同じ。年報は年度の始まりの月が版ごとに違いうるので全部見る。
    // どちらも主キーの索引で絞り、大きな JSON の並ぶ本体を端から読まない。
    let periods: Vec<(String, String, Option<i64>)> = sqlx::query_as(
        "SELECT kind, max(period), NULL FROM report_finals WHERE kind <> 'yearly' GROUP BY kind
         UNION ALL
         SELECT kind, period, json_extract(definition_json, '$.fiscalYearStartMonth')
         FROM report_finals
         WHERE rowid IN (SELECT rowid FROM report_finals WHERE kind = 'yearly')",
    )
    .fetch_all(conn)
    .await
    .map_err(storage)?;
    let mut last = None;
    for (kind, period, month) in periods {
        let day = last_day(&kind, &period, month).ok_or_else(|| {
            BantoError::Storage(format!("完成版の期間を読めません: {kind} {period}"))
        })?;
        last = last.max(Some(day));
    }
    Ok(last)
}

/// 完成版に掛からない最も早い適用開始日。適用開始日の前の日も長さが変わるので、最後の日の翌々日。
fn first_free(last: LocalDate) -> LocalDate {
    plus_days(last, 2)
}

/// 追加で選べる最も早い日。既に行のある日は選べないので飛ばす。
fn earliest_new(starts: &DayStarts, last: LocalDate) -> LocalDate {
    let mut date = first_free(last);
    while starts.has(date) {
        date = plus_days(date, 1);
    }
    date
}

async fn read_settings(
    conn: &mut SqliteConnection,
    zone: &dyn LocalZone,
    now_ms: i64,
) -> Result<ReportDayStartSettings, BantoError> {
    let starts = DayStarts::load_on(conn).await?;
    let rows: Vec<(String, i64, String, i64)> = sqlx::query_as(
        "SELECT apply_from, start_minute, changed_by, changed_at_ms
         FROM report_day_starts ORDER BY apply_from",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(storage)?;
    let last = last_final_day(conn).await?;
    let today = LocalDate::from_epoch_ms(now_ms, zone.offset_at_ms(now_ms));
    Ok(ReportDayStartSettings {
        revision: starts.version(),
        starts: rows
            .into_iter()
            .map(
                |(apply_from, minute, changed_by, changed_at_ms)| ReportDayStart {
                    apply_from,
                    time: hhmm(minute as u32),
                    changed_by: Some(changed_by),
                    changed_at_ms,
                },
            )
            .collect(),
        today: iso_date(today),
        today_time: starts.label_on(today),
        earliest_apply_from: last.map(|last| iso_date(earliest_new(&starts, last))),
    })
}

/// 今の設定。並び・版・完成版は同じスナップショットから読む。
pub async fn read(
    pool: &SqlitePool,
    zone: &dyn LocalZone,
    now_ms: i64,
) -> Result<ReportDayStartSettings, BantoError> {
    let mut tx = pool.begin().await.map_err(storage)?;
    read_settings(&mut tx, zone, now_ms).await
}

fn check_revision(starts: &DayStarts, expected: Option<i64>) -> Result<(), BantoError> {
    match expected {
        None => Err(revision_conflict_error(
            "変更には版（expectedRevision）を指定してください。1 日の始まりの設定を読み直し、その revision を付けてください。",
        )),
        Some(revision) if revision != starts.version() => Err(revision_conflict_error(
            "他の人（または別の画面）が 1 日の始まりの設定を先に変えました。読み直してから、もう一度操作してください。",
        )),
        Some(_) => Ok(()),
    }
}

/// 変更のトランザクションを始め、今の設定を読んで版を照合する。
async fn begin(
    pool: &SqlitePool,
    expected_revision: Option<i64>,
) -> Result<(sqlx::Transaction<'static, sqlx::Sqlite>, DayStarts), BantoError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let starts = DayStarts::load_on(&mut tx).await?;
    check_revision(&starts, expected_revision)?;
    Ok((tx, starts))
}

/// 完成版のある期間に掛かる変更を断る。`message` は、完成版の最後の日から断る文を作る。
async fn check_finals(
    conn: &mut SqliteConnection,
    date: LocalDate,
    message: impl FnOnce(LocalDate) -> String,
) -> Result<(), BantoError> {
    match last_final_day(conn).await? {
        Some(last) if date < first_free(last) => {
            Err(invalid(vec![apply_from_error(message(last))]))
        }
        _ => Ok(()),
    }
}

/// 既にある行を変えてよいか（行の有無と完成版）。`action` は断る文の「変更」「取り消し」。
async fn check_existing(
    conn: &mut SqliteConnection,
    starts: &DayStarts,
    date: LocalDate,
    action: &str,
) -> Result<(), BantoError> {
    if !starts.has(date) {
        return Err(BantoError::NotFound {
            resource: AUDIT_RESOURCE.into(),
            id: iso_date(date),
        });
    }
    check_finals(conn, date, |last| {
        format!(
            "{} までの帳票の完成版があるため、この設定の{action}はできません。{action}ができるのは、適用開始日が {} 以降の設定だけです。",
            iso_date(last),
            iso_date(first_free(last)),
        )
    })
    .await
}

/// 版を進め、変更後の設定を同じトランザクションで読んで確定する。
async fn finish(
    mut tx: sqlx::Transaction<'_, sqlx::Sqlite>,
    zone: &dyn LocalZone,
    now_ms: i64,
    date: LocalDate,
    before: &DayStarts,
) -> Result<DayStartEdit, BantoError> {
    sqlx::query("UPDATE report_day_start_version SET version = version + 1")
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    let after = DayStarts::load_on(&mut tx).await?;
    let settings = read_settings(&mut tx, zone, now_ms).await?;
    tx.commit().await.map_err(storage)?;
    Ok(DayStartEdit {
        settings,
        before: before.label_on(date),
        after: after.label_on(date),
    })
}

/// 適用開始日を足す。`actor` は変えた人として残すユーザー名（権限は呼び出し側が確かめる）。
pub async fn add(
    pool: &SqlitePool,
    zone: &dyn LocalZone,
    now_ms: i64,
    actor: &str,
    payload: &ReportDayStartPayload,
) -> Result<DayStartEdit, BantoError> {
    let (date, minute) = check_input(&payload.apply_from, &payload.time)?;
    let (mut tx, starts) = begin(pool, payload.expected_revision).await?;
    check_finals(&mut tx, date, |last| {
        format!(
            "{} までの帳票の完成版があるため、この日からは変えられません。{} 以降の日を指定してください。",
            iso_date(last),
            iso_date(earliest_new(&starts, last)),
        )
    })
    .await?;
    if starts.has(date) {
        return Err(invalid(vec![apply_from_error(
            "この適用開始日の設定は既にあります。時刻を変えるときは、追加でなく時刻の変更を使ってください。",
        )]));
    }
    sqlx::query(
        "INSERT INTO report_day_starts (apply_from, start_minute, changed_by, changed_at_ms)
         VALUES (?, ?, ?, ?)",
    )
    .bind(iso_date(date))
    .bind(minute)
    .bind(actor)
    .bind(now_ms)
    .execute(&mut *tx)
    .await
    .map_err(storage)?;
    finish(tx, zone, now_ms, date, &starts).await
}

/// 既にある適用開始日の時刻だけを変える。`actor` は [`add`] と同じ。
///
/// 今と同じ時刻でも、ほかの設定の保存と同じく書き込み、版を進める。
pub async fn replace(
    pool: &SqlitePool,
    zone: &dyn LocalZone,
    now_ms: i64,
    actor: &str,
    apply_from: &str,
    payload: &ReportDayStartTimePayload,
) -> Result<DayStartEdit, BantoError> {
    let (date, minute) = check_input(apply_from, &payload.time)?;
    let (mut tx, starts) = begin(pool, payload.expected_revision).await?;
    check_existing(&mut tx, &starts, date, "変更").await?;
    sqlx::query(
        "UPDATE report_day_starts SET start_minute = ?, changed_by = ?, changed_at_ms = ?
         WHERE apply_from = ?",
    )
    .bind(minute)
    .bind(actor)
    .bind(now_ms)
    .bind(iso_date(date))
    .execute(&mut *tx)
    .await
    .map_err(storage)?;
    finish(tx, zone, now_ms, date, &starts).await
}

/// 適用開始日の行を取り消す。その日からは、前の行の時刻（無ければ 00:00）に戻る。
pub async fn remove(
    pool: &SqlitePool,
    zone: &dyn LocalZone,
    now_ms: i64,
    apply_from: &str,
    expected_revision: Option<i64>,
) -> Result<DayStartEdit, BantoError> {
    let date = check_apply_from(apply_from).map_err(|error| invalid(vec![error]))?;
    let (mut tx, starts) = begin(pool, expected_revision).await?;
    check_existing(&mut tx, &starts, date, "取り消し").await?;
    sqlx::query("DELETE FROM report_day_starts WHERE apply_from = ?")
        .bind(iso_date(date))
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    finish(tx, zone, now_ms, date, &starts).await
}
