use super::*;
use crate::aggregate::{AggregateWriter, AGG_FORMAT_VERSION, HOUR_MS};
use crate::dir::PathDir;
use crate::manifest::testing::source;
use crate::manifest::{ArtifactEntry, ArtifactKind};
use crate::raw_parquet::{RawGroup, RawGroupMetadata, RawRow};
use crate::rollup::Integration;
use crate::source::SourceRef;
use arrow_array::ArrayRef;
use arrow_array::Int64Array;
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use parquet::arrow::ArrowWriter;
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use std::sync::Arc;
use tempfile::TempDir;

const T10: i64 = 1_765_015_200_000; // 2025-12-06 10:00:00 UTC（正時）
const T11: i64 = T10 + HOUR_MS;
const T12: i64 = T11 + HOUR_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

fn col(tstore_column: &str, tag_key: &str, data_type: &str) -> RawColumn {
    RawColumn {
        tstore_column: tstore_column.to_string(),
        tag_key: tag_key.to_string(),
        tag_name: format!("{tag_key} の名前"),
        data_type: data_type.to_string(),
        unit: None,
        decimals: 1,
    }
}

fn grp(key: &str, table_index: u32, period_ms: u32, columns: Vec<RawColumn>) -> RawGroup {
    RawGroup {
        key: key.to_string(),
        name: format!("{key} の名前"),
        period_ms,
        table_index,
        columns,
    }
}

fn row(ptime_ms: i64, values: &[Option<f64>]) -> RawRow {
    RawRow {
        ptime_ms,
        values: values.to_vec(),
    }
}

/// 書いた 1 つのファイル・グループの 1 分と 1 時間の集計。
struct Written {
    minute: ArchiveFile,
    hour: ArchiveFile,
    ptime_min_ms: i64,
    ptime_max_ms: i64,
}

impl Written {
    fn hour_ref(&self) -> AggFileRef {
        AggFileRef {
            file: self.hour.clone(),
            ptime_min_ms: self.ptime_min_ms,
            ptime_max_ms: self.ptime_max_ms,
        }
    }
    fn minute_ref(&self) -> AggFileRef {
        AggFileRef {
            file: self.minute.clone(),
            ..self.hour_ref()
        }
    }
}

/// crate の書き手で `dir/<name>-m.parquet`・`dir/<name>-h.parquet` を書く。
fn write(dir: &Path, name: &str, g: &RawGroup, rows: &[RawRow]) -> Written {
    let shared = PathDir::shared(dir);
    let minute = ArchiveFile::new(shared.clone(), format!("{name}-m.parquet"));
    let hour = ArchiveFile::new(shared.clone(), format!("{name}-h.parquet"));
    let src = source("20251206-001.sqlite3", Some("0123456789abcdef"), 0);
    let mut writer = AggregateWriter::create(&shared, &minute.name, &hour.name, &src, g).unwrap();
    writer.write_rows(rows).unwrap();
    writer.finish().unwrap();
    Written {
        minute,
        hour,
        ptime_min_ms: rows.first().unwrap().ptime_ms,
        ptime_max_ms: rows.last().unwrap().ptime_ms,
    }
}

fn spec(from_ms: i64, to_ms: i64, integration: Integration) -> RollupSpec {
    RollupSpec {
        width_ms: HOUR_MS,
        offset_ms: 0,
        from_ms,
        to_ms,
        integration,
    }
}

const RING: Integration = Integration::RingCounter {
    ring_size: 10_000.0,
};

