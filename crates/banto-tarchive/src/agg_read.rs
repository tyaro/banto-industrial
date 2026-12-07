//! 集計の Parquet の読み込みと、読む範囲の前の値の探し方（設計書 §5 の段 2b ③b、#1306）。
//!
//! [`crate::aggregate`] が書いた 1 分・1 時間の集計のファイル（tstore のファイル 1 つ × グループ
//! 1 つ × 種類 1 つ）から、**1 つのタグ**の行を [`AggPiece`] に写し、読む範囲の前の同じタグの最後の
//! 値（[`PrevValue`]）をファイルをさかのぼって探し、[`crate::roll_up`] に渡す。
//!
//! ## タグの見分けと型
//!
//! - ファイルをまたいで同じタグを指すのは**`tag_key`**（メタデータの `columns` の
//!   [`RawColumn::tag_key`]）。tstore の列名（`c1`…）はファイルごとに違ってよい。1 つのファイルの
//!   中で同じ `tag_key` の列が 2 つあるメタデータは断る。タグの列が無いファイルは誤りではなく、
//!   行の無い結果を返す。
//! - 行の型（[`AggPiece::data_type`]）・周期（`period_ms`）・幅（`bucket_ms`）は**そのファイルの
//!   メタデータ**から取る。タグの型が途中で替わっても（型の履歴）、行ごとに書いた時の型が付くので、
//!   積算は合う行にだけ当たる（[`crate::rollup`] の規則 5）。
//!
//! ## 読み込み（[`read_agg_pieces`]）
//!
//! - メタデータ（鍵 [`AGG_METADATA_KEY`]）が無い・JSON が壊れている・形式の版が
//!   [`crate::AGG_FORMAT_VERSION`] でない・種類が 1 分・1 時間の集計でないファイルは断る
//!   （[`AggFileMetadata::from_json`] の検査をそのまま使う）。
//! - 列（`bucket`・`column`・`count`…）が無い・型が違うファイルは [`AggReadError::Schema`]。
//! - 使うのはタグの列の、`bucket` が `[from, to)` に入る行だけ（バッチごとに読んでメモリで絞る。
//!   ファイルは 1 日 × 1 グループなので小さい）。使う行は、`count`・`min`・`max`・`sum`・
//!   最初と最後が NULL でなく、bool の列は `ones`・`transitions`、bool でない列は `rise`・
//!   `falls`・`fall_sum` があり、`bucket` が幅にそろっていなければ [`AggReadError::InvalidRow`]。
//!   件数 0・最初が最後より後などの中身の約束は [`crate::roll_up`] が確かめる。
//!
//! - **幅・範囲・ずらしの相性**: タグの列があるファイルは、求める範囲の始め・終わりがファイルの幅に
//!   そろっていなければ、[`read_rollup`] ではさらに区間の幅がファイルの幅の正の倍数・ずらしが
//!   ファイルの幅にそろっていなければ、行があるかどうかに関係なく [`AggReadError::RangeNotAligned`]
//!   で断る（行を絞る前に確かめる。粗い集計で細かい区間を求めて、行が範囲から外れて空の成功に
//!   なるのを防ぐ）。1 時間の集計で 1 分の区間を求めたら、1 分の集計か生の値へ切り替えるのは
//!   呼ぶ側。タグの列が無いファイルは相性に関係なく行の無い結果。
//!
//! ## 確かめてから全部のタグを読む（[`visit_agg_tags`]、設計書 §12 の読み出し ③b-1）
//!
//! banto-tsquery のトレンドの間引き（2 段目の経路）が、長い期間を 1 分・1 時間の集計から寄せる
//! ための口。[`crate::visit_raw_tags`] と同じ作法で、印の項目（[`ArtifactEntry`]）から読む:
//!
//! - **読む前に確かめる**: 項目の種類が 1 分・1 時間の集計で、ファイルの大きさと SHA-256 が項目と
//!   同じ（ハッシュを数えた同じ記述子を巻き戻して読む）、メタデータの種類・グループの鍵・元が項目と
//!   呼ぶ側の元に合う。ハッシュは**ファイルごとに 1 回**で、求めた全部のタグ（`tag_keys`）の行を
//!   その 1 回の読みで渡す（タグごとに開き直さない）。
//! - 行は `keep_bucket(bucket)` が真のものだけを、`on_row(タグの番号, 行)` で渡す（行を持たない）。
//!   行の検査は [`read_agg_pieces`] と同じ。
//! - **予算**: 渡した行（区間 1 つ × タグ 1 つ）の数が `row_budget` を超えたら、その行を渡す前に
//!   やめて [`AggVisit::OverBudget`]。止める合図は 64 KiB のハッシュの読みとバッチごとに見る
//!   （[`AggVisit::Stopped`]）。
//!
//! ## 前の値（[`last_value_before`]・[`find_prev_value`]）
//!
//! - 1 つのファイルの中では、区間の終わりが `before` 以下（`bucket + bucket_ms ≦ before`）の行の
//!   うち、`last_ptime` が一番大きい行の最後の値と、その列の型。`before` はファイルの幅に
//!   そろっていなければならない（[`AggReadError::Misaligned`]）。そろっていれば、これがちょうど
//!   範囲の前の行で、範囲の中の行（後の区間）は混ざらない。
//! - ファイルをまたいで（前の日へ）さかのぼるのが [`find_prev_value`]。ファイルは印の
//!   [`crate::GroupSpan`] の `ptime` の範囲を付けた [`AggFileRef`] で渡す。`ptime_min ≧ before`
//!   のファイルは開かない。残りを `ptime_max` の大きい順に開き、見つけた値の時刻が次のファイルの
//!   `ptime_max` 以上になったら止める（そのファイルにより後の値は無い）。間の日にタグの値が
//!   無くても、さらに前へ進む。
//! - **さかのぼる上限は呼ぶ側が選ぶ**（`lookback_limit_ms`。`None` なら上限なし）。上限を
//!   与えると、`ptime_max < before − 上限` のファイルは開かず、時刻が `before − 上限` より前の値は
//!   返さない。長い欠測をまたぐカウンタの差は戻った区間へ載せる（オーナー決定 2026-12-06）ので、
//!   上限は必須ではない（何年分も開かないための止め）。
//!
//! ## 呼ぶ側の約束
//!
//! - 読むファイル（`range_files`）と前の値を探すファイル（`prev_files`）は、印と読み分け
//!   （設計書 §6、[`crate::route_sources`]）で呼ぶ側が選ぶ。**時刻の重なる元を両方渡さない**
//!   （重なりは読み分け・補正の集計で先に解く約束。[`crate::roll_up`] は重なりを
//!   [`crate::RollupError::Overlap`] で断る）。同じファイルを 2 回渡すのも重なり。
//! - 前の値を探すファイルは、読むファイルと同じ種類（または幅が `from` をそろえるもの）にする。
//! - [`read_rollup`] は、全部の `range_files` から `[spec.from, spec.to)` の行を読み、
//!   `before = spec.from` の前の値を `prev_files` から探して [`crate::roll_up`] に渡す便利な口。

