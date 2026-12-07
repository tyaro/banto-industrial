//! [`crate::TsQuery::read_decimated`]'s second-tier path (#1306 読み出し ③a,
//! docs/chronogazer/historian-archive-design.md §12): used only when the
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
//! `bin_ms = max(raw_bin_ms, period)` with `period` the largest collection
//! period of every source that describes the group: a Tstore source's
//! `tstore_groups.period_ms`, an Archive source's raw Parquet metadata
//! (`banto_tarchive::peek_raw_group` - read before the values, without the
//! hash; the verified read must then report the same period, else the read
//! is an error). The grid, the all-bins-present `Gap` contract and the
//! passthrough (when `bin_ms == period` and the range has at most
//! `target_bins * 2` rows, the raw rows themselves, from
//! [`crate::archive_raw::merge_routes`] - rows of a source with none of the
//! requested tags give no bin, as in `decimate`) are those of
//! [`crate::decimate`], so a closed day decimates the same from SQLite and
//! from Parquet. The passthrough's row count is that of the merged rows
//! (distinct `ptime`); `decimate` adds up each file's rows, which differs
//! only where sources overlap. A source's group present in its marker with no row anywhere
//! is not in the marker (`banto_tarchive`), so its period is not counted
//! (tstore would count it - only matters if the period changed that day).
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
//! - **Tstore**: SQLite's own `GROUP BY` ([`crate::decimate::accumulate_plan`]).
//! - **Archive**: the Parquet is read row by row
//!   (`banto_tarchive::visit_raw_tags`, size and SHA-256 checked first) and
//!   each row is folded into its bin in Rust with the same
//!   `floor((ptime - from_ms) / bin_ms)` - no row is kept. One read may visit
//!   at most [`STREAM_VALUE_BUDGET`] values (rows x tags), else
//!   [`TsQueryError::TooManyValues`].
//!
//! Sources whose spans intersect (a chain of overlapping spans is one group)
//! are first merged row by row by the same rule as `read_range` (the
//! later-written source's **whole** row - its NULLs are not filled), then
//! binned. That merge holds rows, so it is limited to [`OVERLAP_VALUE_BUDGET`]
//! values (rows x tags), else [`TsQueryError::TooManyValues`]. A Tstore
//! source's span is its rows' `MIN`/`MAX(ptime)` in range; an Archive
//! source's is its marker's span of the group clipped to the range (wider
//! than the rows at worst - an overlap merge that was not needed, never a
//! missed one).
//!
//! The gap check of a source binned alone looks for any of its rows inside a
//! gap that hides it (SQL `LIMIT 1` for Tstore, while visiting for Archive);
//! for a merged group it is [`crate::archive_raw::check_gaps`] on the merged
//! rows.
//!
//! ## Cost
//!
//! Every Archive source is hashed in full on every read (and twice when the
//! passthrough is tried and the range has too many rows for it), so a long
//! range is slow: the trend screen is not wired to this path yet (③c), and
//! long ranges will come from the 1-minute / 1-hour aggregates (③b).

use std::cell::Cell;
use std::sync::Arc;

use banto_tarchive::{
    peek_raw_group, visit_raw_tags, ArchiveDir, ArtifactEntry, ArtifactKind, RawVisit, SourceRoute,
    Tier,
};
use banto_tstore::DataPlace;

use crate::archive_raw::{
    check_gaps, find_gaps, load, merge_routes, raw_gaps, FoundManifest, FoundManifests, Gap,
    Merged, Routing, TstoreSource,
};
use crate::decimate::{
    accumulate_plan, add_sample, bin_index, bin_starts, build_gap_bins, check_input, envelope_bins,
    raw_bin_ms, SumAccumulator,
};
use crate::error::TsQueryError;
use crate::plan::{plan_routed_file, FilePlan};
use crate::types::{Bin, BinValue, DecimatedRange};

/// Values (rows x requested tags) one Parquet read may visit while binning
/// (module doc). No row is kept, so this bounds the work, not the memory.
pub(crate) const STREAM_VALUE_BUDGET: usize = 100_000_000;

/// Values (rows x requested tags) the merge of one group of overlapping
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
    check_input(from_ms, to_ms, target_bins)?;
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

    let result = match query.collect_pieces().await {
        Ok(pieces) => query.decimate(&pieces, target_bins).await,
        Err(err) => Err(err),
    };
    result
}

