//! [`read_range`]: [`crate::TsQuery::read_range`]'s implementation - the one
//! query method that *does* pull materialized rows into Rust (by design,
//! this is the small-range/CSV-export path; large ranges belong on
//! `read_decimated` instead, which is why this enforces `max_rows`).
//!
//! Delegates the per-file row fetch to
//! [`banto_tstore::reader::TsReader::read_range_columns`] (see `plan.rs`'s
//! module doc for why the other three query methods cannot do the same) and
//! only adds: multi-file concatenation in file order (files never overlap in
//! time - see `writer.rs`'s rotation design - so no merge-sort is needed,
//! only concatenation), `tag_keys` projection/reordering, and the row-count
//! limit. Memory is bounded in the query itself: each file is read with
//! `LIMIT remaining_budget + 1` and only the requested tags' columns, so a
//! live writer appending mid-read cannot grow the fetch, and one extra row
//! is enough to know the budget was exceeded. Consequently
//! `TsQueryError::TooManyRows::count` means "at least this many" (rows
//! counted up to the first overshoot), not the true total.
//!
//! With an archive root ([`crate::TsQuery::with_archive`]) `read_range` goes
//! through [`crate::archive_raw`] instead: sources are routed to the second
//! tier / tstore / a gap, and overlapping sources are merged by `ptime` (the
//! later-written source's whole row wins) rather than concatenated. This
//! module's [`read_file`] is that path's tstore tier.
//!
//! Units ([`RawRange::unit_spans`], `crate::units`): each row's value of a
//! tag is put in a span of that file's stored unit of the tag. The spans are
//! built from every returned value sorted by time (`PointUnits`), not in file
//! order: a clock correction or overlapping seq files can put an earlier
//! `ptime` in a later file, and every returned value's time must still fall
//! in a span of its unit (#1306, owner review 2026-12-07). A unit that
//! changes inside the range is not an error (#1306, owner decision
//! 2026-12-07: a unit change is usually a relabel, the values are returned as
//! stored and the caller notes the differing spans).
//!
//! A candidate file whose `TsReader::open` fails with
//! `banto_tstore::TstoreError::Uninitialized` (writer created the file but
//! has not yet committed its schema - see that variant's doc comment) is
//! skipped, not errored: it contributes zero rows, same as a file that
//! never described `group_key` at all. Any other open failure is still a
//! hard [`TsQueryError::IncompatibleFile`].

use banto_tstore::{DataPlace, TsReader, TstoreError};

use crate::error::TsQueryError;
use crate::files::candidate_files;
use crate::plan::file_name;
use crate::types::{RawRange, RawRow};
use crate::units::PointUnits;

/// Default cap on [`crate::TsQuery::read_range`]'s total row count when the
/// caller passes `None` for `max_rows`.
pub const DEFAULT_MAX_RAW_ROWS: usize = 100_000;

pub(crate) async fn read_range(
    place: &DataPlace,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: Option<usize>,
) -> Result<RawRange, TsQueryError> {
    if from_ms > to_ms {
        return Err(TsQueryError::InvalidInput(format!(
            "from_ms ({from_ms}) は to_ms ({to_ms}) 以下である必要があります"
        )));
    }
    let max_rows = max_rows.unwrap_or(DEFAULT_MAX_RAW_ROWS);

    let files = candidate_files(place, from_ms, to_ms)?;
    let mut rows: Vec<RawRow> = Vec::new();
    let mut units = PointUnits::new(tag_keys.len());

    for file in &files {
        // Pinned on a `DataPlace::Managed` (#623 PR7 - `TsReader::open_in`).
        let reader = match TsReader::open_in(place, &file_name(file)?).await {
            Ok(reader) => reader,
            // Uninitialized: the writer created this file but has not yet
            // committed its schema-creation transaction (raced) - not a
            // real error, treat it exactly like a file this crate has not
            // even listed yet: contribute zero rows and move on (see
            // `banto_tstore::TstoreError::Uninitialized`'s doc comment).
            Err(TstoreError::Uninitialized(_)) => continue,
            Err(err) => {
                return Err(TsQueryError::IncompatibleFile {
                    path: file.path.clone(),
                    message: err.to_string(),
                })
            }
        };
        let start = rows.len();
        let result = read_file(
            &reader, group_key, tag_keys, from_ms, to_ms, max_rows, &mut rows,
        )
        .await;
        reader.close().await;
        let file_units = result?;
        for row in &rows[start..] {
            for (tag, value) in row.values.iter().enumerate() {
                if value.is_some() {
                    units.push(tag, row.ptime_ms, file_units.get(tag).unwrap_or(&None));
                }
            }
        }
    }

    Ok(RawRange {
        tag_keys: tag_keys.to_vec(),
        rows,
        gaps: Vec::new(),
        unit_spans: units.finish(),
    })
}

