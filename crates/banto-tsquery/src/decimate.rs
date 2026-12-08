//! [`read_decimated`]: [`crate::TsQuery::read_decimated`]'s implementation -
//! the trend-viewport query (recorder-requirements.md §3.3 "ヒストリカル").
//!
//! ## Design principles (司令塔決定, restated here as the code's contract)
//!
//! - **min/max envelope, never average-only decimation**: a server-side
//!   reducer that returns one averaged point per bin can hide a genuine
//!   spike - exactly what a paperless recorder exists to *not* lose. Every
//!   bin therefore reports both the minimum and maximum of every sample
//!   that landed in it ([`crate::types::BinValue::Range`]), computed by
//!   SQL's own `MIN`/`MAX` aggregates (`fetch_binned`) - never by pulling
//!   raw rows into Rust and reducing them here.
//! - **binning happens in SQLite, per file**: `fetch_binned`'s `GROUP BY
//!   bin_idx` (`floor((ptime - from_ms) / bin_ms)`, written so it cannot
//!   overflow `i64` - see `binned_sql`) runs inside each file's own SQLite
//!   engine; this module
//!   only ever receives back at most `O(bins x tags)` rows total, never
//!   `O(samples)` - a 30-day x 1s range (~2.6M rows/group) still returns at
//!   most `target_bins` grouped rows per file. Merging multiple files'
//!   partial bin results (needed because a bin can straddle a local-midnight
//!   file boundary) happens in `acc`, a `Vec` sized to `num_bins x
//!   tag_keys.len()`, not to the row count.
//! - **gaps are never hidden**: a bin with zero rows at all, or zero
//!   non-NULL rows for one particular tag, is reported as
//!   [`crate::types::BinValue::Gap`] for that tag - never silently dropped
//!   from `DecimatedRange::bins` (every bin index in `[0, num_bins)` is
//!   always present) and never interpolated. See `fetch_binned`'s per-tag
//!   `COUNT(...)` check.
//! - **cross-file tag matching is by `tag_key`, not column position**: a
//!   tag's physical column (`c3`, say) can differ file to file after a
//!   config-change rotation. `plan.rs`'s `FilePlan::columns` already
//!   resolves each requested `tag_key` to this file's column name (or
//!   `None`); a `None` here means this file simply contributes no rows for
//!   that tag, which (combined with the zero-rows-in-this-file-for-this-tag
//!   case) becomes `Gap` exactly like any other missing sample.
//!
//! ## Bin width and the near-native-resolution passthrough
//!
//! `bin_ms` starts as `ceil((to_ms - from_ms + 1) / target_bins)` (the `+ 1`
//! makes the width inclusive of both endpoints, matching this crate's
//! inclusive-both-ends range convention; `target_bins ≒` viewport pixel
//! width) and is then clamped up to the queried group's
//! `period_ms` (the *maximum* `period_ms` seen across every file whose
//! group span - `[MIN, MAX]` of all its rows - meets the range, if it
//! changed; a candidate file of a neighbouring day with no row in or across
//! the range does not count, `FilePlan::meets_range`, #1306 - the same rule
//! as the second tier's, so SQLite and Parquet agree; clamping to a too-small period would just
//! recompute the same grouping SQLite already did per sample, for no
//! benefit; clamping to the true collection period is the floor below which
//! finer bins carry no additional information).
//!
//! When that clamp actually engages (`bin_ms == period_ms`) *and* the total
//! row count in range is small (`<= target_bins * 2` - i.e. the caller is
//! zoomed in close enough that there is roughly at most one real sample per
//! requested bin anyway), this module skips the `GROUP BY` entirely and
//! returns the raw rows themselves (`fetch_raw_passthrough`), each becoming
//! one [`crate::types::Bin`] at its *exact* `ptime_ms` rather than a
//! bin-boundary-aligned timestamp. Without this, every bin's reported time
//! would snap to `from_ms + i * bin_ms` regardless of exactly when its one
//! sample actually landed within the bin, which - once zoomed in far enough
//! that adjacent points are only a few bins apart - reads as a visible
//! "staircase" rather than the smooth line the true sample times would
//! draw. This mode does not synthesize extra `Gap` bins for periods with no
//! samples at all (unlike the binned path, which always fills `[0,
//! num_bins)`) - a deliberate, narrower gap contract than the binned path's,
//! acceptable here because a near-native-resolution zoom is close enough to
//! "show me the raw data" that missing points already read visually as a
//! wider gap between plotted points, without needing an explicit marker.
//!
//! ## Units (#1306 読み出し ③c-2a)
//!
//! Each file's `GROUP BY` result is checked per bin and tag against that
//! file's stored unit (`FilePlan::units`, [`crate::units::BinUnits`]): a bin
//! where one tag got values of two units keeps its envelope of the values as
//! stored (no conversion, never an error, never dropped - a unit change is
//! usually a relabel, #1306 読み出し ③c-2 owner re-review 2026-12-07), and
//! [`DecimatedRange::unit_spans`] gives each tag's units by point time, such a
//! bin's point falling in both units' spans (the passthrough from each row's
//! file).
//!
//! ## Second tier (#1306 読み出し ③a・③b-1)
//!
//! With [`crate::TsQuery::with_archive`], [`crate::archive_decimate`] runs
//! instead of [`read_decimated`] here, reusing this module's pieces (input
//! checks, bin width, grid, per-file `GROUP BY`, envelope bins) so a closed
//! day decimates the same from SQLite and from Parquet. Per source: a tstore
//! source is still binned by SQLite's `GROUP BY` ([`accumulate_plan`]); a
//! Parquet source is read row by row and folded into the same bins in Rust
//! ([`bin_index`]/[`add_sample`] - the same `floor((ptime - from_ms) /
//! bin_ms)`), never holding its rows. Sources whose time spans intersect are
//! first merged row by row (the later-written source's whole row, as
//! `read_range`), then binned. `period_ms` comes from each source's own
//! metadata (`tstore_groups` or the Parquet's), and the passthrough is built
//! from the merged raw rows. That path alone rounds `bin_ms` up to the
//! 1-minute / 1-hour aggregate grid and bins a lone Parquet source from those
//! aggregates when the grid lines up (③b-1). See that module's doc.
//!
//! `read_binned_stats` (with sums, `crate::stats`) uses neither this module's
//! `GROUP BY` nor any `SUM`: on either path it streams a tstore source's raw
//! rows ([`sum_file_rows`]) and adds every value in Rust, the same as a
//! Parquet source's (#1306 読み出し ③b-3 の再レビュー).

