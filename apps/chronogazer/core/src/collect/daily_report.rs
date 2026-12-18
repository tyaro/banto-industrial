//! 日報帳票のための読み出し（#1207 R3 の日報）: 「日報」ページで選んだ表示グループ・
//! **1 日**のタグについて、**1 時間ごと**の最小・最大・平均・件数と、**その日全体**の
//! 最小・最大・平均・件数をデータファイル（`banto-tsquery`）から返す口。帳票の
//! 組み立て・印刷は画面の側で、ここは値を返すだけ。期間 CSV（[`super::export`]）の
//! 双子で、検証・経路・絞り・「理由を返さない」作法を揃えている。
//!
//! # 形と経路
//!
//! * REST `GET /api/collect/daily-report?tagIds=1,2&fromMs=&toMs=` と Tauri
//!   `collect_daily_report` の双子。どちらも [`validate_daily_report_request`] →
//!   [`CollectorService::daily_report`] の**同じ 2 つの関数**を通る。
//! * 床は読み取りと同じ `viewer` 以上。読み取りなので監査しない。収集の操作キューは
//!   通らない。結末は [`Readout`]（`notRunning` は返さない。読めなかった・時間切れは
//!   [`Readout::Unavailable`]、理由はログだけ。2 段目の元が読めないときだけ 422、下の「2 段目」）。
//! * 常に履歴の「長い読み出し」と同じ絞り（[`run_long_read`]）を通す。
//!
//! # 「1 日」の範囲（半開区間）
//!
//! 画面が**ローカルの 0 時**を `fromMs`、**翌日のローカル 0 時**を `toMs` として渡す
//! （タイムゾーンの扱いは画面の側。夏時間の日は 23 / 25 時間になる）。日は
//! **`[fromMs, toMs)`（`toMs` を含まない）**。一方 `banto-tsquery` の
//! `read_binned_stats` / `aggregate` は**両端を含む**ので、tsquery には
//! **`toMs - 1`** を渡す。こうしないと、翌日 0 時ちょうどのサンプルが日の合計に入り、
//! 幅が 1 時間の倍数のときは 25 本目の（ほぼ空の）区間も増える。
//!
//! **日の合計は時間ごとの値と同じ 1 回の読み出し**（`read_binned_stats`）から、
//! 区間の最小の最小・最大の最大・件数の合計・合計値の合計 ÷ 件数（件数で重みを付けた
//! 平均）として組む（[`merge_day`]）。`aggregate` を別に呼ぶと、収集中に 2 回の読み出しの
//! 間でサンプルが増え、日の件数・最小・最大が時間の行と食い違うことがあるため。
//!
//! # 上限
//!
//! * タグは 1〜[`DAILY_REPORT_MAX_TAGS`] 本（重複は 1 本。期間 CSV と同じ文言）、
//! * 期間 `toMs - fromMs` は [`DAILY_REPORT_MIN_WINDOW_MS`]（1 時間）以上
//!   [`DAILY_REPORT_MAX_WINDOW_MS`]（25 時間）以下。区間の幅は 1 時間固定
//!   （[`DAILY_REPORT_BIN_MS`]）で、区間は `fromMs + i * 1 時間` から
//!   `ceil(幅 / 1 時間)` 本（最大 25）。
//!
//! # 返すもの
//!
//! [`CollectDailyReport::tags`] は**要求順**でレジストリに居るタグだけ（列の定義）。
//! 居ないタグは [`CollectDailyReport::unknown_tag_ids`]。[`DailyReportHour::values`]・
//! [`CollectDailyReport::day`] は `tags` と同じ長さ・順で、サンプルが無い（または
//! 最小・最大・平均が非有限の）タグは `null`（期間 CSV と同じ。非有限は欠測として扱う）。
//! 日の合計は、サンプルのある区間のどれかに非有限があれば（時間の行と同じく）`null`、
//! なければ時間の行から組んだ値で、**時間の行と必ず一致する**（件数は時間の件数の和）。
//! 時間の行は**サンプルが無くても必ず出す**（全タグ `null`）。
//!
//! シミュレーション接続の値は記録されない（`null`）。タグを別グループへ移す前の値は
//! 読めない（履歴と同じ割り切り）。
//!
//! # 単位（#1306、2026-12-07 オーナー決定）
//!
//! 単位の変更はたいてい表示の付け直しで、後から付けた**今のタグの単位が正しい**。
//! [`DailyReportTag::unit`] はタグの今の単位（レジストリの `tags.unit`。空・未設定は `null`）で、
//! 日の途中で単位を変えても日報は断らず、値は換算せず保存したまま集計する。保存時の単位は
//! [`DailyReportTag::unit_spans`]（`read_binned_stats` の `BinnedStats::unit_spans`、時間の
//! 区間の頭の時刻で両端を含む）で返し、画面（印刷も）は今の単位と違う区間があるタグを注記する。
//!
//! # 2 段目（#1306 読み出し ④）
//!
//! 締めた日は 2 段目（Parquet、[`banto_historian::archive`]）からも読む（`TsQuery::with_archive(archive_root(..))`。
//! 期間 CSV・トレンドと同じ組み立てで、デスクトップはパス、サービスは握ったフォルダ）。
//! `read_binned_stats` は同じ元・読み分けで、和は生の値から補償付きで寄せる（#1453）。tstore の
//! SQLite を消した後も、締めた日の日報は同じ値で出る。
//!
//! 2 段目の元が読めない・欠けている・印と合わない（`TsQueryError::Archive`、または誤りに
//! ならなかった欠測 `BinnedStats::gaps` が空でない）ときは、空の結果や `Unavailable` にせず
//! **422（`fromMs`、[`ARCHIVE_UNREADABLE_MESSAGE`]）**で区別する（欠けた日報を完全なものと
//! 取り違えさせない。期間 CSV と同じ形。#1449 のオーナーのレビューの宿題）。パスや理由はログだけ。
//!
//! **ファイルの間で時刻が重なるとき（意図した差）**: 時計の変更などで tstore のファイルの間で
//! 時刻が重なると、置き場ありの読み（日報はこちら）は重なる元の**後から書かれた方の行**を採る
//! （後勝ち。例: 同じ時刻に旧 10・新 20 → 件数 1・平均 20）。置き場なしの `read_binned_stats`
//! （tsquery の `sum_tstore_files`。日報はもう使わない）は両方の行を足す（件数 2・平均 15）。
//! 日報の値は SQLite を消す前と後で同じ（どちらも後勝ち）で、置き場なしとの差は意図したもの。
//!
//! ④ の残り（この口には入れない）: 積算の直前の値（`find_prev_value`）、#1437 のグループを
//! またぐ重なりの規則（帳票 #1232 の側）、補正の印の読み分け（③b-2）。