/// オーナーの受け入れ A: 前の日のファイルの最後 9995 → 次のファイルの 11:00:00.000 ちょうどの 3 の
/// 継ぎ目 8 が、11:00 の区間に 1 回だけ載る（範囲の始めから読んでも、前から読んでも同じ）。
#[test]
fn acceptance_a_counter_joint_across_files_counts_once_in_the_later_bucket() {
    let dir = TempDir::new().unwrap();
    let g = grp("g", 1, 1000, vec![col("c1", "cnt", "f64")]);
    let f1 = write(
        dir.path(),
        "one",
        &g,
        &[
            row(T10 + 1000, &[Some(9990.0)]),
            row(T10 + 2000, &[Some(9993.0)]),
            row(T11 - 1000, &[Some(9995.0)]),
        ],
    );
    let f2 = write(
        dir.path(),
        "two",
        &g,
        &[
            row(T11, &[Some(3.0)]),
            row(T11 + 1000, &[Some(5.0)]),
            row(T11 + 2000, &[Some(10.0)]),
        ],
    );
    let prev_files = [f1.hour_ref(), f2.hour_ref()];
    let range = [f1.hour.clone(), f2.hour.clone()];

    // 11:00 からだけ読む: 前の値（9995）はファイル 1 からさかのぼって見つかる。
    let only = read_rollup(&range, &prev_files, "cnt", &spec(T11, T12, RING), None).unwrap();
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].bucket_start_ms, T11);
    assert_eq!(only[0].count, 3);
    // 継ぎ目 9995 → 3 は 8（一周）、ファイル 2 の中は 3 → 5 → 10 で 7。
    assert_eq!(only[0].counter_delta, Some(15.0));

    // 10:00 から読む: 継ぎ目は区間どうしの間で 1 回だけ数えられ、11:00 の値は同じ。
    let both = read_rollup(&range, &prev_files, "cnt", &spec(T10, T12, RING), None).unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].counter_delta, Some(5.0));
    assert_eq!(both[1], only[0]);

    // 1 分の集計から 1 時間の幅で読んでも同じ。
    let minute_range = [f1.minute.clone(), f2.minute.clone()];
    let minute_prev = [f1.minute_ref(), f2.minute_ref()];
    let from_minutes = read_rollup(
        &minute_range,
        &minute_prev,
        "cnt",
        &spec(T11, T12, RING),
        None,
    )
    .unwrap();
    assert_eq!(from_minutes[0].counter_delta, Some(15.0));
    assert_eq!(from_minutes[0].count, 3);
}

/// オーナーの受け入れ B: 同じ bool のタグ（同じ `tag_key`、列名は違う）が 1 秒のグループと 5 秒の
/// グループに 1 回ずつ ON → 1 時間で on_ms 6000。NULL の行は何も足さない。
#[test]
fn acceptance_b_bool_on_time_across_groups_with_different_periods() {
    let dir = TempDir::new().unwrap();
    let fast = grp(
        "fast",
        1,
        1000,
        vec![col("c1", "run", "bit"), col("c2", "other", "f64")],
    );
    let slow = grp(
        "slow",
        2,
        5000,
        vec![col("c1", "other2", "f64"), col("c2", "run", "bit")],
    );
    let f1 = write(
        dir.path(),
        "fast",
        &fast,
        &[
            row(T10, &[Some(1.0), Some(5.0)]),
            row(T10 + 1000, &[None, Some(6.0)]),
            row(T10 + 2000, &[Some(0.0), Some(7.0)]),
        ],
    );
    let half = T10 + HOUR_MS / 2;
    let f2 = write(
        dir.path(),
        "slow",
        &slow,
        &[
            row(half, &[Some(1.0), Some(0.0)]),
            row(half + 5000, &[Some(2.0), Some(1.0)]),
            row(half + 10_000, &[Some(3.0), None]),
        ],
    );
    let out = read_rollup(
        &[f1.hour.clone(), f2.hour.clone()],
        &[],
        "run",
        &spec(T10, T11, Integration::None),
        None,
    )
    .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].on_ms, Some(6000));
    // NULL は数えない: 1 秒 × 2 件 + 5 秒 × 2 件。
    assert_eq!(out[0].count, 4);
    assert_eq!(out[0].valid_ms, 12_000);
    // 1 → 0（ファイル 1 の中）、0 → 0（継ぎ目）、0 → 1（ファイル 2 の中）。
    assert_eq!(out[0].transitions, Some(2));
    assert_eq!(out[0].counter_delta, None);
}

