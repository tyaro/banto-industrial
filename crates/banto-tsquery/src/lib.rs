//! banto-tsquery: I4 時系列クエリ層 (docs/plan.md I4,
//! docs/chronogazer/recorder-requirements.md §3.3 "トレンド3モード" のヒストリカル/
//! ハイブリッド、§3.5 "日報帳票").
//!
//! [`TsQuery`] answers period queries over a `banto-tstore` (I3a) data
//! directory: raw ranges for small windows/CSV export
//! ([`TsQuery::read_range`]), server-side min/max-decimated bins for trend
//! viewports ([`TsQuery::read_decimated`]), per-tag min/max/avg summaries for
//! daily reports ([`TsQuery::aggregate`]), per-interval min/max/avg/count at a
//! fixed bin width for interval CSVs ([`TsQuery::read_binned_stats`]), and what data/groups/tags exist at
//! all for a UI's period picker ([`TsQuery::catalog`]).
//!
//! Like `banto-tstore` itself, this crate never reads the tag registry (I1):
//! every method works from a data directory's self-described
//! `tstore_meta`/`tstore_groups`/`tstore_columns` files alone.
//!
//! ## Second tier: closed days read from the archive too (#1306 読み出し ①・③a・③b-1・③b-3)
//!
//! Optionally ([`TsQuery::with_archive`] - without it nothing changes),
//! [`TsQuery::read_range`], [`TsQuery::read_decimated`] and [`TsQuery::read_binned_stats`] also read the historian's second tier
//! (`banto-tarchive`: closed days exported to Parquet under
//! `<root>/archive/<YYYY>/<MM>`, docs/chronogazer/historian-archive-design.md
//! §6). Per source (tstore file name + id) it reads the archive when that
//! source has a valid marker (current version, every listed file present),
//! the tstore file otherwise, and nothing (a gap) when only an invalid marker
//! remains - so a day reads the same before and after its tstore file is
//! pruned. Where sources overlap in time, a `ptime`'s row comes whole from the
//! source written later. See [`mod@archive_raw`] and [`mod@archive_decimate`]
//! (the same sources and routing, binned per source: SQL for tstore, Rust for
//! Parquet - from the 1-minute / 1-hour aggregates when the bins line up with
//! them). The other query methods do not read the archive yet (later steps
//! of #1306's read wiring).
//!
//! ## Why a `min`/`max` envelope, not averaged decimation
//!
//! A recorder's entire value proposition over a fixed-interval chart is
//! catching the sample a naive average would smooth away - see
//! [`mod@decimate`]'s module doc for the full design rationale. Every
//! [`DecimatedRange`] bin therefore reports [`BinValue::Range { min, max }`]
//! (both ends of the envelope, never just one representative value), and a
//! bin with no valid samples reports [`BinValue::Gap`] rather than being
//! silently omitted or interpolated.
//!
//! ## Module map
//!
//! - [`files`][]: candidate-file pre-selection for a `[from_ms, to_ms]`
//!   range, tolerant of not knowing a file's write-time UTC offset.
//! - [`plan`][]: per-file, per-`group_key` planning (own read-only
//!   connection + `tag_key` -> physical column resolution + SQL-identifier
//!   safety) that `decimate`/`aggregate` build their `GROUP BY`/aggregate
//!   SQL on top of.
//! - [`raw`][]: [`TsQuery::read_range`], delegating the per-file fetch to
//!   [`banto_tstore::TsReader::read_range`].
//! - [`archive_raw`][]: [`TsQuery::read_range`]'s second-tier path (only with
//!   [`TsQuery::with_archive`]).
//! - [`decimate`][]: [`TsQuery::read_decimated`].
//! - [`archive_decimate`][]: [`TsQuery::read_decimated`]'s second-tier path
//!   (only with [`TsQuery::with_archive`]).
//! - [`aggregate`][]: [`TsQuery::aggregate`].
//! - [`stats`][]: [`TsQuery::read_binned_stats`].
//! - [`catalog`][]: [`TsQuery::catalog`].
//! - [`types`][]: every public result shape.
//! - [`error`][]: [`TsQueryError`].