use banto_core::{BantoError, FieldError};
use banto_tsquery::{TagStat, TsQuery, TsQueryError};
use banto_tstore::LocalDate;

use crate::reports::compute::{
    daily, monthly, yearly, DailyReportTable, LocalZone, MonthlyReportTable, ReportComputeError,
    SystemZone, YearlyReportTable,
};
use crate::reports::finals::{
    actions::{self, CompleteRequest, FinalRow, FinalStatus, FinalTarget},
    FinalService, ManualCompletion,
};
use crate::reports::{KIND_MONTHLY, KIND_YEARLY};
use banto_historian::archive::archive_root;

use super::history::{public_unit_spans, HistoryUnitSpan};
use serde::Serialize;
use sqlx::SqlitePool;

use super::history::{
    field_error, run_long_read, tag_placements, LongReadStop, TagPlacement,
    HISTORY_LONG_READ_TIMEOUT,
};
use super::{CollectorService, Readout};

/// 日報に載せるタグの本数の上限（1 枚の横幅に収めるため 8 本のまま。
/// trend-design.md §6、#1207・#1231 PR 5a）。
pub const DAILY_REPORT_MAX_TAGS: usize = 8;

/// 区間の幅（1 時間、固定）。
pub const DAILY_REPORT_BIN_MS: i64 = 3_600_000;

/// 期間の下限（1 時間）。
pub const DAILY_REPORT_MIN_WINDOW_MS: i64 = DAILY_REPORT_BIN_MS;

/// 期間の上限（25 時間 = 夏時間の日）。
pub const DAILY_REPORT_MAX_WINDOW_MS: i64 = 25 * DAILY_REPORT_BIN_MS;

