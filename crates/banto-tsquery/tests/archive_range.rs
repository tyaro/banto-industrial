//! `read_range` with the second tier (#1306 読み出し ①, `TsQuery::with_archive`):
//! a closed day exported to Parquet reads the same with and without its tstore
//! file, a source changed after the export is read from tstore, overlapping
//! sources take the later-written source's whole row, a damaged artifact is an
//! error, a marker with a missing file and no tstore file is a gap, an older
//! source's rows that a gap (a Missing newer source, or a source with only
//! unreadable markers) would have replaced are an error (#1449), and
//! `max_rows` counts SQLite and Parquet rows together.
//!
//! The export goes through `banto-tarchive`'s own writer (`GroupWriter` +
//! `publish_generation`), the same pieces ChronoGazer's close pass uses.

mod common;

use std::path::Path;

use banto_tarchive::{
    ensure_archive_dir, naming, publish_generation, ArtifactKind, GroupWriter, Manifest, PathDir,
    RawColumn, RawGroup, RawRow as ArchiveRow, SourceRef, SourceVersion, MANIFEST_FORMAT_VERSION,
};
use banto_tsquery::{RawRange, TsQuery, TsQueryError};
use banto_tstore::{DataPlace, TsReader};
use common::*;

const DAY_MS: i64 = 86_400_000;

/// Export the tstore file `name` in `dir` as generation `generation` under
/// `dir/archive/<YYYY>/<MM>` (every group with rows; raw + aggregates).
async fn export(dir: &Path, name: &str, generation: u32) -> Manifest {
    let place = DataPlace::Path(dir.to_path_buf());
    let reader = TsReader::open_in(&place, name).await.unwrap();
    let source = SourceRef::new(
        name,
        reader.file_id().map(str::to_string),
        reader.created_at_ms(),
    )
    .unwrap();
    let version = reader.data_version().await.unwrap().expect("版の数");
    let root = PathDir::shared(dir);
    let archive = root.ensure_dir(naming::ARCHIVE_DIR).unwrap();
    let month = ensure_archive_dir(&*archive, &source).unwrap();

    let mut groups = Vec::new();
    let mut files = Vec::new();
    for meta in reader.groups() {
        let indices: Vec<usize> = (0..meta.columns.len()).collect();
        let samples = reader
            .read_range_columns(&meta.key, &indices, i64::MIN, i64::MAX, usize::MAX)
            .await
            .unwrap();
        if samples.is_empty() {
            continue;
        }
        let group = RawGroup {
            key: meta.key.clone(),
            name: meta.name.clone(),
            period_ms: meta.period_ms,
            table_index: meta
                .table_name
                .strip_prefix("samples_")
                .unwrap()
                .parse()
                .unwrap(),
            columns: meta
                .columns
                .iter()
                .map(|c| RawColumn {
                    tstore_column: c.column_name.clone(),
                    tag_key: c.tag_key.clone(),
                    tag_name: c.tag_name.clone(),
                    data_type: c.data_type.clone(),
                    unit: c.unit.clone(),
                    decimals: c.decimals,
                })
                .collect(),
        };
        let rows: Vec<ArchiveRow> = samples
            .into_iter()
            .map(|(ptime_ms, values)| ArchiveRow { ptime_ms, values })
            .collect();
        let mut writer = GroupWriter::create(&month, &source, generation, &group).unwrap();
        writer.write_rows(&rows).unwrap();
        let artifacts = writer.finish().unwrap();
        groups.push(artifacts.group_span(&group));
        files.extend(artifacts.entries(&source, generation, &group));
    }
    reader.close().await;

    let manifest = Manifest {
        format_version: MANIFEST_FORMAT_VERSION,
        source,
        source_version: SourceVersion::DataVersion(version),
        generation,
        groups,
        files,
        written_at_ms: 0,
    };
    publish_generation(&*month, &manifest).unwrap();
    manifest
}

/// The `<YYYY>/<MM>` folder of `manifest`'s artifacts.
fn month_path(dir: &Path, manifest: &Manifest) -> std::path::PathBuf {
    let [year, month] = naming::archive_subdir(&manifest.source);
    dir.join(naming::ARCHIVE_DIR).join(year).join(month)
}

