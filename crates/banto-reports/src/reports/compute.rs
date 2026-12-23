//! 帳票の計算（#1232 段 2b-2・段 3a、docs/chronogazer/report-design.md §5・§6）。段 1a の定義
//! （[`super::Report`]）と期間から、ページごとの表を作る。日報は [`daily`]（1 日・1 時間の行）、
//! 月報は [`monthly`]（1 か月・日の行）、年報は [`yearly`]（1 年度・月の行）。REST・Tauri・画面は
//! 別の段で、ここは計算だけ。メモリの上だけで、保存しない（R1）。3 つの計算は行の区間を作るところ
//! だけが違い、読み・値・欠測・末尾の行・単位の注記は同じ内部関数（`compute_pages`）を通る。
//!
//! ## 期間の区切りと行（§5.1・§5.2）
//!
//! - 日は、その日の 1 日の始まり（[`DayStarts`]、既定はローカルの 0 時。#1628）と翌日の始まりを
//!   **個別に** UTC へ変換した `[頭, 次の頭)`（[`DayStarts::day_bounds`]）。設定は 1 回の計算の
//!   始めに 1 度だけ読み、終わりまで同じものを使う。行はその頭から UTC の 1 時間ごとで、最後が
//!   1 時間に満たなければ短い行（始まりを変えた境目の日など）。夏時間の日は 23・25 行に
//!   なる（行の見出しのローカルの時〔[`ReportRowHead::local_hour`]〕は 25 時間の日に同じ時が 2 回
//!   出る）。ローカル時刻と UTC の対応は [`LocalZone`] から引く（本番は OS の
//!   [`SystemZone`]、試験は差し替える）。始まりの時刻が無い日（夏時間の切り替えで飛ぶ）は
//!   切り替え前のずれで変換する（後ろへずらす）。2 回ある日は先の方。
//! - **月報の行は月の各日**（暦の日数のまま 28〜31 行。[`ReportDayRow`]: ローカルの日付と曜日
//!   〔0 = 日曜 … 6 = 土曜〕）。区間は各日の [`DayStarts::day_bounds`]（固定の 24 時間で刻まない）。
//!   **年報の行は年度の始まりの月から 12 か月**（[`ReportMonthRow`]: ローカルの年・月）。区間は
//!   月の 1 日の始まりと翌月の 1 日の始まりを個別に変換する。年度は「始まりの月
//!   がある年」（始まりの月 4 の 2026 年度 = 2026-04〜2027-03）。始まりの月は帳票の
//!   `fiscal_year_start_month`（無ければ 4）。月報・年報の行は、日・月の区間をそのまま
//!   `read_rows` へ渡して求める（日報の時の行を足し上げて作らない。積算の継ぎ目は `read_rows` が
//!   行の境で続ける）。
//! - 両端が UTC の分にそろわない（UTC からのずれに秒の端数がある）行があれば、検証の誤り（日報
//!   `date`・月報 `month`・年報 `year`。`read_rows` も断る）で断る。正時にそろわない行（+5:30 の
//!   地域・08:30 始まり）は `read_rows` が境の 1 時間だけ 1 分の集計から作る。帳票の種類が違えば
//!   `reportId`、月・年が範囲外（月 1〜12、年 1970〜9000）なら月報は `month`・年報は `year`。
//!
//! ## 読み（§6.1・§6.3、オーナーの助言 2026-12-08）
//!
//! - 行の値は `banto_tsquery::TsQuery::read_rows`（段 2a）から。前の値のさかのぼりは
//!   [`PREV_LOOKBACK_MS`]（31 日、オーナー決定）。積算の見方は
//!   [`crate::tag_integration::effective_for`] で今の記録計の設定を当て、積算の項目があるタグに
//!   だけ渡す（無ければ `Integration::None`。リングカウンタのさかのぼりを要らないタグで
//!   しないため）。
//! - **グループの候補はタグごと**: `banto_tags::memberships_of`（一度でも属した収集グループ、
//!   時刻で絞らない）と今の `collection_group_id` を合わせた集合をタグごとに作り、**集合が同じ
//!   タグだけを 1 回の `read_rows` にまとめる**（集合が違えば別々に呼ぶ）。`read_rows` の読めない
//!   元（`TagRows::unreadable`）は呼び出しで求めた全部のグループの分をどのタグにも付けるので、
//!   全項目の候補を一律に合わせると、別の項目だけが使うグループの読めない元がほかのタグにまで
//!   広がるため（`read_tag_rows`）。呼び出しは分けても、1 回の帳票の計算の全部の `read_rows` は
//!   1 つの `TsQuery::rows_session` を通し、同じ窓の元の一覧（候補の SQLite の版・印）を集め直さない
//!   （年報の計測、2026-12-08。鮮度は `banto_tsquery` の `rows` の「セッションと鮮度」）。
//! - 候補が空のタグ（今の所属も履歴も無い）は読まず、全部の行を記録なしにする。
//!
//! ## 値（§3.2・§4.1）
//!
//! - `average`: 行の `mean`（`Σsum / Σcount`）。
//! - `integral`: 率は `integral`、リングカウンタは `counter_delta`（行の境の増分は後ろの行に
//!   1 度だけ。`read_rows` の規則）。保存した後に積算の設定が `none` へ変わった（`effective_for`
//!   が `None`）項目は、全部の行を [`CellState::NotApplicable`] の空欄にして注記する。
//! - `on_time`: 行の `on_ms`（`Σ ones × period_ms`、ms）。画面が hh:mm で出す。
//! - 値は丸めない（丸めは表に出すとき。§3.3）。有限でない値は記録なしと同じく空欄。
//!
//! ## 欠測（§5.5・§6.4）
//!
//! - **読めない**: `read_rows` の `TsQueryError::Archive`、または `TagRows::unreadable` が 1 つでも
//!   あれば（件数 0 の行しか無くても）、帳票全体を [`ReportComputeError::Unreadable`]（REST は 422、
//!   [`REPORT_UNREADABLE_MESSAGE`]）にする。一部だけ出して取り違えさせない。
//! - **記録なし**: 行に値が無い（件数 0、または集計の種類に当てられる行が無い）→
//!   [`CellState::NoRecord`] の空欄。前の値で埋めない。
//! - **一部欠け**: 有効な時間 `Σ count × period_ms` が行の長さより短い → [`CellState::Partial`]。
//!   値は出して注記（記録の割合は切り捨ての %）。境目（未決 §10 の 3）は決まるまで安全側の
//!   「少しでも短ければ」（[`PARTIAL_BELOW_RATIO`] = 1.0）にし、[`ReportCell::valid_ms`] を返す
//!   （画面で境目を変えられる）。
//! - **まだ**（途中経過）: 頭が `now_ms` 以後の行は [`CellState::Pending`]。欠測ではない
//!   （末尾の行の印にも数えない）。今の時の行は普通に判定する（たいてい一部欠け）。
//!
//! ## 末尾の行（§5.4、オーナー決定 2026-12-08: 行の値から）
//!
//! 値のある行（`Ok`・`Partial`）の最大・最小・単純な平均・和。印の付いた欄だけ出す（ほかは
//! `None`）。値のある行が無ければ値は `None`（空欄）。記録なし・一部欠け・当てられない行が
//! 1 つでもあれば [`TailCell::incomplete`]（§5.4 の「欠測の行が 1 つでもあれば印」を、一部欠けも
//! 含めて安全側に読む）。
//!
//! ## 単位（§6.5）
//!
//! 値は換算しない。見出しの単位は項目の単位（平均で省いたらタグの今の単位）。`TagRows::unit_spans`
//! の保存時の単位がタグの今の単位と違う期間があれば、項目ごとに注記する（積算・1 だった時間も）。
//!
//! ## 型が後から変わったタグ
//!
//! 行ごとに書いた時の型で当てるのは `roll_up`（積算・平均は数値の行、1 だった時間は bool の行）。
//! 欄の覆った時間も項目の集計に当てはまる型の行だけで数える（`numeric_valid_ms`・
//! `bool_valid_ms`）ので、1 時間の途中で型が変わると型の違う側は一部欠けの印になる（今の検証が
//! 型の変更を断るのは積算の設定のあるタグだけ）。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use banto_core::BantoError;
use banto_tsquery::{
    Integration, RowRange, RowTag, RowsSession, TagRows, TsQuery, TsQueryError, UsedSources,
};
use banto_tstore::LocalDate;
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};

use super::day_start::{hhmm, iso_date, DayStartChange, DayStarts};
use super::{
    field_error, finals, storage, Report, ReportItem, ReportService, AGG_AVERAGE, AGG_INTEGRAL,
    AGG_ON_TIME, DEFAULT_FISCAL_YEAR_START_MONTH, KIND_DAILY, KIND_MONTHLY, KIND_YEARLY,
};
use crate::tag_integration::{
    effective_for, row_on as integration_on, EffectiveIntegration, TagIntegration, RATE_PER_HOUR,
    RATE_PER_MINUTE, RATE_PER_SECOND,
};