/// 2 段目の元が読めないときの文言（`fromMs`。期間 CSV の文言にそろえる）。
const ARCHIVE_UNREADABLE_MESSAGE: &str = "この日の記録の一部（2 段目に書き出した締めた日のファイル）が読めないか欠けているため日報を作れません。日付を変えるか、管理者に確認してください";

/// 検証を通った日報の要求。**[`validate_daily_report_request`] でしか作れない**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyReportRequest {
    tag_ids: Vec<i64>,
    from_ms: i64,
    to_ms: i64,
}

impl DailyReportRequest {
    pub fn tag_ids(&self) -> &[i64] {
        &self.tag_ids
    }
}

/// 最小・最大・平均・件数（1 タグの 1 区間、または 1 日全体）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct DailyReportStat {
    pub min: f64,
    pub max: f64,
    pub avg: f64,
    pub count: i64,
}

/// 1 時間ぶんの行。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct DailyReportHour {
    /// 区間の始まり（UTC epoch ミリ秒）。
    pub t_ms: i64,
    /// [`CollectDailyReport::tags`] と同じ長さ・順。サンプルが無いタグは `null`。
    pub values: Vec<Option<DailyReportStat>>,
}

/// 列（タグ）の定義。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct DailyReportTag {
    pub tag_id: i64,
    /// レジストリ上シミュレーション接続か（値は記録されない）。
    pub simulation: bool,
    /// タグの**今の単位**（空・未設定は `null`。モジュール doc「単位」）。
    pub unit: Option<String>,
    /// 値を出した元の**保存時の単位**の区間（時間の区間の頭の時刻で両端を含む、昇順。値の
    /// 無いタグは空）。今の単位と違う区間があれば画面が注記する（値はそのまま）。
    pub unit_spans: Vec<HistoryUnitSpan>,
}

/// 日報の読み出し結果（[`Readout::Ready`] の中身）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct CollectDailyReport {
    pub from_ms: i64,
    pub to_ms: i64,
    /// 常に 3_600_000。
    pub interval_ms: i64,
    /// 列。要求順（重複は除く）。レジストリに居ないタグは含まない。
    pub tags: Vec<DailyReportTag>,
    pub unknown_tag_ids: Vec<i64>,
    /// 時刻の昇順。サンプルが無い時間も行は出す。
    pub hours: Vec<DailyReportHour>,
    /// `tags` と同じ長さ・順の、その日全体の統計量。サンプルが無いタグは `null`。
    pub day: Vec<Option<DailyReportStat>>,
}

/// 日報の要求を検証する。REST と Tauri の**両方がここを通る**。誤りはすべて
/// `field_errors` に並べて返す（フィールド名はワイヤの綴り）。
pub fn validate_daily_report_request(
    tag_ids: &[i64],
    from_ms: i64,
    to_ms: i64,
) -> Result<DailyReportRequest, BantoError> {
    let mut errors: Vec<FieldError> = Vec::new();

    let mut unique: Vec<i64> = Vec::with_capacity(tag_ids.len());
    for &id in tag_ids {
        if !unique.contains(&id) {
            unique.push(id);
        }
    }
    if unique.is_empty() {
        errors.push(field_error("tagIds", "タグを 1 つ以上指定してください"));
    } else if unique.len() > DAILY_REPORT_MAX_TAGS {
        errors.push(field_error(
            "tagIds",
            format!(
                "タグは {DAILY_REPORT_MAX_TAGS} 個までです（{} 個）",
                unique.len()
            ),
        ));
    }

    let width = i128::from(to_ms) - i128::from(from_ms);
    if width < i128::from(DAILY_REPORT_MIN_WINDOW_MS) {
        errors.push(field_error(
            "toMs",
            format!(
                "期間は {} 時間以上にしてください",
                DAILY_REPORT_MIN_WINDOW_MS / DAILY_REPORT_BIN_MS
            ),
        ));
    } else if width > i128::from(DAILY_REPORT_MAX_WINDOW_MS) {
        errors.push(field_error(
            "toMs",
            format!(
                "期間は {} 時間以内にしてください",
                DAILY_REPORT_MAX_WINDOW_MS / DAILY_REPORT_BIN_MS
            ),
        ));
    }

    if errors.is_empty() {
        Ok(DailyReportRequest {
            tag_ids: unique,
            from_ms,
            to_ms,
        })
    } else {
        Err(BantoError::Validation {
            field_errors: errors,
        })
    }
}