use banto_tstore::{DataPlace, TsReader};

use sqlx::Row;

use crate::error::TsQueryError;
use crate::files::candidate_files;
use crate::plan::{close_plans, plan_files, FilePlan};
use crate::raw::visit_file_rows;
use crate::types::{Bin, BinValue, DecimatedRange, UnitSpan};
use crate::units::{BinUnits, PointUnits};

/// Upper bound on `target_bins`, guarding the `Vec` allocation in
/// `fetch_binned`/`build_gap_bins` (`num_bins x tag_keys.len()`) against a
/// caller mistake or hostile input - far above any real chart's pixel width
/// (recorder-requirements.md §4's cited upper bound is "10 系列 x 1万点").
/// Public so a UI can clamp its own `target_bins` before calling rather than
/// discovering the limit only via [`crate::TsQueryError::InvalidInput`].
pub const MAX_TARGET_BINS: usize = 200_000;

pub(crate) async fn read_decimated(
    place: &DataPlace,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    target_bins: usize,
) -> Result<DecimatedRange, TsQueryError> {
    check_input(from_ms, to_ms, target_bins)?;

    // `from_ms`/`to_ms` are used as-is from here on - both for choosing
    // files and for every SQL comparison - so a stored row whose `ptime_ms`
    // lies in the requested range is always a candidate, however extreme the
    // range (`TsWriter::append` does not restrict `ptime_ms`, so such rows
    // can exist). The only arithmetic that could overflow `i64` - the width
    // of the range, the bin width/count and each row's bin index - is done
    // in `i128` on the Rust side (`raw_bin_ms`/`bin_starts`) or with an
    // overflow-free decomposition inside SQLite (`binned_sql`).
    let files = candidate_files(place, from_ms, to_ms)?;
    let plans = plan_files(place, &files, group_key, tag_keys).await?;
    // Only files whose group span meets the range take part (their period
    // floors the bin width - module doc; the others have no row in range).
    let mut meeting = Vec::new();
    let mut others = Vec::new();
    let mut failed = None;
    for plan in plans {
        match plan.meets_range(from_ms, to_ms).await {
            Ok(true) => meeting.push(plan),
            Ok(false) => others.push(plan),
            Err(err) => {
                failed.get_or_insert(err);
                others.push(plan);
            }
        }
    }
    let result = match failed {
        Some(err) => Err(err),
        None => decimate_plans(&meeting, tag_keys, from_ms, to_ms, target_bins).await,
    };
    close_plans(meeting).await;
    close_plans(others).await;
    result
}

/// The argument checks shared with the second-tier path
/// ([`crate::archive_decimate`]), done before any file is touched.
pub(crate) fn check_input(
    from_ms: i64,
    to_ms: i64,
    target_bins: usize,
) -> Result<(), TsQueryError> {
    if from_ms > to_ms {
        return Err(TsQueryError::InvalidInput(format!(
            "from_ms ({from_ms}) は to_ms ({to_ms}) 以下である必要があります"
        )));
    }
    if target_bins == 0 {
        return Err(TsQueryError::InvalidInput(
            "target_bins は1以上である必要があります".to_string(),
        ));
    }
    if target_bins > MAX_TARGET_BINS {
        return Err(TsQueryError::InvalidInput(format!(
            "target_bins が上限を超えています: {target_bins}（上限 {MAX_TARGET_BINS}）"
        )));
    }
    Ok(())
}