/// 1 時間（ms）。
pub const HOUR_MS: i64 = 3_600_000;
const MINUTE_MS: i64 = 60_000;
/// 24 時間（ms）。
pub const DAY_MS: i64 = 86_400_000;
/// リングカウンタの前の値をさかのぼる上限（期間の始めから 31 日。オーナー決定 2026-12-08、
/// 設計書 §6.2）。
pub const PREV_LOOKBACK_MS: i64 = 31 * DAY_MS;
/// 有効な時間 ÷ 行の長さがこれより小さい行を一部欠けにする（未決 §10 の 3。決まるまで安全側）。
pub const PARTIAL_BELOW_RATIO: f64 = 1.0;

/// 2 段目の元が読めないときの文言（`date`）。
pub const REPORT_UNREADABLE_MESSAGE: &str = "この日の記録の一部（2 段目に書き出した締めた日のファイル）が読めないか欠けているため帳票を作れません。日付を変えるか、管理者に確認してください";
/// 月報・年報で 2 段目の元が読めないときの文言（`month`・`year`。日報の文言は期間が「日」なので
/// 別にしてある）。
pub const REPORT_UNREADABLE_PERIOD_MESSAGE: &str = "この期間の記録の一部（2 段目に書き出した締めた日のファイル）が読めないか欠けているため帳票を作れません。期間を変えるか、管理者に確認してください";
/// UTC からのずれに秒の端数がある日の文言（1 分の集計からも行を作れない）。
pub const NON_MINUTE_OFFSET_MESSAGE: &str =
    "UTC からのずれに秒の端数がある地域の帳票は作れません（1 分の集計から行を作れないため）";
/// 夏時間の切り替えと 1 日の始まりの変更が重なり、次の始まりが前の始まりより後にならない日の文言。
pub const EMPTY_DAY_MESSAGE: &str =
    "夏時間の切り替えと 1 日の始まりの変更が重なり、日の長さが無くなるため帳票を作れません";

// --- ローカル時刻 -------------------------------------------------------------

/// UTC の時刻から、その時のローカル時刻のずれ（ms。JST = `+9 h`）を引く口。夏時間の日の
/// 区切りを試験で確かめられるよう差し替えられる形にする。
pub trait LocalZone: Send + Sync {
    fn offset_at_ms(&self, utc_ms: i64) -> i64;
}

/// 本番: OS のタイムゾーン（`time::UtcOffset::local_offset_at`。サービス版も OS の設定、
/// §5.1）。引けなければ今のずれ、それも引けなければ UTC（`banto_tstore::SystemClock` と同じ
/// 割り切り。このプロダクトは Windows で、Windows では引ける）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemZone;

impl LocalZone for SystemZone {
    fn offset_at_ms(&self, utc_ms: i64) -> i64 {
        let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(utc_ms) * 1_000_000);
        let offset = at
            .ok()
            .and_then(|at| time::UtcOffset::local_offset_at(at).ok())
            .or_else(|| time::UtcOffset::current_local_offset().ok());
        offset.map_or(0, |o| i64::from(o.whole_seconds()) * 1000)
    }
}

/// いつも同じずれ（試験・夏時間の無い地域）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedZone(pub i64);

impl LocalZone for FixedZone {
    fn offset_at_ms(&self, _utc_ms: i64) -> i64 {
        self.0
    }
}

/// ローカル時刻（1970-01-01 0 時からのローカルの ms）を UTC へ変換する。前後 1 日のずれを候補に
/// し、そのずれで変換した時刻のずれが同じものの最も早い時刻（2 回ある時刻は先の方）。どれも
/// 合わない（夏時間で飛んだ時刻）ときは、候補の小さい方のずれ（切り替え前）で変換する。
pub fn local_to_utc_ms(zone: &dyn LocalZone, local_ms: i64) -> i64 {
    let candidates = [
        zone.offset_at_ms(local_ms - DAY_MS),
        zone.offset_at_ms(local_ms),
        zone.offset_at_ms(local_ms + DAY_MS),
    ];
    candidates
        .iter()
        .map(|o| local_ms - o)
        .filter(|&t| local_ms - zone.offset_at_ms(t) == t)
        .min()
        .unwrap_or_else(|| local_ms - candidates.iter().copied().min().unwrap_or(0))
}

/// `[from_ms, to_ms)` に掛かるローカルの日付（昇順、YYYYMMDD）。元のファイルはローカルの 0 時で
/// 切るので、1 日の始まりが 0 時でなければ、帳票の最後の日の翌日も入る。
fn source_days(zone: &dyn LocalZone, from_ms: i64, to_ms: i64) -> Vec<String> {
    let day = |at_ms: i64| {
        LocalDate::from_epoch_ms(at_ms, zone.offset_at_ms(at_ms)).to_days_since_epoch()
    };
    (day(from_ms)..=day(to_ms - 1))
        .map(|d| LocalDate::from_epoch_ms(d * DAY_MS, 0).to_yyyymmdd())
        .collect()
}

/// 期間の両端の日のうち、期間がその日の一部にしか掛からず、読みにその日の元が出なかった日だけ、
/// ローカルの 1 日全体の元を値を読まずに記録する（#1628）。08:30 始まりで翌日の記録が 9 時から
/// しか無い日を、元が無い日と区別するため。元があれば締めと版も普通の窓と同じく確かめられる。
/// 0 時始まりの期間はどの日もまるごと掛かるので、窓を足さない。
async fn record_edge_days(
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    from_ms: i64,
    to_ms: i64,
) -> Result<(), TsQueryError> {
    let used = session.used_sources();
    let covered = finals::covered_days(&used, from_ms, to_ms);
    let groups: BTreeSet<String> = finals::period_windows(&used, from_ms, to_ms)
        .flat_map(|w| w.group_keys.iter().cloned())
        .collect();
    let groups: Vec<String> = groups.into_iter().collect();
    if groups.is_empty() {
        return Ok(());
    }
    let day_of = |at_ms: i64| {
        LocalDate::from_epoch_ms(at_ms, zone.offset_at_ms(at_ms)).to_days_since_epoch()
    };
    for day in BTreeSet::from([day_of(from_ms), day_of(to_ms - 1)]) {
        let start_ms = local_to_utc_ms(zone, day * DAY_MS);
        let end_ms = local_to_utc_ms(zone, (day + 1) * DAY_MS);
        let name = LocalDate::from_epoch_ms(day * DAY_MS, 0).to_yyyymmdd();
        let whole = from_ms <= start_ms && end_ms <= to_ms;
        if !whole && !covered.contains(name.as_str()) {
            session.record_sources(&groups, start_ms, end_ms).await?;
        }
    }
    Ok(())
}

/// 期間が終わり、`used` の掛かる元が全部締め済みか。元の判定は完成版の判定（`finals::archive_gate`）と同じ。
fn sealed(used: &UsedSources, days: &[String], from_ms: i64, to_ms: i64, now_ms: i64) -> bool {
    to_ms <= now_ms && finals::archive_gate(used, days, from_ms, to_ms).is_ok()
}

/// 表に入れる [`sealed`]。期間の外の記録しか無い端の日の元を確かめられないときは、表は読めているので誤りにせず偽。
async fn sources_sealed(
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    from_ms: i64,
    to_ms: i64,
    now_ms: i64,
) -> bool {
    to_ms <= now_ms
        && record_edge_days(session, zone, from_ms, to_ms)
            .await
            .is_ok()
        && sealed(
            &session.used_sources(),
            &source_days(zone, from_ms, to_ms),
            from_ms,
            to_ms,
            now_ms,
        )
}

// --- 結果の形 -----------------------------------------------------------------

/// 日報の表（ページごと）。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DailyReportTable {
    pub report_id: i64,
    pub name: String,
    /// 表題（定義の表題、無ければ名前）。
    pub title: String,
    pub stamp_labels: Vec<String>,
    /// 計算に使った定義の版。
    pub revision: i64,
    /// ローカルの日付（`YYYY-MM-DD`）。
    pub date: String,
    /// 日の `[fromMs, toMs)`（UTC の epoch ms）。
    pub from_ms: i64,
    pub to_ms: i64,
    /// 日の頭の UTC からのずれ（ms。完成版に記録する値、§5.1）。
    pub utc_offset_ms: i64,
    /// 期間の最初の日の 1 日の始まり（`HH:MM`）。
    pub day_start: String,
    /// 期間の途中で 1 日の始まりが変わった日（最初の日は含めない。日報ではいつも空）。
    pub day_start_changes: Vec<DayStartChange>,
    /// 期間の始まりと終わり（ローカルの `YYYY-MM-DD HH:MM`、[`DayStarts::period_labels`]）。
    pub period_start: String,
    pub period_end: String,
    /// 期間が終わり、掛かる元が全部締め済みか。`false` なら途中の計算。完成できるかどうかは
    /// 示さない（記録なしなどの判定は完成状況の口で読む）。
    pub sources_sealed: bool,
    /// 行（時刻の昇順。1 時間ごと、最後が 1 時間に満たなければ短い行。ふつう 24 行）。
    pub rows: Vec<ReportRowHead>,
    pub pages: Vec<ComputedPage>,
    /// 注記の節（ページ・項目の順）。
    pub notes: Vec<ReportNote>,
}

