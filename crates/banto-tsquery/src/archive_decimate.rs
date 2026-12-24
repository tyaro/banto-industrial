//! [`crate::TsQuery::read_decimated`]'s second-tier path (#1306 読み出し ③a・③b-1,
//! docs/historian/historian-archive-design.md §12): used only when the
//! handle was given an archive root ([`crate::TsQuery::with_archive`]);
//! without one, `read_decimated` stays the plain tstore path in
//! [`crate::decimate`].
//!
//! ## Same sources, same routing, same gaps as `read_range`
//!
//! The sources (tstore files and markers), their routing (Tstore / Archive /
//! Missing) and the gaps (a source with nothing readable) are exactly those of
//! [`crate::archive_raw`] - the same functions, not a copy. A gap that would
//! hide an older source's row is a [`TsQueryError::Archive`] error; one that
//! hides nothing is returned in [`DecimatedRange::gaps`] and its bins stay
//! [`crate::types::BinValue::Gap`] (no row).
//!
//! ## Bin width, grid and passthrough: as in `decimate`
//!
//! `bin_ms = max(raw_bin_ms, period)`, rounded up to the aggregate grid (see
//! "From the aggregates" below), with `period` the largest collection
//! period of every source whose span of the group meets the range: a Tstore
//! source's `tstore_groups.period_ms`, an Archive source's raw Parquet metadata
//! (`banto_tarchive::peek_raw_group` - read before the values, without the
//! hash; the verified read must then report the same period, else the read
//! is an error). The grid, the all-bins-present `Gap` contract and the
//! passthrough (when `bin_ms == period` and the range has at most
//! `target_bins * 2` rows - and at most [`OVERLAP_VALUE_BUDGET`] values (rows x
//! tags), as the merge holds them; over either, the plain binning below, not
//! an error - the raw rows themselves, from
//! [`crate::archive_raw::merge_routes`] - rows of a source with none of the
//! requested tags give no bin, as in `decimate`) are those of
//! [`crate::decimate`], so a closed day decimates the same from SQLite and
//! from Parquet. The passthrough's row count is that of the merged rows
//! (distinct `ptime`); `decimate` adds up each file's rows, which differs
//! only where sources overlap.
//!
//! ### Which sources' periods count（範囲に掛かる元だけ、#1306 ⑤b の前、2026-12-08）
//!
//! A source counts when its span of the group - all its rows' `[MIN, MAX]`
//! `ptime`, not only those in range - meets `[from_ms, to_ms]` (both ends
//! included; for this path `from_ms` is the grid's origin, "任意の開始時刻"
//! below): for an Archive source its marker's span of the group (no row of
//! the group = not in the marker), for a Tstore source the same span from its
//! rows (`FilePlan::meets_range`: a row in range, or rows on both sides). The
//! marker's span is the one the closing pass took from those rows, so a
//! closed day counts the same sources from SQLite and from Parquet; the plain
//! [`crate::decimate`] path uses the same rule. A source that misses the
//! range has no row to bin anyway and is not a piece: an Archive source's
//! Parquet is then **not opened** (no `peek_raw_group`), exactly as
//! `read_range` does not read it, so a neighbouring day's artifact with a
//! broken footer fails only the reads that meet its day. Before this, every
//! source of the date window (`candidate_date_range`, which reaches into the
//! days around the range) was peeked and its period counted, and such an
//! artifact failed the next day's reads too (PR #1460's acceptance).
//!
//! What is told apart is the **actual window read after rounding**, not the asked
//! dates: the origin is floored to the UTC aggregate grid, so with a UTC offset
//! of a fraction of an hour (+05:30, +09:30) an hour-grid read starting at local
//! 0:00 reaches the previous day's last 30 minutes and meets that source (a
//! whole-hour offset, e.g. JST, and a minute-grid read do not).
//!
//! ## Spans fixed when planning
//!
//! Planning takes each source's span (below) and closes its file; the binning
//! opens it again. Every later read of a source - the SQL `GROUP BY` of one
//! binned alone, its gap check, the overlap merge and the passthrough - is
//! clipped to `[max(from_ms, first), min(to_ms, last)]` of that span (a source
//! with no span is not read). Rows written to a SQLite after its span was
//! taken and outside it are read by no path (the next read takes them), so
//! the grouping into lone sources and overlap groups stays true for every row
//! read: a newer source's row at a time an older source already has, written
//! in between, can no more be binned beside the older row as if the two did
//! not overlap. A row written inside the span is read (it changes no overlap).
//! PR #1451 のオーナーのレビュー（2026-12-07）。
//!
//! ## Where the bins are computed
//!
//! A Tstore source's file is open only while it is peeked and while it is
//! binned (at most one at a time; a merged group opens its own in
//! [`crate::archive_raw::merge_routes`]).
//!
//! Sources whose `ptime` spans inside `[from_ms, to_ms]` do not intersect any
//! other source's (the normal case) are binned one by one and merged per bin
//! (as `decimate` merges files across a midnight):
//!
//! - **Tstore**: SQLite's own `GROUP BY` ([`crate::decimate::accumulate_plan`]);
//!   for the sums of `read_binned_stats` ([`Fold::Sums`]) its raw rows streamed
//!   and added in Rust instead ([`crate::decimate::sum_file_rows`], at most
//!   [`STREAM_VALUE_BUDGET`] values, its gap check while visiting - as Archive
//!   below).
//! - **Archive**: the Parquet is read row by row
//!   (`banto_tarchive::visit_raw_tags`, size and SHA-256 checked first) and
//!   each row is folded into its bin in Rust with the same
//!   `floor((ptime - from_ms) / bin_ms)` - no row is kept. One read may visit
//!   at most [`STREAM_VALUE_BUDGET`] values (rows x tags), else
//!   [`TsQueryError::TooManyValues`].
//!
//! Sources whose spans intersect (a chain of overlapping spans is one group)
//! are split, in time order, at every `ptime` where the set of covering spans
//! changes ([`segments`], #1306): a segment only one source covers is binned
//! alone as above, its span clipped to the segment (a day that overlaps the
//! next one by ten minutes is still read alone outside those minutes); only a
//! segment two or more cover is first merged row by row by the same rule as
//! `read_range` (the later-written source's **whole** row - its NULLs are not
//! filled), then binned. That merge holds rows, so each such segment is limited
//! to [`OVERLAP_VALUE_BUDGET`] values (rows x tags), else
//! [`TsQueryError::TooManyValues`]. A Tstore
//! source's span is its rows' `MIN`/`MAX(ptime)` in range; an Archive
//! source's is its marker's span of the group clipped to the range (wider
//! than the rows at worst - an overlap merge that was not needed, never a
//! missed one).
//!
//! The gap check of a source binned alone looks for any of its rows inside a
//! gap that hides it (SQL `LIMIT 1` for Tstore, while visiting for Archive);
//! for a merged segment it is [`crate::archive_raw::check_gaps`] on the merged
//! rows.
//!
//! ## 集計から寄せる（読み出し ③b-1、2026-12-07）
//!
//! - **幅を格子に丸める**: この経路だけ、上の `bin_ms`（`raw_bin_ms` と周期の下げ止め）が 1 時間
//!   以上なら 1 時間の倍数へ、1 分以上なら 1 分の倍数へ**切り上げる**（区間の数は `target_bins`
//!   以下のまま。置き場の無い [`crate::decimate`] の経路は変えない）。区間の頭は
//!   `origin + i * bin_ms`（`origin` は下の「任意の開始時刻」で `from_ms` を格子へ切り下げた時刻）。素通しの判定も今どおり（丸めた幅が周期と同じとき
//!   だけ）。
//! - **使う条件**: ほかの元と重ならない区間（1 つずつ寄せる）の Archive の元で、`bin_ms` が
//!   1 時間の倍数かつ `from_ms` が 1 時間の格子（UTC の epoch から）にそろえば 1 時間の集計、
//!   1 分の倍数かつ 1 分にそろえば 1 分の集計（`agg_kind`）。どちらでもなければ上の生の値の読み。
//!   2 つ以上の元が重なる区間は生の値を突き合わせる（補正の集計を使うのは ③b-2）。
//!   SQLite の元は今どおり SQL の `GROUP BY`。
//! - 区間は集計の桶の倍数で `from_ms` も桶にそろうので、桶は 1 つの区間にまるごと入る。集計の
//!   桶を使うのは、桶がまるごと `[from_ms, to_ms]` に入り、欠測が隠しうる時刻（`hiding_ranges`）を
//!   含まない桶だけ（`AggPlan`）。範囲の終わりの端の桶（`to_ms` は桶の端と限らない）と、欠測が
//!   隠しうる桶は**その桶だけ**生の値で読む（隠される行の確かめは生の値の読みで今どおり）。
//!   重なりの区間で元を途中で区切ったとき（`Cuts`）は、切れ目の掛かる桶の集計は区間の外の行も
//!   含むので使わず、その桶の区間の中の行だけを生の値で読む（切れ目が桶の境ちょうどなら集計の
//!   まま）。
//!   同じ元の別の時刻なので、1 つの区間で桶と生の値を混ぜても二重に数えない。集計の行の
//!   `min`・`max`・`count`（0 なら値なし）を区間の min/max と `Gap` に使う。
//! - 集計は印の項目から `banto_tarchive::visit_agg_tags` で読む: 大きさと SHA-256 をファイルごとに
//!   1 回確かめ、求めた全部のタグの行をその 1 回の読みで受ける（行を持たない）。渡された行の数
//!   （桶 × タグ）が [`STREAM_VALUE_BUDGET`] を超えたら [`TsQueryError::TooManyValues`]。確かめて
//!   読んだメタデータの周期・単位が読む前の見込み（`peek_raw_group`）と違えば
//!   [`TsQueryError::Archive`]（生の値の読みも同じ）。生の値で読む桶が無ければ、生の値の
//!   ファイルは開かない（ハッシュも数えない）。逆に、その元の範囲に使える集計の桶が 1 つも
//!   無いとき（行が終わりの端の桶・欠測の桶にしか無い）も集計は開かず、生の値と欠測の判定だけ
//!   に進む（PR #1452 のオーナーのレビュー、2026-12-07。使わない集計の壊れで全体を失敗させない）。
//!
//! ## 単位の確かめ（どの経路でも）
//!
//! 区間ごとに、寄せる各片（SQLite の元の列〔`tstore_columns` の `unit`〕、Parquet の生の値・
//! 集計の列〔メタデータの `unit`〕）の同じタグの単位を覚える（`crate::units::BinUnits`）。
//! 単位が `None` どうしは同じ、`None` と `Some` は違う。値の無い元は数えない。1 つずつ寄せる元は、元の範囲の区間だけの下書き（`BinWindow`）に寄せてから単位を
//! 覚えて合わせる（`Grid::put_window`）。重なる元を突き合わせた行は、その行を出した元の単位で
//! 覚える。素通しの区間は生の行 1 つなので比べるものが無い。
//!
//! 間引き（[`Fold::Envelope`]）は区間の中だけで覚え、**断らず、値も落とさない**（#1306 読み出し
//! ③c-2a、2026-12-07 オーナー決定。③c-2 の再レビューで「単位の変更はたいてい表示の付け直し」
//! として、混ざった区間も保存した値のまま 1 つの min/max にする〔換算しない〕）。区間ごとの単位
//! から、タグごとの単位の区間（[`DecimatedRange::unit_spans`]、点の時刻で両端を含む。単位の
//! 混ざった区間の点は両方の単位の区間に入る）を返す。素通しは行を出した元の単位から作る。統計（[`Fold::MinMax`]・
//! [`Fold::Sums`]）も同じく断らず、区間の頭の時刻で単位の区間を返す（`BinnedStats::unit_spans`。
//! #1306 読み出し ③c、2026-12-07 オーナー決定で範囲全体の確かめ〔`MixedUnit`〕をやめた）。
//!
//! ## 任意の開始時刻（読み出し ③c-2a、2026-12-07 オーナー決定）
//!
//! 集計は `from_ms` が格子にそろうときだけ使える（`agg_kind`）ので、トレンドの任意の開始時刻
//! では生の値に戻ってしまう（PR #1452 のオーナーの確認待ちだった点）。そこで間引きのこの経路
//! だけ、区間の幅（`raw_bin_ms` を上の格子に切り上げた幅）が 1 時間以上なら `from_ms` を 1 時間の
//! 格子（UTC の epoch から）へ、1 分以上なら 1 分の格子へ**切り下げ**、区間の格子と読む範囲を
//! そこから始める（最初の区間は `from_ms` より前から始まりうる。返す `DecimatedRange::from_ms`
//! は要求のまま）。切り下げた分で区間が `target_bins` を 1 つ超えるときは、幅を格子の 1 単位
//! だけ広げる（`fit_width`）。素通しは要求の `[from_ms, to_ms]` の行だけ。周期の下げ止めで
//! 幅が広がり 1 時間の倍数になっても始まりが 1 分にしかそろわないときは 1 分の集計を使う。
//! 置き場の無い [`crate::decimate`] の経路と、統計（`read_binned_stats`）は変えない。
//!
//! ## 間隔で揃える統計も（読み出し ③b-3、2026-12-07）
//!
//! [`crate::TsQuery::read_binned_stats`]・[`crate::TsQuery::read_binned_min_max`] の 2 段目の経路
//! （[`read_binned_stats`]）も、ここの元の集め方と区間への寄せ方（`Query::bin_pieces`）をそのまま
//! 使う。幅は呼ぶ側のまま（上の切り上げも素通しも無い）。[`Fold::Sums`] は区間ごとの和も寄せ
//! （SQLite も Parquet も生の値を 1 つずつ補償付きの和へ。SQL の `SUM` は使わない）、**集計を
//! 使わない**（集計の桶の `sum` は桶ごとに丸めた和なので）。[`Fold::MinMax`] は和を寄せず、上の
//! 「集計から寄せる」をそのまま使う。約束は `crate::stats` の冒頭。
//!
//! 元は時刻の順に寄せる（`overlap_groups` は範囲の順、その中の `segments` も時刻の順）。1 つずつ寄せる元の下書きは、空から
//! でなく、それまでに寄せた区間の値の写しから始めて足し、戻す（`Grid::window`・
//! `Grid::put_window`。単位は件数が増えた区間・タグだけ確かめる）。こうして区間の和は元を
//! またいでも 1 本の `KbnSum` に時刻の順に `add` し続けるので、元ごとの和を後から
//! `KbnSum::merge` で合わせる形と違い、元の境の位置（SQLite の有無）で足し方が変わらない。
//!
//! ## Cost
//!
//! An Archive source read from the raw values is hashed in full on every read
//! (and twice when the passthrough is tried and the range has too many rows
//! for it). On the aggregate grid only the (much smaller) aggregate file is
//! hashed, plus the raw file of a source with an edge bucket or a hidden
//! bucket. A source split into segments is opened (and hashed) once per segment.
//! The trend history API reads this path (③c-2a); the screen shows
//! its gaps and units in ③c-2b.