fn raw_entry_path(dir: &Path, manifest: &Manifest) -> std::path::PathBuf {
    let entry = manifest
        .files
        .iter()
        .find(|e| e.kind == ArtifactKind::Raw)
        .unwrap();
    month_path(dir, manifest).join(&entry.path)
}

/// Remove a tstore file with its `-wal`/`-shm` (retrying: Windows may still
/// hold a just-closed pool's handles - see `common::TempDir`).
fn remove_tstore_file(dir: &Path, name: &str) {
    for suffix in ["", "-wal", "-shm"] {
        let path = dir.join(format!("{name}{suffix}"));
        for attempt in 1..=40 {
            match std::fs::remove_file(&path) {
                Ok(()) => break,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                Err(err) if attempt == 40 => panic!("{path:?} を消せません: {err}"),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
    }
}

fn tstore_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    names.sort();
    names
}

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

async fn read_all(query: &TsQuery, keys: &[&str], max_rows: Option<usize>) -> RawRange {
    query
        .read_range(
            "g1",
            &tag_keys(keys),
            DAY1_START_MS - DAY_MS,
            DAY1_START_MS + 3 * DAY_MS,
            max_rows,
        )
        .await
        .unwrap()
}

/// Day 1 (5 rows, some NULL) and day 2 (5 rows), two tags. Returns the file
/// names (day 1 first).
async fn write_two_days(dir: &Path) -> Vec<String> {
    let clock = clock_at(DAY1_START_MS);
    let config = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", Some("℃"), 1)],
    )]);
    let writer = open_writer(dir, config, clock.clone()).await;
    for i in 0..5 {
        let t = DAY1_START_MS + i * 1_000;
        let v = i as f64;
        writer
            .append("g1", t, &[Some(v), (i % 2 == 0).then_some(v * 10.0)])
            .await
            .unwrap();
    }
    writer.flush().await.unwrap();
    clock.advance_ms(DAY_MS);
    for i in 0..5 {
        let t = DAY1_START_MS + DAY_MS + i * 1_000;
        writer
            .append("g1", t, &[Some(100.0 + i as f64), None])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2, "{names:?}");
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_day_reads_the_same_with_and_without_its_sqlite_file() {
    let dir = TempDir::new("archive-same");
    let names = write_two_days(dir.path()).await;
    let baseline = read_all(&TsQuery::new(dir.path()), &["t2", "t1", "nope"], None).await;
    assert_eq!(baseline.rows.len(), 10);

    // No marker yet: the archive path reads tstore only, same rows.
    assert_eq!(
        read_all(&with_archive(dir.path()), &["t2", "t1", "nope"], None).await,
        baseline
    );

    export(dir.path(), &names[0], 1).await;
    assert_eq!(
        read_all(&with_archive(dir.path()), &["t2", "t1", "nope"], None).await,
        baseline,
        "SQLite あり（2 段目から読む）"
    );

    remove_tstore_file(dir.path(), &names[0]);
    let plain = read_all(&TsQuery::new(dir.path()), &["t2", "t1", "nope"], None).await;
    assert_eq!(plain.rows.len(), 5, "置き場なしでは 1 日目が無い");
    assert_eq!(
        read_all(&with_archive(dir.path()), &["t2", "t1", "nope"], None).await,
        baseline,
        "SQLite を消した後"
    );

    // A narrower window inside day 1 (inclusive ends, clipped per source).
    let query = with_archive(dir.path());
    let narrow = query
        .read_range(
            "g1",
            &tag_keys(&["t1"]),
            DAY1_START_MS + 1_000,
            DAY1_START_MS + 3_000,
            None,
        )
        .await
        .unwrap();
    let times: Vec<i64> = narrow.rows.iter().map(|r| r.ptime_ms).collect();
    assert_eq!(
        times,
        vec![
            DAY1_START_MS + 1_000,
            DAY1_START_MS + 2_000,
            DAY1_START_MS + 3_000
        ]
    );
    // Up to i64::MAX does not overflow the half-open Parquet range.
    let to_max = query
        .read_range("g1", &tag_keys(&["t1"]), DAY1_START_MS, i64::MAX, None)
        .await
        .unwrap();
    assert_eq!(to_max.rows, baseline_t1(&baseline));
}