/// 型の履歴: 数値だったタグが次のファイルで bool になる。積算は数値の行にだけ、前の値が数値でも
/// bool の行との継ぎ目には使わない。
#[test]
fn type_history_applies_integration_per_file_column_type() {
    let dir = TempDir::new().unwrap();
    let f1 = write(
        dir.path(),
        "num",
        &grp("g", 1, 1000, vec![col("c1", "x", "f64")]),
        &[row(T10, &[Some(100.0)]), row(T10 + 1000, &[Some(110.0)])],
    );
    let f2 = write(
        dir.path(),
        "bool",
        &grp("g", 1, 1000, vec![col("c3", "x", "bit")]),
        &[row(T11, &[Some(1.0)]), row(T11 + 1000, &[Some(0.0)])],
    );
    let range = [f1.hour.clone(), f2.hour.clone()];
    let prev_files = [f1.hour_ref(), f2.hour_ref()];
    let ring = Integration::RingCounter { ring_size: 1000.0 };

    let out = read_rollup(&range, &prev_files, "x", &spec(T10, T12, ring), None).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].counter_delta, Some(10.0));
    assert_eq!(out[0].on_ms, None);
    assert_eq!(out[1].counter_delta, None);
    assert_eq!(out[1].on_ms, Some(1000));
    assert_eq!(out[1].transitions, Some(1));

    let prev = find_prev_value(&prev_files, "x", T11, None)
        .unwrap()
        .unwrap();
    assert_eq!(prev.data_type, "f64");
    assert_eq!((prev.ptime_ms, prev.value), (T10 + 1000, 110.0));
    let later = read_rollup(&range, &prev_files, "x", &spec(T11, T12, ring), None).unwrap();
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].counter_delta, None);
    assert_eq!(later[0].transitions, Some(1));
}

/// さかのぼり: 間の日にタグの値が無くても 2 つ前のファイルで見つける。範囲より後のファイルと、
/// 見つけた値より古いファイルは開かない（無いパスでも誤りにならない）。上限で止まる。
#[test]
fn find_prev_value_walks_back_over_days_and_stops_early() {
    let dir = TempDir::new().unwrap();
    let g = grp(
        "g",
        1,
        1000,
        vec![col("c1", "cnt", "f64"), col("c2", "other", "f64")],
    );
    let d1 = T10 - 2 * DAY_MS;
    let day1 = write(
        dir.path(),
        "day1",
        &g,
        &[
            row(d1 + 1000, &[Some(7.0), Some(1.0)]),
            row(d1 + 5000, &[Some(8.0), Some(1.0)]),
        ],
    );
    let d2 = T10 - DAY_MS;
    let day2 = write(
        dir.path(),
        "day2",
        &g,
        &[
            row(d2, &[None, Some(1.0)]),
            row(d2 + 1000, &[None, Some(2.0)]),
        ],
    );
    let missing = |name: &str, min: i64, max: i64| AggFileRef {
        file: af(&dir.path().join(format!("{name}-does-not-exist.parquet"))),
        ptime_min_ms: min,
        ptime_max_ms: max,
    };
    let files = [
        missing("day3", T10, T10 + DAY_MS - 1),
        missing("day0", T10 - 4 * DAY_MS, T10 - 3 * DAY_MS),
        day1.hour_ref(),
        day2.hour_ref(),
    ];

    let prev = find_prev_value(&files, "cnt", T10, None).unwrap().unwrap();
    assert_eq!(
        prev,
        PrevValue {
            ptime_ms: d1 + 5000,
            value: 8.0,
            data_type: "f64".to_string(),
        }
    );
    // 上限の中なら見つかる。
    assert_eq!(
        find_prev_value(&files, "cnt", T10, Some(3 * DAY_MS)).unwrap(),
        Some(prev)
    );
    // 上限が 1.5 日なら day1 は開かず、見つからない。
    assert_eq!(
        find_prev_value(&files, "cnt", T10, Some(DAY_MS * 3 / 2)).unwrap(),
        None
    );
    // 上限の中にかかるファイル（グループの範囲が上限をまたぐ）でも、上限より古い値は返さない。
    let wide_day1 = AggFileRef {
        ptime_max_ms: d1 + DAY_MS - 1,
        ..day1.hour_ref()
    };
    assert_eq!(
        find_prev_value(&[wide_day1], "cnt", T10, Some(DAY_MS * 3 / 2)).unwrap(),
        None
    );
    // 見つからないときは古いファイルまで開こうとする（無いパスは誤り）。
    assert!(matches!(
        find_prev_value(&files, "absent", T10, None),
        Err(AggReadError::Io { .. })
    ));
}