use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use arrow_array::{
    Array, Float64Array, RecordBatch, StringArray, TimestampMillisecondArray, UInt64Array,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::errors::ParquetError;

use crate::aggregate::{
    bucket_ms_of, bucket_start, is_bool_data_type, AggFileMetadata, AGG_METADATA_KEY,
};
use crate::dir::{ArchiveDir, ArchiveFile};
use crate::manifest::ArtifactEntry;
use crate::raw_parquet::{RawColumn, RawParquetError};
use crate::raw_read::size_and_hash;
use crate::rollup::{roll_up, AggPiece, PrevValue, RolledBucket, RollupError, RollupSpec};
use crate::source::SourceRef;

/// 1 つの集計のファイルから読んだ 1 つのタグの行と、そのファイルのメタデータ。
#[derive(Debug, Clone, PartialEq)]
pub struct AggFileRead {
    /// ファイルのメタデータ（種類・幅・元・グループ・列）。
    pub metadata: AggFileMetadata,
    /// タグの列。ファイルにタグが無ければ `None`（`pieces` も空）。
    pub column: Option<RawColumn>,
    /// 範囲に入る行（ファイルの順 = `bucket` の昇順）。
    pub pieces: Vec<AggPiece>,
}

/// 前の値を探すファイル 1 つ（印の [`crate::GroupSpan`] の `ptime` の範囲を付ける）。
#[derive(Debug, Clone)]
pub struct AggFileRef {
    pub file: ArchiveFile,
    /// グループの `ptime` の最小（含む）。
    pub ptime_min_ms: i64,
    /// グループの `ptime` の最大（含む）。
    pub ptime_max_ms: i64,
}

/// 集計を読めない。
#[derive(Debug, thiserror::Error)]
pub enum AggReadError {
    #[error("{path} を開けません: {source}")]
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
    /// 集計のメタデータの鍵が無い。
    #[error("{path} に集計のメタデータ（{AGG_METADATA_KEY}）がありません")]
    MissingMetadata { path: PathBuf },
    /// メタデータの JSON が壊れている・形式の版が違う・種類が集計でない・列が約束に合わない。
    #[error("{path} の集計のメタデータを扱えません: {reason}")]
    Metadata { path: PathBuf, reason: String },
    /// ファイルの列が無い・型が違う。
    #[error("{path} の集計の列が約束に合いません: {reason}")]
    Schema { path: PathBuf, reason: String },
    /// 使う行が約束に合わない（要る値が NULL、区間が幅にそろわない）。
    #[error("{path} の集計の行（区間 {bucket_ms}）が正しくありません: {reason}")]
    InvalidRow {
        path: PathBuf,
        bucket_ms: i64,
        reason: String,
    },
    /// 前の値を探す時刻がファイルの幅にそろっていない。
    #[error("{path} の幅 {bucket_ms} に、前の値を探す時刻 {before_ms} がそろっていません")]
    Misaligned {
        path: PathBuf,
        bucket_ms: i64,
        before_ms: i64,
    },
    /// 求める範囲・幅・ずらしがファイルの幅にそろっていない（粗い集計では細かい区間を出せない。
    /// 呼ぶ側が細かい集計か生の値へ切り替える）。
    #[error(
        "{path} の幅 {bucket_ms} に、求める範囲 [{from_ms}, {to_ms})・区間の幅 {width_ms}・ずらし {offset_ms} がそろっていません（もっと細かい集計か生の値が要ります）"
    )]
    RangeNotAligned {
        path: PathBuf,
        bucket_ms: i64,
        from_ms: i64,
        to_ms: i64,
        width_ms: i64,
        offset_ms: i64,
    },
    /// 合わせられない（[`crate::roll_up`]）。
    #[error(transparent)]
    Rollup(#[from] RollupError),
    /// 印の項目の大きさが実際のファイルと違う（[`visit_agg_tags`]）。
    #[error("{path} の大きさが印と違います（印 {expected} バイト、実際 {actual} バイト）")]
    SizeMismatch {
        path: PathBuf,
        expected: u64,
        actual: u64,
    },
    /// 印の項目のハッシュが実際のファイルと違う（[`visit_agg_tags`]）。
    #[error("{path} のハッシュが印と違います（印 {expected}、実際 {actual}）")]
    HashMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    /// 印の項目・呼ぶ側の元とメタデータが合わない（種類・グループの鍵・元。[`visit_agg_tags`]）。
    #[error("{path} が印の項目と合いません: {reason}")]
    Mismatch { path: PathBuf, reason: String },
}