use std::cell::Cell;
use std::sync::Arc;

use banto_tarchive::{
    peek_raw_group, visit_agg_tags, visit_raw_tags, AggVisit, ArchiveDir, ArtifactEntry,
    ArtifactKind, RawColumn, RawVisit, SourceRoute, Tier, HOUR_MS, MINUTE_MS,
};
use banto_tstore::DataPlace;

use crate::archive_raw::{
    check_gaps, find_gaps, load, merge_routes, open_tstore_source, raw_gaps, FoundManifest,
    FoundManifests, Gap, Merged, Routing, TstoreSource,
};
use crate::decimate::{
    accumulate_plan, add_sample, bin_index, bin_starts, build_gap_bins, check_input, envelope_bins,
    raw_bin_ms, sum_file_rows, KbnSum, SumAccumulator,
};
use crate::error::TsQueryError;
use crate::plan::{plan_routed_file, FilePlan};
use crate::types::{Bin, BinValue, DecimatedRange, RawGap, UnitSpan};
use crate::units::{units_of, BinUnits, SpanBuilder};

/// Values (rows x requested tags) one Parquet read may visit while binning
/// (module doc). No row is kept, so this bounds the work, not the memory.
pub(crate) const STREAM_VALUE_BUDGET: usize = 100_000_000;

/// Values (rows x requested tags) the merge of one segment of overlapping
/// sources may hold (module doc; about 16 bytes each plus a row's overhead).
pub(crate) const OVERLAP_VALUE_BUDGET: usize = 16_000_000;

/// The value budgets of one read (the crate's tests pass smaller ones).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budgets {
    pub(crate) stream: usize,
    pub(crate) overlap: usize,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            stream: STREAM_VALUE_BUDGET,
            overlap: OVERLAP_VALUE_BUDGET,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_decimated(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    target_bins: usize,
    budgets: Budgets,
) -> Result<DecimatedRange, TsQueryError> {
    read_decimated_between(
        place,
        root,
        group_key,
        tag_keys,
        from_ms,
        to_ms,
        target_bins,
        budgets,
        None,
    )
    .await
}

/// [`read_decimated`] with `between` awaited after the spans are fixed and
/// before anything is binned (the crate's tests write rows there).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_decimated_after_plan(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    target_bins: usize,
    budgets: Budgets,
    between: Between<'_>,
) -> Result<DecimatedRange, TsQueryError> {
    read_decimated_between(
        place,
        root,
        group_key,
        tag_keys,
        from_ms,
        to_ms,
        target_bins,
        budgets,
        Some(between),
    )
    .await
}

/// A step run between the planning and the binning ([`read_decimated_after_plan`]).
type Between<'b> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'b>>;

#[allow(clippy::too_many_arguments)]
async fn read_decimated_between(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    target_bins: usize,
    budgets: Budgets,
    between: Option<Between<'_>>,
) -> Result<DecimatedRange, TsQueryError> {
    check_input(from_ms, to_ms, target_bins)?;
    // 区間の格子の始まりを集計の格子へ切り下げ、読む範囲もそこから（モジュール冒頭の
    // 「任意の開始時刻」）。幅は要求の範囲から決める。
    let raw_bin_ms = raw_bin_ms(from_ms, to_ms, target_bins);
    let origin_ms = floor_to_agg_grid(from_ms, round_to_agg_grid(raw_bin_ms));
    with_query(
        place,
        root,
        group_key,
        tag_keys,
        (origin_ms, to_ms),
        budgets,
        async |query: &Query<'_>| {
            let pieces = query.collect_pieces().await?;
            if let Some(between) = between {
                between.await;
            }
            query
                .decimate(&pieces, target_bins, raw_bin_ms, from_ms)
                .await
        },
    )
    .await
}

/// [`crate::TsQuery::read_binned_stats`] の 2 段目の経路（読み出し ③b-3。`crate::stats` の冒頭）:
/// 区間の頭（`from_ms + i * bin_ms`、呼ぶ側の幅のまま）と、区間ごと・タグごとの
/// `(min, max, count, sum)`、隠さなかった欠測、列ごとの単位。元の集め方・範囲の固定・1 つずつ／
/// 重なる組・欠測・予算は [`crate::TsQuery::read_decimated`] の 2 段目と同じ（同じ関数。素通しと
/// 幅の丸めだけ無い）。違いは `fold`（和を求めるなら集計を使わない）と、単位を範囲全体で
/// 確かめること。入力の確かめ（区間の数の上限など）は呼ぶ側で済ませる。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_binned_stats(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
    fold: Fold,
    budgets: Budgets,
) -> Result<BinnedAcc, TsQueryError> {
    with_query(
        place,
        root,
        group_key,
        tag_keys,
        (from_ms, to_ms),
        budgets,
        async |query: &Query<'_>| {
            let pieces = query.collect_pieces().await?;
            let starts = bin_starts(from_ms, to_ms, bin_ms)?;
            let (acc, units) = query
                .bin_pieces(&pieces, bin_ms, starts.len(), fold)
                .await?;
            let unit_spans = units.finish(&starts, &acc);
            Ok(BinnedAcc {
                starts,
                acc,
                gaps: raw_gaps(query.gaps),
                unit_spans,
            })
        },
    )
    .await
}

/// [`read_binned_stats`] の結果（区間の頭、区間ごと・タグごとの寄せた値、隠さなかった欠測、
/// 列ごとの単位の区間〔`BinnedStats::unit_spans`〕）。
pub(crate) struct BinnedAcc {
    pub(crate) starts: Vec<i64>,
    pub(crate) acc: Vec<Vec<SumAccumulator>>,
    pub(crate) gaps: Vec<RawGap>,
    pub(crate) unit_spans: Vec<Vec<UnitSpan>>,
}

/// 区間に何を寄せるか（[`Query::bin_pieces`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fold {
    /// 間引きの包絡（`min`・`max`）。集計を使う。
    Envelope,
    /// 統計の `min`・`max`・`count` だけ（和は求めない）。集計を使う。
    MinMax,
    /// 統計の全部（和も）。和は生の値から補償付きで足すので**集計を使わない**（集計の桶の `sum`
    /// は桶ごとに丸めた和で、打ち消しのある値で生の値の和と違う。#1306 読み出し ③b-3 の
    /// オーナーのレビュー）。
    Sums,
}

impl Fold {
    fn with_sum(self) -> bool {
        self == Fold::Sums
    }

    fn uses_aggregates(self) -> bool {
        self != Fold::Sums
    }
}

/// 元を集め、読み分けと欠測を決めた [`Query`] で `f` を走らせる（間引きと統計で共通）。
async fn with_query<R>(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    group_key: &str,
    tag_keys: &[String],
    (from_ms, to_ms): (i64, i64),
    budgets: Budgets,
    f: impl AsyncFnOnce(&Query<'_>) -> Result<R, TsQueryError>,
) -> Result<R, TsQueryError> {
    let (sources, markers) = load(place, root, from_ms, to_ms).await?;
    let routing = Routing::new(&sources, &markers);
    let routes = routing.routes(&markers);
    let gaps = find_gaps(&routes, &markers, group_key, from_ms, to_ms);
    let query = Query {
        place,
        sources: &sources,
        markers: &markers,
        routing: &routing,
        routes: &routes,
        gaps: &gaps,
        group_key,
        tag_keys,
        from_ms,
        to_ms,
        budgets,
    };
    f(&query).await
}

/// One routed source that describes the group.
pub(crate) struct Piece<'a> {
    /// Its index in `routes` (write order).
    pub(crate) order: usize,
    pub(crate) period_ms: i64,
    /// `[first, last]` `ptime` it may have inside `[from_ms, to_ms]`; `None` =
    /// no row there.
    pub(crate) span: Option<(i64, i64)>,
    /// Whether it has any requested tag (a source without one gives no
    /// passthrough bin, as in `decimate`).
    pub(crate) has_columns: bool,
    /// 求めたタグごとの単位（`tag_keys` の順。元に無いタグは `None`。値が無いので比べない）。
    /// SQLite は `tstore_columns` の `unit`、Parquet はメタデータの列の `unit`。
    pub(crate) units: Vec<Option<String>>,
    /// 求めたタグごとの書いた時の型（`tag_keys` の順。元に無いタグは `None`。#1232 の行の読み
    /// `crate::rows` が集計の行の型に使う）。SQLite は `tstore_columns` の `data_type`、Parquet は
    /// メタデータの列の `data_type`。
    pub(crate) data_types: Vec<Option<String>>,
    pub(crate) kind: PieceKind<'a>,
}