/// The query over already-opened `plans` (closed by the caller afterwards -
/// #623 PR7: pool first, then a `Managed` place's pins).
async fn decimate_plans(
    plans: &[FilePlan],
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    target_bins: usize,
) -> Result<DecimatedRange, TsQueryError> {
    let raw_bin_ms = raw_bin_ms(from_ms, to_ms, target_bins);

    if plans.is_empty() {
        // No file describes this group at all in range - every bin is a
        // gap for every requested tag; nothing left to clamp bin_ms
        // against.
        let bins = build_gap_bins(from_ms, to_ms, raw_bin_ms, tag_keys.len())?;
        return Ok(DecimatedRange {
            tag_keys: tag_keys.to_vec(),
            bins,
            bin_ms: raw_bin_ms,
            from_ms,
            to_ms,
            gaps: Vec::new(),
            unit_spans: vec![Vec::new(); tag_keys.len()],
        });
    }

    let period_ms_used = plans.iter().map(|p| p.period_ms).max().unwrap();
    let bin_ms = raw_bin_ms.max(period_ms_used);

    if tag_keys.is_empty() {
        let bins = build_gap_bins(from_ms, to_ms, bin_ms, 0)?;
        return Ok(DecimatedRange {
            tag_keys: Vec::new(),
            bins,
            bin_ms,
            from_ms,
            to_ms,
            gaps: Vec::new(),
            unit_spans: Vec::new(),
        });
    }

    let mut use_raw_passthrough = false;
    if bin_ms == period_ms_used {
        let mut total_rows: i64 = 0;
        for plan in plans {
            let sql = format!(
                "SELECT COUNT(*) FROM {} WHERE ptime >= ? AND ptime <= ?",
                plan.table_name
            );
            // AssertSqlSafe: plan.table_name は plan.rs の「SQL-identifier
            // safety」の通り is_safe_table_name で検証済みの samples_<n> のみ。
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(from_ms)
                .bind(to_ms)
                .fetch_one(plan.pool())
                .await?;
            total_rows += count;
        }
        use_raw_passthrough = total_rows <= target_bins as i64 * 2;
    }

    let (bins, unit_spans) = if use_raw_passthrough {
        fetch_raw_passthrough(plans, tag_keys.len(), from_ms, to_ms).await?
    } else {
        fetch_binned(plans, tag_keys, from_ms, to_ms, bin_ms).await?
    };

    Ok(DecimatedRange {
        tag_keys: tag_keys.to_vec(),
        bins,
        bin_ms,
        from_ms,
        to_ms,
        gaps: Vec::new(),
        unit_spans,
    })
}

/// `ceil(inclusive_width / target_bins)`, computed in `i128`.
///
/// The *inclusive* width of `[from_ms, to_ms]` is `to_ms - from_ms + 1`, not
/// `to_ms - from_ms`: using the exclusive span would make `target_bins == 1`
/// (say) produce *two* bins whenever `to_ms - from_ms` is an exact multiple
/// of the resulting bin width. With the inclusive width,
/// `ceil(width / target_bins)`-wide bins always put `to_ms` inside the last
/// of at most `target_bins` bins.
///
/// The width itself is up to `2^64` (`i64::MIN..=i64::MAX`), which does not
/// fit `i64` - hence `i128`. The resulting bin width fits `i64` except when
/// `ceil(width / target_bins)` itself exceeds `i64::MAX` (only possible for
/// `target_bins <= 2`, since `width <= 2^64`); it is then held at
/// `i64::MAX` (the public `DecimatedRange::bin_ms` is an `i64`), and the bin
/// count becomes `ceil(width / i64::MAX)`, 2 or 3 - the one case where the
/// result has more than `target_bins` bins (documented on
/// [`crate::TsQuery::read_decimated`]). That count is the fewest `i64`-wide
/// bins that can cover the whole requested range.
pub(crate) fn raw_bin_ms(from_ms: i64, to_ms: i64, target_bins: usize) -> i64 {
    let width = i128::from(to_ms) - i128::from(from_ms) + 1;
    let target_bins = target_bins as i128;
    let ceil = (width + target_bins - 1) / target_bins;
    i64::try_from(ceil).unwrap_or(i64::MAX).max(1)
}

pub(crate) fn build_gap_bins(
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
    tag_count: usize,
) -> Result<Vec<Bin>, TsQueryError> {
    Ok(bin_starts(from_ms, to_ms, bin_ms)?
        .into_iter()
        .map(|ptime_ms| Bin {
            ptime_ms,
            tags: vec![BinValue::Gap; tag_count],
        })
        .collect())
}

/// Every bin's start time, `from_ms + i * bin_ms` for
/// `i in 0..=(to_ms - from_ms) / bin_ms` - the aligned grid whose origin is
/// the caller's own `from_ms` and whose last bin contains `to_ms`.
///
/// Computed in `i128` (`to_ms - from_ms` can exceed `i64::MAX`). Every start
/// fits `i64`: `i * bin_ms <= to_ms - from_ms` for every `i` in range, so
/// each start lies in `[from_ms, to_ms]`. The `try_from`s below therefore
/// never fail in practice - they return an error rather than panic only
/// because this module takes arbitrary caller input.
///
/// The count is at most `target_bins` (or 3, see [`raw_bin_ms`]): `bin_ms`
/// is never smaller than `raw_bin_ms`, so `(to_ms - from_ms) / bin_ms + 1 =
/// ceil(width / bin_ms) <= ceil(width / raw_bin_ms)`.
pub(crate) fn bin_starts(from_ms: i64, to_ms: i64, bin_ms: i64) -> Result<Vec<i64>, TsQueryError> {
    let span = i128::from(to_ms) - i128::from(from_ms);
    let count = span / i128::from(bin_ms) + 1;
    let count = usize::try_from(count).map_err(|_| {
        TsQueryError::InvalidInput(format!(
            "計算されたビン数が不正です: {count}（from_ms/to_ms/target_bins を確認してください）"
        ))
    })?;
    (0..count)
        .map(|i| {
            let start = i128::from(from_ms) + i as i128 * i128::from(bin_ms);
            i64::try_from(start).map_err(|_| {
                TsQueryError::InvalidInput(format!("ビンの開始時刻が i64 に収まりません: {start}"))
            })
        })
        .collect()
}

