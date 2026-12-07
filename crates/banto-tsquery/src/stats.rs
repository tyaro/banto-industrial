//! [`read_binned_stats`]: [`crate::TsQuery::read_binned_stats`]'s
//! implementation - per-interval min/max/avg/sum/count at a *fixed* bin width,
//! for interval CSV export (issue #1207 R3: 1 row per 1 min / 10 min / 1 h).
//!
//! Neither neighbour fits: `read_decimated` derives (and clamps) its bin
//! width from a target bin count and reports only a min/max envelope;
//! `aggregate` gives one average over the whole range. This query reuses
//! `decimate.rs`'s overflow-safe per-file `GROUP BY` and cross-file merge
//! (`fetch_accumulated`), additionally fetching `SUM` so that
//! `avg = total_sum / total_count` is formed *after* merging files (a bin can
//! straddle a local-midnight file boundary; an average of per-file averages
//! would be wrong).
//!
//! - bins start at `from_ms + i * bin_ms`; both ends of `[from_ms, to_ms]` are
//!   inclusive (a sample exactly at `to_ms` is counted in the last bin);
//! - `bin_ms` is exactly the caller's: no clamp to the collection period and
//!   no raw passthrough;
//! - every bin index is present; a tag with no non-NULL sample in a bin is
//!   `None` (never dropped, never interpolated);
//! - NULL samples are excluded from all four statistics, as in `aggregate`.
//!   There is no other non-finite handling: SQLite stores NaN as NULL (so it
//!   is excluded like any NULL); `+-inf` is kept as written, so `max`/`avg`
//!   can be `inf` (and an `inf + -inf` sum yields a NaN `avg`).
//!
//! ## 2 段目（読み出し ③b-3、2026-12-07）
//!
//! [`crate::TsQuery::with_archive`] のときだけ、締めた日を 2 段目（Parquet）からも読む
//! （置き場が無ければ上のとおり tstore だけで、何も変わらない）。元の集め方・読み分け・計画の
//! 時点での範囲の固定・範囲の交わらない元は 1 つずつ（SQLite は上と同じ `GROUP BY` に `SUM`、
//! Parquet は生の値を Rust で区間に寄せる）・交わる元のつながりは生の値を後勝ちで突き合わせる・
//! 単位の確かめ（[`TsQueryError::MixedUnit`]）・欠測（隠すなら [`TsQueryError::Archive`]、隠さない
//! ものは [`BinnedStats::gaps`]）・予算・tstore は同時に 1 つまで開く、は
//! [`crate::TsQuery::read_decimated`] の 2 段目（`archive_decimate`）と同じ関数を使う。違いは:
//!
//! - 区間の幅は呼ぶ側の `bin_ms` のまま（間引きの 1 分・1 時間への切り上げも素通しも無い）;
//! - 区間ごとに `min`・`max`・`count` に加えて `sum` も寄せ、`avg = sum / count` は全部の元を
//!   合わせた後;
//! - `bin_ms` が 1 時間（1 分）の倍数で `from_ms` がその格子（UTC の epoch から）にそろうとき、
//!   1 つずつ寄せる Parquet の元は、桶がまるごと `[from_ms, to_ms]` に入り欠測が隠しうる時刻を
//!   含まない桶を 1 時間（1 分）の集計の `min`・`max`・`sum`・`count` から寄せ、範囲の終わりの
//!   端の桶と欠測が隠しうる桶だけ生の値で読む。
//!
//! NULL・NaN・±∞: 2 段目に書き出された日は有限な値だけ（有限でない値・和のあふれのある日は
//! 書き出さず tstore に残る。`banto_tarchive` の集計の約束）なので、上の約束と食い違わない。
//! 和は寄せる順が違う（SQLite の `SUM` と、Rust で元ごと・桶ごとに足した和）ので、小数の和は
//! 最後の桁で違いうる（整数の値なら同じ）。
//!
//! Size limits (checked before any file is opened or allocated): the bin
//! count is capped by [`MAX_STAT_BINS`] and `bins x tags` by
//! [`MAX_STAT_CELLS`], since the dense accumulator is allocated up front even
//! when there is no history.

use std::sync::Arc;

