//! Second-tier fixtures shared by `archive_range.rs` and `archive_decimated.rs`
//! (and the crate's own `archive_decimate` unit tests - so nothing here names
//! `banto_tsquery` itself): export a closed tstore
//! file through `banto-tarchive`'s own writer (`GroupWriter` +
//! `publish_generation`, the pieces ChronoGazer's close pass uses), remove a
//! tstore file, make a source Missing, and the two-day / overlapping / hourly
//! data sets.

use std::path::Path;

use banto_tarchive::{
    ensure_archive_dir, naming, publish_generation, ArtifactKind, GroupWriter, Manifest, PathDir,
    RawColumn, RawGroup, RawRow as ArchiveRow, SourceRef, SourceVersion, MANIFEST_FORMAT_VERSION,
};
use banto_tstore::{DataPlace, TsReader};

use super::*;

pub const DAY_MS: i64 = 86_400_000;

/// Export the tstore file `name` in `dir` as generation `generation` under
/// `dir/archive/<YYYY>/<MM>` (every group with rows; raw + aggregates).
pub async fn export(dir: &Path, name: &str, generation: u32) -> Manifest {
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
pub fn month_path(dir: &Path, manifest: &Manifest) -> std::path::PathBuf {
    let [year, month] = naming::archive_subdir(&manifest.source);
    dir.join(naming::ARCHIVE_DIR).join(year).join(month)
}

pub fn raw_entry_path(dir: &Path, manifest: &Manifest) -> std::path::PathBuf {
    let entry = manifest
        .files
        .iter()
        .find(|e| e.kind == ArtifactKind::Raw)
        .unwrap();
    month_path(dir, manifest).join(&entry.path)
}

/// Remove a tstore file with its `-wal`/`-shm` (retrying: Windows may still
/// hold a just-closed pool's handles - see `common::TempDir`).
pub fn remove_tstore_file(dir: &Path, name: &str) {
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

pub fn tstore_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    names.sort();
    names
}

/// Day 1 (5 rows, some NULL) and day 2 (5 rows), two tags. Returns the file
/// names (day 1 first).
pub async fn write_two_days(dir: &Path) -> Vec<String> {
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

/// `DAY1_START_MS + i` seconds.
pub fn t(i: i64) -> i64 {
    DAY1_START_MS + i * 1_000
}

/// Two day-1 sources overlapping in time: `-001` (t1, t2) at T0..T4 and
/// `-002` (t1, t2, t3 - a config change) at T2..T6 with t2 NULL. Returns the
/// file names (`-001` first).
pub async fn write_overlapping(dir: &Path) -> Vec<String> {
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

/// Make `name`'s source Missing: archived, its SQLite removed, its raw
/// Parquet removed (the marker stays readable but incomplete).
pub async fn make_missing(dir: &Path, name: &str) {
    let manifest = export(dir, name, 1).await;
    remove_tstore_file(dir, name);
    std::fs::remove_file(raw_entry_path(dir, &manifest)).unwrap();
}

/// Day 1: 3 hours every 10 s from `DAY1_START_MS` (`S`); day 2: 2 hours every
/// 10 s from `S + DAY_MS`. Integer values (sums exact in any order). `t1` has a
/// value everywhere, `t2` is NULL on every 7th row and for the whole of day 1's
/// second hour. Returns the file names.
pub async fn write_hours(dir: &Path) -> Vec<String> {
    const S: i64 = DAY1_START_MS;
    const HOUR_MS: i64 = 3_600_000;
    let clock = clock_at(S);
    let config = store_config(vec![group(
        "g1",
        10_000,
        vec![tag("t1", Some("MPa"), 1), tag("t2", None, 1)],
    )]);
    let writer = open_writer_with_large_buffer(dir, config, clock.clone()).await;
    let value = |i: i64| ((i * 37) % 101) as f64 - 50.0;
    for i in 0..1_080 {
        let ptime_ms = S + i * 10_000;
        let second_hour = (HOUR_MS..2 * HOUR_MS).contains(&(ptime_ms - S));
        let t2 = (i % 7 != 0 && !second_hour).then_some(value(i) * 2.0);
        writer
            .append("g1", ptime_ms, &[Some(value(i)), t2])
            .await
            .unwrap();
    }
    writer.flush().await.unwrap();
    clock.advance_ms(DAY_MS);
    for i in 0..720 {
        writer
            .append(
                "g1",
                S + DAY_MS + i * 10_000,
                &[Some(500.0 + value(i)), (i % 7 != 0).then_some(-value(i))],
            )
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2, "{names:?}");
    names
}