pub(crate) enum PieceKind<'a> {
    /// The index in `sources`; opened again, alone, when it is binned.
    Tstore(usize),
    Archive {
        found: &'a FoundManifest,
        entry: ArtifactEntry,
    },
}

/// Everything one read shares.
pub(crate) struct Query<'a> {
    pub(crate) place: &'a DataPlace,
    pub(crate) sources: &'a [TstoreSource],
    pub(crate) markers: &'a FoundManifests,
    pub(crate) routing: &'a Routing,
    pub(crate) routes: &'a [SourceRoute<'a>],
    pub(crate) gaps: &'a [Gap],
    pub(crate) group_key: &'a str,
    pub(crate) tag_keys: &'a [String],
    pub(crate) from_ms: i64,
    pub(crate) to_ms: i64,
    pub(crate) budgets: Budgets,
}

impl<'a> Query<'a> {
    /// Peek every source whose span of the group meets the range (module doc
    /// "Which sources' periods count"): a Tstore source is opened
    /// for its period, span and columns and closed again (never more than one
    /// open at a time), an Archive source's period is read from its metadata.
    pub(crate) async fn collect_pieces(&self) -> Result<Vec<Piece<'a>>, TsQueryError> {
        let mut pieces = Vec::new();
        for (order, route) in self.routes.iter().enumerate() {
            match route.tier {
                Tier::Missing => {}
                Tier::Tstore => {
                    let index = self.routing.tstore_index(route);
                    let Some((plan, span)) = self.tstore_selected(index).await? else {
                        continue;
                    };
                    let has_columns = plan.columns.iter().any(Option::is_some);
                    let period_ms = plan.period_ms;
                    let units = plan.units.clone();
                    let data_types = plan.data_types.clone();
                    plan.file.close().await;
                    pieces.push(Piece {
                        order,
                        period_ms,
                        span,
                        has_columns,
                        units,
                        data_types,
                        kind: PieceKind::Tstore(index),
                    });
                }
                Tier::Archive(manifest) => {
                    let found = &self.markers.found[self.routing.archive_index(manifest)];
                    if let Some(piece) = self.archive_piece(order, found).await? {
                        pieces.push(piece);
                    }
                }
            }
        }
        Ok(pieces)
    }

    /// The `routes` orders [`Self::collect_pieces`] would make pieces of, chosen
    /// by the same rules ([`Self::tstore_selected`], [`Self::archive_span`]) but
    /// without peeking any Parquet (the second look of the sources a finished
    /// report used - [`mod@crate::used`]).
    pub(crate) async fn used_orders(&self) -> Result<Vec<usize>, TsQueryError> {
        let mut orders = Vec::new();
        for (order, route) in self.routes.iter().enumerate() {
            match route.tier {
                Tier::Missing => {}
                Tier::Tstore => {
                    let index = self.routing.tstore_index(route);
                    if let Some((plan, _)) = self.tstore_selected(index).await? {
                        plan.file.close().await;
                        orders.push(order);
                    }
                }
                Tier::Archive(manifest) => {
                    let found = &self.markers.found[self.routing.archive_index(manifest)];
                    if self.archive_span(found).is_some() {
                        orders.push(order);
                    }
                }
            }
        }
        Ok(orders)
    }

    /// The Tstore source at `index`, open, with its span of the group inside
    /// the range (`None` inside = no row there, but rows on both sides of it -
    /// still counted, the Archive rule, `Piece`), or `None` (closed again) when
    /// it is not a piece: no such group, or its group span misses the range.
    /// The caller closes the returned plan.
    async fn tstore_selected(
        &self,
        index: usize,
    ) -> Result<Option<(FilePlan, Option<(i64, i64)>)>, TsQueryError> {
        let Some(plan) = self.open_plan(index).await? else {
            return Ok(None);
        };
        let span = match self.tstore_span(&plan).await {
            Ok(None) => plan
                .meets_range(self.from_ms, self.to_ms)
                .await
                .map(|meets| meets.then_some(None)),
            Ok(span) => Ok(Some(span)),
            Err(err) => Err(err),
        };
        match span {
            Ok(Some(span)) => Ok(Some((plan, span))),
            other => {
                plan.file.close().await;
                other.map(|_| None)
            }
        }
    }

    /// An Archive source's `[first, last]` of the group inside `[from_ms,
    /// to_ms]` by its marker alone, or `None` (not a piece).
    fn archive_span(&self, found: &FoundManifest) -> Option<(i64, i64)> {
        let span = found.checked.manifest().group(self.group_key)?;
        let start = self.from_ms.max(span.ptime_min_ms);
        let last = self.to_ms.min(span.ptime_max_ms);
        (start <= last).then_some((start, last))
    }

    /// Open the Tstore source at `index` (the same file_id and initialised
    /// checks as the routing, [`plan_routed_file`]); the caller closes it.
    async fn open_plan(&self, index: usize) -> Result<Option<FilePlan>, TsQueryError> {
        let source = &self.sources[index];
        plan_routed_file(
            self.place,
            &source.info,
            self.group_key,
            self.tag_keys,
            source.file.source.file_id(),
        )
        .await
    }

    /// Bin the Tstore source at `index` alone (SQL `GROUP BY`, no sums) into
    /// `acc`, the accumulator of `window`'s bins, and check its gaps, holding
    /// its file only for this call.
    async fn bin_tstore(
        &self,
        index: usize,
        piece: &Piece<'a>,
        span: (i64, i64),
        bin_ms: i64,
        window: BinWindow,
        mut acc: Vec<Vec<SumAccumulator>>,
    ) -> Result<Vec<Vec<SumAccumulator>>, TsQueryError> {
        // The span fixed when planning: rows written since then outside it
        // are left to the next read (module doc).
        let Some(plan) = self.open_plan(index).await? else {
            return Ok(acc);
        };
        let result = if plan.period_ms != piece.period_ms {
            Err(TsQueryError::IncompatibleFile {
                path: self.sources[index].info.path.clone(),
                message: "周期が読み分けの後で変わりました".to_string(),
            })
        } else {
            // 区間ごとの単位は件数の増えた区間で確かめる（`Grid::put_window`）。
            match accumulate_plan(
                &plan,
                window.origin_ms,
                span,
                bin_ms,
                &mut acc,
                &mut |_, _| {},
            )
            .await
            {
                Ok(_) => self.check_tstore_gaps(piece.order, span, &plan).await,
                Err(err) => Err(err),
            }
        };
        plan.file.close().await;
        result.map(|()| acc)
    }

    /// [`Fold::Sums`] の Tstore の元（#1306 読み出し ③b-3 の再レビュー）: 固定した範囲の生の
    /// 行を時刻の順に流して読み（`decimate::sum_file_rows`、予算は Parquet と同じ
    /// `budgets.stream`）、値を 1 つずつ `acc`（`window` の区間）へ足す。Parquet の元の生の値と
    /// 同じ足し方なので、SQLite の有無で和が変わらない。欠測が隠しうる行は読みながら確かめる
    /// （Parquet と同じ。`GROUP BY` の経路の `check_tstore_gaps` と同じ条件）。周期とファイルの
    /// 差し替えの確かめは [`Self::bin_tstore`] と同じ。
    async fn sum_tstore(
        &self,
        index: usize,
        piece: &Piece<'a>,
        span: (i64, i64),
        bin_ms: i64,
        window: BinWindow,
        mut acc: Vec<Vec<SumAccumulator>>,
    ) -> Result<Vec<Vec<SumAccumulator>>, TsQueryError> {
        let source = &self.sources[index];
        let reader = open_tstore_source(self.place, source).await?;
        let period_ms = reader
            .group(self.group_key)
            .map(|group| i64::from(group.period_ms));
        let result = match period_ms {
            None => Ok(None),
            Some(period_ms) if period_ms != piece.period_ms => {
                Err(TsQueryError::IncompatibleFile {
                    path: source.info.path.clone(),
                    message: "周期が読み分けの後で変わりました".to_string(),
                })
            }
            Some(_) => {
                let hiding = self.hiding_ranges(piece.order);
                let gaps = self.gaps;
                let check = |ptime_ms: i64| match hiding
                    .iter()
                    .find(|(s, e, _)| *s <= ptime_ms && ptime_ms < *e)
                {
                    Some(&(_, _, gap)) => Err(gaps[gap].error(ptime_ms)),
                    None => Ok(()),
                };
                sum_file_rows(
                    &reader,
                    self.group_key,
                    self.tag_keys,
                    span,
                    window.origin_ms,
                    bin_ms,
                    &mut acc,
                    self.budgets.stream,
                    &check,
                )
                .await
            }
        };
        reader.close().await;
        result.map(|_| acc)
    }

    /// `MIN`/`MAX(ptime)` of the plan's rows in range.
    async fn tstore_span(&self, plan: &FilePlan) -> Result<Option<(i64, i64)>, TsQueryError> {
        let sql = format!(
            "SELECT MIN(ptime), MAX(ptime) FROM {} WHERE ptime >= ? AND ptime <= ?",
            plan.table_name
        );
        // AssertSqlSafe: plan.table_name は plan.rs の「SQL-identifier safety」の通り
        // is_safe_table_name で検証済みの samples_<n> のみ。
        let (min, max): (Option<i64>, Option<i64>) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(self.from_ms)
            .bind(self.to_ms)
            .fetch_one(plan.pool())
            .await?;
        Ok(min.zip(max))
    }

    /// An Archive source's piece (its period from the Parquet metadata), or
    /// `None` when its marker has no row of the group or the marker's span of
    /// the group misses `[from_ms, to_ms]` - then its Parquet is not opened at
    /// all (the same choice as `archive_raw::read_archived`), so a broken
    /// footer of a neighbouring day's artifact cannot fail this read (#1306,
    /// module doc).
    async fn archive_piece(
        &self,
        order: usize,
        found: &'a FoundManifest,
    ) -> Result<Option<Piece<'a>>, TsQueryError> {
        let manifest = found.checked.manifest();
        let Some((start, last)) = self.archive_span(found) else {
            return Ok(None);
        };
        let Some(entry) = manifest
            .files
            .iter()
            .find(|e| e.kind == ArtifactKind::Raw && e.group_key == self.group_key)
            .cloned()
        else {
            return Err(TsQueryError::Archive {
                path: found.dir.display_path().join(manifest.file_name()),
                message: format!("グループ {} の生の値の項目が印にありません", self.group_key),
            });
        };
        let path = found.dir.display_path().join(&entry.path);
        let group = {
            let dir = Arc::clone(&found.dir);
            let source = manifest.source.clone();
            let entry = entry.clone();
            tokio::task::spawn_blocking(move || peek_raw_group(&*dir, &source, &entry))
                .await
                .map_err(|err| TsQueryError::Storage(err.to_string()))?
                .map_err(|err| TsQueryError::Archive {
                    path,
                    message: err.to_string(),
                })?
        };
        Ok(Some(Piece {
            order,
            period_ms: i64::from(group.period_ms),
            span: Some((start, last)),
            has_columns: group
                .columns
                .iter()
                .any(|c| self.tag_keys.contains(&c.tag_key)),
            units: units_of(self.tag_keys, &group.columns),
            data_types: self
                .tag_keys
                .iter()
                .map(|key| {
                    group
                        .columns
                        .iter()
                        .find(|c| &c.tag_key == key)
                        .map(|c| c.data_type.clone())
                })
                .collect(),
            kind: PieceKind::Archive { found, entry },
        }))
    }

    /// `decimate_plans` over the pieces (module doc). `self.from_ms` is the
    /// grid's origin (the caller's `asked_from_ms` floored to the aggregate
    /// grid, module doc "任意の開始時刻"); `raw_bin_ms` is from the asked range.
    async fn decimate(
        &self,
        pieces: &[Piece<'a>],
        target_bins: usize,
        raw_bin_ms: i64,
        asked_from_ms: i64,
    ) -> Result<DecimatedRange, TsQueryError> {
        let (from_ms, to_ms) = (self.from_ms, self.to_ms);
        let tag_count = self.tag_keys.len();
        let result = |bins: Vec<Bin>, bin_ms: i64, unit_spans: Vec<Vec<UnitSpan>>| DecimatedRange {
            tag_keys: self.tag_keys.to_vec(),
            bins,
            bin_ms,
            from_ms: asked_from_ms,
            to_ms,
            gaps: raw_gaps(self.gaps),
            unit_spans,
        };
        let no_spans = || vec![Vec::new(); tag_count];

        let Some(period_ms_used) = pieces.iter().map(|p| p.period_ms).max() else {
            let bin_ms = fit_width(from_ms, to_ms, round_to_agg_grid(raw_bin_ms), target_bins);
            let bins = build_gap_bins(from_ms, to_ms, bin_ms, tag_count)?;
            return Ok(result(bins, bin_ms, no_spans()));
        };
        // 1 分・1 時間の集計の格子へ切り上げる（モジュール冒頭の「集計から寄せる」）。
        let bin_ms = round_to_agg_grid(raw_bin_ms.max(period_ms_used));
        if self.tag_keys.is_empty() {
            let bin_ms = fit_width(from_ms, to_ms, bin_ms, target_bins);
            return Ok(result(
                build_gap_bins(from_ms, to_ms, bin_ms, 0)?,
                bin_ms,
                Vec::new(),
            ));
        }

        // Each source read only inside the span fixed when planning.
        let spans = self.spans(pieces);

        if bin_ms == period_ms_used {
            // The merge holds the rows, so it is bounded by the overlap budget
            // too (rows x tags); over either bound, the plain binning below.
            let max_rows = target_bins
                .saturating_mul(2)
                .min(self.budgets.overlap / tag_count.max(1));
            // 素通しは要求の範囲の生の行だけ（格子を切り下げても、その前の行は返さない）。
            match self
                .merge(0..self.routes.len(), asked_from_ms, to_ms, max_rows, &spans)
                .await
            {
                Ok(merged) => {
                    check_gaps(self.gaps, &merged)?;
                    let piece_of = |order: usize| pieces.iter().find(|p| p.order == order);
                    let mut unit_spans = SpanBuilder::new(tag_count);
                    let mut bins = Vec::new();
                    for (ptime_ms, (order, values)) in merged {
                        let Some(piece) = piece_of(order).filter(|p| p.has_columns) else {
                            continue;
                        };
                        let mut tags = Vec::with_capacity(tag_count);
                        for (tag, value) in values.into_iter().enumerate() {
                            match value {
                                Some(v) => {
                                    // 行は後から書かれた元のまるごと: その元の単位。
                                    let unit = piece.units.get(tag).cloned().flatten();
                                    unit_spans.push(tag, ptime_ms, &unit);
                                    tags.push(BinValue::Range { min: v, max: v });
                                }
                                None => tags.push(BinValue::Gap),
                            }
                        }
                        bins.push(Bin { ptime_ms, tags });
                    }
                    return Ok(result(bins, bin_ms, unit_spans.finish()));
                }
                Err(TsQueryError::TooManyRows { .. }) => {}
                Err(err) => return Err(err),
            }
        }

        let bin_ms = fit_width(from_ms, to_ms, bin_ms, target_bins);
        let starts = bin_starts(from_ms, to_ms, bin_ms)?;
        let (acc, units) = self
            .bin_pieces(pieces, bin_ms, starts.len(), Fold::Envelope)
            .await?;
        // 単位の混ざった区間・タグも値はそのまま（`DecimatedRange::unit_spans`）。
        let unit_spans = units.finish(&starts, &acc);
        Ok(result(envelope_bins(starts, acc), bin_ms, unit_spans))
    }

    /// 元ごとの、計画の時点で固定した範囲（`routes` の順）。
    pub(crate) fn spans(&self, pieces: &[Piece<'a>]) -> Vec<Option<(i64, i64)>> {
        let mut spans: Vec<Option<(i64, i64)>> = vec![None; self.routes.len()];
        for piece in pieces {
            spans[piece.order] = piece.span;
        }
        spans
    }

    /// 区間の格子 `from_ms + i * bin_ms`（`num_bins` 個）に元を寄せる（素通しでない間引きと
    /// 統計で共通。モジュール冒頭の「Where the bins are computed」「集計から寄せる」「単位の
    /// 確かめ」）。[`Fold::Sums`] なら区間ごとの和も寄せ（SQLite も Parquet も生の値の補償付きの
    /// 和。集計は使わない）。区間ごとの単位（[`BinUnits`]、単位の区間を作る）も返す。
    async fn bin_pieces(
        &self,
        pieces: &[Piece<'a>],
        bin_ms: i64,
        num_bins: usize,
        fold: Fold,
    ) -> Result<(Vec<Vec<SumAccumulator>>, BinUnits), TsQueryError> {
        let from_ms = self.from_ms;
        let tag_count = self.tag_keys.len();
        let spans = self.spans(pieces);
        let with_sum = fold.with_sum();
        let mut grid = Grid::new(num_bins, tag_count);
        // 時刻の順に: 1 つの元だけの区間はその元だけ、2 つ以上の区間は突き合わせて寄せる。
        for segment in overlap_groups(pieces).iter().flat_map(|g| segments(g)) {
            let span = segment.span;
            match segment.pieces.as_slice() {
                [piece] => {
                    let window = BinWindow::of(span, from_ms, bin_ms, num_bins);
                    // 元の区間の下書きは、それまでに寄せた値から始める（和は時刻の順に
                    // 1 本の和へ足す。`Grid::window`）。
                    let scratch = grid.window(window);
                    let scratch = match &piece.kind {
                        PieceKind::Tstore(index) if with_sum => {
                            self.sum_tstore(*index, piece, span, bin_ms, window, scratch)
                                .await?
                        }
                        PieceKind::Tstore(index) => {
                            self.bin_tstore(*index, piece, span, bin_ms, window, scratch)
                                .await?
                        }
                        PieceKind::Archive { found, entry } => {
                            self.bin_archive(
                                piece, span, found, entry, bin_ms, window, fold, scratch,
                            )
                            .await?
                        }
                    };
                    grid.put_window(window.first, scratch, &piece.units);
                }
                group => {
                    let orders = group.iter().map(|p| p.order).collect();
                    let merged = self.merge_overlap(orders, span, &spans).await?;
                    for (ptime_ms, (order, values)) in merged {
                        let Some(index) = bin_index(ptime_ms, from_ms, bin_ms, num_bins) else {
                            continue;
                        };
                        // 行は後から書かれた元のまるごと: その元の単位で覚える。
                        let units = group
                            .iter()
                            .find(|p| p.order == order)
                            .map(|p| p.units.as_slice())
                            .unwrap_or_default();
                        for (tag, value) in values.into_iter().enumerate() {
                            if let Some(value) = value {
                                grid.add(index, tag, value, units.get(tag));
                            }
                        }
                    }
                }
            }
        }
        Ok(grid.finish())
    }

    /// 重なる元（`orders`）の `[lo, hi]` を突き合わせた行（[`Self::merge`]。間引き・統計と
    /// `crate::rows` で共通）。持つ値が重なりの予算を超えたら [`TsQueryError::TooManyValues`]、
    /// 欠測が隠しうる行があれば [`TsQueryError::Archive`]。
    pub(crate) async fn merge_overlap(
        &self,
        mut orders: Vec<usize>,
        (lo, hi): (i64, i64),
        spans: &[Option<(i64, i64)>],
    ) -> Result<Merged, TsQueryError> {
        orders.sort_unstable();
        let max_rows = self.budgets.overlap / self.tag_keys.len().max(1);
        let merged = match self.merge(orders, lo, hi, max_rows, spans).await {
            Err(TsQueryError::TooManyRows { .. }) => {
                return Err(TsQueryError::TooManyValues {
                    max: self.budgets.overlap,
                })
            }
            other => other?,
        };
        check_gaps(self.gaps, &merged)?;
        Ok(merged)
    }

    /// [`merge_routes`] of the routes at `orders` over `[from_ms, to_ms]`,
    /// each read only inside its fixed span (`spans`, by order).
    pub(crate) async fn merge(
        &self,
        orders: impl IntoIterator<Item = usize>,
        from_ms: i64,
        to_ms: i64,
        max_rows: usize,
        spans: &[Option<(i64, i64)>],
    ) -> Result<Merged, TsQueryError> {
        // 単位は元の見込み（`Piece::units`）で確かめるので、読んだ元の単位は使わない。
        merge_routes(
            self.place,
            self.sources,
            self.markers,
            self.routing,
            self.routes,
            orders,
            self.group_key,
            self.tag_keys,
            from_ms,
            to_ms,
            max_rows,
            Some(spans),
        )
        .await
        .map(|(merged, _)| merged)
    }

    /// The gaps that would hide a row of the source at `order`, as half-open
    /// `ptime` ranges clipped to the asked range (with the gap's index).
    pub(crate) fn hiding_ranges(&self, order: usize) -> Vec<(i64, i64, usize)> {
        self.gaps
            .iter()
            .enumerate()
            .filter(|(_, gap)| gap.order.is_none_or(|g| order < g))
            .filter_map(|(i, gap)| {
                let start = gap.start_ms.max(self.from_ms);
                let end = gap.end_ms.min(self.to_ms.saturating_add(1));
                // `to_ms == i64::MAX`: the end is held there, so a row at
                // `i64::MAX` itself (never written by tstore) is not looked at.
                (start < end).then_some((start, end, i))
            })
            .collect()
    }

    /// [`TsQueryError::Archive`] if a row of a Tstore source binned alone lies
    /// in a gap that hides it (inside `span`, the rows it was binned from).
    async fn check_tstore_gaps(
        &self,
        order: usize,
        span: (i64, i64),
        plan: &FilePlan,
    ) -> Result<(), TsQueryError> {
        for (start, end, gap) in self.hiding_ranges(order) {
            let start = start.max(span.0);
            let end = end.min(span.1.saturating_add(1));
            if start >= end {
                continue;
            }
            let sql = format!(
                "SELECT ptime FROM {} WHERE ptime >= ? AND ptime < ? ORDER BY ptime LIMIT 1",
                plan.table_name
            );
            // AssertSqlSafe: plan.table_name は検証済みの samples_<n> のみ（plan.rs）。
            let hidden: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(start)
                .bind(end)
                .fetch_optional(plan.pool())
                .await?;
            if let Some(ptime_ms) = hidden {
                return Err(self.gaps[gap].error(ptime_ms));
            }
        }
        Ok(())
    }

    /// Fold `[start, last]` of an Archive source binned alone into `acc`, the accumulator of
    /// `window`'s bins (on the blocking pool), checking its gaps, its period
    /// and its units on the way. When the bins line up with the 1-hour or
    /// 1-minute aggregate (module doc), the whole buckets come from the
    /// aggregate and only the edge bucket, the buckets a gap may hide and the
    /// buckets the segment cuts ([`Cuts`]) from the raw values; otherwise every
    /// row from the raw values.
    #[allow(clippy::too_many_arguments)]
    async fn bin_archive(
        &self,
        piece: &Piece<'a>,
        (start, last): (i64, i64),
        found: &FoundManifest,
        entry: &ArtifactEntry,
        bin_ms: i64,
        window: BinWindow,
        fold: Fold,
        mut acc: Vec<Vec<SumAccumulator>>,
    ) -> Result<Vec<Vec<SumAccumulator>>, TsQueryError> {
        let manifest = found.checked.manifest();
        let end = i128::from(last) + 1;
        let hiding = self.hiding_ranges(piece.order);
        let marker_path = || found.dir.display_path().join(manifest.file_name());

        // 集計を使うなら、その項目と、生の値で読む区間（端の桶・欠測が隠しうる桶）。
        // 和を求める読みは集計を使わない（[`Fold::Sums`]）。
        let agg = match agg_kind(self.from_ms, bin_ms).filter(|_| fold.uses_aggregates()) {
            None => None,
            Some((kind, bucket_ms)) => {
                let Some(agg_entry) = manifest
                    .files
                    .iter()
                    .find(|e| e.kind == kind && e.group_key == self.group_key)
                    .cloned()
                else {
                    return Err(TsQueryError::Archive {
                        path: marker_path(),
                        message: format!(
                            "グループ {} の集計（{kind:?}）の項目が印にありません",
                            self.group_key
                        ),
                    });
                };
                Some((agg_entry, bucket_ms))
            }
        };
        let (raw_ranges, agg_plan) = match &agg {
            None => (vec![(start, clamp_i64(end))], None),
            Some((agg_entry, bucket_ms)) => {
                let cuts = Cuts::of(piece, (start, last));
                let plan = AggPlan::new(self.from_ms, self.to_ms, *bucket_ms, &hiding, cuts);
                let raw = plan.raw_ranges(start, end);
                // この元の範囲に使える集計の桶が 1 つも無ければ、集計のファイルは開かない
                // （大きさ・SHA-256 の照合も走らせない）。
                let agg = plan
                    .uses_any(start, last)
                    .then(|| (agg_entry.clone(), plan));
                (raw, agg)
            }
        };

        let raw_path = found.dir.display_path().join(&entry.path);
        let dir = Arc::clone(&found.dir);
        let source = manifest.source.clone();
        let entry = entry.clone();
        let tags = self.tag_keys.to_vec();
        let budget = self.budgets.stream;
        let (agg_visit, raw_visit, acc, hidden) = tokio::task::spawn_blocking(move || {
            let num_bins = acc.len();
            let agg_visit = agg_plan.map(|(agg_entry, plan)| {
                let visit = visit_agg_tags(
                    &*dir,
                    &source,
                    &agg_entry,
                    &tags,
                    &|bucket| plan.uses(bucket),
                    budget,
                    &|| false,
                    &mut |tag, piece| {
                        if piece.count == 0 {
                            return;
                        }
                        let Some(index) =
                            bin_index(piece.bucket_start_ms, window.origin_ms, bin_ms, num_bins)
                        else {
                            return;
                        };
                        let count = i64::try_from(piece.count).unwrap_or(i64::MAX);
                        // 集計の `sum` は和を求めない読み（`Fold::Sums` 以外）でしか来ないので、
                        // 寄せても使われない。
                        add_range(
                            &mut acc[index][tag],
                            piece.min,
                            piece.max,
                            count,
                            KbnSum::of(piece.sum),
                        );
                    },
                );
                (agg_entry, visit)
            });
            let agg_done = agg_visit
                .as_ref()
                .is_none_or(|(_, v)| matches!(v, Ok(AggVisit::Done { .. })));
            if !agg_done || raw_ranges.is_empty() {
                return (agg_visit, None, acc, None);
            }
            let hidden: Cell<Option<(usize, i64)>> = Cell::new(None);
            let raw_visit = visit_raw_tags(
                &*dir,
                &source,
                &entry,
                &raw_ranges,
                &tags,
                budget,
                &|| hidden.get().is_some(),
                &mut |ptime_ms, values| {
                    if let Some(&(_, _, gap)) = hiding
                        .iter()
                        .find(|(s, e, _)| *s <= ptime_ms && ptime_ms < *e)
                    {
                        hidden.set(Some((gap, ptime_ms)));
                        return;
                    }
                    let Some(index) = bin_index(ptime_ms, window.origin_ms, bin_ms, num_bins)
                    else {
                        return;
                    };
                    for (slot, value) in acc[index].iter_mut().zip(values) {
                        if let Some(value) = *value {
                            add_sample(slot, value);
                        }
                    }
                },
            );
            (agg_visit, Some(raw_visit), acc, hidden.get())
        })
        .await
        .map_err(|err| TsQueryError::Storage(err.to_string()))?;

        if let Some((agg_entry, visit)) = agg_visit {
            let path = found.dir.display_path().join(&agg_entry.path);
            let archive_error = |message: String| TsQueryError::Archive {
                path: path.clone(),
                message,
            };
            match visit.map_err(|err| archive_error(err.to_string()))? {
                AggVisit::Done { metadata } => {
                    self.check_verified(
                        piece,
                        i64::from(metadata.group.period_ms),
                        &metadata.columns,
                    )
                    .map_err(archive_error)?;
                }
                AggVisit::OverBudget => return Err(TsQueryError::TooManyValues { max: budget }),
                // 止める合図は渡していない。
                AggVisit::Stopped => {
                    return Err(archive_error("読み込みが止まりました".to_string()))
                }
            }
        }
        if let Some((gap, ptime_ms)) = hidden {
            return Err(self.gaps[gap].error(ptime_ms));
        }
        let Some(raw_visit) = raw_visit else {
            return Ok(acc);
        };
        let archive_error = |message: String| TsQueryError::Archive {
            path: raw_path.clone(),
            message,
        };
        match raw_visit.map_err(|err| archive_error(err.to_string()))? {
            RawVisit::Done { group } => {
                self.check_verified(piece, i64::from(group.period_ms), &group.columns)
                    .map_err(archive_error)?;
                Ok(acc)
            }
            RawVisit::OverBudget => Err(TsQueryError::TooManyValues { max: budget }),
            // Only the gap above stops the read.
            RawVisit::Stopped => Err(archive_error("読み込みが止まりました".to_string())),
        }
    }

    /// 確かめて読んだメタデータの周期と求めたタグの単位が、読む前の見込み（`peek_raw_group`）と
    /// 同じか。違えば誤りの文言。
    pub(crate) fn check_verified(
        &self,
        piece: &Piece<'a>,
        period_ms: i64,
        columns: &[RawColumn],
    ) -> Result<(), String> {
        if period_ms != piece.period_ms {
            return Err(format!(
                "読む前に見込んだ周期 {} ms と、確かめて読んだ周期 {period_ms} ms が違います",
                piece.period_ms
            ));
        }
        let units = units_of(self.tag_keys, columns);
        if units != piece.units {
            return Err(format!(
                "読む前に見込んだ単位 {:?} と、確かめて読んだ単位 {units:?} が違います",
                piece.units
            ));
        }
        Ok(())
    }
}

/// 区間の幅を 1 分・1 時間の集計の格子へ切り上げる（1 時間以上なら 1 時間の倍数、1 分以上なら
/// 1 分の倍数。それより狭い幅はそのまま）。幅が広がるだけなので区間の数は増えない。
fn round_to_agg_grid(bin_ms: i64) -> i64 {
    let unit = if bin_ms >= HOUR_MS {
        HOUR_MS
    } else if bin_ms >= MINUTE_MS {
        MINUTE_MS
    } else {
        return bin_ms;
    };
    match bin_ms.checked_add(unit - 1) {
        Some(up) => up / unit * unit,
        None => bin_ms,
    }
}

/// 区間の格子の始まり: 幅 `bin_ms`（[`round_to_agg_grid`] の後）が 1 時間以上なら `from_ms` を
/// 1 時間の格子（UTC の epoch から）へ、1 分以上なら 1 分の格子へ切り下げる（それより狭い幅、
/// 切り下げると `i64` に収まらないときは `from_ms` のまま）。モジュール冒頭の「任意の開始時刻」。
fn floor_to_agg_grid(from_ms: i64, bin_ms: i64) -> i64 {
    let unit = if bin_ms >= HOUR_MS {
        HOUR_MS
    } else if bin_ms >= MINUTE_MS {
        MINUTE_MS
    } else {
        return from_ms;
    };
    from_ms
        .checked_sub(from_ms.rem_euclid(unit))
        .unwrap_or(from_ms)
}

/// 切り下げた始まり `origin_ms` からの区間の数が `target_bins` を超えるなら（切り下げた分だけ
/// 1 つ増えうる）、幅を格子の 1 単位だけ広げる（格子にそろったまま、数は `target_bins` 以下に
/// 戻る）。切り下げていなければ幅はそのまま。
fn fit_width(origin_ms: i64, to_ms: i64, bin_ms: i64, target_bins: usize) -> i64 {
    let count = (i128::from(to_ms) - i128::from(origin_ms)) / i128::from(bin_ms) + 1;
    if count <= target_bins as i128 {
        return bin_ms;
    }
    let unit = if bin_ms >= HOUR_MS && bin_ms % HOUR_MS == 0 {
        HOUR_MS
    } else if bin_ms >= MINUTE_MS && bin_ms % MINUTE_MS == 0 {
        MINUTE_MS
    } else {
        return bin_ms;
    };
    bin_ms.checked_add(unit).unwrap_or(bin_ms)
}

/// 区間が集計の格子にそろうなら、使う集計の種類と幅（1 時間を先に）。
fn agg_kind(from_ms: i64, bin_ms: i64) -> Option<(ArtifactKind, i64)> {
    [
        (ArtifactKind::Agg1h, HOUR_MS),
        (ArtifactKind::Agg1m, MINUTE_MS),
    ]
    .into_iter()
    .find(|(_, bucket_ms)| bin_ms % bucket_ms == 0 && from_ms.rem_euclid(*bucket_ms) == 0)
}

pub(crate) fn clamp_i64(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

/// 1 つの元を途中で区切って読む区間（[`Segment`]）の切れ目（`None` = その側は元の端のままで、
/// 切っていない）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Cuts {
    /// 区間の頭（含む）。
    pub(crate) start: Option<i64>,
    /// 区間の終わり（含まない）。
    pub(crate) end: Option<i64>,
}

impl Cuts {
    /// `piece` の `[start, last]` だけを読むときの切れ目。
    pub(crate) fn of(piece: &Piece<'_>, (start, last): (i64, i64)) -> Self {
        Self {
            start: piece.span.filter(|s| s.0 < start).map(|_| start),
            // `last` は元の範囲の終わりより前なので、足してもあふれない。
            end: piece.span.filter(|s| last < s.1).map(|_| last + 1),
        }
    }
}

/// 1 つの元を集計から寄せるときの、集計を使う桶と生の値で読む区間（モジュール冒頭）。
#[derive(Debug, Clone)]
pub(crate) struct AggPlan {
    from_ms: i64,
    bucket_ms: i64,
    /// 集計を使える桶の頭の上限（含まない）: 桶がまるごと `[from_ms, to_ms]` に入るのは
    /// `bucket + bucket_ms <= to_ms + 1` の桶だけ。
    full_end: i128,
    /// 集計を使わない桶（桶の幅にそろえた半開区間。昇順で重ならない）: 欠測が隠しうる時刻を
    /// 含む桶と、元を途中で区切った区間（[`Cuts`]）の外の行を含む桶（区間の外の桶すべてと、
    /// 切れ目の掛かる桶。切れ目が桶の境ちょうどなら、境の内側の桶は使う）。
    skipped: Vec<(i128, i128)>,
}

impl AggPlan {
    pub(crate) fn new(
        from_ms: i64,
        to_ms: i64,
        bucket_ms: i64,
        hiding: &[(i64, i64, usize)],
        cuts: Cuts,
    ) -> Self {
        let b = i128::from(bucket_ms);
        let full_end = (i128::from(to_ms) + 1).div_euclid(b) * b;
        let mut skipped: Vec<(i128, i128)> = hiding
            .iter()
            .map(|&(s, e, _)| {
                let lo = i128::from(s).div_euclid(b) * b;
                let hi = (i128::from(e) + b - 1).div_euclid(b) * b;
                (lo, hi)
            })
            .collect();
        if let Some(start) = cuts.start {
            skipped.push((i128::MIN, (i128::from(start) + b - 1).div_euclid(b) * b));
        }
        if let Some(end) = cuts.end {
            skipped.push((i128::from(end).div_euclid(b) * b, i128::MAX));
        }
        skipped.sort_unstable();
        let mut merged: Vec<(i128, i128)> = Vec::new();
        for (lo, hi) in skipped {
            match merged.last_mut() {
                Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        Self {
            from_ms,
            bucket_ms,
            full_end,
            skipped: merged,
        }
    }

    /// 頭が `bucket` の集計の桶を使うか: まるごと範囲と元の区間の中で、欠測が隠しうる桶でない。
    pub(crate) fn uses(&self, bucket: i64) -> bool {
        let bucket = i128::from(bucket);
        bucket >= i128::from(self.from_ms)
            && bucket + i128::from(self.bucket_ms) <= self.full_end
            && !self
                .skipped
                .iter()
                .any(|&(lo, hi)| lo <= bucket && bucket < hi)
    }

    /// 元の範囲 `[start, last]` に掛かる桶のうち、使える桶が 1 つでもあるか（桶の数を数えず、
    /// 桶にそろえた区間の引き算で判る）。
    pub(crate) fn uses_any(&self, start: i64, last: i64) -> bool {
        let b = i128::from(self.bucket_ms);
        let lo = (i128::from(start).div_euclid(b) * b).max(i128::from(self.from_ms));
        let hi = (i128::from(last).div_euclid(b) * b).min(self.full_end - b);
        let mut cursor = lo;
        for &(sl, sh) in &self.skipped {
            if sh <= cursor {
                continue;
            }
            if sl > hi {
                break;
            }
            if sl > cursor {
                return true;
            }
            cursor = sh;
        }
        cursor <= hi
    }

    /// 生の値で読む区間（`[start, end)` に切る。昇順で重ならない、空でない半開区間）:
    /// 範囲の終わりの端の桶、欠測が隠しうる桶、元を区切った切れ目の掛かる桶。
    pub(crate) fn raw_ranges(&self, start: i64, end: i128) -> Vec<(i64, i64)> {
        let start = i128::from(start);
        let mut ranges: Vec<(i128, i128)> = self.skipped.clone();
        ranges.push((self.full_end, end));
        ranges.sort_unstable();
        let mut out: Vec<(i64, i64)> = Vec::new();
        for (lo, hi) in ranges {
            let (lo, hi) = (lo.max(start), hi.min(end));
            if lo >= hi {
                continue;
            }
            let (lo, hi) = (clamp_i64(lo), clamp_i64(hi));
            match out.last_mut() {
                Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                _ => out.push((lo, hi)),
            }
        }
        out
    }
}

/// 1 つの元が値を寄せうる区間の並び（元の範囲の最初と最後の区間の間）。元はまずここだけの
/// 下書き（`scratch`）に寄せ、単位を確かめてから全体へ合わせる（[`Grid::merge`]）。
#[derive(Debug, Clone, Copy)]
struct BinWindow {
    /// 最初の区間の番号。
    first: usize,
    /// 区間の数。
    len: usize,
    /// 最初の区間の頭（`from_ms + first * bin_ms`）。下書きの区間の番号はここから数える。
    origin_ms: i64,
}

impl BinWindow {
    fn of(span: (i64, i64), from_ms: i64, bin_ms: i64, num_bins: usize) -> Self {
        let first = bin_index(span.0, from_ms, bin_ms, num_bins).unwrap_or(0);
        let last = bin_index(span.1, from_ms, bin_ms, num_bins)
            .unwrap_or(num_bins.saturating_sub(1))
            .max(first);
        let origin = i128::from(from_ms) + first as i128 * i128::from(bin_ms);
        Self {
            first,
            len: last - first + 1,
            // 区間の頭は from_ms..=to_ms の中なので i64 に収まる。
            origin_ms: clamp_i64(origin),
        }
    }
}

/// 区間ごと・タグごとの寄せた値と、その値を出した元の単位（モジュール冒頭の「単位の確かめ」）。
struct Grid {
    acc: Vec<Vec<SumAccumulator>>,
    /// `acc` と同じ形の、区間ごと・タグごとの単位（断らずに覚える）。
    units: BinUnits,
}

impl Grid {
    fn new(num_bins: usize, tag_count: usize) -> Self {
        Self {
            acc: vec![vec![None; tag_count]; num_bins],
            units: BinUnits::new(num_bins, tag_count),
        }
    }

    /// 寄せた値と、区間ごとの単位（単位の区間を作る。[`BinUnits::finish`]）。
    fn finish(self) -> (Vec<Vec<SumAccumulator>>, BinUnits) {
        (self.acc, self.units)
    }

    /// 1 つの元の下書き: `window` の区間の、それまでに寄せた値の写し。元の値はこれに足す
    /// （和は時刻の順に 1 本の和へ足し続けるので、区間が元の境をまたいでも、元ごとの和を
    /// 後から合わせる〔`KbnSum::merge`〕のと違って足し方が SQLite の有無で変わらない。
    /// 元は時刻の順に寄せる〔`overlap_groups`〕）。
    fn window(&self, window: BinWindow) -> Vec<Vec<SumAccumulator>> {
        self.acc[window.first..window.first + window.len].to_vec()
    }

    /// 1 つの元を寄せた下書き（[`Self::window`]、`first` 番目の区間から）を戻す。件数が
    /// 増えた区間・タグ（その元が値を出した）だけ、元の単位を覚える（単位が違っても断らない。
    /// #1306 読み出し ③c-2）。
    fn put_window(
        &mut self,
        first: usize,
        scratch: Vec<Vec<SumAccumulator>>,
        units: &[Option<String>],
    ) {
        for (offset, slots) in scratch.into_iter().enumerate() {
            let bin = first + offset;
            for (tag, slot) in slots.into_iter().enumerate() {
                let count = |slot: &SumAccumulator| slot.map_or(0, |(_, _, count, _)| count);
                if count(&slot) != count(&self.acc[bin][tag]) {
                    self.units.observe(bin, tag, units.get(tag));
                }
                self.acc[bin][tag] = slot;
            }
        }
    }

    /// 重なる元を突き合わせた行の 1 つの値を、その行の元の単位を覚えて寄せる。
    fn add(&mut self, bin: usize, tag: usize, value: f64, unit: Option<&Option<String>>) {
        self.units.observe(bin, tag, unit);
        add_sample(&mut self.acc[bin][tag], value);
    }
}

/// 区間の値（`min`・`max`・件数・和）を寄せる（集計の行と、元ごとの下書きを合わせるとき）。
/// 和は間引き（包絡）では使わないが、統計（`crate::stats`）のためにいつも足す（補償項ごと
/// 合わせる。`KbnSum::merge`）。
fn add_range(slot: &mut SumAccumulator, min: f64, max: f64, count: i64, sum: KbnSum) {
    *slot = Some(match *slot {
        Some((emin, emax, ecount, mut esum)) => {
            esum.merge(sum);
            (
                emin.min(min),
                emax.max(max),
                ecount.saturating_add(count),
                esum,
            )
        }
        None => (min, max, count, sum),
    });
}

/// The pieces with a row in range, grouped so that pieces whose spans
/// intersect (also through a chain) are in one group; ascending by span.
pub(crate) fn overlap_groups<'p, 'a>(pieces: &'p [Piece<'a>]) -> Vec<Vec<&'p Piece<'a>>> {
    let mut with_span: Vec<(&Piece<'a>, (i64, i64))> = pieces
        .iter()
        .filter_map(|p| p.span.map(|span| (p, span)))
        .collect();
    with_span.sort_by_key(|(p, span)| (*span, p.order));
    let mut groups: Vec<Vec<&Piece<'a>>> = Vec::new();
    let mut group_end = i64::MIN;
    for (piece, (start, end)) in with_span {
        match groups.last_mut() {
            Some(group) if start <= group_end => {
                group.push(piece);
                group_end = group_end.max(end);
            }
            _ => {
                groups.push(vec![piece]);
                group_end = end;
            }
        }
    }
    groups
}

/// 重なる元の組の、1 つの区間（[`segments`]）。
pub(crate) struct Segment<'p, 'a> {
    /// 区間の範囲（両端を含む）。
    pub(crate) span: (i64, i64),
    /// 範囲がこの区間を覆う元（組の中の順。ほかの元はこの区間に行を持たない）。
    pub(crate) pieces: Vec<&'p Piece<'a>>,
}

/// 組（[`overlap_groups`]）を、覆っている元の集合が変わる時刻で区切る（時刻の昇順。
/// [`split_spans`]）。元が 1 つの組は、その元の範囲そのままの 1 つの区間。
pub(crate) fn segments<'p, 'a>(group: &[&'p Piece<'a>]) -> Vec<Segment<'p, 'a>> {
    let (pieces, spans): (Vec<&Piece<'a>>, Vec<(i64, i64)>) =
        group.iter().filter_map(|p| p.span.map(|s| (*p, s))).unzip();
    split_spans(&spans)
        .into_iter()
        .map(|(span, covering)| Segment {
            span,
            pieces: covering.into_iter().map(|i| pieces[i]).collect(),
        })
        .collect()
}

/// 範囲（両端を含む）の並びを、覆っている範囲の集合が変わる時刻で区切った区間（両端を含む、
/// 時刻の昇順で重ならない）と、それぞれを覆う範囲の番号（昇順）。どの範囲にも入らない時刻は
/// 区間にしない（つながった組なら隙間は無い）。
fn split_spans(spans: &[(i64, i64)]) -> Vec<((i64, i64), Vec<usize>)> {
    // 終わりは「次の時刻」で区切る（`i64::MAX` の次もあふれないよう i128 で）。
    let mut cuts: Vec<i128> = spans
        .iter()
        .flat_map(|&(start, last)| [i128::from(start), i128::from(last) + 1])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .filter_map(|cut| {
            let span = (clamp_i64(cut[0]), clamp_i64(cut[1] - 1));
            let covering: Vec<usize> = (0..spans.len())
                .filter(|&i| spans[i].0 <= span.0 && span.1 <= spans[i].1)
                .collect();
            (!covering.is_empty()).then_some((span, covering))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    //! The value budgets (`tests/archive_decimated.rs` covers the rest): the
    //! integration tests' fixtures, read through the crate-internal entry with
    //! small budgets.

    #[path = "../../../tests/common/mod.rs"]
    mod common;

    use super::*;
    use banto_tarchive::PathDir;
    use common::archive::*;
    use common::*;

    async fn read(
        dir: &std::path::Path,
        from_ms: i64,
        to_ms: i64,
        budgets: Budgets,
    ) -> Result<DecimatedRange, TsQueryError> {
        read_bins(dir, from_ms, to_ms, 1, budgets).await
    }

    async fn read_bins(
        dir: &std::path::Path,
        from_ms: i64,
        to_ms: i64,
        target_bins: usize,
        budgets: Budgets,
    ) -> Result<DecimatedRange, TsQueryError> {
        let root: Arc<dyn ArchiveDir> = PathDir::shared(dir);
        read_decimated(
            &DataPlace::Path(dir.to_path_buf()),
            &root,
            "g1",
            &tag_keys(&["t1"]),
            from_ms,
            to_ms,
            target_bins,
            budgets,
        )
        .await
    }

    fn range(min: f64, max: f64) -> Vec<BinValue> {
        vec![BinValue::Range { min, max }]
    }

    /// 1 分以上の幅は 1 分・1 時間の倍数へ切り上げ、狭い幅・倍数はそのまま。
    #[test]
    fn bin_widths_are_rounded_up_to_the_aggregate_grid() {
        for (bin_ms, want) in [
            (1, 1),
            (59_999, 59_999),
            (60_000, 60_000),
            (60_001, 120_000),
            (3_599_999, 3_600_000),
            (3_600_001, 7_200_000),
            (i64::MAX, i64::MAX),
        ] {
            assert_eq!(round_to_agg_grid(bin_ms), want, "{bin_ms}");
        }
        assert_eq!(
            agg_kind(HOUR_MS * 5, HOUR_MS * 2),
            Some((ArtifactKind::Agg1h, HOUR_MS))
        );
        assert_eq!(
            agg_kind(MINUTE_MS * 5, HOUR_MS * 2),
            Some((ArtifactKind::Agg1m, MINUTE_MS))
        );
        assert_eq!(
            agg_kind(HOUR_MS, MINUTE_MS * 3),
            Some((ArtifactKind::Agg1m, MINUTE_MS))
        );
        assert_eq!(agg_kind(HOUR_MS + 1, HOUR_MS), None);
        assert_eq!(agg_kind(HOUR_MS, 90_000), None);
    }

    /// 端の桶と、欠測が隠しうる時刻を含む桶は生の値で読み、集計は使わない。
    #[test]
    fn edge_and_hidden_buckets_are_read_from_the_raw_values() {
        let m = MINUTE_MS;
        // 範囲 [0, 10m + 30s]、欠測が隠しうる [3m + 10s, 4m + 5s)。
        let plan = AggPlan::new(
            0,
            10 * m + 30_000,
            m,
            &[(3 * m + 10_000, 4 * m + 5_000, 0)],
            Cuts::default(),
        );
        let used: Vec<i64> = (0..12).map(|i| i * m).filter(|b| plan.uses(*b)).collect();
        assert_eq!(used, vec![0, m, 2 * m, 5 * m, 6 * m, 7 * m, 8 * m, 9 * m]);
        // 元の範囲 [30s, 10m + 30s] に切る。
        assert_eq!(
            plan.raw_ranges(30_000, i128::from(10 * m + 30_001)),
            vec![(3 * m, 5 * m), (10 * m, 10 * m + 30_001)]
        );
        // 元が端の前で終われば、端の桶は読まない。
        assert_eq!(
            plan.raw_ranges(0, i128::from(2 * m)),
            Vec::<(i64, i64)>::new()
        );
    }

    /// 重なる範囲を、覆う元の集合が変わる時刻で区切る（隙間・重複なし、時刻の昇順）。
    #[test]
    fn spans_are_split_where_the_covering_set_changes() {
        const MAX: i64 = i64::MAX;
        type Span = (i64, i64);
        type Case = (&'static str, Vec<Span>, Vec<(Span, Vec<usize>)>);
        let cases: Vec<Case> = vec![
            ("無し", vec![], vec![]),
            ("1 つ", vec![(3, 9)], vec![((3, 9), vec![0])]),
            (
                "入れ子",
                vec![(0, 10), (3, 5)],
                vec![((0, 2), vec![0]), ((3, 5), vec![0, 1]), ((6, 10), vec![0])],
            ),
            (
                "3 つの連鎖",
                vec![(0, 10), (8, 20), (15, 30)],
                vec![
                    ((0, 7), vec![0]),
                    ((8, 10), vec![0, 1]),
                    ((11, 14), vec![1]),
                    ((15, 20), vec![1, 2]),
                    ((21, 30), vec![2]),
                ],
            ),
            (
                "1 点の重なり",
                vec![(0, 5), (5, 9)],
                vec![((0, 4), vec![0]), ((5, 5), vec![0, 1]), ((6, 9), vec![1])],
            ),
            ("同じ範囲", vec![(2, 7), (2, 7)], vec![((2, 7), vec![0, 1])]),
            (
                "外の元の中で隣り合う",
                vec![(0, 9), (2, 4), (5, 7)],
                vec![
                    ((0, 1), vec![0]),
                    ((2, 4), vec![0, 1]),
                    ((5, 7), vec![0, 2]),
                    ((8, 9), vec![0]),
                ],
            ),
            (
                "i64 の端",
                vec![(i64::MIN, MAX), (MAX - 1, MAX), (MAX, MAX)],
                vec![
                    ((i64::MIN, MAX - 2), vec![0]),
                    ((MAX - 1, MAX - 1), vec![0, 1]),
                    ((MAX, MAX), vec![0, 1, 2]),
                ],
            ),
        ];
        for (label, spans, want) in cases {
            assert_eq!(split_spans(&spans), want, "{label}");
        }
    }

    /// 元を途中で区切った区間では、区間の外の行を含む桶の集計を使わず、切れ目の掛かる桶の
    /// 区間の中だけを生の値で読む。切れ目が桶の境ちょうどなら生の値は読まない。
    #[test]
    fn buckets_cut_by_a_segment_are_read_from_the_raw_values() {
        let m = MINUTE_MS;
        let plan = |start, end| AggPlan::new(0, 10 * m - 1, m, &[], Cuts { start, end });
        let used = |plan: &AggPlan| -> Vec<i64> { (-1..11).filter(|i| plan.uses(i * m)).collect() };
        // 桶の途中 [2m + 10s, 5m + 20s)。
        let (start, end) = (2 * m + 10_000, 5 * m + 20_000);
        let cut = plan(Some(start), Some(end));
        assert_eq!(used(&cut), vec![3, 4]);
        assert_eq!(
            cut.raw_ranges(start, i128::from(end)),
            vec![(start, 3 * m), (5 * m, end)]
        );
        assert!(cut.uses_any(start, end - 1));
        // 桶の境ちょうど [2m, 5m)。
        let cut = plan(Some(2 * m), Some(5 * m));
        assert_eq!(used(&cut), vec![2, 3, 4]);
        assert_eq!(cut.raw_ranges(2 * m, i128::from(5 * m)), vec![]);
        assert!(cut.uses_any(2 * m, 5 * m - 1));
        // 1 つの桶の中だけの区間は、全部を生の値で。
        let cut = plan(Some(start), Some(start + 5));
        assert_eq!(used(&cut), Vec::<i64>::new());
        assert_eq!(
            cut.raw_ranges(start, i128::from(start + 5)),
            vec![(start, start + 5)]
        );
        assert!(!cut.uses_any(start, start + 4));
        // 片側だけ切った区間のもう片側（元の端の桶）は集計のまま。
        assert_eq!(used(&plan(Some(start), None)), vec![3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(used(&plan(None, Some(end))), vec![0, 1, 2, 3, 4]);
    }

    /// Day 1 from Parquet (5 rows x 1 tag = 5 values visited): a stream budget
    /// of 5 reads it, 4 is [`TsQueryError::TooManyValues`]. A range starting
    /// 1 ms before the hour with bins under 1 minute is off the aggregate grid
    /// (raw values); with 1-hour-wide bins its start is floored to the hour
    /// (#1306 読み出し ③c-2a), so the aggregate is read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_parquet_read_over_the_stream_budget_is_an_error() {
        let dir = TempDir::new("archive-decimate-stream-budget");
        let names = write_two_days(dir.path()).await;
        export(dir.path(), &names[0], 1).await;
        remove_tstore_file(dir.path(), &names[0]);
        let (from_ms, to_ms) = (DAY1_START_MS - 1, DAY1_START_MS + DAY_MS + 4_000);
        let budgets = |stream| Budgets {
            stream,
            overlap: OVERLAP_VALUE_BUDGET,
        };

        // 格子にそろう始め: 1 日目は 1 時間の集計の 1 行（1 タグ）だけを読む。予算 1 で読め、
        // 0 なら [`TsQueryError::TooManyValues`]。
        let aligned = DAY1_START_MS;
        let ok = read(dir.path(), aligned, to_ms, budgets(1)).await.unwrap();
        assert_eq!(ok.bin_ms, 25 * HOUR_MS);
        assert_eq!(ok.bins[0].tags, range(0.0, 104.0));
        let err = read(dir.path(), aligned, to_ms, budgets(0))
            .await
            .unwrap_err();
        assert!(
            matches!(err, TsQueryError::TooManyValues { max: 0 }),
            "{err}"
        );

        // 格子にそろわない始めも、幅が 1 時間以上なら始まりを 1 時間に切り下げて集計を読む。
        let ok = read(dir.path(), from_ms, to_ms, budgets(1)).await.unwrap();
        assert_eq!(ok.bins[0].ptime_ms, DAY1_START_MS - HOUR_MS);
        assert_eq!(ok.from_ms, from_ms, "要求の始まりを返す");
        assert_eq!(
            ok.bins[0].tags,
            vec![BinValue::Range {
                min: 0.0,
                max: 104.0
            }]
        );

        // 1 分より狭い区間は格子に乗らない: 1 日目の 5 行を生の値から読む。
        let raw_to = DAY1_START_MS + 4_000;
        let ok = read(dir.path(), from_ms, raw_to, budgets(5)).await.unwrap();
        assert_eq!(ok.bins[0].ptime_ms, from_ms);
        assert_eq!(
            ok.bins[0].tags,
            vec![BinValue::Range { min: 0.0, max: 4.0 }]
        );
        let err = read(dir.path(), from_ms, raw_to, budgets(4))
            .await
            .unwrap_err();
        assert!(
            matches!(err, TsQueryError::TooManyValues { max: 4 }),
            "{err}"
        );
    }

    /// The sums of `read_binned_stats` stream a tstore source's raw rows under
    /// the same stream budget as a Parquet's (#1306 読み出し ③b-3 の再レビュー):
    /// day 1 from SQLite (5 rows x 1 tag = 5 values) reads with 5, 4 is
    /// [`TsQueryError::TooManyValues`].
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tstore_sum_read_over_the_stream_budget_is_an_error() {
        let dir = TempDir::new("archive-decimate-tstore-sum-budget");
        write_two_days(dir.path()).await;
        let root: Arc<dyn ArchiveDir> = PathDir::shared(dir.path());
        let place = DataPlace::Path(dir.path().to_path_buf());
        let keys = tag_keys(&["t1"]);
        let read = async |stream| {
            read_binned_stats(
                &place,
                &root,
                "g1",
                &keys,
                DAY1_START_MS,
                DAY1_START_MS + 4_000,
                60_000,
                Fold::Sums,
                Budgets {
                    stream,
                    overlap: OVERLAP_VALUE_BUDGET,
                },
            )
            .await
        };
        let ok = read(5).await.unwrap();
        let (_, _, count, sum) = ok.acc[0][0].unwrap();
        assert_eq!((count, sum.value()), (5, 10.0));
        let err = read(4).await.err().unwrap();
        assert!(
            matches!(err, TsQueryError::TooManyValues { max: 4 }),
            "{err}"
        );
    }

    /// Two sources overlapping at T2..T4 merge 3 rows x 1 tag there: an overlap
    /// budget of 3 reads them, 2 is [`TsQueryError::TooManyValues`] (from tstore
    /// and from Parquet).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_overlap_merge_over_its_budget_is_an_error() {
        let dir = TempDir::new("archive-decimate-overlap-budget");
        let names = write_overlapping(dir.path()).await;
        let budgets = |overlap| Budgets {
            stream: STREAM_VALUE_BUDGET,
            overlap,
        };
        for label in ["tstore", "2 段目"] {
            let ok = read(dir.path(), t(0), t(6), budgets(3)).await.unwrap();
            assert_eq!(
                ok.bins[0].tags,
                vec![BinValue::Range {
                    min: 0.0,
                    max: 106.0
                }],
                "{label}"
            );
            let err = read(dir.path(), t(0), t(6), budgets(2)).await.unwrap_err();
            assert!(
                matches!(err, TsQueryError::TooManyValues { max: 2 }),
                "{label}: {err}"
            );
            if label == "tstore" {
                for name in &names {
                    export(dir.path(), name, 1).await;
                    remove_tstore_file(dir.path(), name);
                }
            }
        }
    }

    /// 重なりがわずかな 2 つの元（`-001` が T0..T99、`-002` が T98..T197）: 突き合わせるのは重なる
    /// 2 行 × 1 タグだけなので、予算 2 で間引き・統計・帳票の行が読め、1 なら
    /// [`TsQueryError::TooManyValues`]（SQLite からも Parquet からも。値は予算によらない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_the_overlapping_part_counts_against_the_overlap_budget() {
        let dir = TempDir::new("archive-decimate-overlap-part-budget");
        for (file, extra) in [(0, None), (1, Some(tag("x", None, 1)))] {
            let mut tags = vec![tag("t1", None, 1)];
            tags.extend(extra);
            let nulls = tags.len() - 1;
            let writer = open_writer(
                dir.path(),
                store_config(vec![group("g1", 1_000, tags)]),
                clock_at(DAY1_START_MS + file * 60_000),
            )
            .await;
            for i in 0..100 {
                let mut values = vec![Some((1_000 * file + i) as f64)];
                values.extend(vec![None; nulls]);
                writer
                    .append("g1", t(98 * file + i), &values)
                    .await
                    .unwrap();
            }
            writer.close().await.unwrap();
        }
        let names = tstore_names(dir.path());
        assert_eq!(names.len(), 2, "{names:?}");
        let root: Arc<dyn ArchiveDir> = PathDir::shared(dir.path());
        let place = DataPlace::Path(dir.path().to_path_buf());
        let keys = tag_keys(&["t1"]);
        let budgets = |overlap| Budgets {
            stream: STREAM_VALUE_BUDGET,
            overlap,
        };
        let stats = async |fold, overlap| {
            let (to_ms, bin_ms) = (t(197), 60_000);
            read_binned_stats(
                &place,
                &root,
                "g1",
                &keys,
                DAY1_START_MS,
                to_ms,
                bin_ms,
                fold,
                budgets(overlap),
            )
            .await
            .map(|got| {
                let slot = |acc: &Vec<SumAccumulator>| acc[0].map(|(min, max, n, _)| (min, max, n));
                got.acc.iter().map(slot).collect::<Vec<_>>()
            })
        };
        let rows = async |overlap| {
            crate::rows::read_rows(
                &place,
                &root,
                &Default::default(),
                &Default::default(),
                &tag_keys(&["g1"]),
                &[crate::RowTag {
                    tag_key: "t1".to_string(),
                    integration: crate::Integration::None,
                }],
                &[crate::RowRange {
                    start_ms: DAY1_START_MS,
                    end_ms: DAY1_START_MS + HOUR_MS,
                }],
                0,
                budgets(overlap),
            )
            .await
            .map(|got| {
                let rolled = got[0].rows[0].rolled.clone().unwrap();
                (rolled.count, rolled.min, rolled.max)
            })
        };
        for label in ["tstore", "2 段目"] {
            let got = read(dir.path(), t(0), t(197), budgets(2)).await.unwrap();
            assert_eq!(got.bins[0].tags, range(0.0, 1_099.0), "{label}");
            for fold in [Fold::MinMax, Fold::Sums] {
                assert_eq!(
                    stats(fold, 2).await.unwrap(),
                    [
                        Some((0.0, 59.0, 60)),
                        Some((60.0, 1_021.0, 60)),
                        Some((1_022.0, 1_081.0, 60)),
                        Some((1_082.0, 1_099.0, 18)),
                    ],
                    "{label} {fold:?}"
                );
            }
            assert_eq!(rows(2).await.unwrap(), (198, 0.0, 1_099.0), "{label}");

            let errors = [
                read(dir.path(), t(0), t(197), budgets(1)).await.err(),
                stats(Fold::MinMax, 1).await.err(),
                stats(Fold::Sums, 1).await.err(),
                rows(1).await.err(),
            ];
            for err in errors {
                assert!(
                    matches!(err, Some(TsQueryError::TooManyValues { max: 1 })),
                    "{label}: {err:?}"
                );
            }
            if label == "tstore" {
                for name in &names {
                    export(dir.path(), name, 1).await;
                    remove_tstore_file(dir.path(), name);
                }
            }
        }
    }

    /// Day 1's 5 rows (1 tag) over 10 one-second bins: `bin_ms` equals the
    /// period, so the passthrough is tried. An overlap budget of 5 values lets
    /// it hold the 5 rows (5 bins, the rows themselves); 4 makes it give way to
    /// the plain binning (all 10 bins, the last 5 `Gap`) - not an error. From
    /// tstore and from Parquet.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_passthrough_holds_no_more_values_than_the_overlap_budget() {
        let dir = TempDir::new("archive-decimate-passthrough-budget");
        let names = write_two_days(dir.path()).await;
        let (from_ms, to_ms) = (DAY1_START_MS, DAY1_START_MS + 9_999);
        let budgets = |overlap| Budgets {
            stream: STREAM_VALUE_BUDGET,
            overlap,
        };
        for label in ["tstore", "2 段目"] {
            let passed = read_bins(dir.path(), from_ms, to_ms, 10, budgets(5))
                .await
                .unwrap();
            assert_eq!(passed.bin_ms, 1_000, "{label}");
            assert_eq!(passed.bins.len(), 5, "{label}");
            for (i, bin) in passed.bins.iter().enumerate() {
                assert_eq!(bin.ptime_ms, DAY1_START_MS + i as i64 * 1_000, "{label}");
                assert_eq!(bin.tags, range(i as f64, i as f64), "{label}");
            }

            let binned = read_bins(dir.path(), from_ms, to_ms, 10, budgets(4))
                .await
                .unwrap();
            assert_eq!(binned.bin_ms, 1_000, "{label}");
            assert_eq!(binned.bins.len(), 10, "{label}");
            for (i, bin) in binned.bins.iter().enumerate() {
                assert_eq!(bin.ptime_ms, DAY1_START_MS + i as i64 * 1_000, "{label}");
                let want = if i < 5 {
                    range(i as f64, i as f64)
                } else {
                    vec![BinValue::Gap]
                };
                assert_eq!(bin.tags, want, "{label}");
            }

            if label == "tstore" {
                export(dir.path(), &names[0], 1).await;
                remove_tstore_file(dir.path(), &names[0]);
            }
        }
    }

    /// An older source archived (t1 = 99 at T10) and a newer SQLite (t1 = 1 at
    /// T0): their spans do not meet when the read plans, so each is binned
    /// alone. A row then written to the SQLite at T10 (value 2) is outside the
    /// SQLite's span fixed when planning, so no path reads it: T10 stays 99,
    /// the answer as of the planning (the next read sees the overlap and takes
    /// the later row). Binned (2 bins of 10 s) and passed through (1 s bins).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rows_written_after_planning_outside_a_sources_span_are_not_read() {
        for (target_bins, label) in [(2, "間引き"), (20, "素通し")] {
            let dir = TempDir::new("archive-decimate-fixed-span");
            // The second config adds t2, so the second writer starts a new file.
            let first = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
            let writer = open_writer(dir.path(), first, clock_at(DAY1_START_MS)).await;
            writer.append("g1", t(10), &[Some(99.0)]).await.unwrap();
            writer.close().await.unwrap();
            let second = store_config(vec![group(
                "g1",
                1_000,
                vec![tag("t1", None, 1), tag("t2", None, 1)],
            )]);
            let writer = open_writer(dir.path(), second, clock_at(DAY1_START_MS + 60_000)).await;
            writer.append("g1", t(0), &[Some(1.0), None]).await.unwrap();
            writer.close().await.unwrap();
            let names = tstore_names(dir.path());
            assert_eq!(names.len(), 2, "{names:?}");
            export(dir.path(), &names[0], 1).await;
            remove_tstore_file(dir.path(), &names[0]);

            let newer = dir.path().join(&names[1]);
            let append_late = Box::pin(async move {
                let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&newer);
                let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
                sqlx::query("INSERT INTO samples_1 (ptime, c1) VALUES (?, ?)")
                    .bind(t(10))
                    .bind(2.0)
                    .execute(&pool)
                    .await
                    .unwrap();
                pool.close().await;
            });
            let root: Arc<dyn ArchiveDir> = PathDir::shared(dir.path());
            let got = read_decimated_after_plan(
                &DataPlace::Path(dir.path().to_path_buf()),
                &root,
                "g1",
                &tag_keys(&["t1"]),
                t(0),
                t(20) - 1,
                target_bins,
                Budgets::default(),
                append_late,
            )
            .await
            .unwrap();
            let at = |ptime_ms: i64| {
                got.bins
                    .iter()
                    .find(|b| b.ptime_ms == ptime_ms)
                    .map(|b| b.tags.clone())
            };
            assert_eq!(at(t(0)), Some(range(1.0, 1.0)), "{label}");
            assert_eq!(at(t(10)), Some(range(99.0, 99.0)), "{label}");

            // The next read plans again: the later SQLite row wins at T10.
            let again = read_bins(dir.path(), t(0), t(20) - 1, target_bins, Budgets::default())
                .await
                .unwrap();
            let at10 = again.bins.iter().find(|b| b.ptime_ms == t(10)).unwrap();
            assert_eq!(at10.tags, range(2.0, 2.0), "{label}");
        }
    }
}
