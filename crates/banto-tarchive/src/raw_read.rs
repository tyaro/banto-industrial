//! 生の値の Parquet の読み込み（設計書 §12 の段 3 ③b-2、#1306）。
//!
//! [`crate::raw_parquet`] が書いた生の値のファイル 1 つ（tstore のファイル 1 つ × グループ 1 つ）
//! から、指定した時刻の区間に入る行を [`RawRow`] で読む。時刻の重なる組の補正
//! （[`crate::correction`]）で、**tstore のファイルが消えて 2 段目の Parquet だけが残る元**の
//! 行を読むための口。
//!
//! ## 約束
//!
//! - **読む前に確かめる**: 印の項目（[`ArtifactEntry`]）の種類が生の値で、`group_key` がメタデータの
//!   グループの鍵と同じ、メタデータの元が呼ぶ側の元と同じ（[`SourceRef::same_source`]）、形式の版が
//!   [`RAW_FORMAT_VERSION`] であること。**さらにファイルの大きさと SHA-256 が印の項目と同じ**
//!   であること（tstore が消えた後は Parquet が唯一の正なので、壊れた・差し替わった中身から補正を
//!   作らない）。ハッシュを数えた同じファイルの記述子を巻き戻して読むので、確かめた後に名前が
//!   差し替わっても読むのは確かめた中身。
//! - **区間**: `ranges` は昇順で重ならない半開区間 `[start, end)`（補正の 1 時間の桶）。空の区間
//!   （`start >= end`）・昇順でない・重なる列は [`RawReadError::InvalidRanges`]。区間に入る行だけを
//!   `ptime_ms` の昇順で返す。行グループの `ptime` の統計が全部の区間の外なら、その行グループは
//!   読まずに飛ばす（統計が無ければ読む。正しさは行ごとの判定が決める）。
//! - **予算**: 行の塊（Arrow のバッチ）ごとに「残した行数 × 列の数」を足し、`value_budget` を
//!   超えたら読むのをやめて [`RawRead::OverBudget`] を返す（誤りではなく結果の 1 つ。補正の側は
//!   メモリを守るために見送る）。列が 0 個（時刻だけ）のファイルでも行は数える（1 行 = 1 値。
//!   `width.max(1)`）。
//! - **止める合図**: `should_stop` をハッシュの照合（64 KiB の読み込みごと）と Arrow のバッチごとに
//!   見て、立っていたら [`RawRead::Stopped`] を返す（誤りではない。呼ぶ側は止めて捨てる）。
//! - **タグを選ぶ読み**（[`read_raw_tags`]。banto-tsquery の期間の読み出し）: Parquet の射影で時刻と
//!   選んだタグの列だけを読み、`values` を呼ぶ側の `tag_keys` の順に並べる（無いタグは `None`）。
//!   予算は「行 × `tag_keys` の数」。
//! - **1 行ずつ渡す読み**（[`visit_raw_tags`]。banto-tsquery のトレンドの間引き、読み出し ③a）:
//!   [`read_raw_tags`] と同じ行を、行を持たずに呼ぶ側の関数へ 1 行ずつ渡す。予算は渡した値の数。
//! - **見込みの読み**（[`peek_raw_group`]）: 行もハッシュも読まずに、メタデータのグループ（周期・列）
//!   だけを返す。値を読む前に区間の幅を決めるためで、値の読みはハッシュを照合する。
//! - **値**: ファイルの値の列は全部 `Float64`（NULL は欠測 = `None`）。型の名前は
//!   [`RawColumn::data_type`] が持ち、ここでは変換しない。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;

use arrow_array::{Array, Float64Array, RecordBatch, TimestampMillisecondArray};
use arrow_schema::{DataType, TimeUnit};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ProjectionMask;
use parquet::errors::ParquetError;
use parquet::file::statistics::Statistics;
use sha2::{Digest, Sha256};

use crate::dir::ArchiveDir;
use crate::manifest::{ArtifactEntry, ArtifactKind};
use crate::raw_parquet::{
    RawFileMetadata, RawGroup, RawParquetError, RawRow, RAW_FORMAT_VERSION, RAW_METADATA_KEY,
    TIME_COLUMN,
};
use crate::source::SourceRef;

/// 読んだ結果。
#[derive(Debug, Clone, PartialEq)]
pub enum RawRead {
    /// 区間に入る行（`ptime_ms` の昇順。区間に行が無ければ空）。
    Rows { group: RawGroup, rows: Vec<RawRow> },
    /// 残した値（行 × 列）が予算を超えたので、途中でやめた。
    OverBudget,
    /// 止める合図が立ったので、途中でやめた（誤りではない）。
    Stopped,
}