fn baseline_t1(baseline: &RawRange) -> Vec<banto_tsquery::RawRow> {
    baseline
        .rows
        .iter()
        .map(|r| banto_tsquery::RawRow {
            ptime_ms: r.ptime_ms,
            values: vec![r.values[1]],
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_changed_after_the_export_is_read_from_tstore() {
    let dir = TempDir::new("archive-changed");
    let names = write_two_days(dir.path()).await;
    export(dir.path(), &names[0], 1).await;

    // Reopen on day 1 (same config = same file) and overwrite one row.
    let clock = clock_at(DAY1_START_MS);
    let config = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", Some("℃"), 1)],
    )]);
    let writer = open_writer(dir.path(), config, clock).await;
    writer
        .append("g1", DAY1_START_MS + 2_000, &[Some(-7.0), Some(-70.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();
    assert_eq!(tstore_names(dir.path()), names, "同じファイルに書いた");

    let got = read_all(&with_archive(dir.path()), &["t1", "t2"], None).await;
    let row = got
        .rows
        .iter()
        .find(|r| r.ptime_ms == DAY1_START_MS + 2_000)
        .unwrap();
    assert_eq!(
        row.values,
        vec![Some(-7.0), Some(-70.0)],
        "tstore の新しい値"
    );
    assert_eq!(got.rows.len(), 10);
}

/// `DAY1_START_MS + i` seconds.
fn t(i: i64) -> i64 {
    DAY1_START_MS + i * 1_000
}

/// Two day-1 sources overlapping in time: `-001` (t1, t2) at T0..T4 and
/// `-002` (t1, t2, t3 - a config change) at T2..T6 with t2 NULL. Returns the
/// file names (`-001` first).
async fn write_overlapping(dir: &Path) -> Vec<String> {
    let first = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", None, 1)],
    )]);
    let writer = open_writer(dir, first, clock_at(DAY1_START_MS)).await;
    for i in 0..5 {
        writer
            .append("g1", t(i), &[Some(i as f64), Some(10.0 * i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let second = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", None, 1), tag("t3", None, 1)],
    )]);
    let writer = open_writer(dir, second, clock_at(DAY1_START_MS + 60_000)).await;
    for i in 2..7 {
        writer
            .append("g1", t(i), &[Some(100.0 + i as f64), None, Some(1.0)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2, "{names:?}");
    names
}

/// The later source's whole row wins at T2..T4 (its NULL t2 is not filled).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_sources_take_the_later_sources_whole_row() {
    let dir = TempDir::new("archive-overlap");
    let names = write_overlapping(dir.path()).await;

    let expected: Vec<(i64, Vec<Option<f64>>)> = (0..7)
        .map(|i| {
            let values = if i < 2 {
                vec![Some(i as f64), Some(10.0 * i as f64)]
            } else {
                vec![Some(100.0 + i as f64), None]
            };
            (t(i), values)
        })
        .collect();
    let as_pairs = |range: RawRange| -> Vec<(i64, Vec<Option<f64>>)> {
        range
            .rows
            .into_iter()
            .map(|r| (r.ptime_ms, r.values))
            .collect()
    };

    // Both in tstore.
    let got = read_all(&with_archive(dir.path()), &["t1", "t2"], None).await;
    assert_eq!(as_pairs(got), expected, "両方 tstore");

    // The earlier one archived and its SQLite removed; the later one in tstore.
    export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    let got = read_all(&with_archive(dir.path()), &["t1", "t2"], None).await;
    assert_eq!(as_pairs(got), expected, "前が 2 段目、後が tstore");

    // Both archived, both SQLite files removed.
    export(dir.path(), &names[1], 1).await;
    remove_tstore_file(dir.path(), &names[1]);
    let got = read_all(&with_archive(dir.path()), &["t1", "t2"], None).await;
    assert_eq!(as_pairs(got), expected, "両方 2 段目");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_artifact_of_the_same_size_is_an_error() {
    let dir = TempDir::new("archive-damaged");
    let names = write_two_days(dir.path()).await;
    let manifest = export(dir.path(), &names[0], 1).await;

    let path = raw_entry_path(dir.path(), &manifest);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();

    let read = || async {
        with_archive(dir.path())
            .read_range(
                "g1",
                &tag_keys(&["t1"]),
                DAY1_START_MS,
                DAY1_START_MS + 10_000,
                None,
            )
            .await
            .unwrap_err()
    };
    // The SQLite file is still there, but its version matches the marker, so
    // the archive is the tier read (and the damage surfaces).
    let err = read().await;
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err}");
    remove_tstore_file(dir.path(), &names[0]);
    let err = read().await;
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_marker_missing_a_file_with_no_tstore_file_is_a_gap() {
    let dir = TempDir::new("archive-gap");
    let names = write_two_days(dir.path()).await;
    let manifest = export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    let agg = manifest
        .files
        .iter()
        .find(|e| e.kind == ArtifactKind::Agg1h)
        .unwrap();
    std::fs::remove_file(month_path(dir.path(), &manifest).join(&agg.path)).unwrap();

    let got = read_all(&with_archive(dir.path()), &["t1"], None).await;
    assert_eq!(got.rows.len(), 5, "1 日目は欠測、2 日目だけ");
    assert!(got
        .rows
        .iter()
        .all(|r| r.ptime_ms >= DAY1_START_MS + DAY_MS));
}

/// #1450 owner's review: a Missing source that hides no row is no error, but
/// is reported in `RawRange::gaps` (a caller promising complete output
/// refuses it). A range it cannot touch has no gaps; a period with no record
/// at all has none either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_source_that_hides_nothing_is_returned_in_gaps() {
    let dir = TempDir::new("archive-gap-report");
    let names = write_two_days(dir.path()).await;
    make_missing(dir.path(), &names[0]).await;
    let query = with_archive(dir.path());

    // 欠損日だけ・欠損日を含む範囲: Ok で gaps にその元の範囲。
    let only = read_t1(&query, DAY1_START_MS, DAY1_START_MS + 4_000)
        .await
        .unwrap();
    assert!(only.rows.is_empty());
    assert_eq!(only.gaps.len(), 1, "{:?}", only.gaps);
    assert_eq!(only.gaps[0].start_ms, DAY1_START_MS);
    assert_eq!(only.gaps[0].end_ms, DAY1_START_MS + 4_000 + 1);
    assert!(only.gaps[0]
        .source
        .contains(names[0].trim_end_matches(".sqlite3")));
    let both = read_all(&query, &["t1"], None).await;
    assert_eq!(both.rows.len(), 5);
    assert_eq!(both.gaps.len(), 1, "{:?}", both.gaps);

    // 欠損日と交わらない範囲は gaps が空。
    let day2 = read_t1(
        &query,
        DAY1_START_MS + DAY_MS,
        DAY1_START_MS + DAY_MS + 4_000,
    )
    .await
    .unwrap();
    assert_eq!(day2.rows.len(), 5);
    assert!(day2.gaps.is_empty(), "{:?}", day2.gaps);

    // 元から何も無い期間は Ok・行 0・gaps 空。
    let none = read_t1(
        &query,
        DAY1_START_MS + 10 * DAY_MS,
        DAY1_START_MS + 11 * DAY_MS,
    )
    .await
    .unwrap();
    assert!(none.rows.is_empty() && none.gaps.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_rows_counts_sqlite_and_parquet_rows_together() {
    let dir = TempDir::new("archive-max-rows");
    let names = write_two_days(dir.path()).await;
    export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);

    let query = with_archive(dir.path());
    let err = query
        .read_range(
            "g1",
            &tag_keys(&["t1", "t2"]),
            DAY1_START_MS - DAY_MS,
            DAY1_START_MS + 3 * DAY_MS,
            Some(9),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, TsQueryError::TooManyRows { max: 9, .. }),
        "{err}"
    );
    let ok = read_all(&query, &["t1", "t2"], Some(10)).await;
    assert_eq!(ok.rows.len(), 10);

    // One source alone above the limit (Parquet: 5 rows > 4).
    let err = query
        .read_range(
            "g1",
            &tag_keys(&["t1"]),
            DAY1_START_MS,
            DAY1_START_MS + 10_000,
            Some(4),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, TsQueryError::TooManyRows { max: 4, .. }),
        "{err}"
    );
}

/// The #1449 gap error (not some other second-tier error).
fn is_gap_error(err: &TsQueryError) -> bool {
    matches!(err, TsQueryError::Archive { message, .. } if message.contains("確かめられません"))
}

async fn read_t1(query: &TsQuery, from_ms: i64, to_ms: i64) -> Result<RawRange, TsQueryError> {
    query
        .read_range("g1", &tag_keys(&["t1"]), from_ms, to_ms, None)
        .await
}

fn times(range: &RawRange) -> Vec<i64> {
    range.rows.iter().map(|r| r.ptime_ms).collect()
}

/// Make `name`'s source Missing: archived, its SQLite removed, its raw
/// Parquet removed (the marker stays readable but incomplete).
async fn make_missing(dir: &Path, name: &str) {
    let manifest = export(dir, name, 1).await;
    remove_tstore_file(dir, name);
    std::fs::remove_file(raw_entry_path(dir, &manifest)).unwrap();
}

/// #1449 review: the newer `-002` (T2..T6) is Missing, so the older `-001`'s
/// T2..T4 are not the newest values - reading them is an error, whether
/// `-001` is read from tstore or from the second tier. A range `-002` cannot
/// touch (T0..T1) reads as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_sources_rows_under_a_newer_missing_source_are_an_error() {
    let dir = TempDir::new("archive-gap-newer");
    let names = write_overlapping(dir.path()).await;
    make_missing(dir.path(), &names[1]).await;

    for label in ["前の元が tstore", "前の元も 2 段目"] {
        let query = with_archive(dir.path());
        let err = read_t1(&query, t(0), t(10)).await.unwrap_err();
        assert!(is_gap_error(&err), "{label}: {err}");
        let err = read_t1(&query, t(4), t(4)).await.unwrap_err();
        assert!(is_gap_error(&err), "{label}: {err}");
        let ok = read_t1(&query, t(0), t(1)).await.unwrap();
        assert_eq!(times(&ok), vec![t(0), t(1)], "{label}");

        if label == "前の元が tstore" {
            export(dir.path(), &names[0], 1).await;
            remove_tstore_file(dir.path(), &names[0]);
        }
    }
}