/// 月報の表（#1232 段 3a）。行は月の各日（1 日の始まり〜翌日の始まり）。共通の欄は日報と同じ。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MonthlyReportTable {
    pub report_id: i64,
    pub name: String,
    pub title: String,
    pub stamp_labels: Vec<String>,
    pub revision: i64,
    /// ローカルの年月（`YYYY-MM`）。
    pub month: String,
    /// 月の `[fromMs, toMs)`（UTC の epoch ms。月の 1 日の始まり〜翌月の 1 日の始まり）。
    pub from_ms: i64,
    pub to_ms: i64,
    /// 月の頭の UTC からのずれ（ms）。
    pub utc_offset_ms: i64,
    /// 月の 1 日の 1 日の始まり（`HH:MM`）。
    pub day_start: String,
    /// 月の途中で 1 日の始まりが変わった日（1 日からの変更は `dayStart` に出る）。
    pub day_start_changes: Vec<DayStartChange>,
    /// 期間の始まりと終わり（ローカルの `YYYY-MM-DD HH:MM`、[`DayStarts::period_labels`]）。
    pub period_start: String,
    pub period_end: String,
    /// 期間が終わり、掛かる元が全部締め済みか（日報と同じ）。
    pub sources_sealed: bool,
    /// 行（日の昇順。28〜31 行）。
    pub rows: Vec<ReportDayRow>,
    pub pages: Vec<ComputedPage>,
    pub notes: Vec<ReportNote>,
}

/// 月報の 1 行（1 日）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportDayRow {
    pub start_ms: i64,
    pub end_ms: i64,
    /// ローカルの日付（`YYYY-MM-DD`）。
    pub date: String,
    /// 曜日（0 = 日曜 … 6 = 土曜）。
    pub weekday: u32,
}

/// 年報の表（#1232 段 3a）。行は年度の始まりの月から 12 か月（各月の 1 日の始まり〜
/// 翌月の 1 日の始まり）。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct YearlyReportTable {
    pub report_id: i64,
    pub name: String,
    pub title: String,
    pub stamp_labels: Vec<String>,
    pub revision: i64,
    /// 年度（始まりの月がある年。始まりの月 4 の 2026 年度 = 2026-04〜2027-03）。
    pub fiscal_year: i32,
    /// 年度の始まりの月（1〜12。計算に使った定義の値）。
    pub start_month: u32,
    /// 年度の `[fromMs, toMs)`。
    pub from_ms: i64,
    pub to_ms: i64,
    pub utc_offset_ms: i64,
    /// 年度の最初の日の 1 日の始まり（`HH:MM`）。
    pub day_start: String,
    /// 年度の途中で 1 日の始まりが変わった日（最初の日からの変更は `dayStart` に出る）。
    pub day_start_changes: Vec<DayStartChange>,
    /// 期間の始まりと終わり（ローカルの `YYYY-MM-DD HH:MM`、[`DayStarts::period_labels`]）。
    pub period_start: String,
    pub period_end: String,
    /// 期間が終わり、掛かる元が全部締め済みか（日報と同じ）。
    pub sources_sealed: bool,
    /// 行（月の昇順。12 行）。
    pub rows: Vec<ReportMonthRow>,
    pub pages: Vec<ComputedPage>,
    pub notes: Vec<ReportNote>,
}

/// 年報の 1 行（1 か月）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportMonthRow {
    pub start_ms: i64,
    pub end_ms: i64,
    /// ローカルの年（暦の年。年度をまたぐと年が変わる）。
    pub year: i32,
    /// ローカルの月（1〜12）。
    pub month: u32,
}

/// 1 つの行の区間と見出し。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportRowHead {
    pub start_ms: i64,
    pub end_ms: i64,
    /// 行の頭のローカルの時（0〜23。25 時間の日は同じ時が 2 回）。
    pub local_hour: u32,
    /// 行の頭のローカルの時刻（`HH:MM`）。
    pub local_time: String,
    /// 行の頭のローカルの日付（`YYYY-MM-DD`）。1 日の始まりが 0 時でなければ翌日の行がある。
    pub local_date: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ComputedPage {
    pub heading: Option<String>,
    pub items: Vec<ComputedItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ComputedItem {
    pub tag_id: i64,
    /// 項目名とは別に計算時の名前を残す。段 4 までの完成版には無い。
    #[serde(default)]
    pub tag_name: Option<String>,
    /// 項目名（定義の見出し、無ければタグの名前）。
    pub heading: String,
    /// `average` | `integral` | `on_time`。
    pub aggregation: String,
    /// 見出しの単位（項目の単位。平均で省いたらタグの今の単位）。
    pub unit: Option<String>,
    /// 表示の桁（項目の桁、無ければタグの `decimals`）。`on_time` は hh:mm なので `null`。
    pub decimals: Option<i64>,
    /// 行ごと（[`DailyReportTable::rows`] と同じ長さ・順）。
    pub cells: Vec<ReportCell>,
    pub tail: ReportTail,
}

/// 1 つの行の値。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportCell {
    /// 丸める前の値（`on_time` は ms）。空欄は `null`。
    pub value: Option<f64>,
    pub state: CellState,
    /// 有効な時間（`Σ count × period_ms`）。一部欠けの割合 = これ ÷ 行の長さ。
    pub valid_ms: i64,
}

/// 行の状態（§5.5。「読めない」は表にならず誤り）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum CellState {
    /// 区間を覆う値。
    Ok,
    /// 値はあるが区間の一部しか覆っていない（印）。
    Partial,
    /// 記録なし（空欄）。
    NoRecord,
    /// まだ来ていない行（途中経過。欠測ではない）。
    Pending,
    /// 当てられない（積算の設定が無くなった・タグが無い）。空欄で注記。
    NotApplicable,
}

/// 末尾の 4 行。印の付いていない欄は `null`（「—」）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportTail {
    pub max: Option<TailCell>,
    pub min: Option<TailCell>,
    pub avg: Option<TailCell>,
    pub sum: Option<TailCell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TailCell {
    /// 値のある行から（全部の行が空欄なら `null`）。
    pub value: Option<f64>,
    /// 値が `f64` で表せない（和があふれる）。`value` は `null` で、値が無いこと
    /// （全部の行が空欄）とは区別する（画面は「計算の範囲外」と出す）。
    pub out_of_range: bool,
    /// 記録なし・一部欠け・当てられない行がある（印）。
    pub incomplete: bool,
}

/// 注記の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum NoteKind {
    /// 一部欠けの行（`row`・`percent`）。
    Partial,
    /// 保存時の単位が今の単位と違う期間がある（`storedUnits`）。
    UnitDiffers,
    /// リングカウンタの前の値がさかのぼる上限の中に無い。
    PrevNotFound,
    /// 積算の設定が無い（保存の後に `none` へ変わった）。
    NoIntegration,
    /// タグが無い。
    TagMissing,
}

/// 注記の 1 行。`message` は画面・xlsx にそのまま出せる文。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportNote {
    /// ページの番号（0 から）。
    pub page: usize,
    /// ページの中の項目の番号（0 から）。
    pub item: usize,
    pub kind: NoteKind,
    /// 一部欠けの行の番号（`Partial` だけ）。
    pub row: Option<usize>,
    /// 記録の割合（切り捨ての %、`Partial` だけ）。
    pub percent: Option<u32>,
    /// 保存時の単位（今と違うもの。`UnitDiffers` だけ。単位なしは空の文字）。
    pub stored_units: Vec<String>,
    pub message: String,
}

/// 計算の誤り。
#[derive(Debug)]
pub enum ReportComputeError {
    /// 定義が無い・日報でない・日付が正しくない・分にそろわないずれ（`NotFound`・`Validation`）。
    Request(BantoError),
    /// 2 段目の元が読めない（422、[`ReportComputeError::unreadable_error`]）。中身はログ用。
    Unreadable(String),
    /// レジストリ・データファイルが読めなかった（理由はログだけ）。
    Unavailable(String),
}

impl ReportComputeError {
    /// 読めない元のときに利用者へ返す誤り（422、`date`）。
    pub fn unreadable_error() -> BantoError {
        validation("date", REPORT_UNREADABLE_MESSAGE)
    }

    /// 月報（`month`）・年報（`year`）の読めない元の誤り（422、[`REPORT_UNREADABLE_PERIOD_MESSAGE`]）。
    pub fn unreadable_period_error(kind: &str) -> BantoError {
        let field = if kind == KIND_YEARLY { "year" } else { "month" };
        validation(field, REPORT_UNREADABLE_PERIOD_MESSAGE)
    }
}

impl std::fmt::Display for ReportComputeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(err) => write!(f, "要求: {err:?}"),
            Self::Unreadable(detail) => write!(f, "2 段目: {detail}"),
            Self::Unavailable(detail) => write!(f, "読み出し: {detail}"),
        }
    }
}

/// 口に渡る日付（`YYYY-MM-DD`）を読む。形か日付が正しくなければ `date` の検証エラー（422）。
pub fn parse_report_date(raw: &str) -> Result<LocalDate, BantoError> {
    let bytes = raw.as_bytes();
    let well_formed = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    well_formed
        .then(|| LocalDate::parse_yyyymmdd(&raw.replace('-', "")))
        .flatten()
        .ok_or_else(|| validation("date", "日付は YYYY-MM-DD で指定してください"))
}