/// 開いたファイルのメタデータとタグの列。
struct Opened {
    metadata: AggFileMetadata,
    column: Option<RawColumn>,
    builder: Option<ParquetRecordBatchReaderBuilder<File>>,
}

fn open(at: &ArchiveFile, path: &Path, tag_key: &str) -> Result<Opened, AggReadError> {
    let io_error = |source| AggReadError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = at
        .dir
        .open_read(&at.name)
        .map_err(io_error)?
        .ok_or_else(|| io_error(io::Error::from(io::ErrorKind::NotFound)))?;
    let builder =
        ParquetRecordBatchReaderBuilder::try_new(file).map_err(|source| AggReadError::Parquet {
            path: path.to_path_buf(),
            source,
        })?;
    let json = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .and_then(|kvs| kvs.iter().find(|kv| kv.key == AGG_METADATA_KEY))
        .and_then(|kv| kv.value.clone())
        .ok_or_else(|| AggReadError::MissingMetadata {
            path: path.to_path_buf(),
        })?;
    let metadata_error = |reason: String| AggReadError::Metadata {
        path: path.to_path_buf(),
        reason,
    };
    let metadata = AggFileMetadata::from_json(&json)
        .map_err(|error: RawParquetError| metadata_error(error.to_string()))?;
    // from_json は種類と幅の食い違いを断るので、生の値の種類はここに来ない（念のため確かめる）。
    if bucket_ms_of(metadata.kind) != Some(metadata.bucket_ms) || metadata.bucket_ms <= 0 {
        return Err(metadata_error(format!(
            "種類 {:?} は 1 分・1 時間の集計ではありません",
            metadata.kind
        )));
    }
    let mut matching = metadata.columns.iter().filter(|c| c.tag_key == tag_key);
    let column = matching.next().cloned();
    if matching.next().is_some() {
        return Err(metadata_error(format!(
            "タグ {tag_key} の列が 2 つ以上あります"
        )));
    }
    Ok(Opened {
        builder: column.is_some().then_some(builder),
        metadata,
        column,
    })
}

