//! [`read_binned_stats`]: [`crate::TsQuery::read_binned_stats`]'s
//! implementation - per-interval min/max/avg/sum/count at a *fixed* bin width,
//! for interval CSV export (issue #1207 R3: 1 row per 1 min / 10 min / 1 h).
//!
//! Neither neighbour fits: `read_decimated` derives (and clamps) its bin
//! width from a target bin count and reports only a min/max envelope;
//! `aggregate` gives one average over the whole range. `read_binned_min_max`
//! reuses `decimate.rs`'s overflow-safe per-file `GROUP BY` and cross-file
//! merge (`fetch_accumulated`); `read_binned_stats` (with the sums) streams the
//! raw rows instead (below), and `avg = total_sum / total_count` is formed
//! *after* every file (a bin can straddle a local-midnight file boundary; an
//! average of per-file averages would be wrong).
//!
//! ## 和と平均（#1306 読み出し ③b-3 のオーナーのレビュー、2026-12-07）
//!
//! - 和（と平均）は**生の値から**、補償付きの和（Kahan–Babuška–Neumaier、`decimate::KbnSum`）で
//!   作る。1 分・1 時間の集計の `sum` は使わない（桶ごとに丸めた和なので、`1e16` の後の桶に
//!   `-1e16, 1` があると生の値の和 1 と違う 0 になる）。
//! - **どの元も生の行を Rust で足す**（同じレビューの再レビュー、2026-12-07）: SQLite の元も
//!   SQL の `SUM` を使わず、生の行（`ptime` と値）を時刻の順に流して読み（`raw::visit_file_rows`、
//!   `TsReader::read_range_columns` を 4,096 行ずつ。行は貯めない）、Parquet の元の生の値・重なる
//!   元を突き合わせた行と同じく値を 1 つずつ `KbnSum::add` で足す（`min`・`max`・`count` も同じ
//!   行から）。元は時刻の順に寄せ、区間の和は元をまたいでも 1 本の和に足し続ける（元ごとの和を
//!   後から合わせない）。SQL の `SUM` は元（ファイル）ごとに 1 つの `f64` に丸めて返り補償項が外へ
//!   出ないので、旧いファイルに `1e16`、次のファイルに `-1e16, 1` があって 1 つの区間に入ると
//!   SQLite だけなら平均 0、Parquet なら 1/3 と違った。
//! - **残る差は無い**: 1 つの区間に来る値の集まりと順（時刻の順）が SQLite の有無で同じなので、
//!   和・平均は同じビットになる（置き場なし・片方だけ締めた混在・両方締めて SQLite を消した後で
//!   同じ。`tests/archive_binned_stats.rs` の `cancelling_values_across_a_file_boundary_*`）。
//!   前提は、2 段目の Parquet が SQLite の行を時刻の順にそのまま写したものであること（書き出しの
//!   約束）と、同じ時刻の行が 2 つの元にあるときは後から書かれた元の行がまるごと勝つこと
//!   （重なる元の突き合わせ。置き場なしの経路ではファイルの時刻は重ならない）。
//! - 予算: 流して読む 1 つの元（SQLite の 1 ファイル・Parquet の 1 つ）ごとに 1 億値（行 ×
//!   タグ、`archive_decimate::STREAM_VALUE_BUDGET`）、超えたら [`TsQueryError::TooManyValues`]。
//!   行を Rust へ運ぶ分、`GROUP BY` より重い（日報は 1 日分なので許容）。
//! - `min`・`max`・`count` だけなら集計を使ってよい: [`crate::TsQuery::read_binned_min_max`]
//!   （`sum`・`avg` は `NaN`。期間 CSV の `min`・`max`）。
//!
//! ## 単位（同じレビュー）
//!
//! [`BinnedStats::unit_spans`]: 列ごとに、値を寄せた元の保存時の単位の区間（`crate::units`、
//! 区間の頭の時刻で）。範囲の途中で単位が変わっても断らず、値はそのまま（換算しない。#1306、
//! 2026-12-07 オーナー決定: 単位の変更はたいてい表示の付け直し）。置き場の無い経路も同じ。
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
//! 時点での範囲の固定・範囲の交わらない元は 1 つずつ（和を求めるなら SQLite も Parquet も生の
//! 値を Rust で区間に寄せる〔上の「和と平均」〕。`min`・`max`・`count` だけなら SQLite は上と
//! 同じ `GROUP BY`）・交わる元のつながりは生の値を後勝ちで突き合わせる・
//! 単位の区間（上の「単位」）・欠測（隠すなら [`TsQueryError::Archive`]、隠さない
//! ものは [`BinnedStats::gaps`]）・予算・tstore は同時に 1 つまで開く、は
//! [`crate::TsQuery::read_decimated`] の 2 段目（`archive_decimate`）と同じ関数を使う。違いは:
//!
//! - 区間の幅は呼ぶ側の `bin_ms` のまま（間引きの 1 分・1 時間への切り上げも素通しも無い）;
//! - 区間ごとに `min`・`max`・`count` に加えて `sum` も寄せ、`avg = sum / count` は全部の元を
//!   合わせた後（和は上の「和と平均」）;
//! - [`crate::TsQuery::read_binned_stats`]（和を求める）は集計を使わず、どの元も生の値から寄せる。
//!   [`crate::TsQuery::read_binned_min_max`] だけ、`bin_ms` が 1 時間（1 分）の倍数で `from_ms` が
//!   その格子（UTC の epoch から）にそろうとき、1 つずつ寄せる Parquet の元は、桶がまるごと
//!   `[from_ms, to_ms]` に入り欠測が隠しうる時刻を含まない桶を 1 時間（1 分）の集計の `min`・
//!   `max`・`count` から寄せ、範囲の終わりの端の桶と欠測が隠しうる桶だけ生の値で読む。
//!
//! NULL・NaN・±∞: 2 段目に書き出された日は有限な値だけ（有限でない値・和のあふれのある日は
//! 書き出さず tstore に残る。`banto_tarchive` の集計の約束）なので、上の約束と食い違わない。
//!
//! Size limits (checked before any file is opened or allocated): the bin
//! count is capped by [`MAX_STAT_BINS`] and `bins x tags` by
//! [`MAX_STAT_CELLS`], since the dense accumulator is allocated up front even
//! when there is no history.