#[test]
fn last_value_before_uses_only_buckets_ending_by_before() {
    let dir = TempDir::new().unwrap();
    let f = write(
        dir.path(),
        "f",
        &grp("g", 1, 1000, vec![col("c1", "cnt", "f64")]),
        &[
            row(T10 + 1000, &[Some(1.0)]),
            row(T11 - 1, &[Some(2.0)]),
            row(T11, &[Some(3.0)]),
        ],
    );
    let prev = last_value_before(&f.hour, "cnt", T11).unwrap().unwrap();
    assert_eq!((prev.ptime_ms, prev.value), (T11 - 1, 2.0));
    assert_eq!(last_value_before(&f.hour, "cnt", T10).unwrap(), None);
    // 1 分の集計なら 10:59 の区間まで。
    let prev = last_value_before(&f.minute, "cnt", T11 - 60_000)
        .unwrap()
        .unwrap();
    assert_eq!((prev.ptime_ms, prev.value), (T10 + 1000, 1.0));
    // 幅にそろわない時刻は断る。
    assert!(matches!(
        last_value_before(&f.hour, "cnt", T11 - 60_000),
        Err(AggReadError::Misaligned { .. })
    ));
}

#[test]
fn read_agg_pieces_fills_metadata_and_filters_the_range() {
    let dir = TempDir::new().unwrap();
    let f = write(
        dir.path(),
        "f",
        &grp(
            "g",
            3,
            250,
            vec![col("c1", "a", "f64"), col("c2", "b", "bool")],
        ),
        &[
            row(T10, &[Some(1.0), Some(1.0)]),
            row(T11, &[Some(2.0), None]),
            row(T12, &[Some(3.0), Some(0.0)]),
        ],
    );
    let read = read_agg_pieces(&f.hour, "b", T10, T12).unwrap();
    assert_eq!(read.metadata.kind, ArtifactKind::Agg1h);
    assert_eq!(read.metadata.bucket_ms, HOUR_MS);
    assert_eq!(read.column.as_ref().unwrap().tstore_column, "c2");
    assert_eq!(read.pieces.len(), 1);
    let p = &read.pieces[0];
    assert_eq!(
        (
            p.bucket_start_ms,
            p.bucket_ms,
            p.period_ms,
            p.data_type.as_str()
        ),
        (T10, HOUR_MS, 250, "bool")
    );
    assert_eq!((p.ones, p.transitions, p.rise), (Some(1), Some(0), None));

    let a = read_agg_pieces(&f.minute, "a", T10, T12 + 60_000).unwrap();
    assert_eq!(a.metadata.bucket_ms, 60_000);
    let buckets: Vec<i64> = a.pieces.iter().map(|p| p.bucket_start_ms).collect();
    assert_eq!(buckets, vec![T10, T11, T12]);
    assert_eq!(a.pieces[0].falls, Some(0));
}

#[test]
fn a_tag_absent_from_the_file_reads_as_empty() {
    let dir = TempDir::new().unwrap();
    let f = write(
        dir.path(),
        "f",
        &grp("g", 1, 1000, vec![col("c1", "a", "f64")]),
        &[row(T10, &[Some(1.0)])],
    );
    let read = read_agg_pieces(&f.hour, "nope", T10, T12).unwrap();
    assert!(read.pieces.is_empty());
    assert_eq!(read.column, None);
    assert_eq!(last_value_before(&f.hour, "nope", T11).unwrap(), None);
}

