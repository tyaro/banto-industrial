//! Public result shapes for [`crate::TsQuery`]'s query methods.

use banto_tarchive::{Integration, PrevValue, RolledBucket};

/// One row from [`crate::TsQuery::read_range`]: a `ptime_ms` plus one
/// `Option<f64>` per requested tag, in `RawRange::tag_keys` order. `None`
/// means either a stored NULL (missing sample, matching
/// [`banto_tstore::reader::Sample`]'s convention) *or* the tag not existing
/// at all in whichever file this row came from (a config-change gap) - both
/// collapse to the same "no value" signal a raw CSV export needs.
#[derive(Debug, Clone, PartialEq)]
pub struct RawRow {
    pub ptime_ms: i64,
    pub values: Vec<Option<f64>>,
}

/// [`crate::TsQuery::read_range`]'s result: every sample in
/// `[from_ms, to_ms]` (both bounds inclusive, matching
/// [`banto_tstore::reader::TsReader::read_range`]'s convention) across
/// however many files the range spans, concatenated in ascending `ptime_ms`
/// order.
#[derive(Debug, Clone, PartialEq)]
pub struct RawRange {
    /// Echoes the caller's requested tag order - `rows[i].values` is always
    /// this same length/order.
    pub tag_keys: Vec<String>,
    pub rows: Vec<RawRow>,
    /// 2 段目（アーカイブ）の印が範囲内の記録を持つと示すのに、Parquet も
    /// SQLite も読めない元の範囲（要求の範囲と交わるものだけ）。古い行を
    /// 隠すときは [`crate::TsQueryError::Archive`] になるので、ここに入るのは
    /// 「読めないが誤りにはならなかった」欠測。完全な出力を約束する呼び手は
    /// 空でなければ断ること。「そもそも記録が無い」期間は空のまま。
    pub gaps: Vec<RawGap>,
    /// `tag_keys` の順に、`rows` に値を出した元の**保存時の単位**の区間の並び（tstore の
    /// `tstore_columns.unit`、Parquet のメタデータの列の `unit`。`crate::units`、#1306 読み出し
    /// ③c、2026-12-07 オーナー決定）。区間は値のある行の時刻（[`RawRow::ptime_ms`]）で表し、
    /// 両端を含む。範囲の途中で単位が変わっても読みは断らず、値はそのまま（換算しない）で、
    /// 区間が単位ごとに分かれる。値の無いタグは空。後から書かれた元に負けた行は数えない。
    pub unit_spans: Vec<Vec<UnitSpan>>,
}

/// 読めなかった元の欠測（[`RawRange::gaps`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawGap {
    /// 欠測が掛かりうる `ptime` の範囲の始まり（含む）。
    pub start_ms: i64,
    /// 同じく終わり（含まない。半開）。
    pub end_ms: i64,
    /// 元の名前（ログ用）。
    pub source: String,
}

/// One tag's value within one [`Bin`]: either the envelope of every sample
/// that landed in the bin, or [`BinValue::Gap`] if none did (design
/// principle: server-side decimation must never hide a spike, and must never
/// hide a genuine absence of data either - see `decimate.rs`'s module doc).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BinValue {
    /// `min`/`max` across every non-NULL sample of this tag within the bin
    /// (`min == max` when exactly one sample landed in the bin, e.g. the
    /// near-native-resolution zoom-in path - see `decimate.rs`).
    Range { min: f64, max: f64 },
    /// Either the bin contained zero rows at all (collection stopped, or no
    /// file covers this time window), or every row it did contain had a
    /// NULL/absent value for this specific tag (this tag was not part of
    /// the group's configuration for whichever file(s) covered this bin, or
    /// the sample itself was a recorded NULL).
    Gap,
}

/// One time bin of [`crate::TsQuery::read_decimated`]'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct Bin {
    /// The bin's start time in the aligned-grid case
    /// (`from_ms + bin_index * bin_ms`), or the exact sample `ptime_ms` in
    /// the near-native-resolution passthrough case (see `decimate.rs`'s
    /// module doc for when each applies) - never bin-center or bin-end.
    pub ptime_ms: i64,
    /// Aligned to `DecimatedRange::tag_keys` order.
    pub tags: Vec<BinValue>,
}