/// One tag's accumulated stats across every file's contribution to one bin:
/// `(min, max, valid_sample_count, sum)`. Merged additively across files
/// because a bin can straddle a file boundary (local-midnight rotation) -
/// see this module's doc comment. `sum` is only meaningful where the raw
/// values were added one by one ([`add_sample`] - `read_binned_stats`); the
/// `GROUP BY` leaves it `0`.
pub(crate) type SumAccumulator = Option<(f64, f64, i64, KbnSum)>;

/// 補償付きの和（Kahan–Babuška–Neumaier。#1306 読み出し ③b-3 のオーナーのレビュー、
/// 2026-12-07）。`read_binned_stats` の和は、どの元（tstore の SQLite・Parquet・重なる元を
/// 突き合わせた行）も生の値を時刻の順に 1 本の和へ [`Self::add`] で 1 つずつ足す（SQL の
/// `SUM` は使わない。元ごとの和は 1 つの `f64` に丸めて返り補償項が外へ出ないので、
/// ファイルの境で値が打ち消し合うと SQLite と Parquet で違った。同じレビューの再レビュー）。
/// 同じ区間に同じ値が同じ順で来るので、SQLite の有無で和は同じビットになる。
/// [`Self::merge`] は和を求めない読み（集計の桶の `sum` は使われない）でだけ使う。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct KbnSum {
    sum: f64,
    compensation: f64,
}

impl KbnSum {
    pub(crate) fn of(value: f64) -> Self {
        Self {
            sum: value,
            compensation: 0.0,
        }
    }

    /// 値を 1 つ足す（Neumaier の手順）。
    pub(crate) fn add(&mut self, value: f64) {
        let t = self.sum + value;
        if self.sum.abs() >= value.abs() {
            self.compensation += (self.sum - t) + value;
        } else {
            self.compensation += (value - t) + self.sum;
        }
        self.sum = t;
    }

    /// 別の和を合わせる（和を足し、補償項も持ち越す）。
    pub(crate) fn merge(&mut self, other: KbnSum) {
        self.add(other.sum);
        self.compensation += other.compensation;
    }

    /// 和。補償項が有限でない（和があふれた）ときは SQLite と同じく補償項を足さない。
    pub(crate) fn value(&self) -> f64 {
        if self.compensation.is_finite() {
            self.sum + self.compensation
        } else {
            self.sum
        }
    }
}

/// The per-file `GROUP BY` query: one row per non-empty bin, `bin_idx` first,
/// then `MIN`/`MAX`/`COUNT` for every `present` column, in that order (so the
/// per-column stride is 3). No `SUM`: the sums of `read_binned_stats` are added
/// from the raw rows in Rust ([`sum_file_rows`]).
///
/// ## Bin index without overflow
///
/// The bin index of a row is `floor((ptime - from_ms) / bin_ms)`. The
/// obvious SQL `(ptime - ?) / ?` is wrong at the extremes: `ptime - from_ms`
/// can exceed `i64::MAX` (e.g. `from_ms = i64::MIN`), and SQLite then
/// silently switches that subtraction to `REAL`, so the column decodes as a
/// float, not the `i64` this module reads.
///
/// Instead, with `b = bin_ms > 0`, split both times by floor division:
/// `p = qp*b + rp` and `f = qf*b + rf` with `0 <= rp, rf < b`. Then
/// `(p - f) / b = (qp - qf) + (rp - rf) / b` with `-1 < (rp - rf) / b < 1`,
/// so
///
/// ```text
/// floor((p - f) / b) = qp - qf - (rp < rf ? 1 : 0)
/// ```
///
/// Every step fits `i64`:
/// - `qf = from_ms.div_euclid(b)` and `rf = from_ms.rem_euclid(b)` are
///   computed in Rust and bound as parameters.
/// - SQLite's `/` and `%` truncate toward zero (C semantics), so
///   `bin_q = ptime / b` and `bin_r = ptime % b` (`-b < bin_r < b`) are
///   turned into the floor pair by `qp = bin_q - (bin_r < 0)` and
///   `rp = bin_r + (bin_r < 0 ? b : 0)`. This is what makes the index
///   right for negative times (before 1970). Neither step overflows:
///   `ptime / b` with `b >= 1` never does; `bin_q - 1` happens only when
///   `bin_r < 0`, which rules out `bin_q = i64::MIN` (that needs `b = 1`,
///   where `bin_r = 0`); and `bin_r + b` lies in `(0, b)`.
/// - `qp - qf` equals the final index plus 0 or 1. For every row the
///   `WHERE ptime >= from_ms AND ptime <= to_ms` keeps, that index is in
///   `[0, number of bins)`, which [`bin_starts`] has already bounded (at
///   most `MAX_TARGET_BINS`), so the subtraction's true result is small and
///   SQLite never overflows it.
///
/// `tests::sql_bin_index_matches_i128_reference` checks this against the
/// `i128` reference for negative/positive times, `from_ms < 0 <= ptime`,
/// both ends of the range, `b = 1`, huge `b` and `i64::MIN..=i64::MAX`.
fn binned_sql(table_name: &str, present: &[(usize, &str)]) -> String {
    let mut sql = String::from(
        "SELECT (bin_q - (bin_r < 0)) - ? \
         - ((bin_r + CASE WHEN bin_r < 0 THEN ? ELSE 0 END) < ?) AS bin_idx",
    );
    for (_, column) in present {
        sql.push_str(&format!(", MIN({column}), MAX({column}), COUNT({column})"));
    }
    // 内側は要求された物理列だけを返す（#1303）。`*` だと 1999 本のグループで
    // 結果の列が SQLite の上限 2000 を超え、1 タグの集約も失敗する。
    // 列名は検証済みの c<i> のみ（重複は除く）。
    let mut inner_cols = String::new();
    let mut seen: Vec<&str> = Vec::new();
    for (_, column) in present {
        if !seen.contains(column) {
            seen.push(column);
            inner_cols.push_str(&format!(", {column}"));
        }
    }
    sql.push_str(&format!(
        " FROM (SELECT ptime / ? AS bin_q, ptime % ? AS bin_r{inner_cols} FROM {table_name} \
         WHERE ptime >= ? AND ptime <= ?) GROUP BY bin_idx ORDER BY bin_idx"
    ));
    sql
}

