//! 1 分と 1 時間の集計の Parquet の書き出し（設計書 §5 の段 2a）。
//!
//! 生の値（[`crate::raw_parquet`]）と同じく、tstore のファイル 1 つ × グループ 1 つにつき、
//! 種類ごと（[`ArtifactKind::Agg1m`]・[`ArtifactKind::Agg1h`]）に 1 つのファイルを作る。行は
//! 生の値と同じ [`RawRow`] を `ptime` の昇順で受けるので、呼ぶ側は tstore のスナップショット
//! （設計書 §4.3）を 1 回読むだけで、同じ行の塊を生の値・集計・[`crate::ContentHasher`] に流せる。
//! 生の値と集計をまとめて書くのが [`GroupWriter`]（一時の名前を自分で決め、失敗したら 3 つとも
//! 消す）。集計だけを書くのが [`AggregateWriter`]（1 回の読みで 1 分と 1 時間の両方を作る）。
//!
//! ## 区間（2026-12-06 に決めた）
//!
//! - **UTC の epoch にそろえる**: 1 分の区間の頭は `floor(ptime / 60_000) * 60_000`、1 時間は
//!   `floor(ptime / 3_600_000) * 3_600_000`（[`bucket_start`]。負の `ptime` も切り捨てで下へ
//!   そろえるが、tstore の `ptime` は普段 0 以上）。区間は `[頭, 頭 + 幅)`。
//! - 1 時間の集計は 1 分の集計から作らず、**生の値から直接**作る（どちらも正確な値）。
//! - **制約**: 1 時間の区間は UTC の正時で切る。時差が正時でない地域（+5:30・+9:30 など）では
//!   地方時の正時とずれる。1 分の区間は今のどの時差でもずれない。
//! - tstore のファイルの境目（日の変わり目・構成の変更）をまたぐ区間は、両方のファイルの集計に
//!   半分ずつ載る。読む側が合わせる（下の「合わせ方」）。
//!
//! ## 区間 × 列ごとに持つ値（形式の版 [`AGG_FORMAT_VERSION`] = 2）
//!
//! NULL（欠測）は除く。区間の中に NULL でない値が 1 つも無い列は行を作らない。
//!
//! - `count`: NULL でない値の数。`min`・`max`・`sum`: その値の最小・最大・和。
//! - `first_ptime`・`first_value`・`last_ptime`・`last_value`: 区間の中の最初と最後の値と時刻。
//! - bool の列（[`is_bool_data_type`]: `data_type` が `bit`〔banto-tags の語〕か `bool`）だけ、
//!   `ones`（値が 0 でない数。0 でない値は 1 とみなす）と `transitions`（区間の**中の**、続いた
//!   2 つの NULL でない値の間の 0 ↔ 1 の切り替わりの数）。bool でない列では NULL。区間の境目の
//!   切り替わりは、前の区間の `last_value` と次の区間の `first_value` で分かる。
//! - bool でない列だけ、カウンタ用の `rise`・`falls`・`fall_sum`（bool の列では NULL）。区間の
//!   **中の**、続いた 2 つの NULL でない値（間の NULL は飛ばす。`transitions` と同じ組の取り方）の
//!   差について、`rise` は増えた分の和、`falls` は減った回数、`fall_sum` は減った分の大きさ
//!   （前 − 今、正の値）の和。等しい組は何も足さない。値が 1 つだけの区間は 3 つとも 0。区間の
//!   境目をまたぐ組はどちらの区間にも数えない（前の区間の `last_value` と次の区間の `first_value`
//!   で読む側が足す）。リングカウンタの増分は、読む側が記録計の設定の一周の大きさ R で
//!   `rise + falls × R − fall_sum` と計算する（書き手は設定を使わない）。
//! - 有効な時間・オンの時間・率の積分は、**サンプルから**読む側が出す（新しい列は無い）:
//!   有効な時間 = `count × period_ms`、オンの時間 = `ones × period_ms`、積分 =
//!   `sum × period_ms ÷ 単位`（`period_ms` はグループの収集の周期、メタデータの `group`）。
//!
//! **合わせ方**（同じタグが複数のファイル・グループに現れるとき。設計書 §5）: `count`・`sum`・
//! `ones`・`transitions`・`rise`・`falls`・`fall_sum` は足す、`min`・`max` は最小・最大、平均は `Σsum / Σcount`（件数の平均。
//! 今の日報と同じ）、`first`・`last` は時刻で選ぶ。区間をまたいだ切り替わりは、時刻の順に並べた
//! 隣どうしの `last_value` と `first_value` を比べて足す。
//!
//! **持たないもの**: 時間で重み付けした平均（オーナー決定 2026-12-06）。欠測は埋めない（`count` が
//! 欠測を除いた数）。積算の属性（率・一周の大きさ）は記録計の設定にあり、書き手は使わない。
//! 集計を読む側は [`crate::rollup`]（合わせ方）と [`crate::agg_read`]（読み込み・前の値）。
//!
//! ## ファイルの形
//!
//! - **縦持ち**: 1 行 = 区間 1 つ × 列 1 つ。並びは（`bucket`、列の順）。列は
//!   `bucket`（区間の頭。Arrow の `Timestamp(Millisecond, "UTC")`、null なし）、`column`
//!   （tstore の列名 `c1`, `c2`, …。null なし。タグとの対応はメタデータ）、`count`（UInt64）、
//!   `min`・`max`・`sum`（Float64）、`first_ptime`（Timestamp）・`first_value`（Float64）、
//!   `last_ptime`（Timestamp）・`last_value`（Float64）、`ones`・`transitions`（UInt64、
//!   bool でない列では null）、`rise`（Float64）・`falls`（UInt64）・`fall_sum`（Float64）
//!   （bool の列では null）。この 5 つのほかは null なし。
//! - 圧縮・行グループ・バッチは生の値と同じ（zstd のレベル 3、[`crate::raw_parquet::ROW_GROUP_ROWS`]・
//!   [`crate::raw_parquet::BATCH_ROWS`]）。持つのは今の区間の集計（列の数だけ）と 1 つのバッチだけ。
//! - **メタデータ**: 鍵 [`AGG_METADATA_KEY`]（`banto.tarchive.agg`）に 1 つの JSON
//!   （[`AggFileMetadata`]）。`columns` は生の値と同じ列の情報（`tstore_column` が `column` の値）。
//!
//!   ```json
//!   {
//!     "format_version": 2, "kind": "agg_1m", "bucket_ms": 60000,
//!     "source": { "file_name": "20261205-001.sqlite3", "file_id": "…", "created_at_ms": 0 },
//!     "group": { "key": "fast", "name": "速い", "period_ms": 1000, "table_index": 1 },
//!     "columns": [
//!       { "tstore_column": "c1", "tag_key": "t1", "tag_name": "温度",
//!         "data_type": "f64", "unit": "℃", "decimals": 1 }
//!     ]
//!   }
//!   ```
//!
//! ## 有限でない集計は失敗にする
//!
//! 無限大の入力値（SQLite の REAL は ±Inf を持てる。NaN は NULL になる）や、有限な値の和のあふれ
//! （1e308 を 2 つ足すなど）で `min`・`max`・`sum`・`first`・`last` のどれかが有限でなくなったら、
//! 区間を閉じるときに [`RawParquetError::NonFiniteAggregate`] で断る。読む側が `Σsum / Σcount` を
//! 無限大にしないため。書き手は使えなくなり、`finish` は一時のファイルを全部消す。呼ぶ側は元の
//! SQLite を tstore に残す。
//!
//! ## 行の無いグループ・値の全部が NULL のグループ
//!
//! - 行が 1 つも無いグループは、生の値と同じく成果物を作らない（`finish` は
//!   [`RawParquetError::Empty`] で断り、一時のファイルを消す）。
//! - 行はあるが値が全部 NULL のグループは、生の値のファイルはできるので、集計も**行の無い
//!   （0 行の）正しいファイル**を作る（列の形とメタデータはある）。こうして、印に載るグループは
//!   いつも生の値・1 分・1 時間の 3 つのファイルを持つ（[`crate::Manifest::validate`]）。
//!
//! 書き出しの失敗・約束違反の扱い（値の数・昇順は何も変えずに断る、書き出しの失敗の後は使えない）
//! は [`crate::RawParquetWriter`] と同じ。

use std::sync::Arc;

use arrow_array::builder::{Float64Builder, StringBuilder, UInt64Builder};
use arrow_array::{ArrayRef, RecordBatch, TimestampMillisecondArray};
use arrow_schema::{DataType, Field, Schema, SchemaRef, TimeUnit};
use parquet::arrow::ArrowWriter;
use serde::{Deserialize, Serialize};

use crate::dir::ArchiveDir;
use crate::manifest::{ArtifactEntry, ArtifactKind, GroupSpan};
use crate::naming;
use crate::raw_parquet::{
    create_parquet, finish_parquet, HashingFile, RawColumn, RawGroup, RawGroupMetadata,
    RawParquetError, RawParquetWriter, RawRow, WrittenArtifact, BATCH_ROWS,
};
use crate::rollup::AggPiece;
use crate::source::SourceRef;