#[test]
fn coarse_file_for_a_finer_range_is_refused_before_filtering() {
    let dir = TempDir::new().unwrap();
    let half = T10 + 30 * 60_000;
    let f = write(
        dir.path(),
        "f",
        &grp("g", 1, 1000, vec![col("c1", "a", "f64")]),
        &[row(half, &[Some(1.0)])],
    );
    let min = 60_000;
    // 1 時間の行（bucket = 10:00）が範囲 [10:30, 10:31) から外れても、空の成功にしない。
    let mut s = spec(half, half + min, Integration::None);
    s.width_ms = min;
    assert!(matches!(
        read_rollup(std::slice::from_ref(&f.hour), &[], "a", &s, None),
        Err(AggReadError::RangeNotAligned { .. })
    ));
    assert!(matches!(
        read_agg_pieces(&f.hour, "a", half, half + min),
        Err(AggReadError::RangeNotAligned { .. })
    ));
    // 幅が 1 時間の倍数でない（90 分）。
    let mut s = spec(T10, T10 + 90 * min, Integration::None);
    s.width_ms = 90 * min;
    assert!(matches!(
        read_rollup(std::slice::from_ref(&f.hour), &[], "a", &s, None),
        Err(AggReadError::RangeNotAligned { .. })
    ));
    // ずらしがそろわない。
    let mut s = spec(T10, T12, Integration::None);
    s.offset_ms = 30 * min;
    assert!(matches!(
        read_rollup(std::slice::from_ref(&f.hour), &[], "a", &s, None),
        Err(AggReadError::RangeNotAligned { .. })
    ));
    // タグの列が無いファイルは、そろっていなくても行の無い結果。
    let mut s = spec(half, half + min, Integration::None);
    s.width_ms = min;
    assert!(
        read_rollup(std::slice::from_ref(&f.hour), &[], "nope", &s, None)
            .unwrap()
            .is_empty()
    );
    assert!(read_agg_pieces(&f.hour, "nope", half, half + min)
        .unwrap()
        .pieces
        .is_empty());
    // 1 分の集計を 1 時間の幅で読むのは今までどおり通る。
    assert!(read_rollup(
        std::slice::from_ref(&f.minute),
        &[],
        "a",
        &spec(T10, T11, Integration::None),
        None
    )
    .is_ok());
}

// ---- 作った（壊した）ファイル ----

fn good_metadata(columns: Vec<RawColumn>) -> AggFileMetadata {
    AggFileMetadata {
        format_version: AGG_FORMAT_VERSION,
        kind: ArtifactKind::Agg1h,
        bucket_ms: HOUR_MS,
        source: source("20251206-001.sqlite3", Some("abc"), 0),
        group: RawGroupMetadata {
            key: "g".to_string(),
            name: "g".to_string(),
            period_ms: 1000,
            table_index: 1,
        },
        columns,
    }
}

/// 1 列（Int64 の `x`）だけのファイル。メタデータは `kv` のとおり。
/// パスのファイルを [`ArchiveFile`] に。
fn af(path: &Path) -> ArchiveFile {
    PathDir::file(path).unwrap()
}

fn write_plain(path: &Path, kv: Option<String>) {
    let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![Arc::new(Int64Array::from(vec![1_i64])) as ArrayRef],
    )
    .unwrap();
    write_batch(path, kv, batch);
}