/// バッチの列を名前で取り、型を確かめる。
fn col<'a, T: 'static>(
    path: &Path,
    batch: &'a RecordBatch,
    name: &str,
) -> Result<&'a T, AggReadError> {
    batch
        .column_by_name(name)
        .and_then(|c| c.as_any().downcast_ref::<T>())
        .ok_or_else(|| AggReadError::Schema {
            path: path.to_path_buf(),
            reason: format!("列 {name} が無いか型が違います"),
        })
}

/// 1 つのバッチの列。
struct Cols<'a> {
    bucket: &'a TimestampMillisecondArray,
    column: &'a StringArray,
    count: &'a UInt64Array,
    min: &'a Float64Array,
    max: &'a Float64Array,
    sum: &'a Float64Array,
    first_ptime: &'a TimestampMillisecondArray,
    first_value: &'a Float64Array,
    last_ptime: &'a TimestampMillisecondArray,
    last_value: &'a Float64Array,
    ones: &'a UInt64Array,
    transitions: &'a UInt64Array,
    rise: &'a Float64Array,
    falls: &'a UInt64Array,
    fall_sum: &'a Float64Array,
}

impl<'a> Cols<'a> {
    fn of(path: &Path, batch: &'a RecordBatch) -> Result<Self, AggReadError> {
        Ok(Self {
            bucket: col(path, batch, "bucket")?,
            column: col(path, batch, "column")?,
            count: col(path, batch, "count")?,
            min: col(path, batch, "min")?,
            max: col(path, batch, "max")?,
            sum: col(path, batch, "sum")?,
            first_ptime: col(path, batch, "first_ptime")?,
            first_value: col(path, batch, "first_value")?,
            last_ptime: col(path, batch, "last_ptime")?,
            last_value: col(path, batch, "last_value")?,
            ones: col(path, batch, "ones")?,
            transitions: col(path, batch, "transitions")?,
            rise: col(path, batch, "rise")?,
            falls: col(path, batch, "falls")?,
            fall_sum: col(path, batch, "fall_sum")?,
        })
    }
}

fn opt<T: arrow_array::ArrowPrimitiveType>(
    a: &arrow_array::PrimitiveArray<T>,
    j: usize,
) -> Option<T::Native> {
    (!a.is_null(j)).then(|| a.value(j))
}