/// 集計の Parquet のメタデータの形式の版。列の形・区間・JSON の項目を変えたら上げる。
pub const AGG_FORMAT_VERSION: u32 = 2;
/// Parquet の key-value のメタデータの鍵。
pub const AGG_METADATA_KEY: &str = "banto.tarchive.agg";
/// 1 分の区間の幅（ms）。
pub const MINUTE_MS: i64 = 60_000;
/// 1 時間の区間の幅（ms）。
pub const HOUR_MS: i64 = 3_600_000;
/// bool として集計する `data_type`（[`is_bool_data_type`]）。
pub const BOOL_DATA_TYPES: &[&str] = &["bit", "bool"];

/// 集計の種類の区間の幅（ms）。生の値は `None`。
pub fn bucket_ms_of(kind: ArtifactKind) -> Option<i64> {
    match kind {
        ArtifactKind::Raw => None,
        ArtifactKind::Agg1m => Some(MINUTE_MS),
        ArtifactKind::Agg1h => Some(HOUR_MS),
    }
}

/// `ptime_ms` の入る区間の頭（UTC の epoch にそろえる。負の値も下へ切り捨てる）。
pub fn bucket_start(ptime_ms: i64, bucket_ms: i64) -> i64 {
    ptime_ms.div_euclid(bucket_ms) * bucket_ms
}

/// bool として集計する列か（`data_type` が [`BOOL_DATA_TYPES`] のどれか。大文字と小文字を区別する）。
pub fn is_bool_data_type(data_type: &str) -> bool {
    BOOL_DATA_TYPES.contains(&data_type)
}

/// 集計の Parquet のメタデータ（鍵 [`AGG_METADATA_KEY`] の JSON。モジュール冒頭）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggFileMetadata {
    /// [`AGG_FORMAT_VERSION`]。
    pub format_version: u32,
    /// [`ArtifactKind::Agg1m`] か [`ArtifactKind::Agg1h`]。
    pub kind: ArtifactKind,
    /// 区間の幅（ms）。種類と合うこと（[`bucket_ms_of`]）。
    pub bucket_ms: i64,
    pub source: SourceRef,
    pub group: RawGroupMetadata,
    /// tstore の列の順。`tstore_column` がファイルの `column` の値。
    pub columns: Vec<RawColumn>,
}

impl AggFileMetadata {
    fn new(kind: ArtifactKind, source: &SourceRef, group: &RawGroup) -> Self {
        Self {
            format_version: AGG_FORMAT_VERSION,
            kind,
            bucket_ms: bucket_ms_of(kind).expect("集計の種類だけを渡す"),
            source: source.clone(),
            group: RawGroupMetadata {
                key: group.key.clone(),
                name: group.name.clone(),
                period_ms: group.period_ms,
                table_index: group.table_index,
            },
            columns: group.columns.clone(),
        }
    }

    /// JSON から読む。形式の版が違う・知らない項目・欠けた項目・種類と幅の食い違いは断る。
    pub fn from_json(json: &str) -> Result<Self, RawParquetError> {
        let value: serde_json::Value = serde_json::from_str(json)?;
        match value.get("format_version").and_then(|v| v.as_u64()) {
            Some(found) if found == u64::from(AGG_FORMAT_VERSION) => {}
            _ => {
                return Err(RawParquetError::Invalid(format!(
                    "集計のメタデータの形式の版 {} は扱えません（扱えるのは {AGG_FORMAT_VERSION}）",
                    value
                        .get("format_version")
                        .map_or_else(|| "（なし）".to_string(), ToString::to_string)
                )));
            }
        }
        let metadata: Self = serde_json::from_value(value)?;
        match bucket_ms_of(metadata.kind) {
            Some(bucket_ms) if bucket_ms == metadata.bucket_ms => Ok(metadata),
            _ => Err(RawParquetError::Invalid(format!(
                "集計の種類 {:?} と区間の幅 {} が合いません",
                metadata.kind, metadata.bucket_ms
            ))),
        }
    }

    /// JSON にする（1 行）。
    pub fn to_json(&self) -> Result<String, RawParquetError> {
        Ok(serde_json::to_string(self)?)
    }
}

/// 集計のファイルの列（モジュール冒頭の「ファイルの形」）。
fn agg_schema() -> SchemaRef {
    let time = || DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()));
    Arc::new(Schema::new(vec![
        Field::new("bucket", time(), false),
        Field::new("column", DataType::Utf8, false),
        Field::new("count", DataType::UInt64, false),
        Field::new("min", DataType::Float64, false),
        Field::new("max", DataType::Float64, false),
        Field::new("sum", DataType::Float64, false),
        Field::new("first_ptime", time(), false),
        Field::new("first_value", DataType::Float64, false),
        Field::new("last_ptime", time(), false),
        Field::new("last_value", DataType::Float64, false),
        Field::new("ones", DataType::UInt64, true),
        Field::new("transitions", DataType::UInt64, true),
        Field::new("rise", DataType::Float64, true),
        Field::new("falls", DataType::UInt64, true),
        Field::new("fall_sum", DataType::Float64, true),
    ]))
}

/// 区間 × 列 1 つの集計。
#[derive(Debug, Clone, Copy)]
struct Acc {
    count: u64,
    min: f64,
    max: f64,
    sum: f64,
    first_ptime: i64,
    first_value: f64,
    last_ptime: i64,
    last_value: f64,
    ones: u64,
    transitions: u64,
    rise: f64,
    falls: u64,
    fall_sum: f64,
}

impl Acc {
    fn new(ptime_ms: i64, value: f64) -> Self {
        Self {
            count: 1,
            min: value,
            max: value,
            sum: value,
            first_ptime: ptime_ms,
            first_value: value,
            last_ptime: ptime_ms,
            last_value: value,
            ones: u64::from(value != 0.0),
            transitions: 0,
            rise: 0.0,
            falls: 0,
            fall_sum: 0.0,
        }
    }

    fn add(&mut self, ptime_ms: i64, value: f64) {
        self.count += 1;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.sum += value;
        if (self.last_value != 0.0) != (value != 0.0) {
            self.transitions += 1;
        }
        // 区間の中の続いた 2 つの値の差（NULL は飛ばす）。等しければ何も足さない。
        let diff = value - self.last_value;
        if diff > 0.0 {
            self.rise += diff;
        } else if diff < 0.0 {
            self.falls += 1;
            self.fall_sum -= diff;
        }
        self.ones += u64::from(value != 0.0);
        self.last_ptime = ptime_ms;
        self.last_value = value;
    }
}

/// 生の値から、1 つのタグ・1 つの元・1 つの桶の集計の行（[`AggPiece`]）をメモリの上で作る
/// （#1232 段 2a。banto-tsquery の `read_rows` が、締める前の元と、時刻の重なる元を突き合わせた
/// 行から使う）。足し方は書き出し（[`AggregateWriter`]）と同じ `Acc` なので、同じ行から作れば
/// 締めた後の集計のファイルの行と同じ値になる。値は時刻の昇順に、同じ桶のものだけを渡す
/// （呼ぶ側の約束。桶が変わったら [`Self::finish`] して作り直す）。
#[derive(Debug, Clone)]
pub struct AggPieceBuilder {
    bucket_start_ms: i64,
    bucket_ms: i64,
    period_ms: u32,
    data_type: String,
    acc: Acc,
}

impl AggPieceBuilder {
    /// 最初の値から始める。桶の頭は `bucket_start(ptime_ms, bucket_ms)`。`bucket_ms` は正。
    pub fn new(bucket_ms: i64, period_ms: u32, data_type: &str, ptime_ms: i64, value: f64) -> Self {
        Self {
            bucket_start_ms: bucket_start(ptime_ms, bucket_ms),
            bucket_ms,
            period_ms,
            data_type: data_type.to_string(),
            acc: Acc::new(ptime_ms, value),
        }
    }

    /// 桶の頭。
    pub fn bucket_start_ms(&self) -> i64 {
        self.bucket_start_ms
    }

    /// 次の値（同じ桶で、前の値より後の時刻）。
    pub fn add(&mut self, ptime_ms: i64, value: f64) {
        self.acc.add(ptime_ms, value);
    }

    /// 集計の行（bool の型なら `ones`・`transitions`、そうでなければ `rise`・`falls`・`fall_sum`。
    /// 書き出しと同じ）。有限でない値は確かめない（[`crate::roll_up`] が断る）。
    pub fn finish(self) -> AggPiece {
        let acc = self.acc;
        let is_bool = is_bool_data_type(&self.data_type);
        AggPiece {
            bucket_start_ms: self.bucket_start_ms,
            bucket_ms: self.bucket_ms,
            period_ms: self.period_ms,
            data_type: self.data_type,
            count: acc.count,
            min: acc.min,
            max: acc.max,
            sum: acc.sum,
            first_ptime_ms: acc.first_ptime,
            first_value: acc.first_value,
            last_ptime_ms: acc.last_ptime,
            last_value: acc.last_value,
            ones: is_bool.then_some(acc.ones),
            transitions: is_bool.then_some(acc.transitions),
            rise: (!is_bool).then_some(acc.rise),
            falls: (!is_bool).then_some(acc.falls),
            fall_sum: (!is_bool).then_some(acc.fall_sum),
        }
    }
}