/// 生の値を読めない。
#[derive(Debug, thiserror::Error)]
pub enum RawReadError {
    #[error("{path} を読めません: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} の Parquet を読めません: {source}")]
    Parquet {
        path: PathBuf,
        #[source]
        source: ParquetError,
    },
    #[error("{path} の Arrow のバッチを読めません: {source}")]
    Arrow {
        path: PathBuf,
        #[source]
        source: arrow_schema::ArrowError,
    },
    /// 印の項目の大きさが実際のファイルと違う。
    #[error("{path} の大きさが印と違います（印 {expected} バイト、実際 {actual} バイト）")]
    SizeMismatch {
        path: PathBuf,
        expected: u64,
        actual: u64,
    },
    /// 印の項目のハッシュが実際のファイルと違う。
    #[error("{path} のハッシュが印と違います（印 {expected}、実際 {actual}）")]
    HashMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    /// 生の値のメタデータの鍵が無い。
    #[error("{path} に生の値のメタデータ（{RAW_METADATA_KEY}）がありません")]
    MissingMetadata { path: PathBuf },
    /// メタデータの JSON が壊れている・形式の版が違う。
    #[error("{path} の生の値のメタデータを扱えません: {reason}")]
    Metadata { path: PathBuf, reason: String },
    /// 印の項目・呼ぶ側の元とメタデータが合わない（種類・グループの鍵・元）。
    #[error("{path} が印の項目と合いません: {reason}")]
    Mismatch { path: PathBuf, reason: String },
    /// 列の名前・型がメタデータと合わない。
    #[error("{path} の列がメタデータと合いません: {reason}")]
    Schema { path: PathBuf, reason: String },
    /// `ranges` が昇順で重ならない空でない半開区間でない。
    #[error("区間が昇順で重ならない空でない半開区間ではありません: {reason}")]
    InvalidRanges { reason: String },
}

/// `entry`（生の値の成果物）のファイルを `dir` から読み、`ranges` に入る行を返す
/// （モジュール冒頭の約束）。`value_budget` は残す値（行 × 列）の上限。`should_stop` は
/// ハッシュの 64 KiB の読み込みごととバッチごとに見て、立っていたら [`RawRead::Stopped`]。
pub fn read_raw_rows(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    ranges: &[(i64, i64)],
    value_budget: usize,
    should_stop: &dyn Fn() -> bool,
) -> Result<RawRead, RawReadError> {
    read_rows(dir, source, entry, ranges, None, value_budget, should_stop)
}

/// [`read_raw_rows`] の、タグ（`tag_key`）を選んで読む版（banto-tsquery の期間の読み出し、
/// 設計書 §12 の読み出し ①）。確かめ・区間・止める合図の約束は同じ。
///
/// 返す行の `values` は `tag_keys` の順で、ファイルの列に無いタグは `None`（同じ `tag_key` の列が
/// 2 つあれば最初の列）。Parquet からは時刻とファイルにあるタグの列だけを読む。返す
/// [`RawRead::Rows`] の `group` はファイルの全部の列を持つ（行の `values` の順とは違う）。
/// 予算は「残した行数 × `tag_keys` の数（0 個なら 1）」で数える。
pub fn read_raw_tags(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    ranges: &[(i64, i64)],
    tag_keys: &[String],
    value_budget: usize,
    should_stop: &dyn Fn() -> bool,
) -> Result<RawRead, RawReadError> {
    read_rows(
        dir,
        source,
        entry,
        ranges,
        Some(tag_keys),
        value_budget,
        should_stop,
    )
}

/// [`read_raw_tags`] の、行を持たずに 1 行ずつ渡す版（banto-tsquery のトレンドの間引き、
/// 設計書 §12 の読み出し ③a）。確かめ・区間・止める合図の約束は同じ。
///
/// 区間に入る行ごとに `on_row(ptime_ms, values)` を `ptime_ms` の昇順で呼ぶ（`values` は
/// `tag_keys` の順、無いタグは `None`。呼び出しの間だけ有効な借り）。予算は**渡した**値の数
/// （行 × `tag_keys` の数、0 個なら 1）で数え、超えたらその塊を渡す前にやめて
/// [`RawVisit::OverBudget`]（行を持たないので、メモリではなく読む手間の上限）。
#[allow(clippy::too_many_arguments)]
pub fn visit_raw_tags(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    ranges: &[(i64, i64)],
    tag_keys: &[String],
    value_budget: usize,
    should_stop: &dyn Fn() -> bool,
    on_row: &mut dyn FnMut(i64, &[Option<f64>]),
) -> Result<RawVisit, RawReadError> {
    visit_rows(
        dir,
        source,
        entry,
        ranges,
        Some(tag_keys),
        value_budget,
        should_stop,
        on_row,
    )
}

/// [`visit_raw_tags`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum RawVisit {
    /// 区間に入る行を全部渡した（`group` はファイルの全部の列を持つ）。
    Done { group: RawGroup },
    /// 渡した値（行 × 列）が予算を超えたので、途中でやめた。
    OverBudget,
    /// 止める合図が立ったので、途中でやめた（誤りではない）。
    Stopped,
}