/// 1 行を [`AggPiece`] に写す（モジュール冒頭の「読み込み」の行の検査）。
fn piece_at(
    path: &Path,
    cols: &Cols<'_>,
    j: usize,
    bucket: i64,
    metadata: &AggFileMetadata,
    data_type: &str,
) -> Result<AggPiece, AggReadError> {
    let invalid = |reason: &str| AggReadError::InvalidRow {
        path: path.to_path_buf(),
        bucket_ms: bucket,
        reason: reason.to_string(),
    };
    if bucket_start(bucket, metadata.bucket_ms) != bucket {
        return Err(invalid("区間の頭が幅にそろっていません"));
    }
    fn need<T>(
        v: Option<T>,
        name: &str,
        invalid: &impl Fn(&str) -> AggReadError,
    ) -> Result<T, AggReadError> {
        v.ok_or_else(|| invalid(&format!("{name} が NULL です")))
    }
    let is_bool = is_bool_data_type(data_type);
    let (ones, transitions) = (opt(cols.ones, j), opt(cols.transitions, j));
    let (rise, falls, fall_sum) = (opt(cols.rise, j), opt(cols.falls, j), opt(cols.fall_sum, j));
    if is_bool && (ones.is_none() || transitions.is_none()) {
        return Err(invalid("bool の列に ones・transitions がありません"));
    }
    if !is_bool && (rise.is_none() || falls.is_none() || fall_sum.is_none()) {
        return Err(invalid(
            "bool でない列に rise・falls・fall_sum がありません",
        ));
    }
    Ok(AggPiece {
        bucket_start_ms: bucket,
        bucket_ms: metadata.bucket_ms,
        period_ms: metadata.group.period_ms,
        data_type: data_type.to_string(),
        count: need(opt(cols.count, j), "count", &invalid)?,
        min: need(opt(cols.min, j), "min", &invalid)?,
        max: need(opt(cols.max, j), "max", &invalid)?,
        sum: need(opt(cols.sum, j), "sum", &invalid)?,
        first_ptime_ms: need(opt(cols.first_ptime, j), "first_ptime", &invalid)?,
        first_value: need(opt(cols.first_value, j), "first_value", &invalid)?,
        last_ptime_ms: need(opt(cols.last_ptime, j), "last_ptime", &invalid)?,
        last_value: need(opt(cols.last_value, j), "last_value", &invalid)?,
        ones: if is_bool { ones } else { None },
        transitions: if is_bool { transitions } else { None },
        rise: if is_bool { None } else { rise },
        falls: if is_bool { None } else { falls },
        fall_sum: if is_bool { None } else { fall_sum },
    })
}

/// タグの列の、`keep(bucket, bucket_ms)` が真の行を読む。
fn read_filtered(
    at: &ArchiveFile,
    tag_key: &str,
    check: impl FnOnce(i64) -> Result<(), AggReadError>,
    keep: impl Fn(i64, i64) -> bool,
) -> Result<AggFileRead, AggReadError> {
    let path_buf = at.display_path();
    let path = path_buf.as_path();
    let Opened {
        metadata,
        column,
        builder,
    } = open(at, path, tag_key)?;
    let (Some(column), Some(builder)) = (column, builder) else {
        return Ok(AggFileRead {
            metadata,
            column: None,
            pieces: Vec::new(),
        });
    };
    // タグの列があるファイルだけ、行を絞る前に幅との相性を確かめる。
    check(metadata.bucket_ms)?;
    let reader = builder.build().map_err(|source| AggReadError::Parquet {
        path: path.to_path_buf(),
        source,
    })?;
    let mut pieces = Vec::new();
    for batch in reader {
        let batch = batch.map_err(|source| AggReadError::Arrow {
            path: path.to_path_buf(),
            source,
        })?;
        let cols = Cols::of(path, &batch)?;
        for j in 0..batch.num_rows() {
            if cols.column.is_null(j) || cols.column.value(j) != column.tstore_column {
                continue;
            }
            let Some(bucket) = opt(cols.bucket, j) else {
                return Err(AggReadError::InvalidRow {
                    path: path.to_path_buf(),
                    bucket_ms: i64::MIN,
                    reason: "bucket が NULL です".to_string(),
                });
            };
            if !keep(bucket, metadata.bucket_ms) {
                continue;
            }
            pieces.push(piece_at(
                path,
                &cols,
                j,
                bucket,
                &metadata,
                &column.data_type,
            )?);
        }
    }
    Ok(AggFileRead {
        metadata,
        column: Some(column),
        pieces,
    })
}