fn write_batch(path: &Path, kv: Option<String>, batch: RecordBatch) {
    let props = WriterProperties::builder()
        .set_key_value_metadata(kv.map(|v| vec![KeyValue::new(AGG_METADATA_KEY.to_string(), v)]))
        .build();
    let mut writer =
        ArrowWriter::try_new(File::create(path).unwrap(), batch.schema(), Some(props)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
}

/// 集計の列の形で、全部の列を NULL 可にした 1 行。
#[derive(Clone)]
struct Crafted {
    bucket: i64,
    column: &'static str,
    count: Option<u64>,
    ones: Option<u64>,
    transitions: Option<u64>,
    rise: Option<f64>,
    falls: Option<u64>,
    fall_sum: Option<f64>,
}

fn numeric(bucket: i64) -> Crafted {
    Crafted {
        bucket,
        column: "c1",
        count: Some(1),
        ones: None,
        transitions: None,
        rise: Some(0.0),
        falls: Some(0),
        fall_sum: Some(0.0),
    }
}

fn write_crafted(path: &Path, metadata: &AggFileMetadata, rows: &[Crafted]) {
    let time = || DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into()));
    let names = [
        ("bucket", time()),
        ("column", DataType::Utf8),
        ("count", DataType::UInt64),
        ("min", DataType::Float64),
        ("max", DataType::Float64),
        ("sum", DataType::Float64),
        ("first_ptime", time()),
        ("first_value", DataType::Float64),
        ("last_ptime", time()),
        ("last_value", DataType::Float64),
        ("ones", DataType::UInt64),
        ("transitions", DataType::UInt64),
        ("rise", DataType::Float64),
        ("falls", DataType::UInt64),
        ("fall_sum", DataType::Float64),
    ];
    let schema = Arc::new(Schema::new(
        names
            .iter()
            .map(|(n, t)| Field::new(*n, t.clone(), true))
            .collect::<Vec<_>>(),
    ));
    let ts = |f: &dyn Fn(&Crafted) -> i64| -> ArrayRef {
        Arc::new(
            TimestampMillisecondArray::from(rows.iter().map(f).collect::<Vec<_>>())
                .with_timezone("UTC"),
        )
    };
    let fl = |v: f64| -> ArrayRef { Arc::new(Float64Array::from(vec![Some(v); rows.len()])) };
    let u = |f: &dyn Fn(&Crafted) -> Option<u64>| -> ArrayRef {
        Arc::new(UInt64Array::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let fo = |f: &dyn Fn(&Crafted) -> Option<f64>| -> ArrayRef {
        Arc::new(Float64Array::from(rows.iter().map(f).collect::<Vec<_>>()))
    };
    let columns: Vec<ArrayRef> = vec![
        ts(&|r| r.bucket),
        Arc::new(StringArray::from(
            rows.iter().map(|r| r.column).collect::<Vec<_>>(),
        )),
        u(&|r| r.count),
        fl(1.0),
        fl(1.0),
        fl(1.0),
        ts(&|r| r.bucket),
        fl(1.0),
        ts(&|r| r.bucket),
        fl(1.0),
        u(&|r| r.ones),
        u(&|r| r.transitions),
        fo(&|r| r.rise),
        u(&|r| r.falls),
        fo(&|r| r.fall_sum),
    ];
    let batch = RecordBatch::try_new(schema, columns).unwrap();
    write_batch(path, Some(metadata.to_json().unwrap()), batch);
}

#[test]
fn missing_garbled_wrong_version_and_raw_kind_metadata_are_refused() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("x.parquet");

    write_plain(&path, None);
    assert!(matches!(
        read_agg_pieces(&af(&path), "a", T10, T12),
        Err(AggReadError::MissingMetadata { .. })
    ));

    write_plain(&path, Some("{not json".to_string()));
    assert!(matches!(
        read_agg_pieces(&af(&path), "a", T10, T12),
        Err(AggReadError::Metadata { .. })
    ));

    let mut value = serde_json::to_value(good_metadata(vec![col("c1", "a", "f64")])).unwrap();
    value["format_version"] = serde_json::json!(AGG_FORMAT_VERSION - 1);
    write_plain(&path, Some(value.to_string()));
    let error = read_agg_pieces(&af(&path), "a", T10, T12).unwrap_err();
    assert!(
        matches!(&error, AggReadError::Metadata { reason, .. } if reason.contains("形式の版")),
        "{error}"
    );

    let mut raw = good_metadata(vec![col("c1", "a", "f64")]);
    raw.kind = ArtifactKind::Raw;
    write_plain(&path, Some(raw.to_json().unwrap()));
    assert!(matches!(
        read_agg_pieces(&af(&path), "a", T10, T12),
        Err(AggReadError::Metadata { .. })
    ));

    let dup = good_metadata(vec![col("c1", "a", "f64"), col("c2", "a", "f64")]);
    write_plain(&path, Some(dup.to_json().unwrap()));
    assert!(matches!(
        read_agg_pieces(&af(&path), "a", T10, T12),
        Err(AggReadError::Metadata { .. })
    ));

    // メタデータは正しいが集計の列が無い。
    write_plain(
        &path,
        Some(
            good_metadata(vec![col("c1", "a", "f64")])
                .to_json()
                .unwrap(),
        ),
    );
    assert!(matches!(
        read_agg_pieces(&af(&path), "a", T10, T12),
        Err(AggReadError::Schema { .. })
    ));
}