/// [`crate::TsQuery::read_decimated`]'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct DecimatedRange {
    pub tag_keys: Vec<String>,
    /// Ascending by `ptime_ms`, one entry per bin covering `[from_ms,
    /// to_ms]` (in the aligned case the first bin starts at `from_ms` and the
    /// last one contains `to_ms`; the count is at most `target_bins`, except
    /// the up-to-3 case described on [`crate::TsQuery::read_decimated`]),
    /// including bins with no data at all (all-`Gap` `tags`), so
    /// the bin sequence itself is a complete, evenly-spaced (in the aligned
    /// case) timeline a chart can walk without needing to infer missing
    /// bins from gaps in this `Vec`.
    pub bins: Vec<Bin>,
    /// The bin width actually used, after clamping to the group's
    /// (file-max) `period_ms` - see `decimate.rs`'s module doc. May differ
    /// from what a naive `(to_ms - from_ms) / target_bins` would have
    /// produced.
    pub bin_ms: i64,
    pub from_ms: i64,
    pub to_ms: i64,
    /// 2 段目（[`crate::TsQuery::with_archive`]）で、読めない元が範囲に掛かるが古い行を
    /// 隠さなかった欠測（[`RawRange::gaps`] と同じ約束）。その時刻の区間は行が無いので
    /// [`BinValue::Gap`] のまま。置き場を渡さない読みでは常に空。
    pub gaps: Vec<RawGap>,
    /// `tag_keys` の順に、値を出した元の**保存時の単位**の区間の並び（時刻の昇順。#1306
    /// 読み出し ③c-2a、2026-12-07 オーナー決定）。区間は点の時刻（[`Bin::ptime_ms`]）で
    /// 表し、両端を含む: その区間に時刻のある値の点は、その単位で保存された値から作った。
    /// 単位が 1 つなら区間も 1 つ、値の無いタグは空。間引きは範囲の中で単位が変わっても
    /// 断らない（[`RawRange::unit_spans`]・[`BinnedStats::unit_spans`] と同じ）。1 つの区間（bin）の中で同じタグの単位が
    /// 違っても値は落とさず、保存した値のまま 1 つの `min`・`max` にする（換算しない。単位の
    /// 変更はたいてい表示の付け直し、#1306 読み出し ③c-2 のオーナーの再レビュー）。その区間の
    /// 点の時刻は、寄せた順に両方の単位の区間に入る。置き場を渡さない読みでも埋める。
    pub unit_spans: Vec<Vec<UnitSpan>>,
}

/// 単位の区間（[`DecimatedRange::unit_spans`]・[`RawRange::unit_spans`]・
/// [`BinnedStats::unit_spans`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSpan {
    /// 区間の最初の点の時刻（含む）。
    pub from_ms: i64,
    /// 区間の最後の点の時刻（含む）。
    pub to_ms: i64,
    /// 保存時の単位（単位なしは `None`）。
    pub unit: Option<String>,
}

/// One tag's summary within [`crate::TsQuery::aggregate`]'s result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagAggregate {
    /// `None` only when `count == 0` (no non-NULL sample of this tag in the
    /// range at all - distinct from a tag that has genuine zero-valued
    /// samples, which reports `Some(0.0)`).
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub avg: Option<f64>,
    /// Number of non-NULL samples the aggregate was computed over (NULLs
    /// excluded, matching SQL `MIN`/`MAX`/`AVG`/`COUNT(column)` semantics -
    /// not `COUNT(*)`).
    pub count: i64,
}

/// One tag as reported by [`crate::TsQuery::catalog`].
#[derive(Debug, Clone, PartialEq)]
pub struct TagCatalogEntry {
    pub tag_key: String,
    /// From the most recently rotated file that still describes this tag
    /// (name/unit/decimals can drift across a config-change rotation; the
    /// latest file's metadata is treated as current - see `catalog.rs`).
    pub tag_name: String,
    pub unit: Option<String>,
    pub decimals: u8,
}

/// One group as reported by [`crate::TsQuery::catalog`].
#[derive(Debug, Clone, PartialEq)]
pub struct GroupCatalogEntry {
    pub group_key: String,
    pub group_name: String,
    /// Union of every tag ever seen for this group across every file in the
    /// data directory (not just the latest file's current columns) - a UI
    /// building a "select tags for this historical range" control needs to
    /// offer tags even if they were retired from the group's live config.
    pub tags: Vec<TagCatalogEntry>,
    /// Earliest/latest `ptime_ms` this group actually has a row for, across
    /// every file - `None` if every file that mentions this `group_key` has
    /// zero rows in its `samples_<n>` table (an edge case: a group defined
    /// but never actually collected into, e.g. immediately disabled).
    pub earliest_ms: Option<i64>,
    pub latest_ms: Option<i64>,
}

/// [`crate::TsQuery::catalog`]'s result - what a UI's period picker/group
/// selector initializes from without needing the tag registry (I1) at all,
/// mirroring `banto-tstore`'s own registry-independence principle.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    pub groups: Vec<GroupCatalogEntry>,
}

/// One tag's statistics within one [`StatBin`]. Computed over the non-NULL
/// samples of the bin (so `count >= 1` always; a bin with none is `None` in
/// [`StatBin::tags`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagStat {
    pub min: f64,
    pub max: f64,
    /// `sum / count` over every file's contribution to the bin (weighted by
    /// sample count, never an average of per-file averages). `NaN` from
    /// [`crate::TsQuery::read_binned_min_max`] (not asked for).
    pub avg: f64,
    /// Sum of the non-NULL samples in the bin across all files
    /// (`avg == sum / count`), a compensated sum of the raw values (never the
    /// 1-minute / 1-hour aggregates' `sum` - `crate::stats`). Lets a caller
    /// re-merge bins (e.g. a day total from hourly bins) without a second
    /// read. `NaN` from [`crate::TsQuery::read_binned_min_max`].
    pub sum: f64,
    pub count: i64,
}