use std::sync::Arc;

use banto_tarchive::ArchiveDir;
use banto_tstore::{DataPlace, TsReader, TstoreError};

use crate::archive_decimate::{self, BinnedAcc, Budgets, Fold, STREAM_VALUE_BUDGET};
use crate::decimate::{bin_starts, fetch_accumulated, sum_file_rows};
use crate::error::TsQueryError;
use crate::files::candidate_files;
use crate::plan::{close_plans, file_name, plan_files};
use crate::types::{BinnedStats, StatBin, TagStat};
use crate::units::BinUnits;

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
/// `fold` = [`Fold::Sums`]（全部、[`crate::TsQuery::read_binned_stats`]）か [`Fold::MinMax`]
/// （和を求めない、[`crate::TsQuery::read_binned_min_max`]。`sum`・`avg` は `NaN`）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_binned_stats(
    place: &DataPlace,
    archive: Option<(&Arc<dyn ArchiveDir>, Budgets)>,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
    fold: Fold,
) -> Result<BinnedStats, TsQueryError> {
    debug_assert_ne!(fold, Fold::Envelope, "統計は Sums か MinMax");
    let with_sum = fold == Fold::Sums;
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

    let BinnedAcc {
        starts,
        acc,
        gaps,
        unit_spans,
    } = if tag_keys.is_empty() {
        let starts = bin_starts(from_ms, to_ms, bin_ms)?;
        let acc = vec![Vec::new(); starts.len()];
        BinnedAcc {
            starts,
            acc,
            gaps: Vec::new(),
            unit_spans: Vec::new(),
        }
    } else if let Some((root, budgets)) = archive {
        archive_decimate::read_binned_stats(
            place, root, group_key, tag_keys, from_ms, to_ms, bin_ms, fold, budgets,
        )
        .await?
    } else if with_sum {
        sum_tstore_files(place, group_key, tag_keys, from_ms, to_ms, bin_ms).await?
    } else {
        // 開いた計画を閉じ損ねないよう、区間の数は計画の前に決める。
        let num_bins = bin_starts(from_ms, to_ms, bin_ms)?.len();
        let files = candidate_files(place, from_ms, to_ms)?;
        let plans = plan_files(place, &files, group_key, tag_keys).await?;
        let mut units = BinUnits::new(num_bins, tag_keys.len());
        let result = fetch_accumulated(&plans, tag_keys, from_ms, to_ms, bin_ms, &mut units).await;
        close_plans(plans).await;
        let (starts, acc) = result?;
        let unit_spans = units.finish(&starts, &acc);
        BinnedAcc {
            starts,
            acc,
            gaps: Vec::new(),
            unit_spans,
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
                    slot.map(|(min, max, count, sum)| {
                        let sum = if with_sum { sum.value() } else { f64::NAN };
                        TagStat {
                            min,
                            max,
                            avg: sum / count as f64,
                            sum,
                            count,
                        }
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
        unit_spans,
    })
}

/// The plain (tstore-only) path of [`crate::TsQuery::read_binned_stats`]: every
/// candidate file in order (`(date, seq)`, so in time order; one open at a
/// time, a not yet initialized one skipped as in `read_range`), its raw rows
/// streamed and added in Rust ([`sum_file_rows`], at most
/// [`STREAM_VALUE_BUDGET`] values per file) - the same sums as the second
/// tier's path (module doc).
async fn sum_tstore_files(
    place: &DataPlace,
    group_key: &str,
    tag_keys: &[String],
    from_ms: i64,
    to_ms: i64,
    bin_ms: i64,
) -> Result<BinnedAcc, TsQueryError> {
    let starts = bin_starts(from_ms, to_ms, bin_ms)?;
    let mut acc = vec![vec![None; tag_keys.len()]; starts.len()];
    let mut units = BinUnits::new(starts.len(), tag_keys.len());
    for file in candidate_files(place, from_ms, to_ms)? {
        let reader = match TsReader::open_in(place, &file_name(&file)?).await {
            Ok(reader) => reader,
            Err(TstoreError::Uninitialized(_)) => continue,
            Err(err) => {
                return Err(TsQueryError::IncompatibleFile {
                    path: file.path.clone(),
                    message: err.to_string(),
                })
            }
        };
        let result = sum_file_rows(
            &reader,
            group_key,
            tag_keys,
            (from_ms, to_ms),
            from_ms,
            bin_ms,
            &mut acc,
            STREAM_VALUE_BUDGET,
            &|_| Ok(()),
        )
        .await;
        reader.close().await;
        if let Some((contributed, file_units)) = result? {
            for (bin, tag) in contributed {
                units.observe(bin, tag, file_units.get(tag));
            }
        }
    }
    let unit_spans = units.finish(&starts, &acc);
    Ok(BinnedAcc {
        starts,
        acc,
        gaps: Vec::new(),
        unit_spans,
    })
}