/// 読み出しが失敗した理由（ログだけ）。
#[derive(Debug)]
enum DailyReportReadError {
    Registry(sqlx::Error),
    Store(TsQueryError),
    /// 2 段目（締めた日の Parquet）の元が読めない・欠けている・印と合わない
    /// （[`TsQueryError::Archive`]。利用者には日報を作れないことを 422 で返す）。
    Archive(TsQueryError),
    /// 誤りにはならなかったが、2 段目の印が示す範囲の元が読めなかった
    /// （[`banto_tsquery::BinnedStats::gaps`]。「そもそも記録が無い」時間は欠測ではない）。
    ArchiveGap {
        group_key: String,
        gaps: Vec<banto_tsquery::RawGap>,
    },
}

impl std::fmt::Display for DailyReportReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry(err) => write!(f, "レジストリ: {err}"),
            Self::Store(err) => write!(f, "データファイル: {err}"),
            Self::Archive(err) => write!(f, "2 段目: {err}"),
            Self::ArchiveGap { group_key, gaps } => {
                write!(f, "2 段目: {group_key} の読めない元")?;
                for gap in gaps {
                    write!(f, " {}[{}, {})", gap.source, gap.start_ms, gap.end_ms)?;
                }
                Ok(())
            }
        }
    }
}

/// `banto_tsquery` の誤りを日報の誤りに写す（`Archive` だけ利用者に見せる）。
fn store_error(err: TsQueryError) -> DailyReportReadError {
    match err {
        err @ TsQueryError::Archive { .. } => DailyReportReadError::Archive(err),
        err => DailyReportReadError::Store(err),
    }
}

/// 読み出しの失敗を日報の結果に写す。`Archive`・`ArchiveGap`（2 段目の元が読めない）は
/// 利用者に見せる誤り（`Err`、422、`fromMs`）で、あとはログに残して `Unavailable`。
fn map_read_error(err: DailyReportReadError) -> Result<Readout<CollectDailyReport>, BantoError> {
    match err {
        err @ (DailyReportReadError::Archive(_) | DailyReportReadError::ArchiveGap { .. }) => {
            eprintln!("banto: 日報の 2 段目の読み出しに失敗しました: {err}");
            Err(BantoError::Validation {
                field_errors: vec![field_error("fromMs", ARCHIVE_UNREADABLE_MESSAGE)],
            })
        }
        err => {
            eprintln!("banto: 日報の読み出しに失敗しました: {err}");
            Ok(Readout::Unavailable)
        }
    }
}

/// 3 つとも有限で件数が 1 以上のときだけ統計量にする（非有限は欠測と同じ `None`）。
fn stat_of(min: f64, max: f64, avg: f64, count: i64) -> Option<DailyReportStat> {
    (count > 0 && min.is_finite() && max.is_finite() && avg.is_finite()).then_some(
        DailyReportStat {
            min,
            max,
            avg,
            count,
        },
    )
}

/// 日の合計を、時間ごとの区間（同じ 1 回の読み出し）から組む。サンプルのある区間
/// （`Some`）だけを見て、どれかの最小・最大・合計・平均が非有限なら `None`（時間の行と
/// 同じく、非有限のサンプルは日も欠測にする）。そうでなければ最小の最小・最大の最大・
/// 件数の和・合計値の和 ÷ 件数の和。件数の和が 0（サンプルなし）も `None`。
fn merge_day<'a>(bins: impl IntoIterator<Item = Option<&'a TagStat>>) -> Option<DailyReportStat> {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut sum = 0.0_f64;
    let mut count = 0_i64;
    for s in bins.into_iter().flatten() {
        if !(s.min.is_finite() && s.max.is_finite() && s.sum.is_finite() && s.avg.is_finite()) {
            return None;
        }
        min = min.min(s.min);
        max = max.max(s.max);
        sum += s.sum;
        count = count.saturating_add(s.count);
    }
    if count <= 0 {
        return None;
    }
    stat_of(min, max, sum / count as f64, count)
}