/// 1 つの集計のファイルから、タグ `tag_key` の行のうち `bucket` が `[from_ms, to_ms)` に入るものを
/// 読む（モジュール冒頭の「読み込み」）。タグの列が無ければ行の無い結果。
pub fn read_agg_pieces(
    file: &ArchiveFile,
    tag_key: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<AggFileRead, AggReadError> {
    read_agg_pieces_checked(file, tag_key, from_ms, to_ms, None)
}

/// [`read_agg_pieces`] と同じで、`width_offset`（区間の幅・ずらし）があればそれもファイルの幅に
/// そろうことを、行を絞る前に確かめる。
fn read_agg_pieces_checked(
    file: &ArchiveFile,
    tag_key: &str,
    from_ms: i64,
    to_ms: i64,
    width_offset: Option<(i64, i64)>,
) -> Result<AggFileRead, AggReadError> {
    let (width_ms, offset_ms) = width_offset.unwrap_or((0, 0));
    read_filtered(
        file,
        tag_key,
        |bucket_ms| {
            let aligned = bucket_ms > 0
                && from_ms.rem_euclid(bucket_ms) == 0
                && to_ms.rem_euclid(bucket_ms) == 0
                && (width_offset.is_none()
                    || (width_ms > 0
                        && width_ms.rem_euclid(bucket_ms) == 0
                        && offset_ms.rem_euclid(bucket_ms) == 0));
            if aligned {
                Ok(())
            } else {
                Err(AggReadError::RangeNotAligned {
                    path: file.display_path(),
                    bucket_ms,
                    from_ms,
                    to_ms,
                    width_ms,
                    offset_ms,
                })
            }
        },
        |bucket, _| bucket >= from_ms && bucket < to_ms,
    )
}

/// [`visit_agg_tags`] の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum AggVisit {
    /// 残す行を全部渡した（`metadata` は確かめたファイルのメタデータ。列の単位・周期を持つ）。
    Done { metadata: AggFileMetadata },
    /// 渡した行の数が予算を超えたので、途中でやめた。
    OverBudget,
    /// 止める合図が立ったので、途中でやめた（誤りではない）。
    Stopped,
}