/// 1 つの種類（1 分か 1 時間）のファイル。
struct AggSink {
    kind: ArtifactKind,
    bucket_ms: i64,
    dir: Arc<dyn ArchiveDir>,
    name: String,
    schema: SchemaRef,
    writer: ArrowWriter<HashingFile>,
    /// 今の区間の頭。
    current: Option<i64>,
    /// 今の区間の列ごとの集計（NULL でない値の無い列は `None`）。
    accs: Vec<Option<Acc>>,
    // 溜めた出力の行。
    buckets: Vec<i64>,
    columns: StringBuilder,
    counts: UInt64Builder,
    mins: Float64Builder,
    maxs: Float64Builder,
    sums: Float64Builder,
    first_ptimes: Vec<i64>,
    first_values: Float64Builder,
    last_ptimes: Vec<i64>,
    last_values: Float64Builder,
    ones: UInt64Builder,
    transitions: UInt64Builder,
    rises: Float64Builder,
    falls: UInt64Builder,
    fall_sums: Float64Builder,
    rows: u64,
}

impl AggSink {
    fn create(
        kind: ArtifactKind,
        dir: &Arc<dyn ArchiveDir>,
        name: &str,
        source: &SourceRef,
        group: &RawGroup,
    ) -> Result<Self, RawParquetError> {
        let metadata = AggFileMetadata::new(kind, source, group);
        let schema = agg_schema();
        let writer = create_parquet(
            &**dir,
            name,
            schema.clone(),
            AGG_METADATA_KEY,
            metadata.to_json()?,
        )?;
        Ok(Self {
            kind,
            bucket_ms: metadata.bucket_ms,
            dir: Arc::clone(dir),
            name: name.to_string(),
            schema,
            writer,
            current: None,
            accs: vec![None; group.columns.len()],
            buckets: Vec::with_capacity(BATCH_ROWS),
            columns: StringBuilder::new(),
            counts: UInt64Builder::with_capacity(BATCH_ROWS),
            mins: Float64Builder::with_capacity(BATCH_ROWS),
            maxs: Float64Builder::with_capacity(BATCH_ROWS),
            sums: Float64Builder::with_capacity(BATCH_ROWS),
            first_ptimes: Vec::with_capacity(BATCH_ROWS),
            first_values: Float64Builder::with_capacity(BATCH_ROWS),
            last_ptimes: Vec::with_capacity(BATCH_ROWS),
            last_values: Float64Builder::with_capacity(BATCH_ROWS),
            ones: UInt64Builder::with_capacity(BATCH_ROWS),
            transitions: UInt64Builder::with_capacity(BATCH_ROWS),
            rises: Float64Builder::with_capacity(BATCH_ROWS),
            falls: UInt64Builder::with_capacity(BATCH_ROWS),
            fall_sums: Float64Builder::with_capacity(BATCH_ROWS),
            rows: 0,
        })
    }

    /// 1 行を足す（約束は確かめ済み）。区間が替わったら前の区間を出す。
    fn push(&mut self, row: &RawRow, meta: &ColumnsInfo) -> Result<(), RawParquetError> {
        let bucket = bucket_start(row.ptime_ms, self.bucket_ms);
        if self.current != Some(bucket) {
            self.close_bucket(meta)?;
            self.current = Some(bucket);
        }
        for (acc, value) in self.accs.iter_mut().zip(&row.values) {
            if let Some(value) = *value {
                match acc {
                    None => *acc = Some(Acc::new(row.ptime_ms, value)),
                    Some(acc) => acc.add(row.ptime_ms, value),
                }
            }
        }
        Ok(())
    }

    /// 今の区間の集計を、列の順に出力の行へ移す。
    fn close_bucket(&mut self, meta: &ColumnsInfo) -> Result<(), RawParquetError> {
        let Some(bucket) = self.current.take() else {
            return Ok(());
        };
        for (i, slot) in self.accs.iter_mut().enumerate() {
            let Some(acc) = slot.take() else {
                continue;
            };
            let is_bool = meta.bools[i];
            // 和のあふれ・無限大の入力は、普通の集計として出さず失敗にする。
            let finite = [
                acc.min,
                acc.max,
                acc.sum,
                acc.first_value,
                acc.last_value,
                acc.rise,
                acc.fall_sum,
            ]
            .iter()
            .all(|v| v.is_finite());
            if !finite {
                return Err(RawParquetError::NonFiniteAggregate {
                    column: meta.names[i].clone(),
                    bucket_ms: bucket,
                });
            }
            self.buckets.push(bucket);
            self.columns.append_value(&meta.names[i]);
            self.counts.append_value(acc.count);
            self.mins.append_value(acc.min);
            self.maxs.append_value(acc.max);
            self.sums.append_value(acc.sum);
            self.first_ptimes.push(acc.first_ptime);
            self.first_values.append_value(acc.first_value);
            self.last_ptimes.push(acc.last_ptime);
            self.last_values.append_value(acc.last_value);
            self.ones.append_option(is_bool.then_some(acc.ones));
            self.transitions
                .append_option(is_bool.then_some(acc.transitions));
            self.rises.append_option((!is_bool).then_some(acc.rise));
            self.falls.append_option((!is_bool).then_some(acc.falls));
            self.fall_sums
                .append_option((!is_bool).then_some(acc.fall_sum));
            self.rows += 1;
        }
        if self.buckets.len() >= BATCH_ROWS {
            self.flush_batch()?;
        }
        Ok(())
    }

    fn flush_batch(&mut self) -> Result<(), RawParquetError> {
        if self.buckets.is_empty() {
            return Ok(());
        }
        let time = |values: Vec<i64>| -> ArrayRef {
            Arc::new(TimestampMillisecondArray::from(values).with_timezone("UTC"))
        };
        let buckets = std::mem::replace(&mut self.buckets, Vec::with_capacity(BATCH_ROWS));
        let first_ptimes =
            std::mem::replace(&mut self.first_ptimes, Vec::with_capacity(BATCH_ROWS));
        let last_ptimes = std::mem::replace(&mut self.last_ptimes, Vec::with_capacity(BATCH_ROWS));
        let arrays: Vec<ArrayRef> = vec![
            time(buckets),
            Arc::new(self.columns.finish()),
            Arc::new(self.counts.finish()),
            Arc::new(self.mins.finish()),
            Arc::new(self.maxs.finish()),
            Arc::new(self.sums.finish()),
            time(first_ptimes),
            Arc::new(self.first_values.finish()),
            time(last_ptimes),
            Arc::new(self.last_values.finish()),
            Arc::new(self.ones.finish()),
            Arc::new(self.transitions.finish()),
            Arc::new(self.rises.finish()),
            Arc::new(self.falls.finish()),
            Arc::new(self.fall_sums.finish()),
        ];
        let batch = RecordBatch::try_new(self.schema.clone(), arrays)?;
        self.writer.write(&batch)?;
        Ok(())
    }

    /// 最後の区間を出して閉じ、ディスクへ確定する。失敗したらファイルを消す。
    fn finish(
        mut self,
        meta: &ColumnsInfo,
        ptime_min_ms: i64,
        ptime_max_ms: i64,
    ) -> Result<WrittenArtifact, RawParquetError> {
        if let Err(error) = self.close_bucket(meta).and_then(|()| self.flush_batch()) {
            self.abandon();
            return Err(error);
        }
        let (size, hash) = finish_parquet(self.writer, &*self.dir, &self.name)?;
        Ok(WrittenArtifact {
            size,
            hash,
            kind: self.kind,
            rows: self.rows,
            ptime_min_ms,
            ptime_max_ms,
        })
    }

    /// 書き手を捨ててファイルを消す。
    fn abandon(self) {
        let (dir, name) = (Arc::clone(&self.dir), self.name.clone());
        drop(self);
        let _ = dir.remove(&name);
    }
}

/// 列ごとの、出力に要る情報（tstore の列名と bool か）。
struct ColumnsInfo {
    names: Vec<String>,
    bools: Vec<bool>,
}

/// 1 分と 1 時間の集計を書き終えたもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateArtifacts {
    pub agg_1m: WrittenArtifact,
    pub agg_1h: WrittenArtifact,
}

/// 1 つのグループの 1 分と 1 時間の集計を、生の値の行の 1 回の流れから 2 つの Parquet へ書く。
///
/// 持つのは種類ごとに今の区間の集計（列の数だけ）と溜めた出力の行だけ（行は昇順なので、`ptime` が
/// 区間を出たら区間を閉じて出す）。行の約束違反（値の数・昇順）は何も変えずに断る。**書き出しの
/// 失敗の後は使えない**（以後は [`RawParquetError::Failed`]。`finish` は 2 つのファイルを消す）。
pub struct AggregateWriter {
    minute: AggSink,
    hour: AggSink,
    info: ColumnsInfo,
    width: usize,
    first_ms: Option<i64>,
    last_ms: Option<i64>,
    failed: bool,
}

