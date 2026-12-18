//! 生の値の Parquet の書き出しと、成果物・古い元のハッシュの作り方（設計書 §4.2・§4.3）。
//!
//! 呼ぶ側（締める処理）が tstore のファイルの 1 つのグループ（表 `samples_<n>`）の行を
//! `ptime` の昇順で読み、[`RawParquetWriter`] に流す。tstore には依存しない: 列の情報
//! （tstore の `ColumnMeta`）と行（tstore の `Sample`）は、この crate の [`RawColumn`]・
//! [`RawRow`] に写して渡す。
//!
//! ## 書く流れ
//!
//! 1. [`crate::publish::ensure_archive_dir`] で置き場のフォルダを作る。
//! 2. 行のあるグループごとに、[`naming::artifact_file_name`]（種類は [`ArtifactKind::Raw`]）の
//!    **一時の名前**（[`naming::temp_file_name`]）へ [`RawParquetWriter::create`] →
//!    [`RawParquetWriter::write_rows`]（何回でも）→ [`RawParquetWriter::finish`]。`finish` は
//!    ファイルを閉じてディスクへ確定（`sync_all`）し、大きさとハッシュを返す。
//! 3. [`WrittenArtifact::group_span`]・[`WrittenArtifact::entry`] で印の `groups`・`files` を
//!    組み、[`crate::publish::publish_generation`] で公開する。
//!
//! ふつうは生の値と集計（[`crate::aggregate`]）を [`crate::GroupWriter`] でまとめて書く（一時の
//! 名前も決める）。印に載るグループは生の値・1 分・1 時間の 3 つのファイルを持つ。
//!
//! 行の無いグループは印に載せず成果物も作らない（[`crate::manifest`]）。行を 1 つも書かずに
//! `finish` すると [`RawParquetError::Empty`] で断り、一時のファイルを消す。途中で失敗して
//! 残った一時のファイルは、やり直しの `create` が消してから作り直す（[`crate::ArchiveDir`] は
//! 既にあるファイルを作らないため）。
//!
//! ## ファイルの形（形式の版 [`RAW_FORMAT_VERSION`] = 1。2026-12-06 に決めた）
//!
//! - **横持ち**: 1 行 = 1 時刻。最初の列 `ptime` は Arrow の `Timestamp(Millisecond, "UTC")`
//!   （Parquet の `TIMESTAMP(isAdjustedToUTC=true, MILLIS)`、値は tstore と同じ UTC の epoch ms、
//!   null なし）。DuckDB などの外部の道具でそのまま時刻として見える（数として要るときは
//!   `epoch_ms(ptime)`）。続いてタグごとに null を許す `Float64` の列を、tstore の列の順
//!   （`c1`, `c2`, …）で並べる。null は tstore の NULL（欠測）。
//! - **列名**（[`file_column_names`]）: タグ名をそのまま使う。ただし、タグ名が空・`ptime` と
//!   同じ・同じグループのほかのタグ名と同じ（どれも ASCII の大文字と小文字を区別しない。
//!   DuckDB の列名は区別しないので）列は、**どれも** `c<i>`（`i` は 1 からの列の位置で、tstore の
//!   列名と同じ）にする。`c<i>` がすでに使われた名前とぶつかるときは、ぶつからなくなるまで後ろに
//!   `_` を足す。名前とタグの対応は下のメタデータが正。
//! - **圧縮**: zstd のレベル 3（zstd の既定。測った数字 §11 は parquet の既定のレベル 1。3 は
//!   書く時間がわずかに増えて少し小さくなる）。
//! - **行の塊**: 行グループは最大 [`ROW_GROUP_ROWS`] 行（1 秒周期の 1 日 86,400 行で 2 つ）。
//!   書き手は [`BATCH_ROWS`] 行ずつ Arrow の RecordBatch にして渡すので、300 タグ × 86,400 行でも
//!   持つのは 1 つの行グループの符号化済みのページと 1 つのバッチだけ。
//! - **メタデータ**: Parquet のファイルの key-value に、鍵 [`RAW_METADATA_KEY`]
//!   （`banto.tarchive.raw`）で 1 つの JSON（[`RawFileMetadata`]）を置く。
//!
//!   ```json
//!   {
//!     "format_version": 1,
//!     "kind": "raw",
//!     "source": { "file_name": "20261205-001.sqlite3", "file_id": "…", "created_at_ms": 0 },
//!     "group": { "key": "fast", "name": "速い", "period_ms": 1000, "table_index": 1 },
//!     "time_column": "ptime",
//!     "columns": [
//!       { "name": "温度", "tstore_column": "c1", "tag_key": "t1", "tag_name": "温度",
//!         "data_type": "f64", "unit": "℃", "decimals": 1 }
//!     ]
//!   }
//!   ```
//!
//!   `columns` はファイルの列の順（`ptime` を除く）。`file_id`・`unit` は無ければ `null`。
//!   **元の版（`data_version`・中身のハッシュ）と世代は入れない**: 古い元の中身のハッシュは全部の
//!   グループを読み終えるまで決まらず、グループごとのファイルを書く時点では分からない。版と世代は
//!   完了の印（と名前）が正で、ファイルは「何の値か」だけを自分で語る。
//!
//! ## ハッシュの作り方（どちらも SHA-256 の小文字の 16 進 64 桁。**版をまたいで変えない**）
//!
//! - **成果物のハッシュ**（[`WrittenArtifact::hash`]・印の [`crate::ArtifactEntry::hash`]）:
//!   ファイルのバイト列そのものの SHA-256。書きながら数える（読み直さない）。
//!   [`FileSha256`] が同じ作り方で外から確かめる [`crate::ArtifactHasher`]。
//! - **古い元の中身のハッシュ**（[`ContentHasher`]、印の [`SourceVersion::ContentHash`]）:
//!   版の数を持たない tstore のファイルのために、読んだ行から作る。Parquet のバイト列には
//!   よらない（圧縮の設定や parquet の版が変わっても同じ値）。次のバイト列の SHA-256:
//!
//!   ```text
//!   "banto-tarchive-content-v1\n"
//!   グループごと（表の番号の昇順。行の無いグループも含めて、ファイルの全部のグループ）:
//!     b'G' ‖ table_index: u32 LE ‖ 鍵のバイト数: u64 LE ‖ 鍵（UTF-8）‖ 列の数: u64 LE
//!       ‖ 名前（バイト数: u64 LE ‖ UTF-8）‖ period_ms: u32 LE
//!       ‖ 列ごと（列の順）: tstore_column・tag_key・tag_name・data_type（それぞれ バイト数: u64 LE ‖ UTF-8）
//!           ‖ unit（無ければ 0x00、あれば 0x01 ‖ バイト数: u64 LE ‖ UTF-8）‖ decimals: u8
//!     行ごと（ptime の昇順）:
//!       b'R' ‖ ptime: i64 LE ‖ 値ごと: NULL は 0x00、値は 0x01 ‖ f64::to_bits: u64 LE
//!   最後に: b'E' ‖ グループの数: u64 LE
//!   ```
//!
//!   NULL と 0.0、グループの鍵・表の番号・列のメタデータ（どのタグの列か）・行の順の違いはどれも別の値になる。作り方を変える
//!   ときは頭の版（`-v1`）を上げる（古い印のハッシュとは合わなくなり、作り直しになる）。