mod aggregate;
mod archive_decimate;
mod archive_raw;
mod catalog;
mod decimate;
mod files;
mod plan;
mod raw;
mod stats;
mod types;
mod units;

pub mod error;

pub use decimate::MAX_TARGET_BINS;
pub use error::TsQueryError;
pub use raw::DEFAULT_MAX_RAW_ROWS;
pub use stats::{MAX_STAT_BINS, MAX_STAT_CELLS};
pub use types::{
    Bin, BinValue, BinnedStats, Catalog, DecimatedRange, GroupCatalogEntry, RawGap, RawRange,
    RawRow, StatBin, TagAggregate, TagCatalogEntry, TagStat, UnitSpan,
};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use banto_tarchive::ArchiveDir;
use banto_tstore::DataPlace;

/// A read-only handle on one `banto-tstore` data directory. Cheap to
/// construct/hold (just a [`DataPlace`] - no connections are opened until a
/// query method is called, and none are kept open between calls, unlike
/// `banto-tstore::TsWriter`'s long-lived pool).
#[derive(Debug, Clone)]
pub struct TsQuery {
    place: DataPlace,
    /// The second tier's root ([`TsQuery::with_archive`]); `None` = tstore only.
    archive: Option<Arc<dyn ArchiveDir>>,
}

