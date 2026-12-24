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
//! `<root>/archive/<YYYY>/<MM>`, docs/historian/historian-archive-design.md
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
//! ## 任意の行の区間で集計を合わせる（#1232 段 2a、#1628）
//!
//! [`TsQuery::read_rows`] は帳票（日報・月報・年報）の行の読み手の、帳票によらない部分:
//! UTC の分にそろった任意の長さの行（23・25 時間の日も）ごとに、締めた元は 2 段目の `agg1h`
//! （行の境が途中に入る 1 時間だけ `agg1m`）、締める前の元は SQLite の生の値から同じ形にその場で
//! 集計した行を `banto_tarchive::roll_up` で合わせ、積算のカウンタの差分を行の境をまたいで続ける。時刻の
//! 重なる区間（同じグループ・#1437 のグループをまたぐもの）は生の値から突き合わせ直す。帳票の
//! こと（集計の種類・末尾の行・欠測の印・注記）は呼ぶ側（ChronoGazer の `chronogazer_core`）に
//! 置く（オーナー決定 2026-12-08）。設計は [`mod@rows`] の冒頭。何度かの読みで同じ窓の元の
//! 一覧を使い回すときは [`TsQuery::rows_session`]（1 回の帳票の計算の間だけ。鮮度は
//! [`mod@rows`] の「セッションと鮮度」）。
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
//! - [`rows`][]: [`TsQuery::read_rows`]・[`RowsSession`]（#1232 段 2a、帳票の行の読み）.
//! - [`used`][]: [`RowsSession::used_sources`]・[`TsQuery::check_used_sources`]（#1232 段 4a、
//!   帳票の完成版が使った元の記録と、記録と今の読み分けの比べ直し）.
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
mod rows;
mod state;
mod stats;
mod types;
mod units;
mod used;

pub mod error;

/// [`SourceRead::Archive`] の元の版（印の `source_version` をそのまま）。
pub use banto_tarchive::SourceVersion;
/// [`TsQuery::read_rows`] の積算の見方・前の値・行の値（`banto_tarchive::roll_up` の型をそのまま）。
pub use banto_tarchive::{Integration, PrevValue, RolledBucket, RollupError};
pub use decimate::MAX_TARGET_BINS;
pub use error::TsQueryError;
pub use raw::DEFAULT_MAX_RAW_ROWS;
pub use state::{StateInterval, StateIntervals, StateTotal};
pub use stats::{MAX_STAT_BINS, MAX_STAT_CELLS};
pub use types::{
    Bin, BinValue, BinnedStats, Catalog, DecimatedRange, GroupCatalogEntry, RawGap, RawRange,
    RawRow, RowRange, RowTag, RowValue, StatBin, TagAggregate, TagCatalogEntry, TagRows, TagStat,
    UnitSpan,
};
pub use used::{ChangeReason, SourceChange, SourceRead, UsedSource, UsedSources, UsedWindow};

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

    /// 任意の行の区間で 1 時間（行の境の時間だけ 1 分）の集計を合わせ、積算を行の境で続ける（#1232 段 2a。設計は
    /// [`mod@rows`] の冒頭）。`group_keys` のすべてのグループで `tags` を読み（同じタグが別の
    /// グループへ移った履歴も合わせる。#1437）、`rows`（昇順・重ならない・両端が UTC の分の
    /// `[start_ms, end_ms)`）ごとに [`TagRows::rows`] を返す（`tags` の順）。リングカウンタの
    /// 最初の行の前の値は、最初の行の頭から `prev_lookback_ms`（1 時間の倍数だけ受ける）までさかのぼって探す（帳票は
    /// 31 日。見つからなければ [`TagRows::prev_not_found`]）。
    ///
    /// [`Self::with_archive`] が要る（無ければ [`TsQueryError::InvalidInput`]）。分にそろわない
    /// 区間・昇順でない区間・グループの鍵が無い・負の上限・1 時間の倍数でない上限も [`TsQueryError::InvalidInput`]、
    /// 積算の設定の誤り・合わせた値が有限でないなどは [`TsQueryError::Rollup`]。古い値を隠しうる
    /// 読めない元は [`TsQueryError::Archive`]、隠さなかった元は [`TagRows::unreadable`]。
    pub async fn read_rows(
        &self,
        group_keys: &[String],
        tags: &[RowTag],
        rows: &[RowRange],
        prev_lookback_ms: i64,
    ) -> Result<Vec<TagRows>, TsQueryError> {
        // 使い捨てのセッション: 呼ぶたびに元を集め直す（今までと同じ）。
        self.rows_session()
            .read_rows(group_keys, tags, rows, prev_lookback_ms)
            .await
    }

    /// 何度かの [`Self::read_rows`] で、同じ範囲の窓の元の一覧（候補の SQLite の版・印）を
    /// 使い回すセッション（#1232: 1 回の帳票の計算につき 1 つ。設計と鮮度は [`mod@rows`] の
    /// 「セッションと鮮度」）。1 回の要求の外へ持ち出さない。
    pub fn rows_session(&self) -> RowsSession<'_> {
        RowsSession {
            query: self,
            loads: archive_raw::LoadCache::default(),
            used: used::UsedRecorder::default(),
        }
    }

    /// 帳票の完成版が使った元の記録（[`RowsSession::used_sources`]）を、今の読み分けと比べる
    /// （#1232 段 4a。規則は [`mod@used`] の「比べる口」）。記録の窓ごとに元をその場で集め直す
    /// （セッションの写しは使わない）。違いが無ければ空。元が消えても（tstore の保持の削除・
    /// 古い世代の掃除）同じ版・同じ世代の 2 段目を返すなら違いにしない。
    ///
    /// [`Self::with_archive`] が要る（無ければ [`TsQueryError::InvalidInput`]）。元を集める・
    /// tstore のファイルを開く誤りはそのまま返す（違いの理由にはしない）。
    pub async fn check_used_sources(
        &self,
        used: &UsedSources,
    ) -> Result<Vec<SourceChange>, TsQueryError> {
        let Some(root) = &self.archive else {
            return Err(TsQueryError::InvalidInput(
                "check_used_sources には 2 段目の置き場（with_archive）が要ります".to_string(),
            ));
        };
        used::check(&self.place, root, used).await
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

/// [`TsQuery::rows_session`]: 同じ範囲の窓の元の一覧を使い回して [`TsQuery::read_rows`] を
/// 何度か呼ぶ（[`mod@rows`] の「セッションと鮮度」）。中身は範囲ちょうどをキーにした写しだけで、
/// セッションを捨てれば消える。帳票の 1 回の計算の間だけ持つ（要求をまたいで覚えない）。
pub struct RowsSession<'q> {
    query: &'q TsQuery,
    loads: archive_raw::LoadCache,
    used: used::UsedRecorder,
}