/// `entry`（1 分・1 時間の集計の成果物）のファイルを `dir` から、大きさと SHA-256 を確かめてから
/// 読み、`tag_keys` のタグの行のうち `keep_bucket(bucket)` が真のものを `on_row(タグの番号, 行)`
/// で渡す（モジュール冒頭の「確かめてから全部のタグを読む」）。`tag_keys` に同じタグが 2 度あれば
/// 両方の番号で渡す。ファイルに無いタグの行は無い。
#[allow(clippy::too_many_arguments)]
pub fn visit_agg_tags(
    dir: &dyn ArchiveDir,
    source: &SourceRef,
    entry: &ArtifactEntry,
    tag_keys: &[String],
    keep_bucket: &dyn Fn(i64) -> bool,
    row_budget: usize,
    should_stop: &dyn Fn() -> bool,
    on_row: &mut dyn FnMut(usize, &AggPiece),
) -> Result<AggVisit, AggReadError> {
    let path_buf = dir.display_path().join(&entry.path);
    let path = path_buf.as_path();
    let io_error = |source| AggReadError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mismatch = |reason: String| AggReadError::Mismatch {
        path: path.to_path_buf(),
        reason,
    };
    let Some(entry_bucket_ms) = bucket_ms_of(entry.kind) else {
        return Err(mismatch(format!(
            "種類が 1 分・1 時間の集計ではありません（{:?}）",
            entry.kind
        )));
    };

    let mut file = dir
        .open_read(&entry.path)
        .map_err(io_error)?
        .ok_or_else(|| io_error(io::Error::from(io::ErrorKind::NotFound)))?;
    let Some((size, hash)) = size_and_hash(&mut file, should_stop).map_err(io_error)? else {
        return Ok(AggVisit::Stopped);
    };
    if size != entry.size {
        return Err(AggReadError::SizeMismatch {
            path: path.to_path_buf(),
            expected: entry.size,
            actual: size,
        });
    }
    if !hash.eq_ignore_ascii_case(&entry.hash) {
        return Err(AggReadError::HashMismatch {
            path: path.to_path_buf(),
            expected: entry.hash.clone(),
            actual: hash,
        });
    }
    file.seek(SeekFrom::Start(0)).map_err(io_error)?;

    let builder =
        ParquetRecordBatchReaderBuilder::try_new(file).map_err(|source| AggReadError::Parquet {
            path: path.to_path_buf(),
            source,
        })?;
    let json = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .and_then(|kvs| kvs.iter().find(|kv| kv.key == AGG_METADATA_KEY))
        .and_then(|kv| kv.value.clone())
        .ok_or_else(|| AggReadError::MissingMetadata {
            path: path.to_path_buf(),
        })?;
    let metadata = AggFileMetadata::from_json(&json).map_err(|error: RawParquetError| {
        AggReadError::Metadata {
            path: path.to_path_buf(),
            reason: error.to_string(),
        }
    })?;
    if metadata.kind != entry.kind || metadata.bucket_ms != entry_bucket_ms {
        return Err(mismatch(format!(
            "メタデータの種類が印と違います（印 {:?}、ファイル {:?}）",
            entry.kind, metadata.kind
        )));
    }
    if metadata.group.key != entry.group_key {
        return Err(mismatch(format!(
            "グループの鍵が違います（印 {}、ファイル {}）",
            entry.group_key, metadata.group.key
        )));
    }
    if !metadata.source.same_source(source) {
        return Err(mismatch("別の元のファイルです".to_string()));
    }

    // tstore の列名 → (タグの番号, 列)。同じ tag_key の列が 2 つあるメタデータは断る（`open` と同じ）。
    let mut wanted: Vec<(&str, usize, &RawColumn)> = Vec::new();
    for (index, tag_key) in tag_keys.iter().enumerate() {
        let mut matching = metadata.columns.iter().filter(|c| &c.tag_key == tag_key);
        let Some(column) = matching.next() else {
            continue;
        };
        if matching.next().is_some() {
            return Err(AggReadError::Metadata {
                path: path.to_path_buf(),
                reason: format!("タグ {tag_key} の列が 2 つ以上あります"),
            });
        }
        wanted.push((column.tstore_column.as_str(), index, column));
    }
    if wanted.is_empty() {
        return Ok(AggVisit::Done { metadata });
    }

    let reader = builder.build().map_err(|source| AggReadError::Parquet {
        path: path.to_path_buf(),
        source,
    })?;
    let mut handed = 0usize;
    for batch in reader {
        if should_stop() {
            return Ok(AggVisit::Stopped);
        }
        let batch = batch.map_err(|source| AggReadError::Arrow {
            path: path.to_path_buf(),
            source,
        })?;
        let cols = Cols::of(path, &batch)?;
        for j in 0..batch.num_rows() {
            if cols.column.is_null(j) {
                continue;
            }
            let name = cols.column.value(j);
            if !wanted.iter().any(|(column, _, _)| *column == name) {
                continue;
            }
            let Some(bucket) = opt(cols.bucket, j) else {
                return Err(AggReadError::InvalidRow {
                    path: path.to_path_buf(),
                    bucket_ms: i64::MIN,
                    reason: "bucket が NULL です".to_string(),
                });
            };
            if !keep_bucket(bucket) {
                continue;
            }
            for (_, index, column) in wanted.iter().filter(|(c, _, _)| *c == name) {
                handed += 1;
                if handed > row_budget {
                    return Ok(AggVisit::OverBudget);
                }
                let piece = piece_at(path, &cols, j, bucket, &metadata, &column.data_type)?;
                on_row(*index, &piece);
            }
        }
    }
    Ok(AggVisit::Done { metadata })
}