#[test]
fn malformed_rows_in_range_are_refused_and_out_of_range_rows_ignored() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("x.parquet");
    let num = good_metadata(vec![col("c1", "a", "f64")]);
    let bool_meta = good_metadata(vec![col("c1", "a", "bit")]);
    let refused = |metadata: &AggFileMetadata, rows: &[Crafted]| {
        write_crafted(&path, metadata, rows);
        matches!(
            read_agg_pieces(&af(&path), "a", T10, T12),
            Err(AggReadError::InvalidRow { .. })
        )
    };

    // 正しい行は読める（作った形が正しいことの確かめ）。
    write_crafted(&path, &num, &[numeric(T10)]);
    assert_eq!(
        read_agg_pieces(&af(&path), "a", T10, T12)
            .unwrap()
            .pieces
            .len(),
        1
    );

    assert!(refused(
        &num,
        &[Crafted {
            count: None,
            ..numeric(T10)
        }]
    ));
    assert!(refused(
        &num,
        &[Crafted {
            rise: None,
            ..numeric(T10)
        }]
    ));
    assert!(refused(
        &num,
        &[Crafted {
            falls: None,
            ..numeric(T11)
        }]
    ));
    assert!(refused(&num, &[numeric(T10 + 1)]));
    // bool の列に ones・transitions が無い。
    assert!(refused(&bool_meta, &[numeric(T10)]));
    let bool_row = Crafted {
        ones: Some(1),
        transitions: Some(0),
        rise: None,
        falls: None,
        fall_sum: None,
        ..numeric(T10)
    };
    write_crafted(&path, &bool_meta, std::slice::from_ref(&bool_row));
    let read = read_agg_pieces(&af(&path), "a", T10, T12).unwrap();
    assert_eq!(read.pieces[0].ones, Some(1));
    assert!(refused(
        &bool_meta,
        &[Crafted {
            transitions: None,
            ..bool_row
        }]
    ));

    // 範囲の外・別の列の壊れた行は使わず、確かめもしない。
    write_crafted(
        &path,
        &num,
        &[
            Crafted {
                count: None,
                ..numeric(T10 - HOUR_MS)
            },
            numeric(T10),
            Crafted {
                column: "c9",
                count: None,
                ..numeric(T11)
            },
        ],
    );
    assert_eq!(
        read_agg_pieces(&af(&path), "a", T10, T12)
            .unwrap()
            .pieces
            .len(),
        1
    );
}

#[test]
fn rollup_errors_pass_through() {
    let dir = TempDir::new().unwrap();
    let g = grp("g", 1, 1000, vec![col("c1", "cnt", "f64")]);
    let f = write(dir.path(), "f", &g, &[row(T10, &[Some(1.0)])]);
    // 同じファイルを 2 回渡すと重なり。
    let error = read_rollup(
        &[f.hour.clone(), f.hour.clone()],
        &[],
        "cnt",
        &spec(T10, T11, RING),
        None,
    )
    .unwrap_err();
    assert!(matches!(
        error,
        AggReadError::Rollup(RollupError::Overlap { .. })
    ));
}

/// 印の項目を付けて書いた 1 分・1 時間の集計（[`visit_agg_tags`] の試験）。
fn write_entries(
    dir: &Path,
    g: &RawGroup,
    rows: &[RawRow],
) -> (Arc<dyn ArchiveDir>, SourceRef, ArtifactEntry, ArtifactEntry) {
    let shared = PathDir::shared(dir);
    let src = source("20251206-001.sqlite3", Some("0123456789abcdef"), 0);
    let mut writer =
        AggregateWriter::create(&shared, "v-m.parquet", "v-h.parquet", &src, g).unwrap();
    writer.write_rows(rows).unwrap();
    let written = writer.finish().unwrap();
    let entry = |path: &str, w: &crate::raw_parquet::WrittenArtifact| ArtifactEntry {
        path: path.to_string(),
        size: w.size,
        hash: w.hash.clone(),
        group_key: g.key.clone(),
        kind: w.kind,
    };
    let minute = entry("v-m.parquet", &written.agg_1m);
    let hour = entry("v-h.parquet", &written.agg_1h);
    (shared, src, minute, hour)
}