/// Run [`binned_sql`] against one file. Bind order follows the `?`s in
/// [`binned_sql`]'s text: `qf`, `b`, `rf` (outer select), then `b`, `b`,
/// and the rows read, `read_ms` (inner select). The grid stays
/// `from_ms + i * bin_ms` whatever `read_ms` is.
#[allow(clippy::too_many_arguments)]
async fn fetch_bin_rows(
    pool: &sqlx::SqlitePool,
    table_name: &str,
    present: &[(usize, &str)],
    from_ms: i64,
    read_ms: (i64, i64),
    bin_ms: i64,
) -> Result<Vec<sqlx::sqlite::SqliteRow>, sqlx::Error> {
    let from_q = from_ms.div_euclid(bin_ms);
    let from_r = from_ms.rem_euclid(bin_ms);
    // AssertSqlSafe: `column`/`table_name` は is_safe_table_name/
    // is_safe_column_name で検証済みの samples_<n>/c<i> のみで構成される
    // （plan.rs の「SQL-identifier safety」）。バインド値のみ可変。
    sqlx::query(sqlx::AssertSqlSafe(binned_sql(table_name, present)))
        .bind(from_q)
        .bind(bin_ms)
        .bind(from_r)
        .bind(bin_ms)
        .bind(bin_ms)
        .bind(read_ms.0)
        .bind(read_ms.1)
        .fetch_all(pool)
        .await
}

async fn fetch_binned(
    plans: &[FilePlan],
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
) -> Result<(Vec<Bin>, Vec<Vec<UnitSpan>>), TsQueryError> {
    // 間引きは単位では断らず、値も落とさない。1 つの区間の中で同じタグの単位が違っても、その
    // まま包絡にし、両方の単位の区間を返す（#1306 読み出し ③c-2、`DecimatedRange::unit_spans`）。
    let starts = bin_starts(from_ms, to_ms, bin_ms)?;
    let num_bins = starts.len();
    let mut acc: Vec<Vec<SumAccumulator>> = vec![vec![None; tag_keys.len()]; num_bins];
    let mut units = BinUnits::new(num_bins, tag_keys.len());
    for plan in plans {
        accumulate_plan(
            plan,
            from_ms,
            (from_ms, to_ms),
            bin_ms,
            &mut acc,
            &mut |bin, tag| {
                units.observe(bin, tag, plan.units.get(tag));
            },
        )
        .await?;
    }
    let spans = units.finish(&starts, &acc);
    Ok((envelope_bins(starts, acc), spans))
}

/// Every bin of the aligned grid from the merged per-bin accumulators
/// (`None` = [`BinValue::Gap`]).
pub(crate) fn envelope_bins(starts: Vec<i64>, acc: Vec<Vec<SumAccumulator>>) -> Vec<Bin> {
    starts
        .into_iter()
        .zip(acc)
        .map(|(ptime_ms, slots)| Bin {
            ptime_ms,
            tags: slots
                .iter()
                .map(|slot| match slot {
                    Some((min, max, _, _)) => BinValue::Range {
                        min: *min,
                        max: *max,
                    },
                    None => BinValue::Gap,
                })
                .collect(),
        })
        .collect()
}

/// The bin index of `ptime_ms` in the grid `from_ms + i * bin_ms` (the same
/// `floor((ptime - from_ms) / bin_ms)` as [`binned_sql`], in `i128`), or
/// `None` outside `[0, num_bins)` - for rows binned in Rust (the second
/// tier's Parquet sources, [`crate::archive_decimate`]).
pub(crate) fn bin_index(
    ptime_ms: i64,
    from_ms: i64,
    bin_ms: i64,
    num_bins: usize,
) -> Option<usize> {
    let index = (i128::from(ptime_ms) - i128::from(from_ms)).div_euclid(i128::from(bin_ms));
    usize::try_from(index).ok().filter(|&i| i < num_bins)
}

/// Add one sample to a bin's accumulator (count 1; `sum` always added - the
/// envelope ignores it, the second tier's binned stats use it).
pub(crate) fn add_sample(slot: &mut SumAccumulator, value: f64) {
    *slot = Some(match *slot {
        Some((min, max, count, mut sum)) => {
            sum.add(value);
            (min.min(value), max.max(value), count + 1, sum)
        }
        None => (value, value, 1, KbnSum::of(value)),
    });
}