use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use arrow_array::builder::Float64Builder;
use arrow_array::{ArrayRef, RecordBatch, TimestampMillisecondArray};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::errors::ParquetError;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dir::ArchiveDir;
use crate::manifest::{required_option, ArtifactEntry, ArtifactKind, GroupSpan, SourceVersion};
use crate::naming;
use crate::source::SourceRef;

/// 生の値の Parquet のメタデータの形式の版。列の形・名前の規則・JSON の項目を変えたら上げる。
pub const RAW_FORMAT_VERSION: u32 = 1;
/// Parquet の key-value のメタデータの鍵。
pub const RAW_METADATA_KEY: &str = "banto.tarchive.raw";
/// 時刻の列の名前。
pub const TIME_COLUMN: &str = "ptime";
/// RecordBatch 1 つの行の数（書き手が溜める上限）。
pub const BATCH_ROWS: usize = 8192;
/// 行グループの行の数の上限。
pub const ROW_GROUP_ROWS: usize = 65_536;
/// zstd のレベル。
pub const ZSTD_LEVEL: i32 = 3;
/// 中身のハッシュの頭（作り方の版）。
pub const CONTENT_HASH_PREFIX: &[u8] = b"banto-tarchive-content-v1\n";

/// 1 つのタグの列（tstore の `ColumnMeta` の写し）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawColumn {
    /// tstore の物理の列名（`c1`, `c2`, …）。
    pub tstore_column: String,
    /// タグの id（tstore の `tag_key`）。
    pub tag_key: String,
    /// その日のタグ名。
    pub tag_name: String,
    /// tstore に記録した型の名前（tstore の `data_type` のまま）。
    pub data_type: String,
    #[serde(deserialize_with = "required_option")]
    pub unit: Option<String>,
    /// 小数の桁。
    pub decimals: u8,
}

/// 1 つのグループ（tstore の表 `samples_<n>`。tstore の `GroupMeta` の写し）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawGroup {
    /// グループの鍵（印の [`GroupSpan::key`]）。
    pub key: String,
    /// グループの表示名。
    pub name: String,
    /// 記録の周期（ms）。
    pub period_ms: u32,
    /// 表 `samples_<n>` の番号。
    pub table_index: u32,
    /// 列。tstore の列の順（行の `values` もこの順）。
    pub columns: Vec<RawColumn>,
}

/// メタデータの中のグループ（[`RawGroup`] から列を除いたもの）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawGroupMetadata {
    pub key: String,
    pub name: String,
    pub period_ms: u32,
    pub table_index: u32,
}

/// 1 行（tstore の `Sample` の写し）。`values` は [`RawGroup::columns`] の順。
#[derive(Debug, Clone, PartialEq)]
pub struct RawRow {
    pub ptime_ms: i64,
    pub values: Vec<Option<f64>>,
}

/// ファイルの列 1 つのメタデータ（[`RawFileMetadata::columns`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawColumnMetadata {
    /// ファイルの中の列名（[`file_column_names`]）。
    pub name: String,
    #[serde(flatten)]
    pub column: RawColumn,
}

/// 生の値の Parquet のメタデータ（鍵 [`RAW_METADATA_KEY`] の JSON。モジュール冒頭）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawFileMetadata {
    /// [`RAW_FORMAT_VERSION`]。
    pub format_version: u32,
    /// 成果物の種類（今は `raw` だけ）。
    pub kind: ArtifactKind,
    pub source: SourceRef,
    pub group: RawGroupMetadata,
    /// 時刻の列の名前（[`TIME_COLUMN`]）。
    pub time_column: String,
    /// ファイルの列の順（時刻の列を除く）。
    pub columns: Vec<RawColumnMetadata>,
}

impl RawFileMetadata {
    fn new(source: &SourceRef, group: &RawGroup) -> Self {
        let names = file_column_names(&group.columns);
        Self {
            format_version: RAW_FORMAT_VERSION,
            kind: ArtifactKind::Raw,
            source: source.clone(),
            group: RawGroupMetadata {
                key: group.key.clone(),
                name: group.name.clone(),
                period_ms: group.period_ms,
                table_index: group.table_index,
            },
            time_column: TIME_COLUMN.to_string(),
            columns: names
                .into_iter()
                .zip(&group.columns)
                .map(|(name, column)| RawColumnMetadata {
                    name,
                    column: column.clone(),
                })
                .collect(),
        }
    }

    /// JSON から読む。形式の版が違う・知らない項目・欠けた項目は断る。
    pub fn from_json(json: &str) -> Result<Self, RawParquetError> {
        let value: serde_json::Value = serde_json::from_str(json)?;
        match value.get("format_version").and_then(|v| v.as_u64()) {
            Some(found) if found == u64::from(RAW_FORMAT_VERSION) => {}
            _ => {
                return Err(RawParquetError::Invalid(format!(
                    "メタデータの形式の版 {} は扱えません（扱えるのは {RAW_FORMAT_VERSION}）",
                    value
                        .get("format_version")
                        .map_or_else(|| "（なし）".to_string(), ToString::to_string)
                )));
            }
        }
        Ok(serde_json::from_value(value)?)
    }

    /// JSON にする（1 行）。
    pub fn to_json(&self) -> Result<String, RawParquetError> {
        Ok(serde_json::to_string(self)?)
    }
}