/// 口に渡る年月（`YYYY-MM`）を読む。形か月が正しくなければ `month` の検証エラー（422）。
/// 年の範囲は計算の側（[`monthly`]）が見る。
pub fn parse_report_month(raw: &str) -> Result<(i32, u32), BantoError> {
    let bytes = raw.as_bytes();
    let well_formed = bytes.len() == 7
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    let parsed = well_formed
        .then(|| Some((raw[..4].parse::<i32>().ok()?, raw[5..].parse::<u32>().ok()?)))
        .flatten()
        .filter(|(_, month)| (1..=12).contains(month));
    parsed.ok_or_else(|| validation("month", "年月は YYYY-MM で指定してください"))
}

/// 口に渡る年度（`YYYY`、始まりの月がある年）を読む。形が正しくなければ `year` の検証エラー
/// （422）。年の範囲は計算の側（[`yearly`]）が見る。
pub fn parse_report_year(raw: &str) -> Result<i32, BantoError> {
    let well_formed = raw.len() == 4 && raw.bytes().all(|b| b.is_ascii_digit());
    well_formed
        .then(|| raw.parse::<i32>().ok())
        .flatten()
        .ok_or_else(|| validation("year", "年度は YYYY で指定してください"))
}

fn validation(field: &str, message: &str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![field_error(field, message)],
    }
}

// --- タグ ---------------------------------------------------------------------

/// 計算に要るタグの今の設定。
#[derive(Debug, Clone)]
struct TagInfo {
    name: String,
    unit: Option<String>,
    decimals: i64,
    /// 積算の見方（`effective_for` が通るときだけ。通らなければ `None`）。
    effective: Option<EffectiveIntegration>,
}