/// The Missing source is the **earlier** one (`-001`, T0..T4): the later
/// `-002`'s rows win over it anyway, so they are read; `-001`'s own T0..T1
/// are simply a gap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_sources_rows_over_an_earlier_missing_source_are_read() {
    let dir = TempDir::new("archive-gap-older");
    let names = write_overlapping(dir.path()).await;
    make_missing(dir.path(), &names[0]).await;

    let got = read_t1(&with_archive(dir.path()), t(0), t(10))
        .await
        .unwrap();
    assert_eq!(times(&got), (2..7).map(t).collect::<Vec<_>>());
    assert_eq!(got.rows[0].values, vec![Some(102.0)]);
}

/// A source known only by an unreadable marker (broken JSON, no SQLite):
/// its write order and span are unknown, so any row inside the span estimated
/// from its name's date (`[D - 38h, D + 62h)`) is an error. Here day 1 is
/// that source; day 2 is inside its estimate, day 4 is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_inside_an_unreadable_only_sources_estimated_span_are_an_error() {
    let dir = TempDir::new("archive-gap-unreadable");
    let clock = clock_at(DAY1_START_MS);
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(dir.path(), config, clock.clone()).await;
    for day in [0, 1, 3] {
        if day > 0 {
            clock.advance_ms(if day == 1 { DAY_MS } else { 2 * DAY_MS });
        }
        for i in 0..3 {
            writer
                .append(
                    "g1",
                    DAY1_START_MS + day * DAY_MS + i * 1_000,
                    &[Some(i as f64)],
                )
                .await
                .unwrap();
        }
        writer.flush().await.unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir.path());
    assert_eq!(names.len(), 3, "{names:?}");

    let manifest = export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    std::fs::write(
        month_path(dir.path(), &manifest).join(manifest.file_name()),
        b"{ not json",
    )
    .unwrap();

    let query = with_archive(dir.path());
    let day2 = DAY1_START_MS + DAY_MS;
    let err = read_t1(&query, day2, day2 + DAY_MS - 1).await.unwrap_err();
    assert!(is_gap_error(&err), "{err}");

    // Outside the estimate (from D + 62h): day 4 only.
    let day4 = DAY1_START_MS + 3 * DAY_MS;
    let ok = read_t1(&query, DAY1_START_MS + 62 * 3_600_000, day4 + DAY_MS)
        .await
        .unwrap();
    assert_eq!(times(&ok), vec![day4, day4 + 1_000, day4 + 2_000]);
}