/// 日報の本体（上限・打ち切りの外側は [`CollectorService::daily_report`]）。
async fn read_daily_report(
    pool: &SqlitePool,
    query: &TsQuery,
    request: &DailyReportRequest,
) -> Result<CollectDailyReport, DailyReportReadError> {
    let placements = tag_placements(pool, &request.tag_ids)
        .await
        .map_err(DailyReportReadError::Registry)?;

    // 列: 要求順で、レジストリに居るタグだけ。
    let mut tags: Vec<DailyReportTag> = Vec::new();
    let mut unknown_tag_ids: Vec<i64> = Vec::new();
    for id in &request.tag_ids {
        match placements.get(id) {
            Some(TagPlacement {
                simulation, unit, ..
            }) => tags.push(DailyReportTag {
                tag_id: *id,
                simulation: *simulation,
                unit: unit.clone(),
                unit_spans: Vec::new(),
            }),
            None => unknown_tag_ids.push(*id),
        }
    }

    // 今の所属グループで束ねる（最初に現れた順）。(グループ, [(列の番号, タグ ID)])
    let mut groups: Vec<(i64, Vec<(usize, i64)>)> = Vec::new();
    for (column, tag) in tags.iter().enumerate() {
        let group_id = placements[&tag.tag_id].group_id;
        match groups.iter_mut().find(|(g, _)| *g == group_id) {
            Some((_, ids)) => ids.push((column, tag.tag_id)),
            None => groups.push((group_id, vec![(column, tag.tag_id)])),
        }
    }

    // 日は `[fromMs, toMs)`、tsquery は両端を含むので `toMs - 1` を渡す
    // （モジュール doc「「1 日」の範囲」）。検証が幅 1 時間以上を保証する。
    let last_ms = request.to_ms - 1;
    let bin_count =
        (request.to_ms - request.from_ms + DAILY_REPORT_BIN_MS - 1) / DAILY_REPORT_BIN_MS;
    let width = tags.len();
    let mut hours: Vec<DailyReportHour> = (0..bin_count)
        .map(|i| DailyReportHour {
            t_ms: request.from_ms + i * DAILY_REPORT_BIN_MS,
            values: vec![None; width],
        })
        .collect();
    let mut day: Vec<Option<DailyReportStat>> = vec![None; width];

    for (group_id, members) in &groups {
        let group_key = format!("grp:{group_id}");
        let keys: Vec<String> = members.iter().map(|(_, id)| format!("tag:{id}")).collect();

        let stats = query
            .read_binned_stats(
                &group_key,
                &keys,
                request.from_ms,
                last_ms,
                DAILY_REPORT_BIN_MS,
            )
            .await
            .map_err(store_error)?;
        if !stats.gaps.is_empty() {
            return Err(DailyReportReadError::ArchiveGap {
                group_key,
                gaps: stats.gaps,
            });
        }
        for (offset, (column, _)) in members.iter().enumerate() {
            tags[*column].unit_spans = public_unit_spans(stats.unit_spans.get(offset));
        }
        for (index, bin) in stats.bins.iter().enumerate() {
            let Some(hour) = hours.get_mut(index) else {
                continue;
            };
            for (offset, (column, _)) in members.iter().enumerate() {
                hour.values[*column] = bin
                    .tags
                    .get(offset)
                    .copied()
                    .flatten()
                    .and_then(|s| stat_of(s.min, s.max, s.avg, s.count));
            }
        }

        // 日の合計は同じ `stats` から（2 回目の読み出しはしない）。
        for (offset, (column, _)) in members.iter().enumerate() {
            day[*column] = merge_day(
                stats
                    .bins
                    .iter()
                    .take(hours.len())
                    .map(|bin| bin.tags.get(offset).and_then(Option::as_ref)),
            );
        }
    }

    Ok(CollectDailyReport {
        from_ms: request.from_ms,
        to_ms: request.to_ms,
        interval_ms: DAILY_REPORT_BIN_MS,
        tags,
        unknown_tag_ids,
        hours,
        day,
    })
}