/// One opened file's rows appended to `rows` (nothing if this file never
/// described `group_key`), returning each requested tag's stored unit in this
/// file (`tag_keys` order; `None` = no unit or no such column - `crate::units`).
/// Also the tstore tier of the second-tier path ([`crate::archive_raw`]).
pub(crate) async fn read_file(
    reader: &TsReader,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    max_rows: usize,
    rows: &mut Vec<RawRow>,
) -> Result<Vec<Option<String>>, TsQueryError> {
    let Some(columns) = Columns::of(reader, group_key, tag_keys) else {
        // this file's schema never included this group - not an error.
        return Ok(vec![None; tag_keys.len()]);
    };

    // Bounded fetch: at most one row past the remaining budget, so an
    // oversized range is detected without materializing it.
    let remaining = max_rows.saturating_sub(rows.len());
    let samples = reader
        .read_range_columns(
            group_key,
            &columns.selected,
            from_ms,
            to_ms,
            remaining.saturating_add(1),
        )
        .await?;
    if samples.len() > remaining {
        return Err(TsQueryError::TooManyRows {
            count: rows.len() + samples.len(),
            max: max_rows,
        });
    }

    for (ptime_ms, fetched) in samples {
        let values = columns
            .slots
            .iter()
            .map(|slot| slot.and_then(|s| fetched[s]))
            .collect();
        rows.push(RawRow { ptime_ms, values });
    }
    Ok(columns.units)
}

/// What [`visit_file_rows`] calls for each row (`ptime_ms`, values in
/// `tag_keys` order); an error stops the read.
pub(crate) type RowVisitor<'v> =
    dyn FnMut(i64, &[Option<f64>]) -> Result<(), TsQueryError> + Send + 'v;

/// Rows one page of [`visit_file_rows`] reads (bounded memory).
const VISIT_PAGE_ROWS: usize = 4_096;

/// [`read_file`]'s rows of one opened file, *streamed*: `visit(ptime_ms,
/// values)` (values in `tag_keys` order) for every row in `[from_ms, to_ms]`
/// in `ptime` order, read [`VISIT_PAGE_ROWS`] rows at a time with the same
/// `TsReader::read_range_columns` (no row is kept). At most `max_values`
/// values (rows x `tag_keys.len()`) are visited, else
/// [`TsQueryError::TooManyValues`] (as a Parquet read,
/// `crate::archive_decimate`). An error from `visit` stops the read. Returns
/// the units as [`read_file`] (`None` = the file never described `group_key`;
/// nothing visited).
///
/// The sums of `read_binned_stats` (#1306 読み出し ③b-3 の再レビュー): the
/// tstore tier adds the raw values in Rust exactly as the Parquet tier does.
pub(crate) async fn visit_file_rows(
    reader: &TsReader,
    group_key: &str,
    tag_keys: &[String],
    (from_ms, to_ms): (i64, i64),
    max_values: usize,
    visit: &mut RowVisitor<'_>,
) -> Result<Option<Vec<Option<String>>>, TsQueryError> {
    let Some(columns) = Columns::of(reader, group_key, tag_keys) else {
        return Ok(None);
    };
    let per_row = tag_keys.len().max(1);
    let mut visited: usize = 0;
    let mut values: Vec<Option<f64>> = vec![None; tag_keys.len()];
    let mut from = from_ms;
    while from <= to_ms {
        let page = reader
            .read_range_columns(group_key, &columns.selected, from, to_ms, VISIT_PAGE_ROWS)
            .await?;
        visited = visited.saturating_add(page.len().saturating_mul(per_row));
        if visited > max_values {
            return Err(TsQueryError::TooManyValues { max: max_values });
        }
        let full = page.len() >= VISIT_PAGE_ROWS;
        let mut last = None;
        for (ptime_ms, fetched) in page {
            for (value, slot) in values.iter_mut().zip(&columns.slots) {
                *value = slot.and_then(|s| fetched[s]);
            }
            visit(ptime_ms, &values)?;
            last = Some(ptime_ms);
        }
        match last {
            Some(last) if full && last < to_ms => from = last + 1,
            _ => break,
        }
    }
    Ok(Some(columns.units))
}

/// Which of one file's columns hold the requested tags.
struct Columns {
    /// The file's column indices to select (each once; an empty selection
    /// still reads `ptime`, so a group present without any requested tag
    /// keeps emitting all-None rows).
    selected: Vec<usize>,
    /// `tag_keys[i]` -> its position in `selected`, or `None` if this file's
    /// frozen schema never had that tag (config-change gap - "ファイル跨ぎは
    /// tag_key マッチ").
    slots: Vec<Option<usize>>,
    /// Each requested tag's stored unit in this file (`crate::units`).
    units: Vec<Option<String>>,
}

impl Columns {
    /// `None` = this file never described `group_key`.
    fn of(reader: &TsReader, group_key: &str, tag_keys: &[String]) -> Option<Self> {
        let group = reader.group(group_key)?;
        let column_indices: Vec<Option<usize>> = tag_keys
            .iter()
            .map(|tag_key| group.columns.iter().position(|c| &c.tag_key == tag_key))
            .collect();
        let mut selected: Vec<usize> = Vec::new();
        let slots = column_indices
            .iter()
            .map(|idx| {
                idx.map(|i| {
                    selected.iter().position(|&s| s == i).unwrap_or_else(|| {
                        selected.push(i);
                        selected.len() - 1
                    })
                })
            })
            .collect();
        let units = column_indices
            .iter()
            .map(|idx| idx.and_then(|i| group.columns[i].unit.clone()))
            .collect();
        Some(Self {
            selected,
            slots,
            units,
        })
    }
}