/// 空の文字は単位なし。
fn norm_unit(unit: Option<&str>) -> Option<String> {
    unit.map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

fn rate_unit_ms(unit: &str) -> Option<i64> {
    match unit {
        RATE_PER_SECOND => Some(1_000),
        RATE_PER_MINUTE => Some(60_000),
        RATE_PER_HOUR => Some(HOUR_MS),
        _ => None,
    }
}

fn integration_of(effective: &EffectiveIntegration) -> Integration {
    match effective {
        EffectiveIntegration::Rate { unit } => match rate_unit_ms(unit) {
            Some(unit_ms) => Integration::Rate { unit_ms },
            None => Integration::None,
        },
        EffectiveIntegration::RingCounter { ring_size } => Integration::RingCounter {
            ring_size: *ring_size,
        },
    }
}

async fn tag_infos(
    conn: &mut SqliteConnection,
    tag_ids: &[i64],
) -> Result<HashMap<i64, (TagInfo, i64)>, BantoError> {
    let mut out = HashMap::new();
    for &id in tag_ids {
        let row: Option<(String, String, Option<String>, i64, i64)> = sqlx::query_as(
            "SELECT name, data_type, unit, decimals, collection_group_id FROM tags WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(storage)?;
        let Some((name, data_type, unit, decimals, group_id)) = row else {
            continue;
        };
        let integration = integration_on(conn, id)
            .await?
            .unwrap_or_else(|| TagIntegration::unset(id));
        out.insert(
            id,
            (
                TagInfo {
                    name,
                    unit: norm_unit(unit.as_deref()),
                    decimals,
                    effective: effective_for(&data_type, &integration),
                },
                group_id,
            ),
        );
    }
    Ok(out)
}

/// 1 つのタグの読みの指定: タグ ID・グループの候補（`collection_groups.id`）・積算の見方。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TagRead {
    pub(crate) tag_id: i64,
    pub(crate) groups: BTreeSet<i64>,
    pub(crate) integration: Integration,
}

/// タグごとの読み（モジュール doc「読み」）。グループの候補の集合が同じタグを 1 回の
/// `read_rows` にまとめ、違えば別々に呼ぶ。候補が空のタグは結果に入れない（記録なし）。
/// 読めない元（`unreadable`）はここでは誤りにせず、タグの結果のまま返す。全部の `read_rows` を
/// 1 つの `session`（1 回の帳票の計算につき 1 つ）に通し、同じ窓の元の一覧を集め直さない。
pub(crate) async fn read_tag_rows(
    session: &RowsSession<'_>,
    reads: &[TagRead],
    rows: &[RowRange],
) -> Result<HashMap<i64, TagRows>, TsQueryError> {
    let mut batches: BTreeMap<Vec<i64>, Vec<&TagRead>> = BTreeMap::new();
    for read in reads {
        if read.groups.is_empty() {
            continue;
        }
        batches
            .entry(read.groups.iter().copied().collect())
            .or_default()
            .push(read);
    }
    let mut out = HashMap::new();
    for (groups, members) in batches {
        let group_keys: Vec<String> = groups.iter().map(|g| format!("grp:{g}")).collect();
        let tags: Vec<RowTag> = members
            .iter()
            .map(|r| RowTag {
                tag_key: format!("tag:{}", r.tag_id),
                integration: r.integration,
            })
            .collect();
        let got = session
            .read_rows(&group_keys, &tags, rows, PREV_LOOKBACK_MS)
            .await?;
        for (read, tag_rows) in members.iter().zip(got) {
            out.insert(read.tag_id, tag_rows);
        }
    }
    Ok(out)
}

// --- 計算 ---------------------------------------------------------------------

/// 帳票 `report_id`（日報）の `date`（ローカルの日付）の表を計算する。`query` は 2 段目の置き場
/// つき（`TsQuery::with_archive`）。`now_ms` より後の行は [`CellState::Pending`]。形・規則は
/// モジュール doc。
pub async fn daily(
    pool: &SqlitePool,
    query: &TsQuery,
    zone: &dyn LocalZone,
    report_id: i64,
    date: LocalDate,
    now_ms: i64,
) -> Result<DailyReportTable, ReportComputeError> {
    let report = load_report(pool, report_id, KIND_DAILY, "日報の帳票ではありません").await?;
    let starts = load_starts(pool).await?;
    let session = query.rows_session();
    daily_table(pool, &session, zone, &starts, &report, date, now_ms).await
}

async fn load_starts(pool: &SqlitePool) -> Result<DayStarts, ReportComputeError> {
    DayStarts::load(pool)
        .await
        .map_err(|err| ReportComputeError::Unavailable(format!("{err:?}")))
}

/// 日報の行の見出し（注記の文に入る）。行がどれも正時から始まる日は「8 時」、端数のある日は
/// 「08:30」。日報の日付より後の日付の行には「翌」を付ける。
fn hour_labels(date: LocalDate, rows: &[ReportRowHead]) -> Vec<String> {
    let date = iso_date(date);
    let on_the_hour = rows.iter().all(|r| r.local_time.ends_with(":00"));
    rows.iter()
        .map(|r| {
            let next = r.local_date > date;
            match (next, on_the_hour) {
                (false, true) => format!("{} 時", r.local_hour),
                (true, true) => format!("翌 {} 時", r.local_hour),
                (false, false) => r.local_time.clone(),
                (true, false) => format!("翌 {}", r.local_time),
            }
        })
        .collect()
}

fn check_day(date: LocalDate) -> Result<(), ReportComputeError> {
    let days = date.to_days_since_epoch();
    if LocalDate::from_epoch_ms(days * DAY_MS, 0) != date {
        return Err(ReportComputeError::Request(validation(
            "date",
            "日付が正しくありません",
        )));
    }
    Ok(())
}

async fn daily_table(
    pool: &SqlitePool,
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    date: LocalDate,
    now_ms: i64,
) -> Result<DailyReportTable, ReportComputeError> {
    check_day(date)?;
    let (from_ms, to_ms) = starts.day_bounds(zone, date);
    check_minute_aligned(&[(from_ms, to_ms)], "date")?;
    let heads: Vec<ReportRowHead> = (from_ms..to_ms)
        .step_by(HOUR_MS as usize)
        .map(|start| {
            let offset = zone.offset_at_ms(start);
            let minute = ((start + offset).rem_euclid(DAY_MS) / MINUTE_MS) as u32;
            ReportRowHead {
                start_ms: start,
                end_ms: (start + HOUR_MS).min(to_ms),
                local_hour: minute / 60,
                local_time: hhmm(minute),
                local_date: iso_date(LocalDate::from_epoch_ms(start, offset)),
            }
        })
        .collect();

    let spans: Vec<Span> = heads
        .iter()
        .zip(hour_labels(date, &heads))
        .map(|(h, label)| Span {
            start_ms: h.start_ms,
            end_ms: h.end_ms,
            label,
        })
        .collect();
    let ComputedPages { pages, notes, .. } =
        compute_pages(pool, session, report, &spans, now_ms).await?;

    let (period_start, period_end) = starts.period_labels(date, date);
    Ok(DailyReportTable {
        report_id: report.id,
        name: report.name.clone(),
        title: report.title.clone().unwrap_or_else(|| report.name.clone()),
        stamp_labels: report.stamp_labels.clone(),
        revision: report.revision,
        date: iso_date(date),
        from_ms,
        to_ms,
        utc_offset_ms: zone.offset_at_ms(from_ms),
        day_start: starts.label_on(date),
        day_start_changes: Vec::new(),
        period_start,
        period_end,
        sources_sealed: sources_sealed(session, zone, from_ms, to_ms, now_ms).await,
        rows: heads,
        pages,
        notes,
    })
}

// --- 月報・年報（#1232 段 3a） ---------------------------------------------------

/// 年の範囲（月報・年報の口。範囲外は検証の誤り）。
const MIN_YEAR: i32 = 1970;
const MAX_YEAR: i32 = 9000;

/// 曜日（0 = 日曜 … 6 = 土曜）。1970-01-01 は木曜。
fn weekday_of(date: LocalDate) -> u32 {
    (date.to_days_since_epoch() + 4).rem_euclid(7) as u32
}

fn next_month(year: i32, month: u32) -> (i32, u32) {
    if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

async fn load_report(
    pool: &SqlitePool,
    report_id: i64,
    kind: &str,
    not_kind_message: &str,
) -> Result<Report, ReportComputeError> {
    let report = ReportService::new(pool.clone())
        .get(report_id)
        .await
        .map_err(ReportComputeError::Request)?;
    if report.kind != kind {
        return Err(ReportComputeError::Request(validation(
            "reportId",
            not_kind_message,
        )));
    }
    Ok(report)
}

/// 行の両端が UTC の分にそろい、長さがあることを確かめる（違えば `field` の誤り）。
fn check_minute_aligned(bounds: &[(i64, i64)], field: &str) -> Result<(), ReportComputeError> {
    let error = |message| Err(ReportComputeError::Request(validation(field, message)));
    if bounds
        .iter()
        .any(|&(from, to)| from.rem_euclid(MINUTE_MS) != 0 || to.rem_euclid(MINUTE_MS) != 0)
    {
        return error(NON_MINUTE_OFFSET_MESSAGE);
    }
    if bounds.iter().any(|&(from, to)| to <= from) {
        return error(EMPTY_DAY_MESSAGE);
    }
    Ok(())
}

/// 帳票 `report_id`（月報）の `year` 年 `month` 月（ローカル）の表を計算する。行は各日（各日の
/// 始まりと翌日の始まりを個別に UTC へ変換。夏時間の日は 23・25 時間）。行の値は日の区間
/// をそのまま `read_rows` へ渡して求める（日報の時の行を足し上げない。積算の継ぎ目は `read_rows`
/// が行の境で続ける）。ほかの規則は日報と同じ（`compute_pages`）。
pub async fn monthly(
    pool: &SqlitePool,
    query: &TsQuery,
    zone: &dyn LocalZone,
    report_id: i64,
    year: i32,
    month: u32,
    now_ms: i64,
) -> Result<MonthlyReportTable, ReportComputeError> {
    let report = load_report(pool, report_id, KIND_MONTHLY, "月報の帳票ではありません").await?;
    let starts = load_starts(pool).await?;
    monthly_table(
        pool,
        &query.rows_session(),
        zone,
        &starts,
        &report,
        year,
        month,
        now_ms,
    )
    .await
}

fn check_month(year: i32, month: u32) -> Result<(), ReportComputeError> {
    if !(1..=12).contains(&month) || !(MIN_YEAR..=MAX_YEAR).contains(&year) {
        return Err(ReportComputeError::Request(validation(
            "month",
            "年月が正しくありません",
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn monthly_table(
    pool: &SqlitePool,
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    year: i32,
    month: u32,
    now_ms: i64,
) -> Result<MonthlyReportTable, ReportComputeError> {
    check_month(year, month)?;
    let (next_year, next_month) = next_month(year, month);
    let first = LocalDate::new(year, month, 1).to_days_since_epoch();
    let last = LocalDate::new(next_year, next_month, 1).to_days_since_epoch();
    let dates: Vec<LocalDate> = (first..last)
        .map(|d| LocalDate::from_epoch_ms(d * DAY_MS, 0))
        .collect();
    let bounds: Vec<(i64, i64)> = dates.iter().map(|d| starts.day_bounds(zone, *d)).collect();
    check_minute_aligned(&bounds, "month")?;
    let (from_ms, to_ms) = (bounds[0].0, bounds[bounds.len() - 1].1);
    let rows: Vec<ReportDayRow> = dates
        .iter()
        .zip(&bounds)
        .map(|(d, &(start_ms, end_ms))| ReportDayRow {
            start_ms,
            end_ms,
            date: iso_date(*d),
            weekday: weekday_of(*d),
        })
        .collect();
    let spans: Vec<Span> = dates
        .iter()
        .zip(&bounds)
        .map(|(d, &(start_ms, end_ms))| Span {
            start_ms,
            end_ms,
            label: format!("{} 日", d.day),
        })
        .collect();
    let ComputedPages { pages, notes, .. } =
        compute_pages(pool, session, report, &spans, now_ms).await?;
    let (period_start, period_end) = starts.period_labels(dates[0], dates[dates.len() - 1]);
    Ok(MonthlyReportTable {
        report_id: report.id,
        name: report.name.clone(),
        title: report.title.clone().unwrap_or_else(|| report.name.clone()),
        stamp_labels: report.stamp_labels.clone(),
        revision: report.revision,
        month: format!("{year:04}-{month:02}"),
        from_ms,
        to_ms,
        utc_offset_ms: zone.offset_at_ms(from_ms),
        day_start: starts.label_on(dates[0]),
        day_start_changes: starts.changes_within(dates[0], dates[dates.len() - 1]),
        period_start,
        period_end,
        sources_sealed: sources_sealed(session, zone, from_ms, to_ms, now_ms).await,
        rows,
        pages,
        notes,
    })
}

/// 帳票 `report_id`（年報）の `fiscal_year` 年度（始まりの月がある年）の表を計算する。始まりの月は
/// 帳票の `fiscal_year_start_month`（無ければ [`DEFAULT_FISCAL_YEAR_START_MONTH`]）。行は始まりの月
/// から 12 か月（各月の 1 日の始まりと翌月の 1 日の始まりを個別に UTC へ変換）で、行の値は
/// 月の区間をそのまま `read_rows` へ渡して求める。ほかの規則は日報と同じ。
pub async fn yearly(
    pool: &SqlitePool,
    query: &TsQuery,
    zone: &dyn LocalZone,
    report_id: i64,
    fiscal_year: i32,
    now_ms: i64,
) -> Result<YearlyReportTable, ReportComputeError> {
    let report = load_report(pool, report_id, KIND_YEARLY, "年報の帳票ではありません").await?;
    let starts = load_starts(pool).await?;
    Ok(yearly_table(
        pool,
        &query.rows_session(),
        zone,
        &starts,
        &report,
        fiscal_year,
        now_ms,
    )
    .await?
    .0)
}

fn fiscal_start(report: &Report, fiscal_year: i32) -> Result<u32, ReportComputeError> {
    // 年度の終わり（始まりの月が 1 でなければ翌年）まで範囲に収める。
    if !(MIN_YEAR..=MAX_YEAR).contains(&fiscal_year) {
        return Err(ReportComputeError::Request(validation(
            "year",
            "年度が正しくありません",
        )));
    }
    let start_month = report
        .fiscal_year_start_month
        .unwrap_or(DEFAULT_FISCAL_YEAR_START_MONTH);
    let start_month = u32::try_from(start_month)
        .ok()
        .filter(|m| (1..=12).contains(m))
        .ok_or_else(|| {
            ReportComputeError::Request(validation("year", "年度の始まりの月が正しくありません"))
        })?;
    Ok(start_month)
}

async fn yearly_table(
    pool: &SqlitePool,
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    fiscal_year: i32,
    now_ms: i64,
) -> Result<(YearlyReportTable, Vec<TagRead>), ReportComputeError> {
    let start_month = fiscal_start(report, fiscal_year)?;
    let months: Vec<(i32, u32)> = (0..12_u32)
        .map(|i| {
            let index = start_month - 1 + i;
            (fiscal_year + (index / 12) as i32, index % 12 + 1)
        })
        .collect();
    let bounds: Vec<(i64, i64)> = months
        .iter()
        .map(|&(y, m)| {
            let (ny, nm) = next_month(y, m);
            (
                starts.start_ms(zone, LocalDate::new(y, m, 1)),
                starts.start_ms(zone, LocalDate::new(ny, nm, 1)),
            )
        })
        .collect();
    check_minute_aligned(&bounds, "year")?;
    let rows: Vec<ReportMonthRow> = months
        .iter()
        .zip(&bounds)
        .map(|(&(year, month), &(start_ms, end_ms))| ReportMonthRow {
            start_ms,
            end_ms,
            year,
            month,
        })
        .collect();
    let spans: Vec<Span> = months
        .iter()
        .zip(&bounds)
        .map(|(&(_, month), &(start_ms, end_ms))| Span {
            start_ms,
            end_ms,
            label: format!("{month} 月"),
        })
        .collect();
    let ComputedPages {
        pages,
        notes,
        reads,
    } = compute_pages(pool, session, report, &spans, now_ms).await?;
    let (from_ms, to_ms) = (bounds[0].0, bounds[11].1);
    let first = LocalDate::new(fiscal_year, start_month, 1);
    let next = LocalDate::new(fiscal_year + 1, start_month, 1);
    let last = LocalDate::from_epoch_ms((next.to_days_since_epoch() - 1) * DAY_MS, 0);
    let (period_start, period_end) = starts.period_labels(first, last);
    Ok((
        YearlyReportTable {
            report_id: report.id,
            name: report.name.clone(),
            title: report.title.clone().unwrap_or_else(|| report.name.clone()),
            stamp_labels: report.stamp_labels.clone(),
            revision: report.revision,
            fiscal_year,
            start_month,
            from_ms,
            to_ms,
            utc_offset_ms: zone.offset_at_ms(from_ms),
            day_start: starts.label_on(first),
            day_start_changes: starts.changes_within(first, last),
            period_start,
            period_end,
            sources_sealed: sources_sealed(session, zone, from_ms, to_ms, now_ms).await,
            rows,
            pages,
            notes,
        },
        reads,
    ))
}

/// 行の区間と見出し（注記の文に入る。日報「3 時」・月報「5 日」・年報「4 月」）。
#[derive(Debug, Clone)]
struct Span {
    start_ms: i64,
    end_ms: i64,
    label: String,
}

struct ComputedPages {
    pages: Vec<ComputedPage>,
    notes: Vec<ReportNote>,
    // 年報の完成判定には計算と同じグループの候補・積算の設定を使う。
    reads: Vec<TagRead>,
}

/// 日報・月報・年報に共通の計算: 行の区間 `spans` を `read_rows` で読み、ページごとの表と注記を作る
/// （モジュール doc「読み」「値」「欠測」）。`daily`・`monthly`・`yearly` はこれを呼ぶだけ。
async fn compute_pages(
    pool: &SqlitePool,
    session: &RowsSession<'_>,
    report: &Report,
    spans: &[Span],
    now_ms: i64,
) -> Result<ComputedPages, ReportComputeError> {
    let ranges: Vec<RowRange> = spans
        .iter()
        .map(|s| RowRange {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
        })
        .collect();

    // タグの今の設定とグループの候補。
    let items: Vec<&ReportItem> = report.pages.iter().flat_map(|p| &p.items).collect();
    let mut tag_ids: Vec<i64> = items.iter().map(|i| i.tag_id).collect();
    tag_ids.sort_unstable();
    tag_ids.dedup();
    let unavailable = |err: BantoError| ReportComputeError::Unavailable(format!("{err:?}"));
    let mut conn = pool
        .acquire()
        .await
        .map_err(|err| ReportComputeError::Unavailable(err.to_string()))?;
    let infos = tag_infos(&mut conn, &tag_ids).await.map_err(unavailable)?;
    let memberships = banto_tags::memberships_of(&mut conn, &tag_ids)
        .await
        .map_err(unavailable)?;
    drop(conn);

    let mut reads: Vec<TagRead> = Vec::new();
    for (&tag_id, (info, group_id)) in &infos {
        let mut groups: BTreeSet<i64> = memberships
            .iter()
            .filter(|(t, _)| *t == tag_id)
            .map(|(_, g)| *g)
            .collect();
        groups.insert(*group_id);
        let wants_integral = items
            .iter()
            .any(|i| i.tag_id == tag_id && i.aggregation == AGG_INTEGRAL);
        let integration = match (&info.effective, wants_integral) {
            (Some(effective), true) => integration_of(effective),
            _ => Integration::None,
        };
        reads.push(TagRead {
            tag_id,
            groups,
            integration,
        });
    }
    reads.sort_by_key(|r| r.tag_id);

    let read = checked_rows(session, &reads, &ranges).await?;

    let mut notes: Vec<ReportNote> = Vec::new();
    let pages = report
        .pages
        .iter()
        .enumerate()
        .map(|(p, page)| ComputedPage {
            heading: page.heading.clone(),
            items: page
                .items
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    compute_item(
                        p,
                        i,
                        item,
                        infos.get(&item.tag_id).map(|(info, _)| info),
                        read.get(&item.tag_id),
                        spans,
                        now_ms,
                        &mut notes,
                    )
                })
                .collect(),
        })
        .collect();
    Ok(ComputedPages {
        pages,
        notes,
        reads,
    })
}

fn read_error(err: TsQueryError) -> ReportComputeError {
    match err {
        err @ TsQueryError::Archive { .. } => ReportComputeError::Unreadable(err.to_string()),
        err => ReportComputeError::Unavailable(err.to_string()),
    }
}

async fn checked_rows(
    session: &RowsSession<'_>,
    reads: &[TagRead],
    ranges: &[RowRange],
) -> Result<HashMap<i64, TagRows>, ReportComputeError> {
    let read = read_tag_rows(session, reads, ranges)
        .await
        .map_err(read_error)?;
    // 読めない元が 1 つでもあれば、件数 0 の項目しか無くても帳票全体を誤りにする（§6.4）。
    let mut unreadable: Vec<String> = Vec::new();
    for (tag_id, tag_rows) in &read {
        for gap in &tag_rows.unreadable {
            unreadable.push(format!(
                "tag:{tag_id} {}[{}, {})",
                gap.source, gap.start_ms, gap.end_ms
            ));
        }
    }
    if !unreadable.is_empty() {
        unreadable.sort();
        unreadable.dedup();
        return Err(ReportComputeError::Unreadable(unreadable.join(" ")));
    }
    Ok(read)
}

fn row_value(item: &ReportItem, b: &banto_tsquery::RolledBucket) -> Option<f64> {
    match item.aggregation.as_str() {
        AGG_AVERAGE => b.numeric_mean,
        AGG_INTEGRAL => b.integral.or(b.counter_delta),
        AGG_ON_TIME => b.on_ms.map(|ms| ms as f64),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

#[allow(clippy::too_many_arguments)]
fn compute_item(
    page: usize,
    index: usize,
    item: &ReportItem,
    info: Option<&TagInfo>,
    rows: Option<&TagRows>,
    heads: &[Span],
    now_ms: i64,
    notes: &mut Vec<ReportNote>,
) -> ComputedItem {
    let heading = item
        .heading
        .clone()
        .or_else(|| info.map(|i| i.name.clone()))
        .unwrap_or_else(|| format!("タグ {}", item.tag_id));
    let note = |kind: NoteKind, message: String| ReportNote {
        page,
        item: index,
        kind,
        row: None,
        percent: None,
        stored_units: Vec::new(),
        message,
    };
    let unit = item.unit.clone().or_else(|| {
        (item.aggregation == AGG_AVERAGE)
            .then(|| info.and_then(|i| i.unit.clone()))
            .flatten()
    });
    let decimals = (item.aggregation != AGG_ON_TIME)
        .then(|| item.decimals.or_else(|| info.map(|i| i.decimals)))
        .flatten();

    // 当てられない項目（タグが無い・積算の設定が無い）。
    let not_applicable = match info {
        None => Some(note(
            NoteKind::TagMissing,
            format!(
                "{heading}: タグ（ID {}）が見つからないため空欄です。",
                item.tag_id
            ),
        )),
        Some(info) if item.aggregation == AGG_INTEGRAL && info.effective.is_none() => Some(note(
            NoteKind::NoIntegration,
            format!("{heading}: タグの積算の設定が無いため空欄です。"),
        )),
        _ => None,
    };
    let cells: Vec<ReportCell> = if let Some(n) = not_applicable {
        notes.push(n);
        heads
            .iter()
            .map(|h| ReportCell {
                value: None,
                state: if h.start_ms >= now_ms {
                    CellState::Pending
                } else {
                    CellState::NotApplicable
                },
                valid_ms: 0,
            })
            .collect()
    } else {
        heads
            .iter()
            .enumerate()
            .map(|(r, head)| {
                if head.start_ms >= now_ms {
                    return ReportCell {
                        value: None,
                        state: CellState::Pending,
                        valid_ms: 0,
                    };
                }
                let rolled = rows
                    .and_then(|t| t.rows.get(r))
                    .and_then(|v| v.rolled.as_ref());
                let value = rolled.and_then(|b| row_value(item, b));
                // 項目の集計に当てはまる型の行だけで、覆った時間を数える（途中で型が変わっても
                // 1 だった時間は bool の行、平均・積算は数値の行の分だけ）。
                let valid_ms = rolled.map_or(0, |b| match item.aggregation.as_str() {
                    AGG_ON_TIME => b.bool_valid_ms,
                    _ => b.numeric_valid_ms,
                });
                let length = head.end_ms - head.start_ms;
                let state = match value {
                    None => CellState::NoRecord,
                    Some(_) if (valid_ms as f64) < length as f64 * PARTIAL_BELOW_RATIO => {
                        CellState::Partial
                    }
                    Some(_) => CellState::Ok,
                };
                if state == CellState::Partial {
                    let percent = ((valid_ms.max(0) as i128 * 100) / i128::from(length)) as u32;
                    let mut n = note(
                        NoteKind::Partial,
                        format!(
                            "{heading}の{}は記録の一部が欠けています（記録の割合 {percent}%）",
                            head.label
                        ),
                    );
                    n.row = Some(r);
                    n.percent = Some(percent);
                    notes.push(n);
                }
                ReportCell {
                    value,
                    state,
                    valid_ms,
                }
            })
            .collect()
    };

    if let (Some(info), Some(tag_rows)) = (info, rows) {
        if item.aggregation == AGG_INTEGRAL && info.effective.is_some() && tag_rows.prev_not_found {
            notes.push(note(
                NoteKind::PrevNotFound,
                format!("{heading}は期間の前の値が無いため、最初の行は期間の中の増分だけです。"),
            ));
        }
        let mut stored: Vec<String> = Vec::new();
        for span in &tag_rows.unit_spans {
            let unit = norm_unit(span.unit.as_deref());
            if unit != info.unit {
                let label = unit.unwrap_or_default();
                if !stored.contains(&label) {
                    stored.push(label);
                }
            }
        }
        if !stored.is_empty() {
            let shown: Vec<&str> = stored
                .iter()
                .map(|u| if u.is_empty() { "なし" } else { u.as_str() })
                .collect();
            let mut n = note(
                NoteKind::UnitDiffers,
                format!(
                    "{heading}: この期間の一部は保存時の単位が今の設定と違います（保存時: {}、今: {}）。値はそのまま集計しています。",
                    shown.join("・"),
                    info.unit.as_deref().unwrap_or("なし")
                ),
            );
            n.stored_units = stored;
            notes.push(n);
        }
    }

    let tail = tail_of(item, &cells);
    ComputedItem {
        tag_id: item.tag_id,
        tag_name: info.map(|i| i.name.clone()),
        heading,
        aggregation: item.aggregation.clone(),
        unit,
        decimals,
        cells,
        tail,
    }
}

/// 値の和。順に足して有限ならそのまま（途中であふれた和は戻らないので、有限なら途中も
/// あふれていない）。あふれた（または途中で `inf - inf` になった）ときは、絶対値の最大で
/// 割って縮めてから足し、最後に掛け戻す（`[1e308, 1e308, -1e308]` は `1e308`）。
/// 掛け戻しもあふれる（本当に表せない）ときは `None`。
fn sum_without_overflow(values: &[f64]) -> Option<f64> {
    let plain: f64 = values.iter().sum();
    if plain.is_finite() {
        return Some(plain);
    }
    let scale = values.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
    if scale == 0.0 || !scale.is_finite() {
        return None;
    }
    let scaled: f64 = values.iter().map(|v| v / scale).sum();
    Some(scaled * scale).filter(|s| s.is_finite())
}

/// 平均。和が有限なら和 ÷ 個数。あふれるときは縮めた和から求め、最小・最大の間に収める
/// （平均は必ずその間にあるので、丸めで外へ出た分を戻すだけ。あふれない）。
fn mean_without_overflow(values: &[f64], min: f64, max: f64) -> f64 {
    let n = values.len() as f64;
    let plain: f64 = values.iter().sum();
    if plain.is_finite() {
        return plain / n;
    }
    let scale = values.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
    let scaled: f64 = values.iter().map(|v| v / scale).sum();
    ((scaled / n) * scale).clamp(min, max)
}

/// 末尾の行（行の値から。モジュール doc「末尾の行」）。和・平均は途中であふれないように
/// 出す（[`sum_without_overflow`]・[`mean_without_overflow`]）。和が表せないときは
/// `out_of_range`（値は `null`）。
fn tail_of(item: &ReportItem, cells: &[ReportCell]) -> ReportTail {
    let values: Vec<f64> = cells.iter().filter_map(|c| c.value).collect();
    let incomplete = cells.iter().any(|c| {
        matches!(
            c.state,
            CellState::NoRecord | CellState::Partial | CellState::NotApplicable
        )
    });
    let cell = |on: bool, value: Option<f64>, out_of_range: bool| {
        on.then_some(TailCell {
            value,
            out_of_range,
            incomplete,
        })
    };
    if values.is_empty() {
        return ReportTail {
            max: cell(item.tail_max, None, false),
            min: cell(item.tail_min, None, false),
            avg: cell(item.tail_avg, None, false),
            sum: cell(item.tail_sum, None, false),
        };
    }
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let sum = sum_without_overflow(&values);
    ReportTail {
        max: cell(item.tail_max, Some(max), false),
        min: cell(item.tail_min, Some(min), false),
        avg: cell(
            item.tail_avg,
            Some(mean_without_overflow(&values, min, max)),
            false,
        ),
        sum: cell(item.tail_sum, sum, sum.is_none()),
    }
}

/// 完成判定の材料（#1232 段 4b）。締め残しや元の変更の確認と保存は呼び出し側で行う。
#[derive(Debug)]
pub struct Completion {
    /// 途中経過と同じ、丸める前の表・末尾の行・注記。
    pub table: serde_json::Value,
    /// 本体とカウンタのさかのぼりを含む、実際に計算したセッションの元。
    pub used: UsedSources,
    pub from_ms: i64,
    pub to_ms: i64,
    pub utc_offset_ms: i64,
    /// 計算に使った 1 日の始まりの設定の版。保存のときに今の版と照合する（#1628）。
    pub day_start_version: i64,
    /// 期間の UTC の範囲に掛かるローカルの日付（YYYYMMDD、昇順。元のファイルの日付）。1 日の始まりが
    /// 0 時でなければ最後の日の翌日も入る。さかのぼりの日は含めない。
    pub days: Vec<String>,
    /// 「記録なし」の行がある（年報は日の行も含む）。
    pub missing: bool,
    /// 手動確認用。年報では月の表に表れない欠測日も含める。
    pub missing_fields: Vec<String>,
    /// 「このまま完成」でも確定できない。
    pub unusable: bool,
}

/// 対象の暦日を `[初日, 翌期間の初日)` の通日で持つ。UTC で 24 時間ずつ進めない。
fn calendar(report: &Report, period: &str) -> Result<std::ops::Range<i64>, ReportComputeError> {
    let (start, end) = match report.kind.as_str() {
        KIND_DAILY => {
            let date = parse_report_date(period).map_err(ReportComputeError::Request)?;
            check_day(date)?;
            let day = date.to_days_since_epoch();
            return Ok(day..day + 1);
        }
        KIND_MONTHLY => {
            let (year, month) = parse_report_month(period).map_err(ReportComputeError::Request)?;
            check_month(year, month)?;
            let (y, m) = next_month(year, month);
            (LocalDate::new(year, month, 1), LocalDate::new(y, m, 1))
        }
        KIND_YEARLY => {
            let year = parse_report_year(period).map_err(ReportComputeError::Request)?;
            let month = fiscal_start(report, year)?;
            (
                LocalDate::new(year, month, 1),
                LocalDate::new(year + 1, month, 1),
            )
        }
        _ => {
            return Err(ReportComputeError::Request(validation(
                "kind",
                "帳票の種類が正しくありません",
            )))
        }
    };
    Ok(start.to_days_since_epoch()..end.to_days_since_epoch())
}

/// 読み出しができないときにも使える、対象期間の UTC の両端（終端は含まない）。
pub(crate) fn completion_bounds(
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    period: &str,
) -> Result<(i64, i64), ReportComputeError> {
    let days = calendar(report, period)?;
    let start_ms = |day: i64| starts.start_ms(zone, LocalDate::from_epoch_ms(day * DAY_MS, 0));
    let bounds = (start_ms(days.start), start_ms(days.end));
    check_minute_aligned(&[bounds], "period")?;
    Ok(bounds)
}

/// 件数 × 絶対値の最大の和がこれ以下のタグは、期間の中のどの区間で足しても桁あふれしない。
const NO_OVERFLOW_TOTAL: f64 = 1e280;

/// 日の並び `days`（昇順・隙間なし）を、日の境の前後の正時で切った行。正時でない境は行の途中に
/// 入る。最初と最後の端は切り上げず、窓を `days` と同じにする。境が全部正時なら `days` と同じ。
fn hour_rows(days: &[RowRange]) -> Vec<RowRange> {
    let (Some(first), Some(last)) = (days.first(), days.last()) else {
        return Vec::new();
    };
    let mut cuts: Vec<i64> = days
        .iter()
        .flat_map(|d| [d.start_ms, d.end_ms])
        .flat_map(|at| {
            let head = at - at.rem_euclid(HOUR_MS);
            let next = if head == at { at } else { head + HOUR_MS };
            [head, next]
        })
        .map(|at| at.clamp(first.start_ms, last.end_ms))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .map(|w| RowRange {
            start_ms: w[0],
            end_ms: w[1],
        })
        .collect()
}

/// `day` に項目の値があるか。日の中に丸ごと入る行に値があれば `Some(true)`、日に掛かるどの行にも
/// 無ければ `Some(false)`。日の境をまたぐ行にだけあれば、どちらの日の値か分からないので `None`。
///
/// 平均・積算（率・リングカウンタ）・1 だった時間は、合う型の値が区間に 1 つでもあれば求まり、
/// 無ければ求まらない（`banto_tarchive::roll_up`。リングカウンタの前の値は大きさを変えるだけ）。
/// だから行に分けて見ても、1 日の区間で見ても、あるなしは同じになる。
fn day_has_value(item: &ReportItem, rows: Option<&TagRows>, day: &RowRange) -> Option<bool> {
    let rows = rows.map_or(&[][..], |r| &r.rows[..]);
    let from = rows.partition_point(|r| r.end_ms <= day.start_ms);
    let mut found = Some(false);
    for row in rows[from..].iter().take_while(|r| r.start_ms < day.end_ms) {
        if row
            .rolled
            .as_ref()
            .and_then(|b| row_value(item, b))
            .is_some()
        {
            if day.start_ms <= row.start_ms && row.end_ms <= day.end_ms {
                return Some(true);
            }
            found = None;
        }
    }
    found
}

/// 値がとても大きく、区間の取り方で和があふれうるか。あふれは読みの誤りになるので、日の区間
/// そのもので確かめる。
fn may_overflow(read: &TagRead, rows: &TagRows) -> bool {
    let ring = match read.integration {
        Integration::RingCounter { ring_size } => ring_size,
        _ => 0.0,
    };
    let total: f64 = rows
        .rows
        .iter()
        .filter_map(|r| r.rolled.as_ref())
        .map(|b| b.count as f64 * (b.min.abs().max(b.max.abs()) + ring))
        .sum();
    // 和があふれて無限大になったときも含む。
    total > NO_OVERFLOW_TOTAL
}

/// 年報の表では 1 日の記録なしを「一部欠け」としか判定できない。完成時だけ、月の行と
/// 同じ読みの設定・同じ窓で日ごとの集計も確かめる（§5.5）。表の値は日から合成しない。
///
/// 要るのは値のあるなしだけなので、日の境が正時でなければ（08:30 始まり）、先に正時で切った行
/// （[`hour_rows`]）を読む。期間の両端のほかは 1 時間の集計だけで済み、全部の日の 1 分の集計を
/// 開かない（#1628）。境の 1 時間にしか値が無く、どちらの日のものか分からない日
/// （[`day_has_value`]）だけ、本来の境で読み直す。どの読みも窓・グループが月の行と同じなので、
/// 使った元の記録は増えない。境が全部正時なら、日の行を 1 回読むだけ。
async fn missing_days(
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    reads: &[TagRead],
    dates: &[LocalDate],
) -> Result<Vec<Vec<String>>, ReportComputeError> {
    let bounds: Vec<_> = dates.iter().map(|d| starts.day_bounds(zone, *d)).collect();
    check_minute_aligned(&bounds, "year")?;
    let days: Vec<_> = bounds
        .into_iter()
        .map(|(start_ms, end_ms)| RowRange { start_ms, end_ms })
        .collect();
    let items: Vec<&ReportItem> = report.pages.iter().flat_map(|p| &p.items).collect();
    let rows = hour_rows(&days);
    let on_the_hour = rows == days;
    let read = match checked_rows(session, reads, &rows).await {
        Ok(read) => Some(read),
        Err(err) if on_the_hour => return Err(err),
        // 細かい行だけの誤り（打ち消し合う値の途中のあふれ）かもしれないので、日の区間で決める。
        Err(_) => None,
    };
    let overflowing: BTreeSet<i64> = reads
        .iter()
        .filter(|_| !on_the_hour)
        .filter(|r| {
            read.as_ref()
                .and_then(|read| read.get(&r.tag_id))
                .is_some_and(|rows| may_overflow(r, rows))
        })
        .map(|r| r.tag_id)
        .collect();
    let mut found: Vec<Vec<Option<bool>>> = items
        .iter()
        .map(|item| {
            let judge = |day| match &read {
                Some(read) if !overflowing.contains(&item.tag_id) => {
                    day_has_value(item, read.get(&item.tag_id), day)
                }
                _ => None,
            };
            days.iter().map(judge).collect()
        })
        .collect();

    // 決まらなかった日とタグだけ、日の区間を行にして読み直す。間は埋めて窓を変えない。
    let mut open_tags = BTreeSet::new();
    let mut open_days = BTreeSet::new();
    for (item, found) in items.iter().zip(&found) {
        for (day, _) in found.iter().enumerate().filter(|(_, f)| f.is_none()) {
            open_tags.insert(item.tag_id);
            open_days.insert(day);
        }
    }
    if let (Some(first), Some(last), false) = (days.first(), days.last(), open_days.is_empty()) {
        let mut rows = Vec::new();
        let mut at = first.start_ms;
        let fill = |rows: &mut Vec<RowRange>, start_ms, end_ms| {
            if start_ms < end_ms {
                rows.push(RowRange { start_ms, end_ms });
            }
        };
        for &day in &open_days {
            fill(&mut rows, at, days[day].start_ms);
            rows.push(days[day]);
            at = days[day].end_ms;
        }
        fill(&mut rows, at, last.end_ms);
        let reads: Vec<TagRead> = reads
            .iter()
            .filter(|r| open_tags.contains(&r.tag_id))
            .cloned()
            .collect();
        let read = checked_rows(session, &reads, &rows).await?;
        for (item, found) in items.iter().zip(&mut found) {
            for (day, found) in days.iter().zip(found).filter(|(_, f)| f.is_none()) {
                *found = day_has_value(item, read.get(&item.tag_id), day);
            }
        }
    }
    Ok(found
        .iter()
        .map(|found| {
            dates
                .iter()
                .zip(found)
                .filter(|(_, found)| **found != Some(true))
                .map(|(date, _)| iso_date(*date))
                .collect()
        })
        .collect())
}

/// 今の 1 日の始まりの設定を読んで [`completion_with`] を呼ぶ。
pub async fn completion(
    pool: &SqlitePool,
    query: &TsQuery,
    zone: &dyn LocalZone,
    report: &Report,
    period: &str,
    now_ms: i64,
) -> Result<Completion, ReportComputeError> {
    let starts = load_starts(pool).await?;
    completion_with(pool, query, zone, &starts, report, period, now_ms).await
}

/// 指定された定義と 1 日の始まりの設定の写しで計算する。途中で定義を読み直さず、全ての読みが終わってから
/// そのセッションの元を受け取る。読めない元は「記録なし」にせず誤りのまま返す。
pub(crate) async fn completion_with(
    pool: &SqlitePool,
    query: &TsQuery,
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    period: &str,
    now_ms: i64,
) -> Result<Completion, ReportComputeError> {
    let dates: Vec<_> = calendar(report, period)?
        .map(|day| LocalDate::from_epoch_ms(day * DAY_MS, 0))
        .collect();
    let first = dates[0];
    let session = query.rows_session();
    let mut hours = Vec::new();
    let (table, pages, from_ms, to_ms, utc_offset_ms, annual_reads) = match report.kind.as_str() {
        KIND_DAILY => {
            let t = daily_table(pool, &session, zone, starts, report, first, now_ms).await?;
            hours = hour_labels(first, &t.rows);
            (
                serde_json::to_value(&t),
                t.pages,
                t.from_ms,
                t.to_ms,
                t.utc_offset_ms,
                None,
            )
        }
        KIND_MONTHLY => {
            let t = monthly_table(
                pool,
                &session,
                zone,
                starts,
                report,
                first.year,
                first.month,
                now_ms,
            )
            .await?;
            (
                serde_json::to_value(&t),
                t.pages,
                t.from_ms,
                t.to_ms,
                t.utc_offset_ms,
                None,
            )
        }
        KIND_YEARLY => {
            let (t, reads) =
                yearly_table(pool, &session, zone, starts, report, first.year, now_ms).await?;
            (
                serde_json::to_value(&t),
                t.pages,
                t.from_ms,
                t.to_ms,
                t.utc_offset_ms,
                Some(reads),
            )
        }
        _ => unreachable!("calendar で検証済み"),
    };
    let mut table = table.map_err(|err| ReportComputeError::Unavailable(err.to_string()))?;
    let unusable = now_ms < to_ms
        || pages
            .iter()
            .flat_map(|p| &p.items)
            .flat_map(|i| &i.cells)
            .any(|cell| matches!(cell.state, CellState::Pending | CellState::NotApplicable));
    let mut days = match annual_reads.filter(|_| !unusable) {
        Some(reads) => missing_days(&session, zone, starts, report, &reads, &dates).await?,
        None => Vec::new(),
    }
    .into_iter();
    let mut missing_fields = Vec::new();
    for (page_index, page) in pages.iter().enumerate() {
        for (column, item) in page.items.iter().enumerate() {
            let mut labels = Vec::new();
            for (index, cell) in item.cells.iter().enumerate() {
                if cell.state != CellState::NoRecord {
                    continue;
                }
                let row = &table["rows"][index];
                labels.push(match report.kind.as_str() {
                    KIND_DAILY => {
                        format!("{}（{}行目）", hours[index].replace(' ', ""), index + 1)
                    }
                    KIND_MONTHLY => format!("{}日", index + 1),
                    _ => format!("{}年{}月", row["year"], row["month"]),
                });
            }
            if let Some(dates) = days.next() {
                labels.extend(dates);
            }
            if !labels.is_empty() {
                missing_fields.push(format!(
                    "{}ページ {}列目 {}：{}",
                    page_index + 1,
                    column + 1,
                    item.heading,
                    labels.join("、")
                ));
            }
        }
    }
    // 表の `sourcesSealed` で確かめ済みなら同じ窓になる。確かめられなければ、ここで誤りにする。
    record_edge_days(&session, zone, from_ms, to_ms)
        .await
        .map_err(read_error)?;
    // 表を作ったときは確かめられず、今は確かめられたのかもしれない。返す元の一覧で決め直す。
    let used = session.used_sources();
    let days = source_days(zone, from_ms, to_ms);
    table["sourcesSealed"] = sealed(&used, &days, from_ms, to_ms, now_ms).into();
    Ok(Completion {
        table,
        used,
        from_ms,
        to_ms,
        utc_offset_ms,
        day_start_version: starts.version(),
        days,
        missing: !missing_fields.is_empty(),
        missing_fields,
        unusable,
    })
}

#[cfg(test)]
mod tests;