/// The sums of `read_binned_stats` from one opened tstore file (#1306 読み出し
/// ③b-3 の再レビュー): its raw rows in `read_ms` (inclusive), streamed in
/// `ptime` order ([`crate::raw::visit_file_rows`], at most `max_values`
/// values), each value added with [`add_sample`] to its bin of the grid
/// `origin_ms + i * bin_ms` (`acc.len()` bins) - exactly as a Parquet source's
/// raw values (`crate::archive_decimate`), so a bin's sum is the same
/// compensated sum of the same values in the same order on either tier.
/// `check(ptime_ms)` runs on every row first (the second tier's gap check; an
/// error stops the read). Returns the bins and tags that got a value (`(bin,
/// tag)`, each once - rows come in `ptime` order) and the file's units of the tags, or `None` if the file
/// never described `group_key`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sum_file_rows(
    reader: &TsReader,
    group_key: &str,
    tag_keys: &[String],
    read_ms: (i64, i64),
    origin_ms: i64,
    bin_ms: i64,
    acc: &mut [Vec<SumAccumulator>],
    max_values: usize,
    check: &(dyn Fn(i64) -> Result<(), TsQueryError> + Sync),
) -> Result<Option<(Vec<(usize, usize)>, Vec<Option<String>>)>, TsQueryError> {
    let num_bins = acc.len();
    // 行は時刻の順なので、タグごとに最後に記した区間と違えば記す（区間は戻らないので重複なし）。
    let mut last_bin: Vec<Option<usize>> = vec![None; tag_keys.len()];
    let mut contributed: Vec<(usize, usize)> = Vec::new();
    let units = visit_file_rows(
        reader,
        group_key,
        tag_keys,
        read_ms,
        max_values,
        &mut |ptime_ms, values| {
            check(ptime_ms)?;
            let Some(index) = bin_index(ptime_ms, origin_ms, bin_ms, num_bins) else {
                return Ok(());
            };
            for (tag, (slot, value)) in acc[index].iter_mut().zip(values).enumerate() {
                if let Some(value) = *value {
                    add_sample(slot, value);
                    if last_bin[tag] != Some(index) {
                        last_bin[tag] = Some(index);
                        contributed.push((index, tag));
                    }
                }
            }
            Ok(())
        },
    )
    .await?;
    Ok(units.map(|units| (contributed, units)))
}

/// The shared per-file `GROUP BY` + cross-file merge: returns every bin start
/// plus, per bin and tag, the merged `(min, max, count, _)` (`None` = no
/// non-NULL sample; the sum is not fetched and left `0`). Used by
/// [`fetch_binned`] (envelope) and [`crate::stats`]'s `read_binned_min_max`.
///
/// `units`: ファイルごとに、値を出した区間・タグをそのファイルの単位（`FilePlan::units`）で
/// 数える（単位の区間、`crate::units`。断らない）。
pub(crate) async fn fetch_accumulated(
    plans: &[FilePlan],
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
    units: &mut BinUnits,
) -> Result<(Vec<i64>, Vec<Vec<SumAccumulator>>), TsQueryError> {
    let starts = bin_starts(from_ms, to_ms, bin_ms)?;
    let num_bins = starts.len();
    let mut acc: Vec<Vec<SumAccumulator>> = vec![vec![None; tag_keys.len()]; num_bins];
    for plan in plans {
        accumulate_plan(
            plan,
            from_ms,
            (from_ms, to_ms),
            bin_ms,
            &mut acc,
            &mut |bin, tag| units.observe(bin, tag, plan.units.get(tag)),
        )
        .await?;
    }
    Ok((starts, acc))
}

/// One file's `GROUP BY` merged into `acc` (one entry per bin of the grid
/// `from_ms + i * bin_ms`, each `tag_count` long) - [`fetch_accumulated`]'s
/// per-file step, also used per tstore source by the second-tier path, which
/// reads only the rows in `read_ms` (inclusive, inside the grid's range; the
/// span fixed when it planned, `archive_decimate`). `observe(bin, tag)` is
/// called for every bin and tag this file put a value into (the envelope's
/// per-bin units, [`crate::units::BinUnits`]).
pub(crate) async fn accumulate_plan(
    plan: &FilePlan,
    from_ms: i64,
    read_ms: (i64, i64),
    bin_ms: i64,
    acc: &mut [Vec<SumAccumulator>],
    observe: &mut (dyn FnMut(usize, usize) + Send),
) -> Result<Vec<bool>, TsQueryError> {
    let num_bins = acc.len();
    let stride = 3;
    let mut contributed = vec![false; plan.columns.len()];
    {
        let present: Vec<(usize, &str)> = plan
            .columns
            .iter()
            .enumerate()
            .filter_map(|(tag_index, column)| column.as_deref().map(|c| (tag_index, c)))
            .collect();
        if present.is_empty() {
            return Ok(contributed);
        }

        let rows = fetch_bin_rows(
            plan.pool(),
            &plan.table_name,
            &present,
            from_ms,
            read_ms,
            bin_ms,
        )
        .await?;

        for row in rows {
            let bin_idx: i64 = row.try_get(0)?;
            if bin_idx < 0 {
                continue; // defensive: WHERE ptime >= from_ms already guarantees this cannot happen.
            }
            let bin_idx = bin_idx as usize;
            if bin_idx >= num_bins {
                continue; // defensive: WHERE ptime <= to_ms already guarantees this cannot happen.
            }

            for (result_col, (tag_index, _)) in present.iter().enumerate() {
                let base = 1 + result_col * stride;
                let min: Option<f64> = row.try_get(base)?;
                let max: Option<f64> = row.try_get(base + 1)?;
                let count: i64 = row.try_get(base + 2)?;
                if count == 0 {
                    continue; // every row in this bin was NULL for this tag - stays Gap.
                }
                let sum = KbnSum::default();
                let (min, max) = (min.unwrap(), max.unwrap());
                let slot = &mut acc[bin_idx][*tag_index];
                *slot = Some(match *slot {
                    Some((emin, emax, ecount, mut esum)) => {
                        esum.merge(sum);
                        (emin.min(min), emax.max(max), ecount + count, esum)
                    }
                    None => (min, max, count, sum),
                });
                contributed[*tag_index] = true;
                observe(bin_idx, *tag_index);
            }
        }
    }

    Ok(contributed)
}