/// 1 つの集計のファイルの、`before_ms` より前に終わる区間の中のタグの最後の値（モジュール冒頭の
/// 「前の値」）。`before_ms` はファイルの幅にそろえる。
pub fn last_value_before(
    file: &ArchiveFile,
    tag_key: &str,
    before_ms: i64,
) -> Result<Option<PrevValue>, AggReadError> {
    let read = read_filtered(
        file,
        tag_key,
        |_| Ok(()),
        |bucket, bucket_ms| bucket.saturating_add(bucket_ms) <= before_ms,
    )?;
    if before_ms.rem_euclid(read.metadata.bucket_ms) != 0 {
        return Err(AggReadError::Misaligned {
            path: file.display_path(),
            bucket_ms: read.metadata.bucket_ms,
            before_ms,
        });
    }
    Ok(read
        .pieces
        .into_iter()
        .filter(|p| p.last_ptime_ms < before_ms)
        .max_by_key(|p| p.last_ptime_ms)
        .map(|p| PrevValue {
            ptime_ms: p.last_ptime_ms,
            value: p.last_value,
            data_type: p.data_type,
        }))
}

/// ファイルをさかのぼって、`before_ms` より前のタグの最後の値を探す（モジュール冒頭の「前の値」）。
/// `lookback_limit_ms` は呼ぶ側が選ぶ上限（`None` なら上限なし）。
pub fn find_prev_value(
    files: &[AggFileRef],
    tag_key: &str,
    before_ms: i64,
    lookback_limit_ms: Option<i64>,
) -> Result<Option<PrevValue>, AggReadError> {
    let floor_ms = lookback_limit_ms.map(|limit| before_ms.saturating_sub(limit.max(0)));
    let mut candidates: Vec<&AggFileRef> = files
        .iter()
        .filter(|f| f.ptime_min_ms < before_ms)
        .collect();
    candidates.sort_by_key(|f| std::cmp::Reverse(f.ptime_max_ms));
    let mut best: Option<PrevValue> = None;
    for file in candidates {
        if floor_ms.is_some_and(|floor| file.ptime_max_ms < floor) {
            break;
        }
        if best
            .as_ref()
            .is_some_and(|b| b.ptime_ms >= file.ptime_max_ms)
        {
            break;
        }
        if let Some(found) = last_value_before(&file.file, tag_key, before_ms)? {
            if floor_ms.is_some_and(|floor| found.ptime_ms < floor) {
                continue;
            }
            if best.as_ref().is_none_or(|b| found.ptime_ms > b.ptime_ms) {
                best = Some(found);
            }
        }
    }
    Ok(best)
}

/// `range_files` から `[spec.from_ms, spec.to_ms)` の行を読み、`spec.from_ms` の前の値を
/// `prev_files` から探して [`crate::roll_up`] で合わせる（モジュール冒頭の「呼ぶ側の約束」）。
pub fn read_rollup(
    range_files: &[ArchiveFile],
    prev_files: &[AggFileRef],
    tag_key: &str,
    spec: &RollupSpec,
    lookback_limit_ms: Option<i64>,
) -> Result<Vec<RolledBucket>, AggReadError> {
    let mut pieces = Vec::new();
    for file in range_files {
        pieces.extend(
            read_agg_pieces_checked(
                file,
                tag_key,
                spec.from_ms,
                spec.to_ms,
                Some((spec.width_ms, spec.offset_ms)),
            )?
            .pieces,
        );
    }
    let prev = find_prev_value(prev_files, tag_key, spec.from_ms, lookback_limit_ms)?;
    Ok(roll_up(&pieces, prev.as_ref(), spec)?)
}

#[cfg(test)]
mod tests;