/// 成果物のメタデータのグループ（周期・列）だけを、行もハッシュも読まずに返す
/// （banto-tsquery の間引きが、読む前に区間の幅を周期で下げ止めるため。設計書 §12 の読み出し ③a）。
///
/// 確かめるのは種類・大きさ・メタデータ（形式の版・グループの鍵・元・列）まで。**ハッシュは
/// 数えない**ので、返した値は「読む前の見込み」。値を読むときは [`visit_raw_tags`] 等が
/// ハッシュを照合し、そこで返る `group` と見込みが違えば呼ぶ側が断ること。
pub fn peek_raw_group(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
) -> Result<RawGroup, RawReadError> {
    match open_checked(dir, source, entry, None)? {
        Some((_, group)) => Ok(group),
        None => unreachable!("ハッシュを数えないので止まらない"),
    }
}

/// [`read_raw_rows`]（`tag_keys` が `None`: 全部の列をファイルの順で）と [`read_raw_tags`] の本体。
fn read_rows(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    ranges: &[(i64, i64)],
    tag_keys: Option<&[String]>,
    value_budget: usize,
    should_stop: &dyn Fn() -> bool,
) -> Result<RawRead, RawReadError> {
    let mut rows = Vec::new();
    let visit = visit_rows(
        dir,
        source,
        entry,
        ranges,
        tag_keys,
        value_budget,
        should_stop,
        &mut |ptime_ms, values| {
            rows.push(RawRow {
                ptime_ms,
                values: values.to_vec(),
            })
        },
    )?;
    Ok(match visit {
        RawVisit::Done { group } => RawRead::Rows { group, rows },
        RawVisit::OverBudget => RawRead::OverBudget,
        RawVisit::Stopped => RawRead::Stopped,
    })
}

/// 開いて、項目・大きさ・（`should_stop` があれば）ハッシュ・メタデータ・列を確かめる。
/// ハッシュを数えている間に止める合図が立てば `None`。
#[allow(clippy::type_complexity)]
fn open_checked(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    should_stop: Option<&dyn Fn() -> bool>,
) -> Result<Option<(ParquetRecordBatchReaderBuilder<File>, RawGroup)>, RawReadError> {
    let path = dir.display_path().join(&entry.path);
    let io_error = |source| RawReadError::Io {
        path: path.clone(),
        source,
    };
    if entry.kind != ArtifactKind::Raw {
        return Err(RawReadError::Mismatch {
            path,
            reason: format!("種類が生の値ではありません（{:?}）", entry.kind),
        });
    }

    let mut file = dir
        .open_read(&entry.path)
        .map_err(io_error)?
        .ok_or_else(|| io_error(io::Error::from(io::ErrorKind::NotFound)))?;
    match should_stop {
        // 大きさとハッシュ（同じ記述子を巻き戻して読む）。
        Some(should_stop) => {
            let Some((size, hash)) = size_and_hash(&mut file, should_stop).map_err(io_error)?
            else {
                return Ok(None);
            };
            if size != entry.size {
                return Err(RawReadError::SizeMismatch {
                    path,
                    expected: entry.size,
                    actual: size,
                });
            }
            if !hash.eq_ignore_ascii_case(&entry.hash) {
                return Err(RawReadError::HashMismatch {
                    path,
                    expected: entry.hash.clone(),
                    actual: hash,
                });
            }
            file.seek(SeekFrom::Start(0)).map_err(io_error)?;
        }
        // 大きさだけ（見込みのためのメタデータの読み）。
        None => {
            let size = file.metadata().map_err(io_error)?.len();
            if size != entry.size {
                return Err(RawReadError::SizeMismatch {
                    path,
                    expected: entry.size,
                    actual: size,
                });
            }
        }
    }

    let builder =
        ParquetRecordBatchReaderBuilder::try_new(file).map_err(|source| RawReadError::Parquet {
            path: path.clone(),
            source,
        })?;
    let json = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .and_then(|kvs| kvs.iter().find(|kv| kv.key == RAW_METADATA_KEY))
        .and_then(|kv| kv.value.clone())
        .ok_or_else(|| RawReadError::MissingMetadata { path: path.clone() })?;
    let meta = RawFileMetadata::from_json(&json).map_err(|error: RawParquetError| {
        RawReadError::Metadata {
            path: path.clone(),
            reason: error.to_string(),
        }
    })?;
    let mismatch = |reason: String| RawReadError::Mismatch {
        path: path.clone(),
        reason,
    };
    if meta.format_version != RAW_FORMAT_VERSION {
        return Err(mismatch(format!(
            "形式の版 {} は扱えません",
            meta.format_version
        )));
    }
    if meta.kind != ArtifactKind::Raw {
        return Err(mismatch(format!(
            "メタデータの種類が生の値ではありません（{:?}）",
            meta.kind
        )));
    }
    if meta.group.key != entry.group_key {
        return Err(mismatch(format!(
            "グループの鍵が違います（印 {}、ファイル {}）",
            entry.group_key, meta.group.key
        )));
    }
    if !meta.source.same_source(source) {
        return Err(mismatch("別の元のファイルです".to_string()));
    }
    if meta.time_column != TIME_COLUMN {
        return Err(mismatch(format!(
            "時刻の列の名前が {TIME_COLUMN} ではありません（{}）",
            meta.time_column
        )));
    }

    // 列の名前と型。
    let schema_error = |reason: String| RawReadError::Schema {
        path: path.clone(),
        reason,
    };
    let schema = builder.schema().clone();
    let fields = schema.fields();
    if fields.len() != meta.columns.len() + 1 {
        return Err(schema_error(format!(
            "列が {} 個です（メタデータは時刻と {} 個）",
            fields.len(),
            meta.columns.len()
        )));
    }
    if fields[0].name() != TIME_COLUMN
        || fields[0].data_type() != &DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()))
    {
        return Err(schema_error(
            "最初の列が UTC のミリ秒の時刻 ptime ではありません".to_string(),
        ));
    }
    for (field, column) in fields[1..].iter().zip(&meta.columns) {
        if field.name() != &column.name || field.data_type() != &DataType::Float64 {
            return Err(schema_error(format!(
                "列 {} が Float64 の {} ではありません",
                field.name(),
                column.name
            )));
        }
    }

    let group = RawGroup {
        key: meta.group.key.clone(),
        name: meta.group.name.clone(),
        period_ms: meta.group.period_ms,
        table_index: meta.group.table_index,
        columns: meta.columns.iter().map(|c| c.column.clone()).collect(),
    };
    Ok(Some((builder, group)))
}