async fn fetch_raw_passthrough(
    plans: &[FilePlan],
    tag_count: usize,
    from_ms: i64,
    to_ms: i64,
) -> Result<(Vec<Bin>, Vec<Vec<UnitSpan>>), TsQueryError> {
    let mut bins = Vec::new();
    // 単位の区間は時刻で並べ直して作る（ファイルの順の連結は時刻が戻ることがある、`PointUnits`）。
    let mut spans = PointUnits::new(tag_count);

    for plan in plans {
        let present: Vec<(usize, &str)> = plan
            .columns
            .iter()
            .enumerate()
            .filter_map(|(tag_index, column)| column.as_deref().map(|c| (tag_index, c)))
            .collect();
        if present.is_empty() {
            continue;
        }

        let mut column_list = String::from("ptime");
        for (_, column) in &present {
            column_list.push_str(", ");
            column_list.push_str(column);
        }
        let sql = format!(
            "SELECT {column_list} FROM {} WHERE ptime >= ? AND ptime <= ? ORDER BY ptime ASC",
            plan.table_name
        );

        // AssertSqlSafe: `column_list`/`plan.table_name` は is_safe_table_name/
        // is_safe_column_name で検証済みの samples_<n>/c<i> のみで構成される
        // （plan.rs の「SQL-identifier safety」）。
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(from_ms)
            .bind(to_ms)
            .fetch_all(plan.pool())
            .await?;

        for row in rows {
            let ptime_ms: i64 = row.try_get(0)?;
            let mut tags = vec![BinValue::Gap; tag_count];
            for (result_col, (tag_index, _)) in present.iter().enumerate() {
                let value: Option<f64> = row.try_get(result_col + 1)?;
                if let Some(value) = value {
                    tags[*tag_index] = BinValue::Range {
                        min: value,
                        max: value,
                    };
                    let unit = plan.units.get(*tag_index).cloned().flatten();
                    spans.push(*tag_index, ptime_ms, &unit);
                }
            }
            bins.push(Bin { ptime_ms, tags });
        }
    }

    // `plans` is already in ascending (date, seq) order and same-group files
    // never overlap in time (a rotation only ever starts a *new* file going
    // forward - see banto-tstore/src/writer.rs's module doc), and each
    // file's own rows are already `ORDER BY ptime ASC` - so the
    // concatenation above is already globally time-ordered without an
    // extra sort pass.
    Ok((bins, spans.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    #[test]
    fn the_compensated_sum_keeps_what_cancels_also_across_merges() {
        let mut sum = KbnSum::of(1e16);
        sum.add(-1e16);
        sum.add(1.0);
        assert_eq!(sum.value(), 1.0);
        // Merging partial sums keeps each one's compensation.
        let mut a = KbnSum::of(1.0);
        a.add(1e16);
        let mut b = KbnSum::of(-1e16);
        b.add(1.0);
        a.merge(b);
        assert_eq!(a.value(), 2.0);
        assert_eq!(1.0 + 1e16 - 1e16 + 1.0, 1.0, "the plain sum loses one");
        // Overflow: as SQLite, the sum without a non-finite compensation.
        let mut inf = KbnSum::of(f64::INFINITY);
        inf.add(1.0);
        assert_eq!(inf.value(), f64::INFINITY);
        inf.add(f64::NEG_INFINITY);
        assert!(inf.value().is_nan());
    }

    /// The bin index this module must produce, computed where nothing can
    /// overflow (`i128`, floor division).
    fn reference_index(ptime_ms: i64, from_ms: i64, bin_ms: i64) -> i128 {
        (i128::from(ptime_ms) - i128::from(from_ms)).div_euclid(i128::from(bin_ms))
    }

    /// The aligned-grid contract: first bin at `from_ms`, evenly spaced by
    /// `bin_ms`, every start inside `[from_ms, to_ms]`, last bin contains
    /// `to_ms`.
    fn assert_grid_covers(starts: &[i64], from_ms: i64, to_ms: i64, bin_ms: i64) {
        assert!(!starts.is_empty());
        assert_eq!(starts[0], from_ms);
        for pair in starts.windows(2) {
            assert_eq!(
                i128::from(pair[1]) - i128::from(pair[0]),
                i128::from(bin_ms)
            );
        }
        let last = *starts.last().unwrap();
        assert!(last <= to_ms);
        assert!(i128::from(last) + i128::from(bin_ms) > i128::from(to_ms));
    }

    #[test]
    fn raw_bin_ms_and_grid_cover_the_whole_requested_range() {
        let ranges = [
            (i64::MIN, i64::MAX),
            (i64::MIN, i64::MIN),
            (i64::MAX, i64::MAX),
            (i64::MIN, -1),
            (0, i64::MAX),
            (-1, 0),
            (i64::MAX / 4 + 1, i64::MAX / 4 + 1),
            (-86_400_000 * 3 - 7, 86_400_000 * 5 + 11),
        ];
        for (from_ms, to_ms) in ranges {
            for target_bins in [1usize, 2, 3, 7, 1_000, MAX_TARGET_BINS] {
                let bin_ms = raw_bin_ms(from_ms, to_ms, target_bins);
                assert!(bin_ms >= 1);
                let starts = bin_starts(from_ms, to_ms, bin_ms).unwrap();
                assert_grid_covers(&starts, from_ms, to_ms, bin_ms);
                let width = i128::from(to_ms) - i128::from(from_ms) + 1;
                let ideal_bin_ms = (width + target_bins as i128 - 1) / target_bins as i128;
                if ideal_bin_ms <= i128::from(i64::MAX) {
                    assert_eq!(i128::from(bin_ms), ideal_bin_ms.max(1));
                    assert!(
                        starts.len() <= target_bins,
                        "{from_ms}..{to_ms} / {target_bins}"
                    );
                } else {
                    // bin_ms held at i64::MAX: the documented up-to-3 case.
                    assert_eq!(bin_ms, i64::MAX);
                    assert!(starts.len() <= 3);
                }
            }
        }
        // MIN..MAX in one requested bin: [MIN, -1, MAX - 1] with bin_ms = MAX.
        let starts = bin_starts(i64::MIN, i64::MAX, raw_bin_ms(i64::MIN, i64::MAX, 1)).unwrap();
        assert_eq!(starts, vec![i64::MIN, -1, i64::MAX - 1]);
    }

    /// `binned_sql`'s overflow-free bin index against the `i128` reference.
    /// Each case table holds rows whose value is their expected index, so a
    /// group whose `MIN`/`MAX` differ from its `bin_idx` means some row was
    /// put in the wrong bin.
    #[tokio::test]
    async fn sql_bin_index_matches_i128_reference() {
        let options: SqliteConnectOptions = "sqlite::memory:".parse().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();

        let froms = [
            i64::MIN,
            i64::MIN + 1,
            -1_000_000_000_007,
            -86_400_001,
            -8,
            -7,
            -1,
            0,
            1,
            7,
            1_000_000_000_003,
            i64::MAX / 4 + 1,
            i64::MAX - 10,
            i64::MAX,
        ];
        let bin_widths = [
            1,
            2,
            3,
            7,
            1_000,
            86_400_000,
            i64::MAX / 3,
            i64::MAX / 2,
            i64::MAX / 2 + 1,
            i64::MAX - 1,
            i64::MAX,
        ];
        let mut checked_rows = 0usize;
        for from_ms in froms {
            for bin_ms in bin_widths {
                let b = i128::from(bin_ms);
                let f = i128::from(from_ms);
                let mut candidates: Vec<i128> = [
                    0,
                    1,
                    2,
                    b - 1,
                    b,
                    b + 1,
                    2 * b - 1,
                    2 * b,
                    3 * b,
                    1_000 * b + 17,
                ]
                .iter()
                .map(|k| f + k)
                .collect();
                candidates.extend([
                    i128::from(i64::MIN),
                    i128::from(i64::MIN) + 1,
                    -b - 1,
                    -b,
                    -b + 1,
                    -1,
                    0,
                    1,
                    b - 1,
                    b,
                    b + 1,
                    i128::from(i64::MAX) - 2,
                    i128::from(i64::MAX) - 1,
                    i128::from(i64::MAX),
                ]);
                let mut ptimes: Vec<i64> = candidates
                    .into_iter()
                    .filter_map(|p| i64::try_from(p).ok())
                    .filter(|&p| p >= from_ms)
                    // The index is the position in a grid of at most
                    // MAX_TARGET_BINS bins in real use; keep it well inside
                    // what an f64 value column holds exactly.
                    .filter(|&p| reference_index(p, from_ms, bin_ms) < (1 << 40))
                    .collect();
                ptimes.sort_unstable();
                ptimes.dedup();

                sqlx::query("DROP TABLE IF EXISTS samples_1")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("CREATE TABLE samples_1 (ptime INTEGER NOT NULL, c0 REAL)")
                    .execute(&pool)
                    .await
                    .unwrap();
                for &p in &ptimes {
                    sqlx::query("INSERT INTO samples_1 (ptime, c0) VALUES (?, ?)")
                        .bind(p)
                        .bind(reference_index(p, from_ms, bin_ms) as f64)
                        .execute(&pool)
                        .await
                        .unwrap();
                }

                let rows = fetch_bin_rows(
                    &pool,
                    "samples_1",
                    &[(0, "c0")],
                    from_ms,
                    (from_ms, i64::MAX),
                    bin_ms,
                )
                .await
                .unwrap_or_else(|e| panic!("from={from_ms} b={bin_ms}: {e}"));
                let mut seen = 0i64;
                for row in rows {
                    let bin_idx: i64 = row
                        .try_get(0)
                        .unwrap_or_else(|e| panic!("from={from_ms} b={bin_ms}: {e}"));
                    let min: f64 = row.try_get(1).unwrap();
                    let max: f64 = row.try_get(2).unwrap();
                    let count: i64 = row.try_get(3).unwrap();
                    assert_eq!(
                        (min, max),
                        (bin_idx as f64, bin_idx as f64),
                        "from={from_ms} b={bin_ms} bin_idx={bin_idx}"
                    );
                    seen += count;
                }
                assert_eq!(seen as usize, ptimes.len(), "from={from_ms} b={bin_ms}");
                checked_rows += ptimes.len();
            }
        }
        assert!(checked_rows > 1_000, "only {checked_rows} rows checked");
    }
}