/// 書き出しの失敗。
#[derive(Debug, thiserror::Error)]
pub enum RawParquetError {
    #[error("{path} の書き出しに失敗しました: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Parquet の書き出しに失敗しました: {0}")]
    Parquet(#[from] ParquetError),
    #[error("Arrow の組み立てに失敗しました: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
    #[error("メタデータの JSON を扱えません: {0}")]
    Json(#[from] serde_json::Error),
    /// 行の値の数が列の数と違う。この呼び出しの行はどれも書いていない。
    #[error("時刻 {ptime_ms} の行の値が {actual} 個です（列は {expected} 個）")]
    RowLength {
        ptime_ms: i64,
        expected: usize,
        actual: usize,
    },
    /// `ptime` が前の行より大きくない（昇順・重なりなし）。この呼び出しの行はどれも書いていない。
    #[error("時刻 {ptime_ms} が前の行の {previous_ms} より後ではありません")]
    NotAscending { previous_ms: i64, ptime_ms: i64 },
    /// 行を 1 つも書かずに閉じようとした（行の無いグループは成果物を作らない）。
    #[error("行が 1 つもありません（行の無いグループは書き出しません）")]
    Empty,
    /// 前の書き出しで失敗したので、この書き手は使えない（作り直す）。
    #[error("前の書き出しで失敗したので、作り直す必要があります")]
    Failed,
    /// 集計の値が有限でない（無限大の入力、または和のあふれ）。書き出しは失敗し、元は残す。
    #[error("集計の和が有限でない（あふれ・無限大の値）: 列 {column}、区間 {bucket_ms}")]
    NonFiniteAggregate { column: String, bucket_ms: i64 },
    /// グループ・元・メタデータが約束に合わない。
    #[error("{0}")]
    Invalid(String),
}

/// ファイルの中の列名を決める（モジュール冒頭の「列名」）。結果は `columns` と同じ順。
pub fn file_column_names(columns: &[RawColumn]) -> Vec<String> {
    let fold = |name: &str| name.to_ascii_lowercase();
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for column in columns {
        *counts.entry(fold(&column.tag_name)).or_default() += 1;
    }
    let keeps: Vec<bool> = columns
        .iter()
        .map(|column| {
            let folded = fold(&column.tag_name);
            !column.tag_name.is_empty() && folded != TIME_COLUMN && counts[&folded] == 1
        })
        .collect();
    let mut used: std::collections::HashSet<String> = columns
        .iter()
        .zip(&keeps)
        .filter(|(_, keep)| **keep)
        .map(|(column, _)| fold(&column.tag_name))
        .collect();
    used.insert(TIME_COLUMN.to_string());
    columns
        .iter()
        .zip(&keeps)
        .enumerate()
        .map(|(i, (column, keep))| {
            if *keep {
                return column.tag_name.clone();
            }
            let mut name = format!("c{}", i + 1);
            while used.contains(&fold(&name)) {
                name.push('_');
            }
            used.insert(fold(&name));
            name
        })
        .collect()
}

/// 書きながら大きさと SHA-256 を数える（生の値・集計・出来事で共有する）。
pub struct HashingFile {
    file: File,
    hasher: Sha256,
    size: u64,
}

impl HashingFile {
    /// 新しく作った空のファイルに、先頭から順に書く。
    pub fn new(file: File) -> Self {
        Self {
            file,
            hasher: Sha256::new(),
            size: 0,
        }
    }

    /// ディスクへ確定して、大きさ（バイト）と SHA-256 の 16 進を返す。
    pub fn finish(mut self) -> io::Result<(u64, String)> {
        self.flush()?;
        self.file.sync_all()?;
        Ok((self.size, hex::encode(self.hasher.finalize())))
    }
}

impl Write for HashingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.file.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// フォルダ `dir` のファイル `name` を作り直して、zstd・行グループの上限・key-value の
/// メタデータ 1 つを付けた書き手を開く（生の値と集計で共有する）。
///
/// 作り直し: [`ArchiveDir::create_new`] は既にあると作らないので、残り（途中で失敗した前の
/// 一時のファイル）があれば消してから作る。一時の名前は読み手が使わないので、消してよい。
pub(crate) fn create_parquet(
    dir: &dyn ArchiveDir,
    name: &str,
    schema: SchemaRef,
    metadata_key: &str,
    metadata_json: String,
) -> Result<ArrowWriter<HashingFile>, RawParquetError> {
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::try_new(ZSTD_LEVEL)?))
        .set_max_row_group_row_count(Some(ROW_GROUP_ROWS))
        .set_key_value_metadata(Some(vec![KeyValue::new(
            metadata_key.to_string(),
            metadata_json,
        )]))
        .build();
    let create = || -> io::Result<File> {
        if let Some(file) = dir.create_new(name)? {
            return Ok(file);
        }
        dir.remove(name)?;
        dir.create_new(name)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{name} がもうあります"),
            )
        })
    };
    let file = create().map_err(|source| RawParquetError::Io {
        path: dir.display_path().join(name),
        source,
    })?;
    let sink = HashingFile::new(file);
    Ok(ArrowWriter::try_new(sink, schema, Some(props))?)
}

/// 閉じて、ディスクへ確定（`sync_all`）し、（大きさ, SHA-256 の 16 進）を返す。失敗したら
/// `dir` の `name` を（できれば）消す。
pub(crate) fn finish_parquet(
    writer: ArrowWriter<HashingFile>,
    dir: &dyn ArchiveDir,
    name: &str,
) -> Result<(u64, String), RawParquetError> {
    let sink = match writer.into_inner() {
        Ok(sink) => sink,
        Err(error) => {
            let _ = dir.remove(name);
            return Err(error.into());
        }
    };
    sink.finish().map_err(|source| {
        let _ = dir.remove(name);
        RawParquetError::Io {
            path: dir.display_path().join(name),
            source,
        }
    })
}

/// 書き終えた成果物 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenArtifact {
    /// ファイルのバイト数。
    pub size: u64,
    /// ファイルのバイト列の SHA-256（小文字の 16 進）。
    pub hash: String,
    /// 成果物の種類。
    pub kind: ArtifactKind,
    /// 書いた行の数（集計では集計の行の数。0 もありうる: [`crate::aggregate`]）。
    pub rows: u64,
    /// 元の最初の行の `ptime`（集計でも生の値の行の範囲）。
    pub ptime_min_ms: i64,
    /// 元の最後の行の `ptime`（含む）。
    pub ptime_max_ms: i64,
}