/// [`read_rows`] と [`visit_raw_tags`] の本体: 確かめてから、区間に入る行を `on_row` へ渡す。
#[allow(clippy::too_many_arguments)]
fn visit_rows(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    ranges: &[(i64, i64)],
    tag_keys: Option<&[String]>,
    value_budget: usize,
    should_stop: &dyn Fn() -> bool,
    on_row: &mut dyn FnMut(i64, &[Option<f64>]),
) -> Result<RawVisit, RawReadError> {
    check_ranges(ranges)?;
    let path = dir.display_path().join(&entry.path);
    let schema_error = |reason: String| RawReadError::Schema {
        path: path.clone(),
        reason,
    };
    let Some((builder, group)) = open_checked(dir, source, entry, Some(should_stop))? else {
        return Ok(RawVisit::Stopped);
    };
    // 読む列（ファイルの列の添字の昇順。Parquet の射影は列をファイルの順で返す）と、返す
    // `values` の各位置がその何番目か。
    let (projected, slots): (Vec<usize>, Vec<Option<usize>>) = match tag_keys {
        None => (
            (0..group.columns.len()).collect(),
            (0..group.columns.len()).map(Some).collect(),
        ),
        Some(tag_keys) => {
            let wanted: Vec<Option<usize>> = tag_keys
                .iter()
                .map(|key| group.columns.iter().position(|c| &c.tag_key == key))
                .collect();
            let mut projected: Vec<usize> = wanted.iter().flatten().copied().collect();
            projected.sort_unstable();
            projected.dedup();
            let slots = wanted
                .iter()
                .map(|w| w.and_then(|c| projected.binary_search(&c).ok()))
                .collect();
            (projected, slots)
        }
    };
    let width = projected.len();

    // 統計で全部の区間の外の行グループを飛ばす。
    let selected: Vec<usize> = builder
        .metadata()
        .row_groups()
        .iter()
        .enumerate()
        .filter(|(_, rg)| {
            let stats = (rg.num_columns() > 0)
                .then(|| rg.column(0).statistics())
                .flatten();
            match stats {
                Some(Statistics::Int64(s)) => match (s.min_opt(), s.max_opt()) {
                    (Some(&min), Some(&max)) => ranges.iter().any(|&(a, b)| min < b && max >= a),
                    _ => true,
                },
                _ => true,
            }
        })
        .map(|(i, _)| i)
        .collect();
    if selected.is_empty() {
        return Ok(RawVisit::Done { group });
    }
    let builder = match tag_keys {
        None => builder,
        Some(_) => {
            let mask = ProjectionMask::roots(
                builder.parquet_schema(),
                std::iter::once(0).chain(projected.iter().map(|c| c + 1)),
            );
            builder.with_projection(mask)
        }
    };
    let reader = builder
        .with_row_groups(selected)
        .build()
        .map_err(|source| RawReadError::Parquet {
            path: path.clone(),
            source,
        })?;

    let mut values_used = 0usize;
    let mut values: Vec<Option<f64>> = Vec::with_capacity(slots.len());
    for batch in reader {
        if should_stop() {
            return Ok(RawVisit::Stopped);
        }
        let batch = batch.map_err(|source| RawReadError::Arrow {
            path: path.clone(),
            source,
        })?;
        let times = batch
            .column(0)
            .as_any()
            .downcast_ref::<TimestampMillisecondArray>()
            .ok_or_else(|| schema_error("ptime を読めません".to_string()))?;
        let value_columns = float_columns(&batch, width)
            .ok_or_else(|| schema_error("値の列を Float64 として読めません".to_string()))?;
        let kept: Vec<usize> = (0..batch.num_rows())
            .filter(|&i| in_ranges(ranges, times.value(i)))
            .collect();
        values_used = values_used.saturating_add(kept.len().saturating_mul(slots.len().max(1)));
        if values_used > value_budget {
            return Ok(RawVisit::OverBudget);
        }
        for i in kept {
            values.clear();
            values.extend(slots.iter().map(|slot| {
                slot.and_then(|j| {
                    let c = value_columns[j];
                    (!c.is_null(i)).then(|| c.value(i))
                })
            }));
            on_row(times.value(i), &values);
        }
    }
    Ok(RawVisit::Done { group })
}