impl TsQuery {
    /// Read the directory at `data_dir` by path ([`DataPlace::Path`] -
    /// desktop, Hub, tests).
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_place(DataPlace::Path(data_dir.into()))
    }

    /// 書き手と同じ置き場で読む（#623 PR7）。[`DataPlace::Managed`]（LocalSystem のサービスの
    /// 握った `data.dir`）なら、一覧は握ったハンドルから、各ファイルは本体・`-wal`・`-shm` を
    /// 握ってから読み取り専用で開き（[`DataPlace::open_readonly`]）、リンクにされた名前は
    /// 開かずに断る。握りは問い合わせごとに、pool を閉じ終えた後に離す。
    /// [`DataPlace::Path`] は [`TsQuery::new`] と同じ。
    pub fn with_place(place: DataPlace) -> Self {
        Self {
            place,
            archive: None,
        }
    }

    /// 2 段目（締めた日の Parquet）も読む（#1306 読み出し ①）。`root` は置き場の根（ふつうは
    /// tstore と同じデータの置き場。ChronoGazer の `archive_root`）で、その下の
    /// `archive/<YYYY>/<MM>` の印と成果物を読む（フォルダは作らない）。今は
    /// [`TsQuery::read_range`] と [`TsQuery::read_decimated`]（読み出し ③a）と
    /// [`TsQuery::read_binned_stats`]・[`TsQuery::read_binned_min_max`]（読み出し ③b-3）が使い、元ごとに
    /// 2 段目 / tstore / 欠測を選び、時刻の重なる元は後から書かれた元の行を使う
    /// （[`mod@archive_raw`]・[`mod@archive_decimate`]）。呼ばなければ今と全く同じ。
    pub fn with_archive(mut self, root: Arc<dyn ArchiveDir>) -> Self {
        self.archive = Some(root);
        self
    }

    /// Every sample for `group_key`/`tag_keys` with `from_ms <= ptime_ms <=
    /// to_ms` (both bounds inclusive - matching
    /// [`banto_tstore::TsReader::read_range`]'s convention), concatenated
    /// across however many files the range spans, ascending by `ptime_ms`.
    /// Intended for small ranges (CSV export - recorder-requirements.md
    /// §3.5): errors with [`TsQueryError::TooManyRows`] rather than
    /// returning a partial result if the total row count would exceed
    /// `max_rows` (`None` = [`DEFAULT_MAX_RAW_ROWS`]). For anything wider,
    /// use [`Self::read_decimated`]. [`RawRange::unit_spans`] gives each
    /// tag's stored units by time; a unit that changes inside the range is
    /// not an error (the values are returned as stored, #1306).
    ///
    /// With [`Self::with_archive`], closed days are also read from the second
    /// tier (see the crate doc); `max_rows` then counts the merged result rows
    /// across tstore and Parquet sources, and an archived file that does not
    /// match its marker is [`TsQueryError::Archive`].
    pub async fn read_range(
        &self,
        group_key: &str,
        tag_keys: &[String],
        from_ms: i64,
        to_ms: i64,
        max_rows: Option<usize>,
    ) -> Result<RawRange, TsQueryError> {
        match &self.archive {
            None => {
                raw::read_range(&self.place, group_key, tag_keys, from_ms, to_ms, max_rows).await
            }
            Some(root) => {
                archive_raw::read_range(
                    &self.place,
                    root,
                    group_key,
                    tag_keys,
                    from_ms,
                    to_ms,
                    max_rows,
                )
                .await
            }
        }
    }

    /// Server-side min/max-decimated bins across `[from_ms, to_ms]`, sized
    /// so the result has roughly `target_bins` entries (≒ the caller's
    /// viewport pixel width) regardless of how many raw samples the range
    /// actually contains - see [`mod@decimate`]'s module doc for the full
    /// bin-width/gap/near-native-zoom design.
    ///
    /// Any `from_ms <= to_ms` is accepted, up to `i64::MIN..=i64::MAX`. The
    /// returned range is always the requested one, the aligned bins start at
    /// `from_ms` (without the archive) and the last one contains `to_ms`.
    /// [`DecimatedRange::unit_spans`] gives each tag's stored units by time on
    /// either path; a bin where one tag has two units keeps its envelope of
    /// the stored values (no conversion, never an error) and its point falls
    /// in both units' spans (#1306 読み出し ③c-2). The binned result has at
    /// most `target_bins` bins, with one exception: when `target_bins <= 2`
    /// and the range is so wide that `ceil(width / target_bins)` does not fit
    /// `DecimatedRange::bin_ms` (`i64`), `bin_ms` is held at `i64::MAX` and
    /// the result has up to 3 bins (`i64::MIN..=i64::MAX` gives exactly 3).
    ///
    /// With [`Self::with_archive`], closed days are also read from the second
    /// tier with the same grid and passthrough, the bin width rounded up to a
    /// multiple of 1 minute (or 1 hour) once it is at least that wide, so long
    /// ranges come from the 1-minute / 1-hour aggregates
    /// ([`mod@archive_decimate`]) - and, once the width is at least 1 minute,
    /// the grid starts at `from_ms` floored to that grid (the first bin may
    /// start before `from_ms`; at most one wider grid step keeps the count at
    /// `target_bins`); a source that cannot be read is
    /// [`DecimatedRange::gaps`] (or [`TsQueryError::Archive`] when it would
    /// hide an older value), and too many values in one Parquet read or one
    /// merge of overlapping sources is [`TsQueryError::TooManyValues`].
    pub async fn read_decimated(
        &self,
        group_key: &str,
        tag_keys: &[String],
        from_ms: i64,
        to_ms: i64,
        target_bins: usize,
    ) -> Result<DecimatedRange, TsQueryError> {
        match &self.archive {
            None => {
                decimate::read_decimated(
                    &self.place,
                    group_key,
                    tag_keys,
                    from_ms,
                    to_ms,
                    target_bins,
                )
                .await
            }
            Some(root) => {
                archive_decimate::read_decimated(
                    &self.place,
                    root,
                    group_key,
                    tag_keys,
                    from_ms,
                    to_ms,
                    target_bins,
                    archive_decimate::Budgets::default(),
                )
                .await
            }
        }
    }

    /// Per-tag `min`/`max`/`avg`/`count` over `[from_ms, to_ms]` (both
    /// bounds inclusive), `NULL` samples excluded from all four (daily
    /// report use case - recorder-requirements.md §3.5). Returned in the
    /// same order as `tag_keys`.
    pub async fn aggregate(
        &self,
        group_key: &str,
        tag_keys: &[String],
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<TagAggregate>, TsQueryError> {
        aggregate::aggregate(&self.place, group_key, tag_keys, from_ms, to_ms).await
    }

    /// Fixed-width bins (`from_ms + i * bin_ms`, both range ends inclusive)
    /// with per-tag `min`/`max`/`avg`/`count` (NULLs excluded; `None` for a
    /// tag with no sample in a bin). `bin_ms` is used exactly as given. Errors
    /// with [`TsQueryError::InvalidInput`] for `bin_ms <= 0`, `from_ms >
    /// to_ms`, or more than [`MAX_STAT_BINS`] bins. See [`mod@stats`].
    ///
    /// `sum`/`avg` are a compensated sum of the raw values (never the
    /// 1-minute / 1-hour aggregates' `sum` - [`mod@stats`]).
    /// [`BinnedStats::unit_spans`] gives each tag's stored units by bin
    /// start; a unit that changes inside the range is not an error (#1306).
    ///
    /// With [`Self::with_archive`], closed days are also read from the second
    /// tier (読み出し ③b-3: the same sources and routing as
    /// [`Self::read_decimated`]'s, bins exactly `bin_ms` wide, every source
    /// from its raw values); a source that cannot be read is
    /// [`BinnedStats::gaps`] (or [`TsQueryError::Archive`] when it would hide
    /// an older value).
    pub async fn read_binned_stats(
        &self,
        group_key: &str,
        tag_keys: &[String],
        from_ms: i64,
        to_ms: i64,
        bin_ms: i64,
    ) -> Result<BinnedStats, TsQueryError> {
        self.binned(
            group_key,
            tag_keys,
            from_ms,
            to_ms,
            bin_ms,
            archive_decimate::Fold::Sums,
        )
        .await
    }

    /// [`Self::read_binned_stats`] without the sums: each [`TagStat`]'s `min`,
    /// `max` and `count` are the same, its `sum` and `avg` are `NaN` (not
    /// computed). With [`Self::with_archive`] whole 1-minute / 1-hour buckets
    /// come from the aggregates when the bins line up with them (only their
    /// `min`/`max`/`count` - [`mod@stats`]), so a long range is cheaper than
    /// from the raw values. The period CSV's `min`/`max` use this.
    pub async fn read_binned_min_max(
        &self,
        group_key: &str,
        tag_keys: &[String],
        from_ms: i64,
        to_ms: i64,
        bin_ms: i64,
    ) -> Result<BinnedStats, TsQueryError> {
        self.binned(
            group_key,
            tag_keys,
            from_ms,
            to_ms,
            bin_ms,
            archive_decimate::Fold::MinMax,
        )
        .await
    }

    async fn binned(
        &self,
        group_key: &str,
        tag_keys: &[String],
        from_ms: i64,
        to_ms: i64,
        bin_ms: i64,
        fold: archive_decimate::Fold,
    ) -> Result<BinnedStats, TsQueryError> {
        stats::read_binned_stats(
            &self.place,
            self.archive
                .as_ref()
                .map(|root| (root, archive_decimate::Budgets::default())),
            group_key,
            tag_keys,
            from_ms,
            to_ms,
            bin_ms,
            fold,
        )
        .await
    }

    /// Every group/tag this data directory's files describe, with the
    /// earliest/latest `ptime_ms` each group actually has data for -
    /// intended for a UI's period-selection/group-selection initialization,
    /// not a hot path (opens every recognized file in the directory; see
    /// [`mod@catalog`]'s module doc).
    pub async fn catalog(&self) -> Result<Catalog, TsQueryError> {
        catalog::catalog(&self.place).await
    }

    /// The data directory this handle reads from (a `Managed` place's
    /// pinned handle's real path - for display, not for reopening).
    pub fn data_dir(&self) -> &Path {
        self.place.path()
    }
}