impl AggregateWriter {
    /// フォルダ `dir` の `minute_name`・`hour_name`（ふつうは一時の名前）を作り直して書き始める。
    pub fn create(
        dir: &Arc<dyn ArchiveDir>,
        minute_name: &str,
        hour_name: &str,
        source: &SourceRef,
        group: &RawGroup,
    ) -> Result<Self, RawParquetError> {
        if group.key.is_empty() {
            return Err(RawParquetError::Invalid("グループの鍵が空です".to_string()));
        }
        if minute_name == hour_name {
            return Err(RawParquetError::Invalid(
                "1 分と 1 時間の集計に同じファイルは使えません".to_string(),
            ));
        }
        let minute = AggSink::create(ArtifactKind::Agg1m, dir, minute_name, source, group)?;
        let hour = match AggSink::create(ArtifactKind::Agg1h, dir, hour_name, source, group) {
            Ok(hour) => hour,
            Err(error) => {
                minute.abandon();
                return Err(error);
            }
        };
        Ok(Self {
            minute,
            hour,
            info: ColumnsInfo {
                names: group
                    .columns
                    .iter()
                    .map(|c| c.tstore_column.clone())
                    .collect(),
                bools: group
                    .columns
                    .iter()
                    .map(|c| is_bool_data_type(&c.data_type))
                    .collect(),
            },
            width: group.columns.len(),
            first_ms: None,
            last_ms: None,
            failed: false,
        })
    }

    /// 行を足す。約束は [`RawParquetWriter::write_rows`] と同じ。
    pub fn write_rows(&mut self, rows: &[RawRow]) -> Result<(), RawParquetError> {
        self.write_rows_where(rows, &|_| true)
    }

    /// [`AggregateWriter::write_rows`] と同じで、1 分の集計には `to_minute(ptime)` が真の行だけを
    /// 足す（1 時間の集計には全部の行）。補正の集計（[`crate::correction`]）が、1 時間の区間に広げた
    /// 行の中から、1 分の区間に広げた範囲の行だけを 1 分の集計に入れるために使う。
    pub(crate) fn write_rows_where(
        &mut self,
        rows: &[RawRow],
        to_minute: &dyn Fn(i64) -> bool,
    ) -> Result<(), RawParquetError> {
        if self.failed {
            return Err(RawParquetError::Failed);
        }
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
            let minute = if to_minute(row.ptime_ms) {
                self.minute.push(row, &self.info)
            } else {
                Ok(())
            };
            let result = minute.and_then(|()| self.hour.push(row, &self.info));
            if let Err(error) = result {
                self.failed = true;
                return Err(error);
            }
        }
        self.first_ms.get_or_insert(rows[0].ptime_ms);
        self.last_ms = previous;
        Ok(())
    }

    /// 閉じて、2 つのファイルをディスクへ確定（`sync_all`）し、大きさとハッシュを返す。行が 1 つも
    /// 無ければ 2 つとも消して [`RawParquetError::Empty`]。失敗したら 2 つとも（できれば）消す。
    pub fn finish(self) -> Result<AggregateArtifacts, RawParquetError> {
        let Self {
            minute,
            hour,
            info,
            first_ms,
            last_ms,
            failed,
            ..
        } = self;
        if failed {
            minute.abandon();
            hour.abandon();
            return Err(RawParquetError::Failed);
        }
        let (Some(min_ms), Some(max_ms)) = (first_ms, last_ms) else {
            minute.abandon();
            hour.abandon();
            return Err(RawParquetError::Empty);
        };
        let (minute_dir, minute_name) = (Arc::clone(&minute.dir), minute.name.clone());
        let agg_1m = match minute.finish(&info, min_ms, max_ms) {
            Ok(written) => written,
            Err(error) => {
                hour.abandon();
                return Err(error);
            }
        };
        let agg_1h = match hour.finish(&info, min_ms, max_ms) {
            Ok(written) => written,
            Err(error) => {
                let _ = minute_dir.remove(&minute_name);
                return Err(error);
            }
        };
        Ok(AggregateArtifacts { agg_1m, agg_1h })
    }

    /// 書き手を捨てて 2 つのファイルを消す。
    pub fn abandon(self) {
        self.minute.abandon();
        self.hour.abandon();
    }
}

/// 1 つのグループの生の値・1 分・1 時間の 3 つを書き終えたもの。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupArtifacts {
    pub raw: WrittenArtifact,
    pub agg_1m: WrittenArtifact,
    pub agg_1h: WrittenArtifact,
}

impl GroupArtifacts {
    /// 印の `groups` の 1 つ（生の値の行の範囲）。
    pub fn group_span(&self, group: &RawGroup) -> GroupSpan {
        self.raw.group_span(group)
    }

    /// 印の `files` に足す 3 つ（生の値・1 分・1 時間の順。最終の名前）。
    pub fn entries(
        &self,
        source: &SourceRef,
        generation: u32,
        group: &RawGroup,
    ) -> [ArtifactEntry; 3] {
        [
            self.raw.entry(source, generation, group),
            self.agg_1m.entry(source, generation, group),
            self.agg_1h.entry(source, generation, group),
        ]
    }
}

/// 置き場のフォルダの中の、`kind` の成果物の一時の名前（1 要素）。
pub fn temp_artifact_name(
    source: &SourceRef,
    generation: u32,
    kind: ArtifactKind,
    table_index: u32,
) -> String {
    naming::temp_file_name(&naming::artifact_file_name(
        source,
        generation,
        kind,
        table_index,
    ))
}

/// 1 つのグループの生の値と集計（1 分・1 時間）を、同じ行の流れから 3 つの一時のファイルへ書く。
///
/// 名前は [`temp_artifact_name`]（元・世代・表の番号から決まる）。行の約束違反は
/// 何も変えずに断る。書き出しの失敗の後は使えず、`finish` は 3 つとも消す。行の無いグループは
/// [`RawParquetError::Empty`]（3 つとも消す）。
pub struct GroupWriter {
    raw: RawParquetWriter,
    dir: Arc<dyn ArchiveDir>,
    raw_name: String,
    agg: AggregateWriter,
    failed: bool,
}

impl GroupWriter {
    /// 置き場のフォルダ `dir`（[`crate::publish::ensure_archive_dir`]）に書き始める。
    pub fn create(
        dir: &Arc<dyn ArchiveDir>,
        source: &SourceRef,
        generation: u32,
        group: &RawGroup,
    ) -> Result<Self, RawParquetError> {
        let name = |kind| temp_artifact_name(source, generation, kind, group.table_index);
        let raw_name = name(ArtifactKind::Raw);
        let raw = RawParquetWriter::create(dir, &raw_name, source, group)?;
        let agg = match AggregateWriter::create(
            dir,
            &name(ArtifactKind::Agg1m),
            &name(ArtifactKind::Agg1h),
            source,
            group,
        ) {
            Ok(agg) => agg,
            Err(error) => {
                drop(raw);
                let _ = dir.remove(&raw_name);
                return Err(error);
            }
        };
        Ok(Self {
            raw,
            dir: Arc::clone(dir),
            raw_name,
            agg,
            failed: false,
        })
    }

    /// 行を足す（約束は [`RawParquetWriter::write_rows`] と同じ）。
    pub fn write_rows(&mut self, rows: &[RawRow]) -> Result<(), RawParquetError> {
        if self.failed {
            return Err(RawParquetError::Failed);
        }
        match self.raw.write_rows(rows) {
            Ok(()) => {}
            // 約束違反はどこにも書いていないので、そのまま返す（使い続けてよい）。
            Err(
                error @ (RawParquetError::RowLength { .. } | RawParquetError::NotAscending { .. }),
            ) => {
                return Err(error);
            }
            Err(error) => {
                self.failed = true;
                return Err(error);
            }
        }
        // 生の値が受けた行は集計も受ける（同じ約束）。ここで失敗したら 2 つが食い違うので使えない。
        if let Err(error) = self.agg.write_rows(rows) {
            self.failed = true;
            return Err(error);
        }
        Ok(())
    }