fn float_columns(batch: &RecordBatch, width: usize) -> Option<Vec<&Float64Array>> {
    (0..width)
        .map(|c| batch.column(c + 1).as_any().downcast_ref::<Float64Array>())
        .collect()
}

fn check_ranges(ranges: &[(i64, i64)]) -> Result<(), RawReadError> {
    let invalid = |reason: String| RawReadError::InvalidRanges { reason };
    let mut previous_end: Option<i64> = None;
    for &(start, end) in ranges {
        if start >= end {
            return Err(invalid(format!("[{start}, {end}) が空です")));
        }
        if previous_end.is_some_and(|p| start < p) {
            return Err(invalid(format!(
                "[{start}, {end}) が前の区間と重なる・前にあります"
            )));
        }
        previous_end = Some(end);
    }
    Ok(())
}

/// `t` が区間のどれかに入るか（`ranges` は昇順で重ならない）。
fn in_ranges(ranges: &[(i64, i64)], t: i64) -> bool {
    let i = ranges.partition_point(|&(_, end)| end <= t);
    ranges.get(i).is_some_and(|&(start, _)| start <= t)
}

/// 大きさとハッシュ。止める合図が立ったら `None`（集計の読み [`crate::visit_agg_tags`] も使う）。
pub(crate) fn size_and_hash(
    file: &mut File,
    should_stop: &dyn Fn() -> bool,
) -> io::Result<Option<(u64, String)>> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        if should_stop() {
            return Ok(None);
        }
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buf[..read]);
    }
    Ok(Some((size, hex::encode(hasher.finalize()))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dir::PathDir;
    use crate::manifest::testing::source;
    use crate::raw_parquet::{RawColumn, RawParquetWriter, BATCH_ROWS};
    use std::fs;
    use std::path::Path;

    fn column(i: usize, name: &str, data_type: &str) -> RawColumn {
        RawColumn {
            tstore_column: format!("c{i}"),
            tag_key: format!("tag-{i}"),
            tag_name: name.to_string(),
            data_type: data_type.to_string(),
            unit: (i % 2 == 1).then(|| "℃".to_string()),
            decimals: 1,
        }
    }

    fn group() -> RawGroup {
        let types = ["f64", "f32", "i16", "u32", "bool", "i64"];
        RawGroup {
            key: "fast".into(),
            name: "速い".into(),
            period_ms: 1000,
            table_index: 1,
            columns: types
                .iter()
                .enumerate()
                .map(|(i, t)| column(i + 1, &format!("タグ{i}"), t))
                .collect(),
        }
    }

    fn src() -> SourceRef {
        source("20261205-001.sqlite3", Some("0123456789abcdef"), 1_000)
    }

    fn rows(n: usize) -> Vec<RawRow> {
        (0..n)
            .map(|i| RawRow {
                ptime_ms: 1_000_000 + i as i64 * 1000,
                values: vec![
                    Some(i as f64 * 0.25),
                    (i % 3 != 0).then_some(i as f64),
                    Some(-(i as f64)),
                    None,
                    Some((i % 2) as f64),
                    Some(1.0e15 + i as f64),
                ],
            })
            .collect()
    }

    /// 書いて、印の項目を作る。
    fn write(dir: &Path, rows: &[RawRow]) -> ArtifactEntry {
        let src = src();
        let g = group();
        let name = "raw.parquet";
        let file = PathDir::file(&dir.join(name)).unwrap();
        let mut writer = RawParquetWriter::create(&file.dir, &file.name, &src, &g).unwrap();
        writer.write_rows(rows).unwrap();
        let written = writer.finish().unwrap();
        let mut entry = written.entry(&src, 1, &g);
        entry.path = name.to_string();
        entry
    }

    fn rows_of(read: RawRead) -> (RawGroup, Vec<RawRow>) {
        match read {
            RawRead::Rows { group, rows } => (group, rows),
            RawRead::OverBudget => panic!("予算を超えた"),
            RawRead::Stopped => panic!("止まった"),
        }
    }

    #[test]
    fn round_trips_all_types_and_nulls() {
        let tmp = tempfile::tempdir().unwrap();
        let all = rows(BATCH_ROWS + 10);
        let entry = write(tmp.path(), &all);
        let dir = PathDir::new(tmp.path());
        let read = read_raw_rows(
            &dir,
            &src(),
            &entry,
            &[(i64::MIN, i64::MAX)],
            usize::MAX,
            &|| false,
        )
        .unwrap();
        let (got_group, got_rows) = rows_of(read);
        assert_eq!(got_group, group());
        assert_eq!(got_rows, all);
    }

    #[test]
    fn range_start_is_inclusive_end_is_exclusive_and_gaps_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let all = rows(20);
        let entry = write(tmp.path(), &all);
        let dir = PathDir::new(tmp.path());
        let t = |i: i64| 1_000_000 + i * 1000;
        // [t(2), t(5)) と [t(10), t(12)): 3,4 と 2 行。間の 5〜9 は落ちる。
        let read = read_raw_rows(
            &dir,
            &src(),
            &entry,
            &[(t(2), t(5)), (t(10), t(12))],
            usize::MAX,
            &|| false,
        )
        .unwrap();
        let (_, got) = rows_of(read);
        let times: Vec<i64> = got.iter().map(|r| r.ptime_ms).collect();
        assert_eq!(times, [t(2), t(3), t(4), t(10), t(11)]);
        assert_eq!(got[0], all[2]);
        // 全部の区間の外は空。
        let read = read_raw_rows(&dir, &src(), &entry, &[(0, 10)], usize::MAX, &|| false).unwrap();
        assert!(rows_of(read).1.is_empty());
    }

    #[test]
    fn invalid_ranges_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(3));
        let dir = PathDir::new(tmp.path());
        for bad in [
            vec![(5, 5)],
            vec![(6, 5)],
            vec![(0, 10), (5, 20)],
            vec![(10, 20), (0, 5)],
        ] {
            let err = read_raw_rows(&dir, &src(), &entry, &bad, usize::MAX, &|| false).unwrap_err();
            assert!(matches!(err, RawReadError::InvalidRanges { .. }), "{bad:?}");
        }
    }

    #[test]
    fn size_hash_source_group_and_kind_mismatches_are_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(5));
        let dir = PathDir::new(tmp.path());
        let all = [(i64::MIN, i64::MAX)];
        let run = |source: &SourceRef, entry: &ArtifactEntry| {
            read_raw_rows(&dir, source, entry, &all, usize::MAX, &|| false).unwrap_err()
        };

        let mut bad = entry.clone();
        bad.size += 1;
        assert!(matches!(
            run(&src(), &bad),
            RawReadError::SizeMismatch { .. }
        ));

        let mut bad = entry.clone();
        bad.hash = "0".repeat(64);
        assert!(matches!(
            run(&src(), &bad),
            RawReadError::HashMismatch { .. }
        ));

        let other = source("20261206-001.sqlite3", Some("0123456789abcdef"), 1_000);
        assert!(matches!(run(&other, &entry), RawReadError::Mismatch { .. }));

        let mut bad = entry.clone();
        bad.group_key = "slow".into();
        assert!(matches!(run(&src(), &bad), RawReadError::Mismatch { .. }));

        let mut bad = entry.clone();
        bad.kind = ArtifactKind::Agg1m;
        assert!(matches!(run(&src(), &bad), RawReadError::Mismatch { .. }));
    }

    #[test]
    fn a_corrupted_file_is_rejected_by_the_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(5));
        let path = tmp.path().join(&entry.path);
        let mut bytes = fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xff;
        fs::write(&path, bytes).unwrap();
        let dir = PathDir::new(tmp.path());
        let err = read_raw_rows(
            &dir,
            &src(),
            &entry,
            &[(i64::MIN, i64::MAX)],
            usize::MAX,
            &|| false,
        )
        .unwrap_err();
        assert!(matches!(err, RawReadError::HashMismatch { .. }));
    }

    #[test]
    fn a_missing_file_is_an_io_error() {
        let tmp = tempfile::tempdir().unwrap();
        let mut entry = write(tmp.path(), &rows(2));
        entry.path = "nothing.parquet".into();
        let dir = PathDir::new(tmp.path());
        let err = read_raw_rows(
            &dir,
            &src(),
            &entry,
            &[(i64::MIN, i64::MAX)],
            usize::MAX,
            &|| false,
        )
        .unwrap_err();
        assert!(matches!(err, RawReadError::Io { .. }));
    }

    #[test]
    fn value_budget_stops_the_read() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(10));
        let dir = PathDir::new(tmp.path());
        let all = [(i64::MIN, i64::MAX)];
        // 10 行 × 6 列 = 60 値。
        let over = read_raw_rows(&dir, &src(), &entry, &all, 59, &|| false).unwrap();
        assert_eq!(over, RawRead::OverBudget);
        let exact = read_raw_rows(&dir, &src(), &entry, &all, 60, &|| false).unwrap();
        assert_eq!(rows_of(exact).1.len(), 10);
        // 残した行だけを数える: 区間で 2 行に絞れば 12 値で足りる。
        let t = |i: i64| 1_000_000 + i * 1000;
        let few = read_raw_rows(&dir, &src(), &entry, &[(t(0), t(2))], 12, &|| false).unwrap();
        assert_eq!(rows_of(few).1.len(), 2);
    }

    #[test]
    fn a_file_without_value_columns_still_counts_rows_against_the_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let src = src();
        let mut g = group();
        g.columns.clear();
        let name = "empty-cols.parquet";
        let file = PathDir::file(&tmp.path().join(name)).unwrap();
        let mut writer = RawParquetWriter::create(&file.dir, &file.name, &src, &g).unwrap();
        writer
            .write_rows(&[
                RawRow {
                    ptime_ms: 1_000_000,
                    values: vec![],
                },
                RawRow {
                    ptime_ms: 1_001_000,
                    values: vec![],
                },
            ])
            .unwrap();
        let written = writer.finish().unwrap();
        let mut entry = written.entry(&src, 1, &g);
        entry.path = name.to_string();
        let dir = PathDir::new(tmp.path());
        let all = [(i64::MIN, i64::MAX)];
        let over = read_raw_rows(&dir, &src, &entry, &all, 1, &|| false).unwrap();
        assert_eq!(over, RawRead::OverBudget);
        let ok = read_raw_rows(&dir, &src, &entry, &all, 2, &|| false).unwrap();
        assert_eq!(rows_of(ok).1.len(), 2);
    }

    #[test]
    fn the_stop_signal_ends_the_read_early() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(10));
        let dir = PathDir::new(tmp.path());
        let all = [(i64::MIN, i64::MAX)];
        let first = read_raw_rows(&dir, &src(), &entry, &all, usize::MAX, &|| true).unwrap();
        assert_eq!(first, RawRead::Stopped);
        // 数回目に立つ（2 回目 = ハッシュの読み込み、3 回目 = 最初のバッチの前）。
        for stop_at in [2, 3] {
            let calls = std::cell::Cell::new(0);
            let stop = || {
                calls.set(calls.get() + 1);
                calls.get() >= stop_at
            };
            let read = read_raw_rows(&dir, &src(), &entry, &all, usize::MAX, &stop).unwrap();
            assert_eq!(read, RawRead::Stopped, "stop_at={stop_at}");
        }
    }

    #[test]
    fn read_raw_tags_picks_and_orders_the_requested_tags_only() {
        let tmp = tempfile::tempdir().unwrap();
        let all_rows = rows(BATCH_ROWS + 10);
        let entry = write(tmp.path(), &all_rows);
        let dir = PathDir::new(tmp.path());
        // tag-5 → tag-1、無いタグ、同じタグを 2 度。
        let wanted: Vec<String> = ["tag-5", "nope", "tag-1", "tag-5"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let read = read_raw_tags(
            &dir,
            &src(),
            &entry,
            &[(i64::MIN, i64::MAX)],
            &wanted,
            usize::MAX,
            &|| false,
        )
        .unwrap();
        let (got_group, got_rows) = rows_of(read);
        assert_eq!(got_group, group(), "group はファイルの全部の列");
        let expected: Vec<RawRow> = all_rows
            .iter()
            .map(|r| RawRow {
                ptime_ms: r.ptime_ms,
                values: vec![r.values[4], None, r.values[0], r.values[4]],
            })
            .collect();
        assert_eq!(got_rows, expected);

        // タグを 1 つも選ばなくても時刻は読む（values は空）。
        let none = read_raw_tags(
            &dir,
            &src(),
            &entry,
            &[(i64::MIN, i64::MAX)],
            &[],
            usize::MAX,
            &|| false,
        )
        .unwrap();
        let (_, none_rows) = rows_of(none);
        assert_eq!(none_rows.len(), all_rows.len());
        assert!(none_rows.iter().all(|r| r.values.is_empty()));
    }

    #[test]
    fn read_raw_tags_counts_the_budget_by_the_requested_tags() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(10));
        let dir = PathDir::new(tmp.path());
        let all = [(i64::MIN, i64::MAX)];
        let two: Vec<String> = vec!["tag-1".into(), "tag-2".into()];
        // 10 行 × 2 タグ = 20 値（ファイルの 6 列ではない）。
        let over = read_raw_tags(&dir, &src(), &entry, &all, &two, 19, &|| false).unwrap();
        assert_eq!(over, RawRead::OverBudget);
        let exact = read_raw_tags(&dir, &src(), &entry, &all, &two, 20, &|| false).unwrap();
        assert_eq!(rows_of(exact).1.len(), 10);
        // 選んだタグの読みでも、壊れた中身はハッシュで断る。
        let mut bytes = fs::read(tmp.path().join(&entry.path)).unwrap();
        let last = bytes.len() - 20;
        bytes[last] ^= 0xff;
        fs::write(tmp.path().join(&entry.path), &bytes).unwrap();
        let err =
            read_raw_tags(&dir, &src(), &entry, &all, &two, usize::MAX, &|| false).unwrap_err();
        assert!(matches!(err, RawReadError::HashMismatch { .. }), "{err}");
    }

    /// 1 行ずつ渡す読みは、選んだタグの読みと同じ行を同じ順で渡し、予算は渡した値で数える。
    #[test]
    fn visit_raw_tags_hands_the_same_rows_one_by_one() {
        let tmp = tempfile::tempdir().unwrap();
        let all_rows = rows(BATCH_ROWS + 10);
        let entry = write(tmp.path(), &all_rows);
        let dir = PathDir::new(tmp.path());
        let wanted: Vec<String> = vec!["tag-5".into(), "nope".into(), "tag-1".into()];
        let ranges = [(1_002_000, 1_010_000), (1_020_000, i64::MAX)];
        let read = read_raw_tags(&dir, &src(), &entry, &ranges, &wanted, usize::MAX, &|| {
            false
        })
        .unwrap();
        let (_, expected) = rows_of(read);
        let mut got = Vec::new();
        let visit = visit_raw_tags(
            &dir,
            &src(),
            &entry,
            &ranges,
            &wanted,
            usize::MAX,
            &|| false,
            &mut |ptime_ms, values| {
                got.push(RawRow {
                    ptime_ms,
                    values: values.to_vec(),
                })
            },
        )
        .unwrap();
        assert_eq!(visit, RawVisit::Done { group: group() });
        assert_eq!(got, expected);

        // 10 行 × 3 タグ = 30 値。
        let few = rows(10);
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &few);
        let dir = PathDir::new(tmp.path());
        let all = [(i64::MIN, i64::MAX)];
        let mut count = 0;
        let over = visit_raw_tags(
            &dir,
            &src(),
            &entry,
            &all,
            &wanted,
            29,
            &|| false,
            &mut |_, _| count += 1,
        )
        .unwrap();
        assert_eq!((over, count), (RawVisit::OverBudget, 0));
        let exact = visit_raw_tags(
            &dir,
            &src(),
            &entry,
            &all,
            &wanted,
            30,
            &|| false,
            &mut |_, _| count += 1,
        )
        .unwrap();
        assert_eq!((exact, count), (RawVisit::Done { group: group() }, 10));
        let stopped = visit_raw_tags(
            &dir,
            &src(),
            &entry,
            &all,
            &wanted,
            30,
            &|| true,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(stopped, RawVisit::Stopped);
    }

    /// 見込みの読みはハッシュを数えない（同じ大きさで壊れた中身でもメタデータは読める）が、
    /// 大きさ・元・種類は確かめる。値の読みは同じ壊れをハッシュで断る。
    #[test]
    fn peek_raw_group_reads_the_metadata_without_the_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let entry = write(tmp.path(), &rows(10));
        let dir = PathDir::new(tmp.path());
        assert_eq!(peek_raw_group(&dir, &src(), &entry).unwrap(), group());

        let mut bad = entry.clone();
        bad.size += 1;
        let err = peek_raw_group(&dir, &src(), &bad).unwrap_err();
        assert!(matches!(err, RawReadError::SizeMismatch { .. }), "{err}");
        let other = source("20261206-001.sqlite3", Some("0123456789abcdef"), 1_000);
        let err = peek_raw_group(&dir, &other, &entry).unwrap_err();
        assert!(matches!(err, RawReadError::Mismatch { .. }), "{err}");
        let mut bad = entry.clone();
        bad.kind = ArtifactKind::Agg1m;
        let err = peek_raw_group(&dir, &src(), &bad).unwrap_err();
        assert!(matches!(err, RawReadError::Mismatch { .. }), "{err}");

        let mut bad = entry.clone();
        bad.hash = "0".repeat(64);
        assert_eq!(peek_raw_group(&dir, &src(), &bad).unwrap(), group());
        let err = visit_raw_tags(
            &dir,
            &src(),
            &bad,
            &[(i64::MIN, i64::MAX)],
            &[],
            usize::MAX,
            &|| false,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(err, RawReadError::HashMismatch { .. }), "{err}");
    }
}