/// One routed source that describes the group.
struct Piece<'a> {
    /// Its index in `routes` (write order).
    order: usize,
    period_ms: i64,
    /// `[first, last]` `ptime` it may have inside `[from_ms, to_ms]`; `None` =
    /// no row there.
    span: Option<(i64, i64)>,
    /// Whether it has any requested tag (a source without one gives no
    /// passthrough bin, as in `decimate`).
    has_columns: bool,
    kind: PieceKind<'a>,
}

enum PieceKind<'a> {
    /// The index in `sources`; opened again, alone, when it is binned.
    Tstore(usize),
    Archive {
        found: &'a FoundManifest,
        entry: ArtifactEntry,
    },
}

/// Everything one read shares.
struct Query<'a> {
    place: &'a DataPlace,
    sources: &'a [TstoreSource],
    markers: &'a FoundManifests,
    routing: &'a Routing,
    routes: &'a [SourceRoute<'a>],
    gaps: &'a [Gap],
    group_key: &'a str,
    tag_keys: &'a [String],
    from_ms: i64,
    to_ms: i64,
    budgets: Budgets,
}

impl<'a> Query<'a> {
    /// Peek every source that describes the group: a Tstore source is opened
    /// for its period, span and columns and closed again (never more than one
    /// open at a time), an Archive source's period is read from its metadata.
    async fn collect_pieces(&self) -> Result<Vec<Piece<'a>>, TsQueryError> {
        let mut pieces = Vec::new();
        for (order, route) in self.routes.iter().enumerate() {
            match route.tier {
                Tier::Missing => {}
                Tier::Tstore => {
                    let index = self.routing.tstore_index(route);
                    let Some(plan) = self.open_plan(index).await? else {
                        continue;
                    };
                    let span = self.tstore_span(&plan).await;
                    let has_columns = plan.columns.iter().any(Option::is_some);
                    let period_ms = plan.period_ms;
                    plan.file.close().await;
                    pieces.push(Piece {
                        order,
                        period_ms,
                        span: span?,
                        has_columns,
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

    /// Bin the Tstore source at `index` alone into `acc` and check its gaps,
    /// holding its file only for this call.
    async fn bin_tstore(
        &self,
        piece: &Piece<'a>,
        index: usize,
        bin_ms: i64,
        acc: &mut [Vec<SumAccumulator>],
    ) -> Result<(), TsQueryError> {
        let Some(plan) = self.open_plan(index).await? else {
            return Ok(());
        };
        let result = if plan.period_ms != piece.period_ms {
            Err(TsQueryError::IncompatibleFile {
                path: self.sources[index].info.path.clone(),
                message: "周期が読み分けの後で変わりました".to_string(),
            })
        } else {
            match accumulate_plan(&plan, self.from_ms, self.to_ms, bin_ms, false, acc).await {
                Ok(()) => self.check_tstore_gaps(piece.order, &plan).await,
                Err(err) => Err(err),
            }
        };
        plan.file.close().await;
        result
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
    /// `None` when its marker has no row of the group.
    async fn archive_piece(
        &self,
        order: usize,
        found: &'a FoundManifest,
    ) -> Result<Option<Piece<'a>>, TsQueryError> {
        let manifest = found.checked.manifest();
        let Some(span) = manifest.group(self.group_key) else {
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
        let start = self.from_ms.max(span.ptime_min_ms);
        let last = self.to_ms.min(span.ptime_max_ms);
        Ok(Some(Piece {
            order,
            period_ms: i64::from(group.period_ms),
            span: (start <= last).then_some((start, last)),
            has_columns: group
                .columns
                .iter()
                .any(|c| self.tag_keys.contains(&c.tag_key)),
            kind: PieceKind::Archive { found, entry },
        }))
    }

    /// `decimate_plans` over the pieces (module doc).
    async fn decimate(
        &self,
        pieces: &[Piece<'a>],
        target_bins: usize,
    ) -> Result<DecimatedRange, TsQueryError> {
        let (from_ms, to_ms) = (self.from_ms, self.to_ms);
        let raw_bin_ms = raw_bin_ms(from_ms, to_ms, target_bins);
        let tag_count = self.tag_keys.len();
        let result = |bins: Vec<Bin>, bin_ms: i64| DecimatedRange {
            tag_keys: self.tag_keys.to_vec(),
            bins,
            bin_ms,
            from_ms,
            to_ms,
            gaps: raw_gaps(self.gaps),
        };

        let Some(period_ms_used) = pieces.iter().map(|p| p.period_ms).max() else {
            let bins = build_gap_bins(from_ms, to_ms, raw_bin_ms, tag_count)?;
            return Ok(result(bins, raw_bin_ms));
        };
        let bin_ms = raw_bin_ms.max(period_ms_used);
        if self.tag_keys.is_empty() {
            return Ok(result(build_gap_bins(from_ms, to_ms, bin_ms, 0)?, bin_ms));
        }

        if bin_ms == period_ms_used {
            let max_rows = target_bins.saturating_mul(2);
            match self
                .merge(0..self.routes.len(), from_ms, to_ms, max_rows)
                .await
            {
                Ok(merged) => {
                    check_gaps(self.gaps, &merged)?;
                    let has_columns =
                        |order: usize| pieces.iter().any(|p| p.order == order && p.has_columns);
                    let bins = merged
                        .into_iter()
                        .filter(|(_, (order, _))| has_columns(*order))
                        .map(|(ptime_ms, (_, values))| Bin {
                            ptime_ms,
                            tags: values
                                .into_iter()
                                .map(|value| match value {
                                    Some(v) => BinValue::Range { min: v, max: v },
                                    None => BinValue::Gap,
                                })
                                .collect(),
                        })
                        .collect();
                    return Ok(result(bins, bin_ms));
                }
                Err(TsQueryError::TooManyRows { .. }) => {}
                Err(err) => return Err(err),
            }
        }

        let starts = bin_starts(from_ms, to_ms, bin_ms)?;
        let mut acc: Vec<Vec<SumAccumulator>> = vec![vec![None; tag_count]; starts.len()];
        for group in overlap_groups(pieces) {
            match group.as_slice() {
                [piece] => match &piece.kind {
                    PieceKind::Tstore(index) => {
                        self.bin_tstore(piece, *index, bin_ms, &mut acc).await?;
                    }
                    PieceKind::Archive { found, entry } => {
                        acc = self
                            .stream_archive(piece, found, entry, bin_ms, acc)
                            .await?;
                    }
                },
                _ => {
                    let lo = group.iter().filter_map(|p| p.span).map(|s| s.0).min();
                    let hi = group.iter().filter_map(|p| p.span).map(|s| s.1).max();
                    let (Some(lo), Some(hi)) = (lo, hi) else {
                        continue;
                    };
                    let mut orders: Vec<usize> = group.iter().map(|p| p.order).collect();
                    orders.sort_unstable();
                    let max_rows = self.budgets.overlap / tag_count.max(1);
                    let merged = match self.merge(orders, lo, hi, max_rows).await {
                        Err(TsQueryError::TooManyRows { .. }) => {
                            return Err(TsQueryError::TooManyValues {
                                max: self.budgets.overlap,
                            })
                        }
                        other => other?,
                    };
                    check_gaps(self.gaps, &merged)?;
                    for (ptime_ms, (_, values)) in merged {
                        let Some(index) = bin_index(ptime_ms, from_ms, bin_ms, acc.len()) else {
                            continue;
                        };
                        for (slot, value) in acc[index].iter_mut().zip(values) {
                            if let Some(value) = value {
                                add_sample(slot, value);
                            }
                        }
                    }
                }
            }
        }
        Ok(result(envelope_bins(starts, acc), bin_ms))
    }

    /// [`merge_routes`] of the routes at `orders` over `[from_ms, to_ms]`.
    async fn merge(
        &self,
        orders: impl IntoIterator<Item = usize>,
        from_ms: i64,
        to_ms: i64,
        max_rows: usize,
    ) -> Result<Merged, TsQueryError> {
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
        )
        .await
    }

    /// The gaps that would hide a row of the source at `order`, as half-open
    /// `ptime` ranges clipped to the asked range (with the gap's index).
    fn hiding_ranges(&self, order: usize) -> Vec<(i64, i64, usize)> {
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
    /// in a gap that hides it.
    async fn check_tstore_gaps(&self, order: usize, plan: &FilePlan) -> Result<(), TsQueryError> {
        for (start, end, gap) in self.hiding_ranges(order) {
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

    /// Fold an Archive source binned alone into `acc` (moved to the blocking
    /// read and back), checking its gaps and its period on the way.
    async fn stream_archive(
        &self,
        piece: &Piece<'a>,
        found: &FoundManifest,
        entry: &ArtifactEntry,
        bin_ms: i64,
        mut acc: Vec<Vec<SumAccumulator>>,
    ) -> Result<Vec<Vec<SumAccumulator>>, TsQueryError> {
        let Some((start, last)) = piece.span else {
            return Ok(acc);
        };
        let path = found.dir.display_path().join(&entry.path);
        let dir = Arc::clone(&found.dir);
        let source = found.checked.manifest().source.clone();
        let entry = entry.clone();
        let tags = self.tag_keys.to_vec();
        let hiding = self.hiding_ranges(piece.order);
        let from_ms = self.from_ms;
        let budget = self.budgets.stream;
        let (visit, acc, hidden) = tokio::task::spawn_blocking(move || {
            let hidden: Cell<Option<(usize, i64)>> = Cell::new(None);
            let num_bins = acc.len();
            let visit = visit_raw_tags(
                &*dir,
                &source,
                &entry,
                &[(start, last.saturating_add(1))],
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
                    let Some(index) = bin_index(ptime_ms, from_ms, bin_ms, num_bins) else {
                        return;
                    };
                    for (slot, value) in acc[index].iter_mut().zip(values) {
                        if let Some(value) = *value {
                            add_sample(slot, value);
                        }
                    }
                },
            );
            (visit, acc, hidden.get())
        })
        .await
        .map_err(|err| TsQueryError::Storage(err.to_string()))?;
        if let Some((gap, ptime_ms)) = hidden {
            return Err(self.gaps[gap].error(ptime_ms));
        }
        let archive_error = |message: String| TsQueryError::Archive {
            path: path.clone(),
            message,
        };
        match visit.map_err(|err| archive_error(err.to_string()))? {
            RawVisit::Done { group } if i64::from(group.period_ms) == piece.period_ms => Ok(acc),
            RawVisit::Done { group } => Err(archive_error(format!(
                "読む前に見込んだ周期 {} ms と、確かめて読んだ周期 {} ms が違います",
                piece.period_ms, group.period_ms
            ))),
            RawVisit::OverBudget => Err(TsQueryError::TooManyValues { max: budget }),
            // Only the gap above stops the read.
            RawVisit::Stopped => Err(archive_error("読み込みが止まりました".to_string())),
        }
    }
}

/// The pieces with a row in range, grouped so that pieces whose spans
/// intersect (also through a chain) are in one group; ascending by span.
fn overlap_groups<'p, 'a>(pieces: &'p [Piece<'a>]) -> Vec<Vec<&'p Piece<'a>>> {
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
        let root: Arc<dyn ArchiveDir> = PathDir::shared(dir);
        read_decimated(
            &DataPlace::Path(dir.to_path_buf()),
            &root,
            "g1",
            &tag_keys(&["t1"]),
            from_ms,
            to_ms,
            1,
            budgets,
        )
        .await
    }

    /// Day 1 from Parquet (5 rows x 1 tag = 5 values visited): a stream budget
    /// of 5 reads it, 4 is [`TsQueryError::TooManyValues`].
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_parquet_read_over_the_stream_budget_is_an_error() {
        let dir = TempDir::new("archive-decimate-stream-budget");
        let names = write_two_days(dir.path()).await;
        export(dir.path(), &names[0], 1).await;
        remove_tstore_file(dir.path(), &names[0]);
        let (from_ms, to_ms) = (DAY1_START_MS, DAY1_START_MS + DAY_MS + 4_000);
        let budgets = |stream| Budgets {
            stream,
            overlap: OVERLAP_VALUE_BUDGET,
        };

        let ok = read(dir.path(), from_ms, to_ms, budgets(5)).await.unwrap();
        assert_eq!(
            ok.bins[0].tags,
            vec![BinValue::Range {
                min: 0.0,
                max: 104.0
            }]
        );
        let err = read(dir.path(), from_ms, to_ms, budgets(4))
            .await
            .unwrap_err();
        assert!(
            matches!(err, TsQueryError::TooManyValues { max: 4 }),
            "{err}"
        );
    }

    /// Two overlapping sources merge into 7 rows x 1 tag: an overlap budget of
    /// 7 reads them, 6 is [`TsQueryError::TooManyValues`] (from tstore and
    /// from Parquet).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_overlap_merge_over_its_budget_is_an_error() {
        let dir = TempDir::new("archive-decimate-overlap-budget");
        let names = write_overlapping(dir.path()).await;
        let budgets = |overlap| Budgets {
            stream: STREAM_VALUE_BUDGET,
            overlap,
        };
        for label in ["tstore", "2 段目"] {
            let ok = read(dir.path(), t(0), t(6), budgets(7)).await.unwrap();
            assert_eq!(
                ok.bins[0].tags,
                vec![BinValue::Range {
                    min: 0.0,
                    max: 106.0
                }],
                "{label}"
            );
            let err = read(dir.path(), t(0), t(6), budgets(6)).await.unwrap_err();
            assert!(
                matches!(err, TsQueryError::TooManyValues { max: 6 }),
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
}