impl RowsSession<'_> {
    /// [`TsQuery::read_rows`] と同じ読み（引数・誤り・結果も同じ）。窓の元の一覧だけ、この
    /// セッションで同じ範囲を前に集めていればそれを使う。
    pub async fn read_rows(
        &self,
        group_keys: &[String],
        tags: &[RowTag],
        rows: &[RowRange],
        prev_lookback_ms: i64,
    ) -> Result<Vec<TagRows>, TsQueryError> {
        let Some(root) = &self.query.archive else {
            return Err(TsQueryError::InvalidInput(
                "read_rows には 2 段目の置き場（with_archive）が要ります".to_string(),
            ));
        };
        rows::read_rows(
            &self.query.place,
            root,
            &self.loads,
            &self.used,
            group_keys,
            tags,
            rows,
            prev_lookback_ms,
            archive_decimate::Budgets::default(),
        )
        .await
    }

    /// `[start_ms, end_ms)`（UTC の分にそろえる）の `group_keys` の元だけを、値を読まずに
    /// [`Self::used_sources`] の窓として記録する（#1628）。帳票の期間が端の日の一部にしか掛からず、
    /// その範囲に記録が無いときに、その日の元の有無と締めを確かめるために使う。元の選び方は
    /// [`TsQuery::check_used_sources`] と同じ。
    pub async fn record_sources(
        &self,
        group_keys: &[String],
        start_ms: i64,
        end_ms: i64,
    ) -> Result<(), TsQueryError> {
        let Some(root) = &self.query.archive else {
            return Err(TsQueryError::InvalidInput(
                "record_sources には 2 段目の置き場（with_archive）が要ります".to_string(),
            ));
        };
        used::record_sources(
            &self.query.place,
            root,
            &self.loads,
            &self.used,
            group_keys,
            start_ms,
            end_ms,
        )
        .await
    }

    /// このセッションで窓の元の一覧を実際に集めた回数（範囲ごとに 1 回。計測・試験用）。
    pub fn loads(&self) -> usize {
        self.loads.loads()
    }

    /// このセッションの読みが実際に使った元（#1232 段 4a。主の窓・リングカウンタのさかのぼりの
    /// 窓のすべて。形と並びは [`mod@used`]）。誤りで終わった読みの窓も、元を集め終えていれば
    /// 入る（完成させない読みなので使わない）。帳票の完成版に保存し、
    /// [`TsQuery::check_used_sources`] で比べる。
    pub fn used_sources(&self) -> UsedSources {
        self.used.snapshot()
    }
}