impl CollectorService {
    /// **日報の読み出し**（`GET /api/collect/daily-report` / `collect_daily_report`）。
    /// 形・上限・割り切りはこのモジュールの doc。
    ///
    /// * 読めた → `Ok(Readout::Ready)`、
    /// * 2 段目の元が読めない・欠けている → `Err(Validation)`（`fromMs`、
    ///   [`ARCHIVE_UNREADABLE_MESSAGE`]。REST は 422）、
    /// * レジストリかデータファイルを読めなかった・時間切れ → `Ok(Readout::Unavailable)`
    ///   （理由はログだけ）。
    ///
    /// **常に**長い読み出しの絞り（[`run_long_read`]）を通す。
    pub async fn daily_report(
        &self,
        request: &DailyReportRequest,
    ) -> Result<Readout<CollectDailyReport>, BantoError> {
        let ctx = &self.inner.ctx;
        let place = ctx.data_place();
        // 締めた日は 2 段目も読む（モジュール doc「2 段目」）。
        let query = TsQuery::with_place(place.clone()).with_archive(archive_root(&place));
        let pool = ctx.pool.clone();
        let request = request.clone();
        let outcome = run_long_read(
            &self.inner.history_long_reads,
            HISTORY_LONG_READ_TIMEOUT,
            async move { read_daily_report(&pool, &query, &request).await },
        )
        .await;
        match outcome {
            Ok(Ok(report)) => Ok(Readout::Ready { data: report }),
            Ok(Err(err)) => map_read_error(err),
            Err(LongReadStop::TimedOut) => {
                eprintln!(
                    "banto: 日報の読み出しが{}秒以内に終わりませんでした",
                    HISTORY_LONG_READ_TIMEOUT.as_secs()
                );
                Ok(Readout::Unavailable)
            }
            Err(LongReadStop::Aborted) => {
                eprintln!("banto: 日報の読み出しのタスクが途中で終わりました");
                Ok(Readout::Unavailable)
            }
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
    ) -> Result<DailyReportTable, BantoError> {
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
    ) -> Result<MonthlyReportTable, BantoError> {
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
    ) -> Result<YearlyReportTable, BantoError> {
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
        self.run_report(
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
        .await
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

    /// 帳票の計算 3 種の共通の外側。長い読み出しの絞りを通し、[`ReportComputeError`] を
    /// 口の誤りへ写す（`label` はログの頭、`unreadable` は読めない元の 422）。
    async fn run_report<T, F, Fut>(
        &self,
        label: &str,
        unreadable: fn() -> BantoError,
        build: F,
    ) -> Result<T, BantoError>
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
        let unavailable = || BantoError::Storage(REPORT_UNAVAILABLE_MESSAGE.to_owned());
        match outcome {
            Ok(Ok(table)) => Ok(table),
            Ok(Err(ReportComputeError::Request(err))) => Err(err),
            Ok(Err(ReportComputeError::Unreadable(detail))) => {
                eprintln!("banto: {label}の元が読めません: {detail}");
                Err(unreadable())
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

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn ts(min: f64, max: f64, sum: f64, count: i64) -> TagStat {
        TagStat {
            min,
            max,
            avg: sum / count as f64,
            sum,
            count,
        }
    }

    #[test]
    fn merges_weighted_by_count() {
        let a = ts(1.0, 5.0, 12.0, 4); // avg 3
        let b = ts(-2.0, 3.0, 4.0, 1);
        let got = merge_day([Some(&a), None, Some(&b)]).unwrap();
        assert_eq!((got.min, got.max, got.count), (-2.0, 5.0, 5));
        assert!((got.avg - 3.2).abs() < 1e-12, "avg {}", got.avg);
    }

    #[test]
    fn empty_or_all_gaps_is_none() {
        assert_eq!(merge_day([]), None);
        assert_eq!(merge_day([None, None]), None);
    }

    #[test]
    fn any_non_finite_bin_poisons_the_day() {
        let ok = ts(1.0, 2.0, 3.0, 2);
        for bad in [
            ts(1.0, f64::INFINITY, f64::INFINITY, 1),
            ts(f64::NEG_INFINITY, 1.0, f64::NEG_INFINITY, 1),
            TagStat {
                min: 1.0,
                max: 1.0,
                avg: f64::NAN,
                sum: f64::NAN,
                count: 1,
            },
        ] {
            assert_eq!(merge_day([Some(&ok), Some(&bad)]), None);
            assert_eq!(merge_day([Some(&bad), Some(&ok)]), None);
        }
    }
}

#[cfg(test)]
mod tests;