use banto_tarchive::ArchiveDir;
use banto_tstore::DataPlace;

use crate::archive_decimate::{self, BinnedAcc, Budgets};
use crate::decimate::{bin_starts, fetch_accumulated};
use crate::error::TsQueryError;
use crate::files::candidate_files;
use crate::plan::{close_plans, plan_files};
use crate::types::{BinnedStats, StatBin, TagStat};

/// Upper bound on the number of bins, guarding the `num_bins x
/// tag_keys.len()` allocation and the size of the result: each bin becomes
/// one CSV row, and 100,000 rows (about 69 days at 1 min) is already far
/// beyond what a spreadsheet user can sensibly open. Public so a UI can
/// choose a coarser interval up front instead of discovering the limit via
/// [`TsQueryError::InvalidInput`].
pub const MAX_STAT_BINS: usize = 100_000;

/// Upper bound on `bins x tags` (accumulator cells). Each cell is about 40
/// bytes, so the worst case is about 40 MB. The ChronoGazer CSV export uses
/// at most 8 tags x 100,000 bins = 800,000 cells. Checked before any
/// allocation, even when there is no history.
pub const MAX_STAT_CELLS: usize = 1_000_000;

/// `archive` = 2 段目の置き場と予算（[`crate::TsQuery::with_archive`]）。`None` なら tstore だけ。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_binned_stats(
    place: &DataPlace,
    archive: Option<(&Arc<dyn ArchiveDir>, Budgets)>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
) -> Result<BinnedStats, TsQueryError> {
    if from_ms > to_ms {
        return Err(TsQueryError::InvalidInput(format!(
            "from_ms ({from_ms}) は to_ms ({to_ms}) 以下である必要があります"
        )));
    }
    if bin_ms <= 0 {
        return Err(TsQueryError::InvalidInput(format!(
            "bin_ms は1以上である必要があります: {bin_ms}"
        )));
    }
    let count = (i128::from(to_ms) - i128::from(from_ms)) / i128::from(bin_ms) + 1;
    if count > MAX_STAT_BINS as i128 {
        return Err(TsQueryError::InvalidInput(format!(
            "ビン数が上限を超えています: {count}（上限 {MAX_STAT_BINS}）。間隔を広げるか期間を狭めてください"
        )));
    }
    let cells = count * tag_keys.len() as i128;
    if cells > MAX_STAT_CELLS as i128 {
        return Err(TsQueryError::InvalidInput(format!(
            "ビン数 × タグ数が上限を超えています: {count} × {}（上限 {MAX_STAT_CELLS}）。期間を狭める・間隔を広げる・タグ数を絞るのいずれかをしてください",
            tag_keys.len()
        )));
    }

    let BinnedAcc { starts, acc, gaps } = if tag_keys.is_empty() {
        let starts = bin_starts(from_ms, to_ms, bin_ms)?;
        let acc = vec![Vec::new(); starts.len()];
        BinnedAcc {
            starts,
            acc,
            gaps: Vec::new(),
        }
    } else if let Some((root, budgets)) = archive {
        archive_decimate::read_binned_stats(
            place, root, group_key, tag_keys, from_ms, to_ms, bin_ms, budgets,
        )
        .await?
    } else {
        let files = candidate_files(place, from_ms, to_ms)?;
        let plans = plan_files(place, &files, group_key, tag_keys).await?;
        let result = fetch_accumulated(&plans, tag_keys.len(), from_ms, to_ms, bin_ms, true).await;
        close_plans(plans).await;
        let (starts, acc) = result?;
        BinnedAcc {
            starts,
            acc,
            gaps: Vec::new(),
        }
    };

    let bins = starts
        .into_iter()
        .zip(acc)
        .map(|(ptime_ms, slots)| StatBin {
            ptime_ms,
            tags: slots
                .into_iter()
                .map(|slot| {
                    slot.map(|(min, max, count, sum)| TagStat {
                        min,
                        max,
                        avg: sum / count as f64,
                        sum,
                        count,
                    })
                })
                .collect(),
        })
        .collect();

    Ok(BinnedStats {
        tag_keys: tag_keys.to_vec(),
        bin_ms,
        bins,
        gaps,
    })
}