impl WrittenArtifact {
    /// 印の `groups` の 1 つ。
    pub fn group_span(&self, group: &RawGroup) -> GroupSpan {
        GroupSpan {
            key: group.key.clone(),
            table_index: group.table_index,
            ptime_min_ms: self.ptime_min_ms,
            ptime_max_ms: self.ptime_max_ms,
        }
    }

    /// 印の `files` の 1 つ（最終の名前。種類は [`WrittenArtifact::kind`]）。
    pub fn entry(&self, source: &SourceRef, generation: u32, group: &RawGroup) -> ArtifactEntry {
        ArtifactEntry {
            path: naming::artifact_file_name(source, generation, self.kind, group.table_index),
            size: self.size,
            hash: self.hash.clone(),
            group_key: group.key.clone(),
            kind: self.kind,
        }
    }
}

/// 1 つのグループの生の値を 1 つの Parquet へ書く（モジュール冒頭の「書く流れ」）。
///
/// 行の約束違反（値の数・昇順）は何も変えずに断るので、直して呼び直してよい。**書き出し（Arrow・
/// Parquet・ファイル）の失敗の後は、数えた行とファイルの中身が食い違いうるので、書き手は使えない**
/// （以後の `write_rows`・`finish` は [`RawParquetError::Failed`]。`finish` は一時のファイルを消す）。
/// 一時のファイルを捨てて、新しい書き手で最初からやり直す。
pub struct RawParquetWriter {
    dir: Arc<dyn ArchiveDir>,
    name: String,
    schema: SchemaRef,
    writer: ArrowWriter<HashingFile>,
    width: usize,
    ptimes: Vec<i64>,
    builders: Vec<Float64Builder>,
    rows: u64,
    first_ms: Option<i64>,
    last_ms: Option<i64>,
    /// 書き出しが失敗した（上の説明）。
    failed: bool,
}

impl RawParquetWriter {
    /// フォルダ `dir` の `name`（ふつうは一時の名前）を作り直して書き始める。
    pub fn create(
        dir: &Arc<dyn ArchiveDir>,
        name: &str,
        source: &SourceRef,
        group: &RawGroup,
    ) -> Result<Self, RawParquetError> {
        if group.key.is_empty() {
            return Err(RawParquetError::Invalid("グループの鍵が空です".to_string()));
        }
        let metadata = RawFileMetadata::new(source, group);
        let mut fields = vec![Field::new(
            TIME_COLUMN,
            DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())),
            false,
        )];
        fields.extend(
            metadata
                .columns
                .iter()
                .map(|column| Field::new(&column.name, DataType::Float64, true)),
        );
        let schema: SchemaRef = Arc::new(Schema::new(fields));
        let writer = create_parquet(
            &**dir,
            name,
            schema.clone(),
            RAW_METADATA_KEY,
            metadata.to_json()?,
        )?;
        let width = group.columns.len();
        Ok(Self {
            dir: Arc::clone(dir),
            name: name.to_string(),
            schema,
            writer,
            width,
            ptimes: Vec::with_capacity(BATCH_ROWS),
            builders: (0..width)
                .map(|_| Float64Builder::with_capacity(BATCH_ROWS))
                .collect(),
            rows: 0,
            first_ms: None,
            last_ms: None,
            failed: false,
        })
    }

    /// 行を足す。`ptime` は前の呼び出しも含めて狭義の昇順。約束に合わない行が 1 つでもあれば、
    /// この呼び出しの行はどれも書かずに断る。
    pub fn write_rows(&mut self, rows: &[RawRow]) -> Result<(), RawParquetError> {
        if self.failed {
            return Err(RawParquetError::Failed);
        }
        // 空の呼び出しは何もしない（下の `rows[0]` を読ませない）。
        if rows.is_empty() {
            return Ok(());
        }
        let mut previous = self.last_ms;
        for row in rows {
            if row.values.len() != self.width {
                return Err(RawParquetError::RowLength {
                    ptime_ms: row.ptime_ms,
                    expected: self.width,
                    actual: row.values.len(),
                });
            }
            if let Some(previous_ms) = previous {
                if row.ptime_ms <= previous_ms {
                    return Err(RawParquetError::NotAscending {
                        previous_ms,
                        ptime_ms: row.ptime_ms,
                    });
                }
            }
            previous = Some(row.ptime_ms);
        }
        for row in rows {
            self.ptimes.push(row.ptime_ms);
            for (builder, value) in self.builders.iter_mut().zip(&row.values) {
                builder.append_option(*value);
            }
            if self.ptimes.len() >= BATCH_ROWS {
                self.flush_batch()?;
            }
        }
        if let Some(last) = previous {
            self.first_ms.get_or_insert(rows[0].ptime_ms);
            self.last_ms = Some(last);
            self.rows += rows.len() as u64;
        }
        Ok(())
    }

    /// 溜めた行を書く。失敗したら書き手を使えなくする（`failed`）。
    fn flush_batch(&mut self) -> Result<(), RawParquetError> {
        let result = self.try_flush_batch();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn try_flush_batch(&mut self) -> Result<(), RawParquetError> {
        if self.ptimes.is_empty() {
            return Ok(());
        }
        let ptimes = std::mem::replace(&mut self.ptimes, Vec::with_capacity(BATCH_ROWS));
        let mut arrays: Vec<ArrayRef> = Vec::with_capacity(self.width + 1);
        arrays.push(Arc::new(
            TimestampMillisecondArray::from(ptimes).with_timezone("UTC"),
        ));
        arrays.extend(
            self.builders
                .iter_mut()
                .map(|builder| Arc::new(builder.finish()) as ArrayRef),
        );
        let batch = RecordBatch::try_new(self.schema.clone(), arrays)?;
        self.writer.write(&batch)?;
        Ok(())
    }

    /// 閉じて、ディスクへ確定（`sync_all`）し、大きさとハッシュを返す。行が 1 つも無ければ
    /// ファイルを消して [`RawParquetError::Empty`]。失敗した書き手（[`RawParquetError::Failed`]）
    /// や、閉じる途中で書き出しに失敗したときも、一時のファイルを（できれば）消す。
    pub fn finish(mut self) -> Result<WrittenArtifact, RawParquetError> {
        let (dir, name) = (Arc::clone(&self.dir), self.name.clone());
        let discard = |writer: Self, error: RawParquetError| {
            drop(writer);
            let _ = dir.remove(&name);
            Err(error)
        };
        if self.failed {
            return discard(self, RawParquetError::Failed);
        }
        let (Some(ptime_min_ms), Some(ptime_max_ms)) = (self.first_ms, self.last_ms) else {
            return discard(self, RawParquetError::Empty);
        };
        if let Err(error) = self.flush_batch() {
            return discard(self, error);
        }
        let rows = self.rows;
        let (size, hash) = finish_parquet(self.writer, &*dir, &name)?;
        Ok(WrittenArtifact {
            size,
            hash,
            kind: ArtifactKind::Raw,
            rows,
            ptime_min_ms,
            ptime_max_ms,
        })
    }
}