    /// 3 つを閉じてディスクへ確定する。失敗したら 3 つとも（できれば）消す。
    pub fn finish(self) -> Result<GroupArtifacts, RawParquetError> {
        let Self {
            raw,
            dir,
            raw_name,
            agg,
            failed,
        } = self;
        if failed {
            drop(raw);
            let _ = dir.remove(&raw_name);
            agg.abandon();
            return Err(RawParquetError::Failed);
        }
        let raw = match raw.finish() {
            Ok(raw) => raw,
            Err(error) => {
                agg.abandon();
                return Err(error);
            }
        };
        let aggs = match agg.finish() {
            Ok(aggs) => aggs,
            Err(error) => {
                let _ = dir.remove(&raw_name);
                return Err(error);
            }
        };
        Ok(GroupArtifacts {
            raw,
            agg_1m: aggs.agg_1m,
            agg_1h: aggs.agg_1h,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dir::PathDir;
    use crate::manifest::testing::source;
    use crate::manifest::{Manifest, MANIFEST_FORMAT_VERSION};
    use crate::publish::{ensure_archive_dir, publish_generation};
    use crate::raw_parquet::{FileSha256, RAW_METADATA_KEY};
    use crate::verify::{CheckedManifest, DirProbe};
    use arrow_array::{Array, Float64Array, StringArray, UInt64Array};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::fs::File;
    use std::path::{Path, PathBuf};

    fn column(i: usize, name: &str, data_type: &str) -> RawColumn {
        RawColumn {
            tstore_column: format!("c{i}"),
            tag_key: format!("tag-{i}"),
            tag_name: name.to_string(),
            data_type: data_type.to_string(),
            unit: None,
            decimals: 1,
        }
    }

    /// `types` は列ごとの `data_type`。
    fn group(key: &str, table_index: u32, types: &[&str]) -> RawGroup {
        RawGroup {
            key: key.to_string(),
            name: format!("{key} の名前"),
            period_ms: 1000,
            table_index,
            columns: types
                .iter()
                .enumerate()
                .map(|(i, t)| column(i + 1, &format!("t{}", i + 1), t))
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

    /// 読み戻した集計の 1 行。
    #[derive(Debug, Clone, PartialEq)]
    struct Out {
        bucket: i64,
        column: String,
        count: u64,
        min: f64,
        max: f64,
        sum: f64,
        first_ptime: i64,
        first_value: f64,
        last_ptime: i64,
        last_value: f64,
        ones: Option<u64>,
        transitions: Option<u64>,
        rise: Option<f64>,
        falls: Option<u64>,
        fall_sum: Option<f64>,
    }

    fn read_back(path: &Path) -> (SchemaRef, Vec<Out>, AggFileMetadata) {
        let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
        let kv = builder
            .metadata()
            .file_metadata()
            .key_value_metadata()
            .unwrap()
            .iter()
            .find(|kv| kv.key == AGG_METADATA_KEY)
            .and_then(|kv| kv.value.clone())
            .unwrap();
        let schema = builder.schema().clone();
        let mut out = Vec::new();
        for batch in builder.build().unwrap() {
            let batch = batch.unwrap();
            let ts = |i: usize| {
                batch
                    .column(i)
                    .as_any()
                    .downcast_ref::<TimestampMillisecondArray>()
                    .unwrap()
                    .clone()
            };
            let f = |i: usize| {
                batch
                    .column(i)
                    .as_any()
                    .downcast_ref::<Float64Array>()
                    .unwrap()
                    .clone()
            };
            let u = |i: usize| {
                batch
                    .column(i)
                    .as_any()
                    .downcast_ref::<UInt64Array>()
                    .unwrap()
                    .clone()
            };
            let names = batch
                .column(1)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .clone();
            let opt = |a: &UInt64Array, j: usize| (!a.is_null(j)).then(|| a.value(j));
            let (bucket, count, min, max, sum) = (ts(0), u(2), f(3), f(4), f(5));
            let (fp, fv, lp, lv, ones, tr) = (ts(6), f(7), ts(8), f(9), u(10), u(11));
            let (rise, falls, fall_sum) = (f(12), u(13), f(14));
            let optf = |a: &Float64Array, j: usize| (!a.is_null(j)).then(|| a.value(j));
            for j in 0..batch.num_rows() {
                out.push(Out {
                    bucket: bucket.value(j),
                    column: names.value(j).to_string(),
                    count: count.value(j),
                    min: min.value(j),
                    max: max.value(j),
                    sum: sum.value(j),
                    first_ptime: fp.value(j),
                    first_value: fv.value(j),
                    last_ptime: lp.value(j),
                    last_value: lv.value(j),
                    ones: opt(&ones, j),
                    transitions: opt(&tr, j),
                    rise: optf(&rise, j),
                    falls: opt(&falls, j),
                    fall_sum: optf(&fall_sum, j),
                });
            }
        }
        (schema, out, AggFileMetadata::from_json(&kv).unwrap())
    }

    /// 素直な作り方の集計（試験の正）: 区間ごとに値を集めてから数える。
    fn reference(group: &RawGroup, rows: &[RawRow], bucket_ms: i64) -> Vec<Out> {
        let mut by_bucket: BTreeMap<i64, Vec<&RawRow>> = BTreeMap::new();
        for r in rows {
            by_bucket
                .entry(bucket_start(r.ptime_ms, bucket_ms))
                .or_default()
                .push(r);
        }
        let mut out = Vec::new();
        for (bucket, rows) in by_bucket {
            for (i, c) in group.columns.iter().enumerate() {
                let samples: Vec<(i64, f64)> = rows
                    .iter()
                    .filter_map(|r| r.values[i].map(|v| (r.ptime_ms, v)))
                    .collect();
                if samples.is_empty() {
                    continue;
                }
                let values: Vec<f64> = samples.iter().map(|s| s.1).collect();
                let is_bool = is_bool_data_type(&c.data_type);
                let ones = values.iter().filter(|v| **v != 0.0).count() as u64;
                let transitions = values
                    .windows(2)
                    .filter(|w| (w[0] != 0.0) != (w[1] != 0.0))
                    .count() as u64;
                let (mut rise, mut falls, mut fall_sum) = (0.0, 0u64, 0.0);
                for w in values.windows(2) {
                    if w[1] > w[0] {
                        rise += w[1] - w[0];
                    } else if w[1] < w[0] {
                        falls += 1;
                        fall_sum += w[0] - w[1];
                    }
                }
                out.push(Out {
                    bucket,
                    column: c.tstore_column.clone(),
                    count: values.len() as u64,
                    min: values.iter().copied().fold(f64::INFINITY, f64::min),
                    max: values.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    sum: values.iter().sum(),
                    first_ptime: samples[0].0,
                    first_value: samples[0].1,
                    last_ptime: samples[samples.len() - 1].0,
                    last_value: samples[samples.len() - 1].1,
                    ones: is_bool.then_some(ones),
                    transitions: is_bool.then_some(transitions),
                    rise: (!is_bool).then_some(rise),
                    falls: (!is_bool).then_some(falls),
                    fall_sum: (!is_bool).then_some(fall_sum),
                });
            }
        }
        out
    }

    /// 同じフォルダの 2 つのパスへ書く [`AggregateWriter`]。
    fn agg_at(
        minute: &Path,
        hour: &Path,
        source: &SourceRef,
        g: &RawGroup,
    ) -> Result<AggregateWriter, RawParquetError> {
        assert_eq!(minute.parent(), hour.parent());
        let dir = PathDir::shared(minute.parent().unwrap());
        let name = |p: &Path| p.file_name().unwrap().to_str().unwrap().to_string();
        AggregateWriter::create(&dir, &name(minute), &name(hour), source, g)
    }

    /// `dir` の中の一時の名前のパス。
    fn temp_artifact_path(
        dir: &Path,
        source: &SourceRef,
        generation: u32,
        kind: ArtifactKind,
        table_index: u32,
    ) -> PathBuf {
        dir.join(temp_artifact_name(source, generation, kind, table_index))
    }

    fn sha256_of(path: &Path) -> String {
        hex::encode(Sha256::digest(fs::read(path).unwrap()))
    }

    fn write_agg(dir: &Path, g: &RawGroup, batches: &[&[RawRow]]) -> AggregateArtifacts {
        let mut writer = agg_at(&dir.join("m.parquet"), &dir.join("h.parquet"), &src(), g).unwrap();
        for batch in batches {
            writer.write_rows(batch).unwrap();
        }
        writer.finish().unwrap()
    }

    #[test]
    fn bucket_start_aligns_to_the_utc_epoch() {
        assert_eq!(bucket_start(0, MINUTE_MS), 0);
        assert_eq!(bucket_start(59_999, MINUTE_MS), 0);
        assert_eq!(bucket_start(60_000, MINUTE_MS), 60_000);
        assert_eq!(bucket_start(3_599_999, HOUR_MS), 0);
        assert_eq!(bucket_start(3_600_000, HOUR_MS), 3_600_000);
        // 2026-12-05T00:00:00Z = 1_764_892_800_000。JST の 0 時（前の日の 15 時 UTC）も正時。
        assert_eq!(
            bucket_start(1_764_892_800_000 + 1_234, HOUR_MS),
            1_764_892_800_000
        );
        // 負は下へ切り捨てる。
        assert_eq!(bucket_start(-1, MINUTE_MS), -60_000);
        assert_eq!(bucket_ms_of(ArtifactKind::Raw), None);
        assert!(is_bool_data_type("bit"));
        assert!(is_bool_data_type("bool"));
        assert!(!is_bool_data_type("BIT"));
        assert!(!is_bool_data_type("i16"));
    }

    #[test]
    fn hand_computed_buckets_with_nulls_first_last_and_bool() {
        let dir = tempfile::tempdir().unwrap();
        // c1: f64、c2: bit、c3: 全部 NULL。
        let g = group("g", 1, &["f64", "bit", "f64"]);
        let rows = [
            // 区間 0（0〜59,999）
            row(1_000, &[Some(2.0), Some(0.0), None]),
            row(2_000, &[None, Some(1.0), None]),
            row(3_000, &[Some(-1.0), Some(1.0), None]),
            row(4_000, &[Some(5.0), Some(0.0), None]),
            // 区間 60,000: c1 は NULL だけ → 行なし。境目ちょうどの切り替わり（0 → 1）。
            row(60_000, &[None, Some(1.0), None]),
            row(61_000, &[None, None, None]),
            // 区間 120,000: 全部の列が NULL → 行なし。
            row(120_000, &[None, None, None]),
            // 区間 180,000
            row(180_500, &[Some(7.5), Some(2.0), None]),
        ];
        let written = write_agg(dir.path(), &g, &[&rows[..3], &rows[3..]]);
        let (_, minute, meta) = read_back(&dir.path().join("m.parquet"));
        let out = |bucket: i64,
                   column: &str,
                   count: u64,
                   (min, max, sum): (f64, f64, f64),
                   first: (i64, f64),
                   last: (i64, f64),
                   bools: Option<(u64, u64)>,
                   counter: Option<(f64, u64, f64)>| Out {
            bucket,
            column: column.to_string(),
            count,
            min,
            max,
            sum,
            first_ptime: first.0,
            first_value: first.1,
            last_ptime: last.0,
            last_value: last.1,
            ones: bools.map(|(o, _)| o),
            transitions: bools.map(|(_, t)| t),
            rise: counter.map(|c| c.0),
            falls: counter.map(|c| c.1),
            fall_sum: counter.map(|c| c.2),
        };
        let expected = vec![
            out(
                0,
                "c1",
                3,
                (-1.0, 5.0, 6.0),
                (1_000, 2.0),
                (4_000, 5.0),
                None,
                Some((6.0, 1, 3.0)),
            ),
            // 0,1,1,0: 1 は 2 つ、切り替わりは 2。
            out(
                0,
                "c2",
                4,
                (0.0, 1.0, 2.0),
                (1_000, 0.0),
                (4_000, 0.0),
                Some((2, 2)),
                None,
            ),
            // 区間の中は 1 つだけ: 切り替わり 0（境目の 0 → 1 は前の last と比べて分かる）。
            out(
                60_000,
                "c2",
                1,
                (1.0, 1.0, 1.0),
                (60_000, 1.0),
                (60_000, 1.0),
                Some((1, 0)),
                None,
            ),
            out(
                180_000,
                "c1",
                1,
                (7.5, 7.5, 7.5),
                (180_500, 7.5),
                (180_500, 7.5),
                None,
                Some((0.0, 0, 0.0)),
            ),
            // 0 でない値は 1 とみなす。
            out(
                180_000,
                "c2",
                1,
                (2.0, 2.0, 2.0),
                (180_500, 2.0),
                (180_500, 2.0),
                Some((1, 0)),
                None,
            ),
        ];
        assert_eq!(minute, expected);
        assert_eq!(minute, reference(&g, &rows, MINUTE_MS));
        assert_eq!(written.agg_1m.rows, 5);
        assert_eq!(written.agg_1m.kind, ArtifactKind::Agg1m);
        assert_eq!(
            (written.agg_1m.ptime_min_ms, written.agg_1m.ptime_max_ms),
            (1_000, 180_500)
        );
        assert_eq!(meta.kind, ArtifactKind::Agg1m);
        assert_eq!(meta.bucket_ms, MINUTE_MS);
        assert_eq!(meta.columns, g.columns);

        // 1 時間: 全部が 1 つの区間。
        let (_, hour, meta) = read_back(&dir.path().join("h.parquet"));
        assert_eq!(
            hour,
            vec![
                out(
                    0,
                    "c1",
                    4,
                    (-1.0, 7.5, 13.5),
                    (1_000, 2.0),
                    (180_500, 7.5),
                    None,
                    Some((8.5, 1, 3.0))
                ),
                // 0,1,1,0,1,2: 1 は 4 つ、切り替わり 3（1 → 2 は切り替わりでない）。
                out(
                    0,
                    "c2",
                    6,
                    (0.0, 2.0, 5.0),
                    (1_000, 0.0),
                    (180_500, 2.0),
                    Some((4, 3)),
                    None
                ),
            ]
        );
        assert_eq!(written.agg_1h.rows, 2);
        assert_eq!(meta.kind, ArtifactKind::Agg1h);
        assert_eq!(meta.bucket_ms, HOUR_MS);
        for (path, w) in [
            ("m.parquet", &written.agg_1m),
            ("h.parquet", &written.agg_1h),
        ] {
            let path = dir.path().join(path);
            assert_eq!(w.size, fs::metadata(&path).unwrap().len());
            assert_eq!(w.hash, sha256_of(&path));
        }
    }

    /// メモリの上で作る行（[`AggPieceBuilder`]、#1232 段 2a）は、書き出した 1 時間の集計の
    /// ファイルから読んだ行と同じ（bool・NULL・桶の境を含む）。
    #[test]
    fn piece_builder_matches_the_written_hour_file() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f32", "bit"]);
        let rows: Vec<RawRow> = (0..1_100i64)
            .map(|i| {
                let p = 1_764_892_800_000 - 30_000 + i * 7_000;
                row(
                    p,
                    &[
                        (i % 5 != 0).then_some(((i * 37) % 101) as f64 - 50.0),
                        (i % 3 != 1).then_some(((i / 4) % 2) as f64),
                    ],
                )
            })
            .collect();
        write_agg(dir.path(), &g, &[&rows]);
        let file = crate::dir::ArchiveFile::new(PathDir::shared(dir.path()), "h.parquet");
        for (c, column) in g.columns.iter().enumerate() {
            let read =
                crate::agg_read::read_agg_pieces(&file, &column.tag_key, 0, 600_000 * HOUR_MS)
                    .unwrap();
            let mut built: Vec<AggPiece> = Vec::new();
            let mut current: Option<AggPieceBuilder> = None;
            for r in &rows {
                let Some(v) = r.values[c] else { continue };
                match current.as_mut() {
                    Some(b) if b.bucket_start_ms() == bucket_start(r.ptime_ms, HOUR_MS) => {
                        b.add(r.ptime_ms, v)
                    }
                    _ => {
                        built.extend(current.take().map(AggPieceBuilder::finish));
                        current = Some(AggPieceBuilder::new(
                            HOUR_MS,
                            g.period_ms,
                            &column.data_type,
                            r.ptime_ms,
                            v,
                        ));
                    }
                }
            }
            built.extend(current.map(AggPieceBuilder::finish));
            assert_eq!(built.len(), 4);
            assert_eq!(read.pieces, built, "{}", column.tag_key);
        }
    }

    #[test]
    fn many_rows_match_the_reference_for_both_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f32", "bit", "i16"]);
        // 前の時間の 30 秒 + 2 時間と少し（4 つの時間）、7 秒周期、NULL と bool の切り替わりを混ぜる。出力はバッチの大きさを超える。
        let rows: Vec<RawRow> = (0..1_100i64)
            .map(|i| {
                let p = 1_764_892_800_000 - 30_000 + i * 7_000;
                row(
                    p,
                    &[
                        (i % 5 != 0).then_some((i as f64) * 0.25 - 40.0),
                        (i % 3 != 1).then_some(((i / 4) % 2) as f64),
                        (i % 11 == 0).then_some(i as f64),
                    ],
                )
            })
            .collect();
        let chunks: Vec<&[RawRow]> = rows.chunks(97).collect();
        let written = write_agg(dir.path(), &g, &chunks);
        let (schema, minute, _) = read_back(&dir.path().join("m.parquet"));
        let (_, hour, _) = read_back(&dir.path().join("h.parquet"));
        assert_eq!(minute, reference(&g, &rows, MINUTE_MS));
        // 1 時間は生の値から直接作ったものと同じ。
        assert_eq!(hour, reference(&g, &rows, HOUR_MS));
        assert_eq!(
            hour.iter()
                .map(|o| o.bucket)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            4
        );
        assert_eq!(written.agg_1m.rows, minute.len() as u64);
        assert_eq!(written.agg_1h.rows, hour.len() as u64);
        // 1 時間の件数・和は 1 分の和と合う（合わせ方の確かめ）。
        let total = |v: &[Out], col: &str| -> (u64, f64) {
            v.iter()
                .filter(|o| o.column == col)
                .fold((0, 0.0), |(c, s), o| (c + o.count, s + o.sum))
        };
        assert_eq!(total(&minute, "c3"), total(&hour, "c3"));

        let names: Vec<_> = schema.fields().iter().map(|f| f.name().clone()).collect();
        assert_eq!(
            names,
            [
                "bucket",
                "column",
                "count",
                "min",
                "max",
                "sum",
                "first_ptime",
                "first_value",
                "last_ptime",
                "last_value",
                "ones",
                "transitions",
                "rise",
                "falls",
                "fall_sum"
            ]
        );
        let utc = DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()));
        assert_eq!(schema.field(0).data_type(), &utc);
        assert_eq!(schema.field(6).data_type(), &utc);
        assert_eq!(schema.field(2).data_type(), &DataType::UInt64);
        let nullable: Vec<bool> = schema.fields().iter().map(|f| f.is_nullable()).collect();
        assert_eq!(
            nullable,
            [
                false, false, false, false, false, false, false, false, false, false, true, true,
                true, true, true
            ]
        );
    }

    #[test]
    fn metadata_format_version_is_2() {
        assert_eq!(AGG_FORMAT_VERSION, 2);
    }

    #[test]
    fn metadata_json_shape_is_pinned() {
        let meta = AggFileMetadata::new(ArtifactKind::Agg1h, &src(), &group("g", 3, &["bit"]));
        let value: serde_json::Value = serde_json::from_str(&meta.to_json().unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "format_version": 2,
                "kind": "agg_1h",
                "bucket_ms": 3_600_000,
                "source": {
                    "file_name": "20261205-001.sqlite3",
                    "file_id": "0123456789abcdef",
                    "created_at_ms": 1000
                },
                "group": { "key": "g", "name": "g の名前", "period_ms": 1000, "table_index": 3 },
                "columns": [{
                    "tstore_column": "c1", "tag_key": "tag-1", "tag_name": "t1",
                    "data_type": "bit", "unit": null, "decimals": 1
                }]
            })
        );
        assert_eq!(
            AggFileMetadata::from_json(&value.to_string()).unwrap(),
            meta
        );
        let refused = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut v = value.clone();
            edit(&mut v);
            AggFileMetadata::from_json(&v.to_string()).is_err()
        };
        assert!(refused(&|v| v["format_version"] = serde_json::json!(1)));
        assert!(refused(&|v| {
            v.as_object_mut().unwrap().remove("format_version");
        }));
        assert!(refused(&|v| v["extra"] = serde_json::json!(1)));
        assert!(refused(&|v| {
            v.as_object_mut().unwrap().remove("bucket_ms");
        }));
        // 種類と幅の食い違い・生の値の種類。
        assert!(refused(&|v| v["bucket_ms"] = serde_json::json!(60_000)));
        assert!(refused(&|v| v["kind"] = serde_json::json!("raw")));
        assert!(refused(&|v| v["columns"][0]["extra"] = serde_json::json!(1)));
    }

    #[test]
    fn an_all_null_group_writes_valid_empty_aggregates() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64", "bit"]);
        let written = write_agg(
            dir.path(),
            &g,
            &[&[row(10, &[None, None]), row(70_000, &[None, None])]],
        );
        for (name, w) in [
            ("m.parquet", &written.agg_1m),
            ("h.parquet", &written.agg_1h),
        ] {
            let path = dir.path().join(name);
            let (schema, out, meta) = read_back(&path);
            assert!(out.is_empty());
            assert_eq!(schema.fields().len(), 15);
            assert_eq!(meta.columns, g.columns);
            assert_eq!(w.rows, 0);
            assert_eq!((w.ptime_min_ms, w.ptime_max_ms), (10, 70_000));
            assert_eq!(w.hash, sha256_of(&path));
        }
    }

    #[test]
    fn bad_rows_are_refused_without_changing_anything() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64"]);
        let mut writer = agg_at(&dir.path().join("m"), &dir.path().join("h"), &src(), &g).unwrap();
        writer.write_rows(&[row(10, &[Some(1.0)])]).unwrap();
        assert!(matches!(
            writer.write_rows(&[row(11, &[Some(5.0)]), row(12, &[])]),
            Err(RawParquetError::RowLength { .. })
        ));
        assert!(matches!(
            writer.write_rows(&[row(20, &[Some(5.0)]), row(20, &[Some(5.0)])]),
            Err(RawParquetError::NotAscending { .. })
        ));
        assert!(matches!(
            writer.write_rows(&[row(10, &[Some(5.0)])]),
            Err(RawParquetError::NotAscending { .. })
        ));
        writer.write_rows(&[row(11, &[Some(3.0)])]).unwrap();
        writer.finish().unwrap();
        let (_, out, _) = read_back(&dir.path().join("m"));
        // 断った呼び出しの 5.0 は入っていない。
        assert_eq!((out[0].count, out[0].sum, out[0].max), (2, 4.0, 3.0));
    }

    #[test]
    fn empty_and_failed_writers_remove_both_files() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64"]);
        let (m, h) = (dir.path().join("m"), dir.path().join("h"));
        let writer = agg_at(&m, &h, &src(), &g).unwrap();
        assert!(matches!(writer.finish(), Err(RawParquetError::Empty)));
        assert!(!m.exists() && !h.exists());

        let mut writer = agg_at(&m, &h, &src(), &g).unwrap();
        writer.write_rows(&[row(1, &[Some(1.0)])]).unwrap();
        // 書き出しの失敗を起こしたことにする（本物の失敗は write_rows が同じ印を立てる）。
        writer.failed = true;
        assert!(matches!(
            writer.write_rows(&[row(2, &[Some(1.0)])]),
            Err(RawParquetError::Failed)
        ));
        assert!(matches!(writer.finish(), Err(RawParquetError::Failed)));
        assert!(!m.exists() && !h.exists());

        assert!(matches!(
            agg_at(&m, &m, &src(), &g),
            Err(RawParquetError::Invalid(_))
        ));
        assert!(matches!(
            agg_at(&m, &h, &src(), &group("", 1, &["f64"])),
            Err(RawParquetError::Invalid(_))
        ));
    }

    #[test]
    fn group_writer_poisons_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let source = src();
        let g = group("g", 1, &["f64"]);
        let temps = || {
            [ArtifactKind::Raw, ArtifactKind::Agg1m, ArtifactKind::Agg1h]
                .map(|k| temp_artifact_path(dir.path(), &source, 1, k, 1))
        };
        // 行の無いグループ。
        let writer = GroupWriter::create(&PathDir::shared(dir.path()), &source, 1, &g).unwrap();
        assert!(temps().iter().all(|p| p.exists()));
        assert!(matches!(writer.finish(), Err(RawParquetError::Empty)));
        assert!(temps().iter().all(|p| !p.exists()));
        // 約束違反は使い続けられる、書き出しの失敗の後は使えない。
        let mut writer = GroupWriter::create(&PathDir::shared(dir.path()), &source, 1, &g).unwrap();
        writer.write_rows(&[row(5, &[Some(1.0)])]).unwrap();
        assert!(matches!(
            writer.write_rows(&[row(5, &[Some(1.0)])]),
            Err(RawParquetError::NotAscending { .. })
        ));
        writer.write_rows(&[row(6, &[Some(1.0)])]).unwrap();
        writer.failed = true;
        assert!(matches!(
            writer.write_rows(&[row(7, &[Some(1.0)])]),
            Err(RawParquetError::Failed)
        ));
        assert!(matches!(writer.finish(), Err(RawParquetError::Failed)));
        assert!(temps().iter().all(|p| !p.exists()));
    }

    #[test]
    fn non_finite_aggregates_fail_and_remove_both_files() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64"]);
        let (m, h) = (dir.path().join("m"), dir.path().join("h"));
        let big = Some(1e308);
        // 途中で区間が閉じるとき（3 つ目の行が次の 1 分の区間を開く）。
        let mut writer = agg_at(&m, &h, &src(), &g).unwrap();
        assert!(matches!(
            writer.write_rows(&[
                row(0, &[big]),
                row(1_000, &[big]),
                row(61_000, &[Some(1.0)])
            ]),
            Err(RawParquetError::NonFiniteAggregate { bucket_ms: 0, .. })
        ));
        assert!(matches!(
            writer.write_rows(&[row(70_000, &[Some(1.0)])]),
            Err(RawParquetError::Failed)
        ));
        assert!(matches!(writer.finish(), Err(RawParquetError::Failed)));
        assert!(!m.exists() && !h.exists());
        // 最後の区間が finish で閉じるとき。
        let mut writer = agg_at(&m, &h, &src(), &g).unwrap();
        writer
            .write_rows(&[row(0, &[big]), row(1_000, &[big])])
            .unwrap();
        assert!(matches!(
            writer.finish(),
            Err(RawParquetError::NonFiniteAggregate { .. })
        ));
        assert!(!m.exists() && !h.exists());
        // 1 分ごとは有限でも、1 時間の和があふれる。
        let mut writer = agg_at(&m, &h, &src(), &g).unwrap();
        writer
            .write_rows(&[row(0, &[big]), row(60_000, &[big])])
            .unwrap();
        assert!(matches!(
            writer.finish(),
            Err(RawParquetError::NonFiniteAggregate { .. })
        ));
        assert!(!m.exists() && !h.exists());
        // 無限大の入力。
        let mut writer = agg_at(&m, &h, &src(), &g).unwrap();
        writer
            .write_rows(&[row(0, &[Some(f64::INFINITY)])])
            .unwrap();
        assert!(matches!(
            writer.finish(),
            Err(RawParquetError::NonFiniteAggregate { .. })
        ));
        assert!(!m.exists() && !h.exists());
    }

    #[test]
    fn group_writer_with_non_finite_input_removes_all_files() {
        let dir = tempfile::tempdir().unwrap();
        let source = src();
        let g = group("g", 1, &["f64"]);
        let temps = || {
            [ArtifactKind::Raw, ArtifactKind::Agg1m, ArtifactKind::Agg1h]
                .map(|k| temp_artifact_path(dir.path(), &source, 1, k, 1))
        };
        let mut writer = GroupWriter::create(&PathDir::shared(dir.path()), &source, 1, &g).unwrap();
        writer
            .write_rows(&[row(0, &[Some(1e308)]), row(1_000, &[Some(1e308)])])
            .unwrap();
        assert!(matches!(
            writer.finish(),
            Err(RawParquetError::NonFiniteAggregate { .. })
        ));
        assert!(temps().iter().all(|p| !p.exists()));
        // 途中で閉じる場合は書き手が使えなくなる。
        let mut writer = GroupWriter::create(&PathDir::shared(dir.path()), &source, 1, &g).unwrap();
        assert!(matches!(
            writer.write_rows(&[
                row(0, &[Some(f64::NEG_INFINITY)]),
                row(61_000, &[Some(1.0)])
            ]),
            Err(RawParquetError::NonFiniteAggregate { .. })
        ));
        assert!(matches!(
            writer.write_rows(&[row(70_000, &[Some(1.0)])]),
            Err(RawParquetError::Failed)
        ));
        assert!(matches!(writer.finish(), Err(RawParquetError::Failed)));
        assert!(temps().iter().all(|p| !p.exists()));
    }

    #[test]
    fn counter_wrap_rise_falls_and_fall_sum() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["u16"]);
        let rows = [
            row(1_000, &[Some(9990.0)]),
            row(2_000, &[Some(9995.0)]),
            row(3_000, &[Some(3.0)]),
            row(4_000, &[Some(8.0)]),
        ];
        write_agg(dir.path(), &g, &[&rows]);
        let (_, minute, _) = read_back(&dir.path().join("m.parquet"));
        assert_eq!(minute.len(), 1);
        let o = &minute[0];
        assert_eq!(
            (o.rise, o.falls, o.fall_sum),
            (Some(10.0), Some(1), Some(9992.0))
        );
        assert_eq!(o.ones, None);
        assert_eq!(o.transitions, None);
        // 一周 R = 10000 のとき、読む側の増分 = rise + falls × R − fall_sum。
        let delta = o.rise.unwrap() + o.falls.unwrap() as f64 * 10_000.0 - o.fall_sum.unwrap();
        assert_eq!(delta, 18.0);
        assert_eq!(minute, reference(&g, &rows, MINUTE_MS));
    }

    #[test]
    fn nulls_are_skipped_for_counter_pairs_and_not_filled() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["u16"]);
        let mut rows = vec![row(0, &[Some(100.0)])];
        // 長い NULL の連なり（埋めない）。
        for i in 1..50 {
            rows.push(row(i * 1_000, &[None]));
        }
        rows.push(row(50_000, &[Some(130.0)]));
        rows.push(row(51_000, &[Some(130.0)]));
        rows.push(row(52_000, &[None]));
        rows.push(row(53_000, &[Some(120.0)]));
        write_agg(dir.path(), &g, &[&rows]);
        let (_, minute, _) = read_back(&dir.path().join("m.parquet"));
        assert_eq!(minute.len(), 1);
        let o = &minute[0];
        // 100 → 130（NULL をまたぐ）、130 → 130（等しい）、130 → 120（NULL をまたぐ）。
        assert_eq!(o.count, 4);
        assert_eq!(
            (o.rise, o.falls, o.fall_sum),
            (Some(30.0), Some(1), Some(10.0))
        );
        assert_eq!(minute, reference(&g, &rows, MINUTE_MS));
    }

    #[test]
    fn single_value_bucket_has_zero_counter_columns() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64"]);
        write_agg(dir.path(), &g, &[&[row(5_000, &[Some(42.0)])]]);
        let (_, minute, _) = read_back(&dir.path().join("m.parquet"));
        assert_eq!(
            (minute[0].rise, minute[0].falls, minute[0].fall_sum),
            (Some(0.0), Some(0), Some(0.0))
        );
    }

    #[test]
    fn boundary_pair_counts_in_neither_bucket() {
        let dir = tempfile::tempdir().unwrap();
        // c1: カウンタ、c2: bit。
        let g = group("g", 1, &["u16", "bit"]);
        let rows = [
            row(58_000, &[Some(10.0), Some(0.0)]),
            row(59_999, &[Some(20.0), Some(1.0)]),
            // ちょうど区間の頭は新しい区間に入る。
            row(60_000, &[Some(5.0), Some(0.0)]),
            row(61_000, &[Some(8.0), Some(1.0)]),
        ];
        write_agg(dir.path(), &g, &[&rows]);
        let (_, minute, _) = read_back(&dir.path().join("m.parquet"));
        let get = |bucket: i64, col: &str| {
            minute
                .iter()
                .find(|o| o.bucket == bucket && o.column == col)
                .unwrap()
                .clone()
        };
        let a = get(0, "c1");
        assert_eq!((a.count, a.last_value), (2, 20.0));
        assert_eq!(
            (a.rise, a.falls, a.fall_sum),
            (Some(10.0), Some(0), Some(0.0))
        );
        let b = get(60_000, "c1");
        assert_eq!((b.count, b.first_ptime, b.first_value), (2, 60_000, 5.0));
        // 20 → 5 の組は新しい区間にも前の区間にも数えない。
        assert_eq!(
            (b.rise, b.falls, b.fall_sum),
            (Some(3.0), Some(0), Some(0.0))
        );
        // bool: 区間の中の切り替わりだけ（境目の 1 → 0 は数えない）。
        assert_eq!(get(0, "c2").transitions, Some(1));
        assert_eq!(get(60_000, "c2").transitions, Some(1));
        assert_eq!(minute, reference(&g, &rows, MINUTE_MS));
    }

    #[test]
    fn counter_columns_are_null_for_bool_and_bool_columns_for_numeric() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64", "bit", "bool"]);
        let rows = [
            row(1_000, &[Some(1.0), Some(0.0), Some(1.0)]),
            row(2_000, &[Some(2.0), Some(1.0), Some(0.0)]),
        ];
        write_agg(dir.path(), &g, &[&rows]);
        let (_, minute, _) = read_back(&dir.path().join("m.parquet"));
        for o in &minute {
            if o.column == "c1" {
                assert!(o.ones.is_none() && o.transitions.is_none());
                assert!(o.rise.is_some() && o.falls.is_some() && o.fall_sum.is_some());
            } else {
                assert!(o.ones.is_some() && o.transitions.is_some());
                assert!(o.rise.is_none() && o.falls.is_none() && o.fall_sum.is_none());
            }
        }
    }

    #[test]
    fn overflowing_difference_fails_without_leaving_files() {
        let dir = tempfile::tempdir().unwrap();
        let g = group("g", 1, &["f64"]);
        // 1e308 → -1e308 の落ち幅は 2e308 であふれる（和は 0 で有限、min・max も有限）。
        for rows in [
            [row(0, &[Some(1e308)]), row(1_000, &[Some(-1e308)])],
            // 逆向きの増え幅のあふれ。
            [row(0, &[Some(-1e308)]), row(1_000, &[Some(1e308)])],
        ] {
            let (m, h) = (dir.path().join("m"), dir.path().join("h"));
            let mut writer = agg_at(&m, &h, &src(), &g).unwrap();
            writer.write_rows(&rows).unwrap();
            assert!(matches!(
                writer.finish(),
                Err(RawParquetError::NonFiniteAggregate { .. })
            ));
            assert!(!m.exists() && !h.exists());
        }
    }

    #[test]
    fn writes_raw_and_aggregates_publishes_and_checks_a_generation() {
        let root = tempfile::tempdir().unwrap();
        let source = src();
        let generation = 1;
        let dir = ensure_archive_dir(&PathDir::new(root.path()), &source).unwrap();
        let groups = [
            group("fast", 1, &["f64", "bit"]),
            group("slow", 2, &["f32"]),
        ];
        let mut spans = Vec::new();
        let mut files = Vec::new();
        // 元の中身のハッシュも同じ流れで作る（設計書 §4.3）。
        let mut content = crate::ContentHasher::new();
        for (i, g) in groups.iter().enumerate() {
            let mut writer = GroupWriter::create(&dir, &source, generation, g).unwrap();
            content.begin_group(g).unwrap();
            let width = g.columns.len();
            let batches = [
                vec![row(100 + i as i64, &vec![Some(1.0); width])],
                vec![
                    row(70_000, &vec![None; width]),
                    row(3_700_000, &vec![Some(0.0); width]),
                ],
            ];
            for batch in &batches {
                writer.write_rows(batch).unwrap();
                content.add_rows(batch).unwrap();
            }
            let written = writer.finish().unwrap();
            assert_eq!(written.agg_1m.rows, 2 * width as u64);
            assert_eq!(written.agg_1h.rows, 2 * width as u64);
            spans.push(written.group_span(g));
            files.extend(written.entries(&source, generation, g));
        }
        let manifest = Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            source: source.clone(),
            source_version: content.finish_version(),
            generation,
            groups: spans,
            files,
            written_at_ms: 2_000,
        };
        publish_generation(&*dir, &manifest).unwrap();
        let hasher = FileSha256::new(&*dir);
        let checked =
            CheckedManifest::check(manifest.clone(), &DirProbe::new(&*dir), Some(&hasher)).unwrap();
        let dir = dir.display_path();
        assert!(checked.is_complete());
        assert_eq!(checked.manifest().group("slow").unwrap().ptime_min_ms, 101);
        assert_eq!(manifest.files.len(), 6);
        // 一時の名前は残らない。
        assert!(fs::read_dir(&dir).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
        // 公開した名前のファイルが、種類どおりに読める。
        for file in &manifest.files {
            let path = dir.join(&file.path);
            let builder =
                ParquetRecordBatchReaderBuilder::try_new(File::open(&path).unwrap()).unwrap();
            let keys: Vec<String> = builder
                .metadata()
                .file_metadata()
                .key_value_metadata()
                .unwrap()
                .iter()
                .map(|kv| kv.key.clone())
                .collect();
            if file.kind == ArtifactKind::Raw {
                assert!(keys.contains(&RAW_METADATA_KEY.to_string()));
            } else {
                let (_, _, meta) = read_back(&path);
                assert_eq!(meta.kind, file.kind);
                assert_eq!(meta.group.key, file.group_key);
            }
        }
    }
}