#[test]
fn visit_agg_tags_checks_the_hash_once_and_hands_every_requested_tag() {
    let dir = TempDir::new().unwrap();
    let g = grp(
        "g",
        1,
        1000,
        vec![col("c1", "a", "f64"), col("c2", "b", "f64")],
    );
    let rows = [
        row(T10, &[Some(1.0), Some(10.0)]),
        row(T10 + 1_000, &[Some(3.0), None]),
        row(T11, &[Some(2.0), Some(20.0)]),
        row(T12, &[None, Some(30.0)]),
    ];
    let (shared, src, minute, hour) = write_entries(dir.path(), &g, &rows);
    let keys = vec!["b".to_string(), "nope".to_string(), "a".to_string()];

    let mut got = Vec::new();
    let visit = visit_agg_tags(
        &*shared,
        &src,
        &hour,
        &keys,
        &|bucket| bucket < T12,
        usize::MAX,
        &|| false,
        &mut |i, p| got.push((i, p.bucket_start_ms, p.count, p.min, p.max)),
    )
    .unwrap();
    let AggVisit::Done { metadata } = visit else {
        panic!("{visit:?}");
    };
    assert_eq!(metadata.kind, ArtifactKind::Agg1h);
    got.sort_by(|x, y| (x.1, x.0).partial_cmp(&(y.1, y.0)).unwrap());
    assert_eq!(
        got,
        vec![
            (0, T10, 1, 10.0, 10.0),
            (2, T10, 2, 1.0, 3.0),
            (0, T11, 1, 20.0, 20.0),
            (2, T11, 1, 2.0, 2.0),
        ]
    );

    // 予算: 1 分の集計の 5 行（T10 の a・b、T11 の a・b、T12 の b）。5 なら読め、4 なら途中でやめる。
    let count = |budget| {
        let mut n = 0;
        let visit = visit_agg_tags(
            &*shared,
            &src,
            &minute,
            &keys,
            &|_| true,
            budget,
            &|| false,
            &mut |_, _| n += 1,
        )
        .unwrap();
        (visit, n)
    };
    assert!(matches!(count(5), (AggVisit::Done { .. }, 5)));
    assert_eq!(count(4), (AggVisit::OverBudget, 4));

    // 止める合図。
    let stopped = visit_agg_tags(
        &*shared,
        &src,
        &minute,
        &keys,
        &|_| true,
        usize::MAX,
        &|| true,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(stopped, AggVisit::Stopped);

    // 種類・元・グループが印と違う。
    let mut raw_kind = hour.clone();
    raw_kind.kind = ArtifactKind::Raw;
    let mut swapped = hour.clone();
    swapped.kind = ArtifactKind::Agg1m;
    let mut other_group = hour.clone();
    other_group.group_key = "h".to_string();
    for entry in [raw_kind, swapped, other_group] {
        let err = visit_agg_tags(
            &*shared,
            &src,
            &entry,
            &keys,
            &|_| true,
            usize::MAX,
            &|| false,
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                AggReadError::Mismatch { .. } | AggReadError::HashMismatch { .. }
            ),
            "{err}"
        );
    }
    let other = source("20251206-002.sqlite3", Some("0123456789abcdef"), 0);
    let err = visit_agg_tags(
        &*shared,
        &other,
        &hour,
        &keys,
        &|_| true,
        usize::MAX,
        &|| false,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(err, AggReadError::Mismatch { .. }), "{err}");

    // 同じ大きさで壊す → ハッシュが違う。大きさが違う → 大きさの誤り。
    let path = dir.path().join("v-h.parquet");
    let mut bytes = std::fs::read(&path).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    let err = visit_agg_tags(
        &*shared,
        &src,
        &hour,
        &keys,
        &|_| true,
        usize::MAX,
        &|| false,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(err, AggReadError::HashMismatch { .. }), "{err}");
    bytes.push(0);
    std::fs::write(&path, &bytes).unwrap();
    let err = visit_agg_tags(
        &*shared,
        &src,
        &hour,
        &keys,
        &|_| true,
        usize::MAX,
        &|| false,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(err, AggReadError::SizeMismatch { .. }), "{err}");
}