/// 成果物のハッシュ（ファイルのバイト列の SHA-256）を、印のあるフォルダのファイルから作る
/// [`crate::ArtifactHasher`]（控えの検査など。普段の確かめには使わない）。
#[derive(Debug, Clone, Copy)]
pub struct FileSha256<'a> {
    dir: &'a dyn ArchiveDir,
}

impl<'a> FileSha256<'a> {
    pub fn new(dir: &'a dyn ArchiveDir) -> Self {
        Self { dir }
    }
}

impl crate::verify::ArtifactHasher for FileSha256<'_> {
    fn hash(&self, path: &str) -> io::Result<String> {
        let mut file = self.dir.open_read(path)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("{path} がありません"))
        })?;
        sha256_hex_of(&mut file)
    }
}

/// 開いたファイル（今の読み位置から終わりまで）の SHA-256 の 16 進。パスを開き直さないので、
/// 呼び手が同じハンドルでほかの読み（ファイルの跡など）と組み合わせられる。
pub fn sha256_hex_of(file: &mut impl io::Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 古い元の中身のハッシュ（モジュール冒頭の作り方）。ファイルの全部のグループを表の番号の
/// 昇順に [`ContentHasher::begin_group`] し、それぞれの行を `ptime` の昇順に
/// [`ContentHasher::add_rows`] で流してから [`ContentHasher::finish`] する。
pub struct ContentHasher {
    hasher: Sha256,
    groups: u64,
    table_index: Option<u32>,
    width: usize,
    last_ms: Option<i64>,
}

impl Default for ContentHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentHasher {
    pub fn new() -> Self {
        let mut hasher = Sha256::new();
        hasher.update(CONTENT_HASH_PREFIX);
        Self {
            hasher,
            groups: 0,
            table_index: None,
            width: 0,
            last_ms: None,
        }
    }

    fn put_str(&mut self, text: &str) {
        self.hasher.update((text.len() as u64).to_le_bytes());
        self.hasher.update(text.as_bytes());
    }

    /// 次のグループを始める。表の番号は前のグループより大きいこと。列のメタデータ（どのタグの
    /// 列か）も中身に含める（同じ値でも列の意味が違えば別のハッシュ）。
    pub fn begin_group(&mut self, group: &RawGroup) -> Result<(), RawParquetError> {
        let key = group.key.as_str();
        let table_index = group.table_index;
        let column_count = group.columns.len();
        if key.is_empty() {
            return Err(RawParquetError::Invalid("グループの鍵が空です".to_string()));
        }
        if self
            .table_index
            .is_some_and(|previous| table_index <= previous)
        {
            return Err(RawParquetError::Invalid(format!(
                "表の番号 {table_index} が前のグループより大きくありません"
            )));
        }
        self.hasher.update(b"G");
        self.hasher.update(table_index.to_le_bytes());
        self.hasher.update((key.len() as u64).to_le_bytes());
        self.hasher.update(key.as_bytes());
        self.hasher.update((column_count as u64).to_le_bytes());
        self.put_str(&group.name);
        self.hasher.update(group.period_ms.to_le_bytes());
        for column in &group.columns {
            self.put_str(&column.tstore_column);
            self.put_str(&column.tag_key);
            self.put_str(&column.tag_name);
            self.put_str(&column.data_type);
            match &column.unit {
                None => self.hasher.update([0u8]),
                Some(unit) => {
                    self.hasher.update([1u8]);
                    self.put_str(unit);
                }
            }
            self.hasher.update([column.decimals]);
        }
        self.groups += 1;
        self.table_index = Some(table_index);
        self.width = column_count;
        self.last_ms = None;
        Ok(())
    }

    /// 今のグループの行を足す。約束（値の数・`ptime` の狭義の昇順）は [`RawParquetWriter::write_rows`]
    /// と同じで、合わない行があればこの呼び出しの行はどれも足さない。
    pub fn add_rows(&mut self, rows: &[RawRow]) -> Result<(), RawParquetError> {
        if self.table_index.is_none() {
            return Err(RawParquetError::Invalid(
                "begin_group の前に行を足せません".to_string(),
            ));
        }
        let mut previous = self.last_ms;
        for row in rows {
            if row.values.len() != self.width {
                return Err(RawParquetError::RowLength {
                    ptime_ms: row.ptime_ms,
                    expected: self.width,
                    actual: row.values.len(),
                });
            }
            if let Some(previous_ms) = previous {
                if row.ptime_ms <= previous_ms {
                    return Err(RawParquetError::NotAscending {
                        previous_ms,
                        ptime_ms: row.ptime_ms,
                    });
                }
            }
            previous = Some(row.ptime_ms);
        }
        for row in rows {
            self.hasher.update(b"R");
            self.hasher.update(row.ptime_ms.to_le_bytes());
            for value in &row.values {
                match value {
                    None => self.hasher.update([0u8]),
                    Some(value) => {
                        self.hasher.update([1u8]);
                        self.hasher.update(value.to_bits().to_le_bytes());
                    }
                }
            }
        }
        self.last_ms = previous;
        Ok(())
    }

    /// SHA-256 の小文字の 16 進。
    pub fn finish(mut self) -> String {
        self.hasher.update(b"E");
        self.hasher.update(self.groups.to_le_bytes());
        hex::encode(self.hasher.finalize())
    }

    /// 印の元の版として。
    pub fn finish_version(self) -> SourceVersion {
        SourceVersion::ContentHash(self.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dir::PathDir;
    use crate::manifest::testing::source;
    use arrow_array::{Array, Float64Array};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use std::fs;
    use std::path::Path;

    fn column(i: usize, name: &str) -> RawColumn {
        RawColumn {
            tstore_column: format!("c{i}"),
            tag_key: format!("tag-{i}"),
            tag_name: name.to_string(),
            data_type: "f64".to_string(),
            unit: (i % 2 == 1).then(|| "℃".to_string()),
            decimals: 1,
        }
    }

    fn group(key: &str, table_index: u32, names: &[&str]) -> RawGroup {
        RawGroup {
            key: key.to_string(),
            name: format!("{key} の名前"),
            period_ms: 1000,
            table_index,
            columns: names
                .iter()
                .enumerate()
                .map(|(i, name)| column(i + 1, name))
                .collect(),
        }
    }

    fn row(ptime_ms: i64, values: &[Option<f64>]) -> RawRow {
        RawRow {
            ptime_ms,
            values: values.to_vec(),
        }
    }

    fn src() -> SourceRef {
        source("20261205-001.sqlite3", Some("0123456789abcdef"), 1_000)
    }

    /// パス `path` へ書く [`RawParquetWriter`]。
    fn create_at(
        path: &Path,
        source: &SourceRef,
        group: &RawGroup,
    ) -> Result<RawParquetWriter, RawParquetError> {
        let file = PathDir::file(path).unwrap();
        RawParquetWriter::create(&file.dir, &file.name, source, group)
    }

    fn read_back(path: &Path) -> (SchemaRef, Vec<RecordBatch>, RawFileMetadata) {
        let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
        let kv = builder
            .metadata()
            .file_metadata()
            .key_value_metadata()
            .unwrap()
            .iter()
            .find(|kv| kv.key == RAW_METADATA_KEY)
            .and_then(|kv| kv.value.clone())
            .unwrap();
        let schema = builder.schema().clone();
        let batches = builder
            .build()
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        (schema, batches, RawFileMetadata::from_json(&kv).unwrap())
    }

    fn sha256_of(path: &Path) -> String {
        hex::encode(Sha256::digest(fs::read(path).unwrap()))
    }

    #[test]
    fn column_names_fall_back_deterministically() {
        let names = file_column_names(
            &group("g", 1, &["温度", "", "PTime", "a", "A", "c2", "c3", "b"]).columns,
        );
        // 空・ptime・大小の違いだけの重なりはどれも c<i>。2 列目・3 列目の c2・c3 は実在のタグ名
        // （6・7 列目、そのまま残る）とぶつかるので _ を足す。
        assert_eq!(names, ["温度", "c2_", "c3_", "c4", "c5", "c2", "c3", "b"]);
    }

    #[test]
    fn writes_and_reads_back_two_groups() {
        let dir = tempfile::tempdir().unwrap();
        let source = src();

        // 1 つ目: 重なるタグ名・NULL・バッチの大きさを超える行。
        let fast = group("fast", 1, &["温度", "圧力", "温度"]);
        let n = BATCH_ROWS * 2 + 5;
        let rows: Vec<RawRow> = (0..n)
            .map(|i| {
                let i64_ = i as i64;
                row(
                    1_000_000 + i64_ * 1000,
                    &[Some(i as f64), (i % 3 != 0).then_some(i as f64 * 0.5), None],
                )
            })
            .collect();
        let path = dir.path().join("fast.parquet");
        let mut writer = create_at(&path, &source, &fast).unwrap();
        // 何回かに分けて渡す。
        for chunk in rows.chunks(1000) {
            writer.write_rows(chunk).unwrap();
        }
        let written = writer.finish().unwrap();
        assert_eq!(written.rows, n as u64);
        assert_eq!(written.ptime_min_ms, 1_000_000);
        assert_eq!(written.ptime_max_ms, 1_000_000 + (n as i64 - 1) * 1000);
        assert_eq!(written.size, fs::metadata(&path).unwrap().len());
        assert_eq!(written.hash, sha256_of(&path));

        let (schema, batches, meta) = read_back(&path);
        let field_names: Vec<_> = schema.fields().iter().map(|f| f.name().clone()).collect();
        assert_eq!(field_names, ["ptime", "c1", "圧力", "c3"]);
        assert_eq!(
            schema.field(0).data_type(),
            &DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()))
        );
        assert!(!schema.field(0).is_nullable());
        assert!(schema.field(1).is_nullable());
        let mut got = 0usize;
        for batch in &batches {
            let ptime = batch
                .column(0)
                .as_any()
                .downcast_ref::<TimestampMillisecondArray>()
                .unwrap();
            for j in 0..batch.num_rows() {
                let expected = &rows[got + j];
                assert_eq!(ptime.value(j), expected.ptime_ms);
                for (c, value) in expected.values.iter().enumerate() {
                    let array = batch
                        .column(c + 1)
                        .as_any()
                        .downcast_ref::<Float64Array>()
                        .unwrap();
                    match value {
                        Some(v) => assert_eq!(array.value(j), *v),
                        None => assert!(array.is_null(j)),
                    }
                }
            }
            got += batch.num_rows();
        }
        assert_eq!(got, n);

        assert_eq!(meta.format_version, RAW_FORMAT_VERSION);
        assert_eq!(meta.kind, ArtifactKind::Raw);
        assert_eq!(meta.source, source);
        assert_eq!(meta.group.key, "fast");
        assert_eq!(meta.group.table_index, 1);
        assert_eq!(meta.time_column, "ptime");
        let names: Vec<_> = meta.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["c1", "圧力", "c3"]);
        assert_eq!(meta.columns[1].column, fast.columns[1]);
        assert_eq!(meta.columns[2].column.tag_key, "tag-3");

        // 2 つ目: 小さなグループ。
        let slow = group("slow", 2, &["流量"]);
        let path2 = dir.path().join("slow.parquet");
        let mut writer = create_at(&path2, &source, &slow).unwrap();
        writer
            .write_rows(&[row(5, &[None]), row(6, &[Some(0.0)])])
            .unwrap();
        let written2 = writer.finish().unwrap();
        assert_eq!(written2.hash, sha256_of(&path2));
        let (_, batches, meta) = read_back(&path2);
        let values = batches[0]
            .column(1)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap();
        assert!(values.is_null(0));
        assert_eq!(values.value(1), 0.0);
        assert_eq!(meta.group.key, "slow");
        assert_eq!(meta.columns[0].column.unit, Some("℃".to_string()));
    }

    #[test]
    fn metadata_json_shape_is_pinned() {
        let meta = RawFileMetadata::new(&src(), &group("g", 3, &["温度"]));
        let value: serde_json::Value = serde_json::from_str(&meta.to_json().unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "format_version": 1,
                "kind": "raw",
                "source": {
                    "file_name": "20261205-001.sqlite3",
                    "file_id": "0123456789abcdef",
                    "created_at_ms": 1000
                },
                "group": { "key": "g", "name": "g の名前", "period_ms": 1000, "table_index": 3 },
                "time_column": "ptime",
                "columns": [{
                    "name": "温度", "tstore_column": "c1", "tag_key": "tag-1", "tag_name": "温度",
                    "data_type": "f64", "unit": "℃", "decimals": 1
                }]
            })
        );
        let mut other = value.clone();
        other["format_version"] = serde_json::json!(2);
        assert!(RawFileMetadata::from_json(&other.to_string()).is_err());
        let mut unknown = value;
        unknown["extra"] = serde_json::json!(1);
        assert!(RawFileMetadata::from_json(&unknown.to_string()).is_err());
    }

    #[test]
    fn bad_rows_are_refused_and_nothing_of_the_call_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.parquet");
        let mut writer = create_at(&path, &src(), &group("g", 1, &["a", "b"])).unwrap();
        writer.write_rows(&[row(10, &[None, None])]).unwrap();
        assert!(matches!(
            writer.write_rows(&[row(11, &[None, None]), row(12, &[None])]),
            Err(RawParquetError::RowLength {
                ptime_ms: 12,
                expected: 2,
                actual: 1
            })
        ));
        // 前の呼び出しの最後と同じ時刻・戻る時刻・呼び出しの中の重なり。
        for bad in [
            vec![row(10, &[None, None])],
            vec![row(9, &[None, None])],
            vec![row(20, &[None, None]), row(20, &[None, None])],
        ] {
            assert!(matches!(
                writer.write_rows(&bad),
                Err(RawParquetError::NotAscending { .. })
            ));
        }
        // 断った呼び出しの行（11・20）は入っていないので、11 から続けられる。
        writer.write_rows(&[row(11, &[Some(1.0), None])]).unwrap();
        let written = writer.finish().unwrap();
        assert_eq!(written.rows, 2);
        assert_eq!((written.ptime_min_ms, written.ptime_max_ms), (10, 11));
    }

    #[test]
    fn an_empty_call_in_the_middle_is_a_no_op() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty_call.parquet");
        let mut writer = create_at(&path, &src(), &group("g", 1, &["a"])).unwrap();
        writer
            .write_rows(&[row(10, &[Some(1.0)]), row(11, &[None])])
            .unwrap();
        // 前の呼び出しがあるとき（last_ms が入っている）の空の呼び出し。
        writer.write_rows(&[]).unwrap();
        writer.write_rows(&[row(12, &[Some(2.0)])]).unwrap();
        let written = writer.finish().unwrap();
        assert_eq!(written.rows, 3);
        assert_eq!((written.ptime_min_ms, written.ptime_max_ms), (10, 12));
        assert_eq!(written.hash, sha256_of(&path));
    }

    #[test]
    fn an_empty_add_rows_does_not_change_the_content_hash() {
        let rows = vec![row(1, &[Some(1.0), None]), row(2, &[Some(0.0), Some(2.5)])];
        let plain = content_hash(&[("g", 1, 2, rows.clone())]);
        let mut hasher = ContentHasher::new();
        hasher.begin_group(&group_of("g", 1, 2)).unwrap();
        hasher.add_rows(&rows[..1]).unwrap();
        hasher.add_rows(&[]).unwrap();
        hasher.add_rows(&rows[1..]).unwrap();
        assert_eq!(hasher.finish(), plain);
        // 最初に空を入れても同じ。
        let mut first_empty = ContentHasher::new();
        first_empty.begin_group(&group_of("g", 1, 2)).unwrap();
        first_empty.add_rows(&[]).unwrap();
        first_empty.add_rows(&rows).unwrap();
        assert_eq!(first_empty.finish(), plain);
    }

    #[test]
    fn an_empty_writer_is_refused_and_its_file_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.parquet");
        let writer = create_at(&path, &src(), &group("g", 1, &["a"])).unwrap();
        assert!(matches!(writer.finish(), Err(RawParquetError::Empty)));
        assert!(!path.exists());
    }

    fn group_of(key: &str, table_index: u32, width: usize) -> RawGroup {
        let names: Vec<String> = (0..width).map(|i| format!("t{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        group(key, table_index, &names)
    }

    fn content_hash(groups: &[(&str, u32, usize, Vec<RawRow>)]) -> String {
        let mut hasher = ContentHasher::new();
        for (key, table_index, width, rows) in groups {
            hasher
                .begin_group(&group_of(key, *table_index, *width))
                .unwrap();
            hasher.add_rows(rows).unwrap();
        }
        hasher.finish()
    }

    #[test]
    fn content_hash_is_deterministic_and_sensitive() {
        let rows = || vec![row(1, &[Some(1.0), None]), row(2, &[Some(0.0), Some(2.5)])];
        let base = content_hash(&[("a", 1, 2, rows()), ("b", 2, 2, vec![])]);
        assert_eq!(base.len(), 64);
        assert_eq!(
            base,
            content_hash(&[("a", 1, 2, rows()), ("b", 2, 2, vec![])])
        );
        // 分けて渡しても同じ。
        let mut split = ContentHasher::new();
        split.begin_group(&group_of("a", 1, 2)).unwrap();
        split.add_rows(&rows()[..1]).unwrap();
        split.add_rows(&rows()[1..]).unwrap();
        split.begin_group(&group_of("b", 2, 2)).unwrap();
        assert_eq!(split.finish(), base);

        let others = [
            // NULL と 0.0。
            content_hash(&[
                (
                    "a",
                    1,
                    2,
                    vec![
                        row(1, &[Some(1.0), Some(0.0)]),
                        row(2, &[Some(0.0), Some(2.5)]),
                    ],
                ),
                ("b", 2, 2, vec![]),
            ]),
            // 鍵の違い。
            content_hash(&[("x", 1, 2, rows()), ("b", 2, 2, vec![])]),
            // 表の番号の違い。
            content_hash(&[("a", 1, 2, rows()), ("b", 3, 2, vec![])]),
            // 行のグループの付け替え（同じ行が別のグループに）。
            content_hash(&[("a", 1, 2, vec![]), ("b", 2, 2, rows())]),
            // 行の無いグループを足す・減らす。
            content_hash(&[("a", 1, 2, rows())]),
            // 時刻の違い。
            content_hash(&[
                (
                    "a",
                    1,
                    2,
                    vec![row(1, &[Some(1.0), None]), row(3, &[Some(0.0), Some(2.5)])],
                ),
                ("b", 2, 2, vec![]),
            ]),
        ];
        for other in &others {
            assert_ne!(other, &base);
        }
        // 作り方を固定する（変えたら頭の版を上げる）。
        assert_eq!(
            content_hash(&[("g", 1, 1, vec![row(0, &[None]), row(1, &[Some(1.0)])])]),
            {
                let mut bytes = CONTENT_HASH_PREFIX.to_vec();
                bytes.extend(b"G");
                bytes.extend(1u32.to_le_bytes());
                bytes.extend(1u64.to_le_bytes());
                bytes.extend(b"g");
                bytes.extend(1u64.to_le_bytes());
                let put = |bytes: &mut Vec<u8>, text: &str| {
                    bytes.extend((text.len() as u64).to_le_bytes());
                    bytes.extend(text.as_bytes());
                };
                put(&mut bytes, "g の名前");
                bytes.extend(1000u32.to_le_bytes());
                let column = column(1, "t0");
                put(&mut bytes, &column.tstore_column);
                put(&mut bytes, &column.tag_key);
                put(&mut bytes, &column.tag_name);
                put(&mut bytes, &column.data_type);
                match &column.unit {
                    None => bytes.push(0),
                    Some(unit) => {
                        bytes.push(1);
                        put(&mut bytes, unit);
                    }
                }
                bytes.push(column.decimals);
                bytes.extend(b"R");
                bytes.extend(0i64.to_le_bytes());
                bytes.push(0);
                bytes.extend(b"R");
                bytes.extend(1i64.to_le_bytes());
                bytes.push(1);
                bytes.extend(1.0f64.to_bits().to_le_bytes());
                bytes.extend(b"E");
                bytes.extend(1u64.to_le_bytes());
                hex::encode(Sha256::digest(&bytes))
            }
        );
    }

    #[test]
    fn content_hash_includes_the_column_metadata() {
        let hash = |edit: &dyn Fn(&mut RawGroup)| {
            let mut g = group("g", 1, &["a", "b"]);
            edit(&mut g);
            let mut hasher = ContentHasher::new();
            hasher.begin_group(&g).unwrap();
            hasher
                .add_rows(&[row(1, &[Some(1.0), None]), row(2, &[Some(2.0), Some(3.0)])])
                .unwrap();
            hasher.finish()
        };
        let base = hash(&|_| {});
        assert_eq!(base, hash(&|_| {}));
        // 同じ時刻・値でも、列の意味（タグ）が違えば別のハッシュ。
        assert_ne!(
            base,
            hash(&|g| g.columns[0].tag_key = "tag-other".to_string())
        );
        assert_ne!(base, hash(&|g| g.columns[1].tag_name = "other".to_string()));
        assert_ne!(base, hash(&|g| g.columns[0].unit = None));
        assert_ne!(base, hash(&|g| g.columns[0].unit = Some("K".to_string())));
        assert_ne!(base, hash(&|g| g.columns[0].decimals = 2));
        assert_ne!(base, hash(&|g| g.columns[0].data_type = "i32".to_string()));
        assert_ne!(
            base,
            hash(&|g| g.columns[1].tstore_column = "c9".to_string())
        );
        assert_ne!(base, hash(&|g| g.name = "別の名前".to_string()));
        assert_ne!(base, hash(&|g| g.period_ms = 500));
    }

    #[test]
    fn a_validation_error_does_not_poison_the_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v.parquet");
        let mut writer = create_at(&path, &src(), &group("g", 1, &["a"])).unwrap();
        writer.write_rows(&[row(10, &[Some(1.0)])]).unwrap();
        assert!(matches!(
            writer.write_rows(&[row(10, &[Some(2.0)])]),
            Err(RawParquetError::NotAscending { .. })
        ));
        assert!(matches!(
            writer.write_rows(&[row(11, &[])]),
            Err(RawParquetError::RowLength { .. })
        ));
        writer.write_rows(&[row(11, &[Some(2.0)])]).unwrap();
        let written = writer.finish().unwrap();
        assert_eq!(written.rows, 2);
        assert!(path.exists());
    }

    #[test]
    fn a_writer_that_failed_refuses_more_rows_and_removes_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.parquet");
        let mut writer = create_at(&path, &src(), &group("g", 1, &["a"])).unwrap();
        writer.write_rows(&[row(10, &[Some(1.0)])]).unwrap();
        // 書き出しの失敗を起こしたことにする（本物の失敗は flush_batch が同じ印を立てる）。
        writer.failed = true;
        assert!(matches!(
            writer.write_rows(&[row(11, &[Some(2.0)])]),
            Err(RawParquetError::Failed)
        ));
        assert!(matches!(writer.finish(), Err(RawParquetError::Failed)));
        assert!(!path.exists());
    }

    #[test]
    fn content_hasher_refuses_out_of_order_input() {
        let mut hasher = ContentHasher::new();
        assert!(hasher.add_rows(&[]).is_err());
        hasher.begin_group(&group_of("a", 2, 1)).unwrap();
        assert!(hasher.begin_group(&group_of("b", 2, 1)).is_err());
        assert!(hasher.begin_group(&group_of("b", 1, 1)).is_err());
        assert!(matches!(
            hasher.add_rows(&[row(1, &[None, None])]),
            Err(RawParquetError::RowLength { .. })
        ));
        hasher.add_rows(&[row(5, &[None])]).unwrap();
        assert!(matches!(
            hasher.add_rows(&[row(5, &[None])]),
            Err(RawParquetError::NotAscending { .. })
        ));
        // 次のグループでは時刻がまた最初から。
        hasher.begin_group(&group_of("b", 3, 1)).unwrap();
        hasher.add_rows(&[row(1, &[None])]).unwrap();
    }
}