/// One fixed-width time bin of [`crate::TsQuery::read_binned_stats`].
#[derive(Debug, Clone, PartialEq)]
pub struct StatBin {
    /// The bin's start time, `from_ms + index * bin_ms`.
    pub ptime_ms: i64,
    /// Aligned to [`BinnedStats::tag_keys`]. `None` = no non-NULL sample of
    /// that tag landed in this bin (a gap - never interpolated).
    pub tags: Vec<Option<TagStat>>,
}

/// [`crate::TsQuery::read_binned_stats`]'s result: min/max/avg/count per
/// tag for every fixed-width bin of `[from_ms, to_ms]`.
#[derive(Debug, Clone, PartialEq)]
pub struct BinnedStats {
    pub tag_keys: Vec<String>,
    /// Exactly the caller's `bin_ms` (never clamped to the collection period).
    pub bin_ms: i64,
    /// Ascending, one entry per bin index (empty bins included, all-`None`).
    pub bins: Vec<StatBin>,
    /// 2 段目（[`crate::TsQuery::with_archive`]）で、読めない元が範囲に掛かるが古い行を
    /// 隠さなかった欠測（[`RawRange::gaps`] と同じ約束）。その時刻の区間は値が無いので
    /// `None` のまま。置き場を渡さない読みでは常に空。
    pub gaps: Vec<RawGap>,
    /// `tag_keys` の順に、値を寄せた元の**保存時の単位**の区間の並び（[`RawRange::unit_spans`]
    /// と同じ約束。区間は値のある区間の頭の時刻〔[`StatBin::ptime_ms`]〕で表し、両端を含む。
    /// 1 つの区間に同じタグの違う単位の値が寄っても値は落とさず〔換算しない〕、その区間の頭の
    /// 時刻は寄せた順に両方の単位の区間に入る。値の無いタグは空）。
    pub unit_spans: Vec<Vec<UnitSpan>>,
}

/// [`crate::TsQuery::read_rows`] の 1 つのタグ（#1232 段 2a）: `tag_key` と積算の見方（記録計の
/// 設定。`banto_tarchive::roll_up` の [`Integration`]）。ChronoGazer の
/// `tag_integration::effective_for` で決めるのは呼ぶ側（この crate は設定を読まない）。
#[derive(Debug, Clone, PartialEq)]
pub struct RowTag {
    pub tag_key: String,
    pub integration: Integration,
}

/// [`crate::TsQuery::read_rows`] の 1 つの行の区間 `[start_ms, end_ms)`（UTC の epoch ms）。
/// 長さは行ごとに違ってよい（帳票の 23・25 時間の日）。両端は UTC の分にそろえる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowRange {
    pub start_ms: i64,
    pub end_ms: i64,
}

/// 1 つのタグの 1 つの行の値（[`TagRows::rows`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct RowValue {
    pub start_ms: i64,
    pub end_ms: i64,
    /// 行に入る 1 時間（行の境の時間だけ 1 分）の集計を `banto_tarchive::roll_up` で
    /// 合わせたもの（件数・最小・最大・
    /// 平均・最初・最後・有効な時間 `Σ count × period_ms`・bool の 1 だった時間と切り替わり・
    /// 率の積算・カウンタの差分）。`None` = 行に値が無い（記録なし）。
    pub rolled: Option<RolledBucket>,
}

impl RowValue {
    /// 行の区間の長さ（`end_ms - start_ms`）。
    pub fn length_ms(&self) -> i64 {
        self.end_ms - self.start_ms
    }

    /// 有効な時間（`Σ count × period_ms`。値が無ければ 0）。[`Self::length_ms`] より短ければ
    /// 区間の一部しか覆っていない（一部欠け）。
    pub fn valid_ms(&self) -> i64 {
        self.rolled.as_ref().map_or(0, |r| r.valid_ms)
    }
}

/// [`crate::TsQuery::read_rows`] の 1 つのタグの結果。
#[derive(Debug, Clone, PartialEq)]
pub struct TagRows {
    pub tag_key: String,
    /// 求めた行ごとに 1 つ（同じ順）。
    pub rows: Vec<RowValue>,
    /// 最初の行に前の値として渡した値（リングカウンタだけ。最初の行より前の、さかのぼる上限の
    /// 中の最後の値。ほかの積算では `None`）。
    pub prev: Option<PrevValue>,
    /// リングカウンタで、さかのぼる上限の中に前の値が無かった（最初の行の差分は行の中の増分
    /// だけ。帳票は注記する）。ほかの積算では探さないので常に `false`。
    pub prev_not_found: bool,
    /// 読めない元のうち、古い値を隠さなかったもの（ほかの読みの `gaps` と同じ約束。求めた全部の
    /// グループの分。リングカウンタはさかのぼった範囲の、見つけた前の値より後に掛かる分も）。
    /// 古い値を隠しうる元は [`crate::TsQueryError::Archive`] の誤りになる。
    pub unreadable: Vec<RawGap>,
    /// 行の値の**保存時の単位**の区間（[`RawRange::unit_spans`] と同じ約束。使った 1 時間・
    /// 1 分の集計の行ごとの最初と最後の `ptime` で表す）。
    pub unit_spans: Vec<UnitSpan>,
}
