//! `read_decimated` with the second tier from the 1-minute / 1-hour aggregates
//! (#1306 読み出し ③b-1, `TsQuery::with_archive`): when the bins line up with
//! the aggregate grid, a lone Parquet source's whole buckets come from the
//! aggregate and its edge bucket from the raw values - the bins are the same
//! as those of the same width from the raw values (SQLite before the export,
//! SQLite still there, SQLite removed); the bin width is rounded up to the
//! grid only with the archive; mixed units in one bin are refused; a damaged
//! aggregate is an error.

mod common;

use std::path::Path;

use banto_tarchive::{ArtifactKind, Manifest, PathDir};
use banto_tsquery::{BinValue, DecimatedRange, TsQuery, TsQueryError};
use common::archive::*;
use common::*;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const S: i64 = DAY1_START_MS;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

/// Day 1: 3 hours every 10 s from `S`; day 2: 2 hours every 10 s from `S +
/// DAY_MS`. `t1` has a value everywhere, `t2` is NULL on every 7th row and
/// for the whole of day 1's second hour. Returns the file names.
async fn write_hours(dir: &Path) -> Vec<String> {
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

/// `(from_ms, to_ms, target_bins, expected bin_ms, label)`.
fn cases() -> Vec<(i64, i64, usize, i64, &'static str)> {
    vec![
        (
            S,
            S + DAY_MS + 3 * HOUR_MS - 1,
            10,
            3 * HOUR_MS,
            "1 時間の集計（両方の日、端がそろう）",
        ),
        (
            S,
            S + DAY_MS + 90 * MINUTE_MS + 7_000,
            12,
            3 * HOUR_MS,
            "1 時間の集計（終わりが桶の途中）",
        ),
        (
            S + 2 * HOUR_MS,
            S + DAY_MS + HOUR_MS,
            5,
            5 * HOUR_MS,
            "1 時間の集計（日をまたぐ区間）",
        ),
        (
            S + 5 * MINUTE_MS,
            S + 2 * HOUR_MS + 17_000,
            30,
            4 * MINUTE_MS,
            "1 分の集計（終わりが桶の途中）",
        ),
        (
            S + 30 * MINUTE_MS,
            S + 2 * HOUR_MS + 29 * MINUTE_MS + 59_999,
            60,
            2 * MINUTE_MS,
            "1 分の集計（1 時間にそろわない始め）",
        ),
        (
            S + 1_234,
            S + DAY_MS + HOUR_MS,
            7,
            4 * HOUR_MS,
            "格子にそろわない始め（生の値の経路）",
        ),
    ]
}

async fn read_cases(query: &TsQuery) -> Vec<DecimatedRange> {
    let mut got = Vec::new();
    for (from_ms, to_ms, target_bins, _, label) in cases() {
        let range = query
            .read_decimated(
                "g1",
                &tag_keys(&["t2", "nope", "t1"]),
                from_ms,
                to_ms,
                target_bins,
            )
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        assert!(range.gaps.is_empty(), "{label}: {:?}", range.gaps);
        got.push(range);
    }
    got
}

fn artifact_path(dir: &Path, manifest: &Manifest, kind: ArtifactKind) -> std::path::PathBuf {
    let entry = manifest.files.iter().find(|e| e.kind == kind).unwrap();
    month_path(dir, manifest).join(&entry.path)
}

/// Flip one byte in the middle (same size); returns the original bytes.
fn damage(path: &Path) -> Vec<u8> {
    let original = std::fs::read(path).unwrap();
    let mut bytes = original.clone();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(path, &bytes).unwrap();
    original
}

fn is_archive_error(err: &TsQueryError) -> bool {
    matches!(err, TsQueryError::Archive { .. })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_ranges_from_the_aggregates_match_the_raw_values() {
    let dir = TempDir::new("archive-agg-decimate-same");
    let names = write_hours(dir.path()).await;
    let baseline = read_cases(&with_archive(dir.path())).await;

    // The baseline (tstore only, the same widths) exercises what it claims to.
    for (range, (from_ms, to_ms, target_bins, bin_ms, label)) in baseline.iter().zip(cases()) {
        assert_eq!(range.bin_ms, bin_ms, "{label}");
        assert!(range.bins.len() <= target_bins, "{label}");
        let times: Vec<i64> = range.bins.iter().map(|b| b.ptime_ms).collect();
        let want: Vec<i64> = (0..)
            .map(|i| from_ms + i * bin_ms)
            .take_while(|t| *t <= to_ms)
            .collect();
        assert_eq!(times, want, "{label}: 区間の頭は from_ms から");
        assert!(
            range
                .bins
                .iter()
                .any(|b| matches!(b.tags[2], BinValue::Range { .. })),
            "{label}"
        );
    }
    // Day 1's second hour has no t2: a bin of exactly that hour is a gap.
    let minute = &baseline[4];
    let gap_bin = minute
        .bins
        .iter()
        .find(|b| b.ptime_ms == S + HOUR_MS)
        .unwrap();
    assert_eq!(gap_bin.tags[0], BinValue::Gap);
    assert_eq!(gap_bin.tags[1], BinValue::Gap, "無いタグ");

    // Without the archive the width is not rounded (2.7 h stays 2.7 h).
    let plain = TsQuery::new(dir.path())
        .read_decimated(
            "g1",
            &tag_keys(&["t1"]),
            S,
            S + DAY_MS + 3 * HOUR_MS - 1,
            10,
        )
        .await
        .unwrap();
    assert_eq!(plain.bin_ms, (DAY_MS + 3 * HOUR_MS) / 10);

    let day1 = export(dir.path(), &names[0], 1).await;
    let day2 = export(dir.path(), &names[1], 1).await;
    assert_eq!(
        read_cases(&with_archive(dir.path())).await,
        baseline,
        "SQLite あり（2 段目から読む）"
    );
    remove_tstore_file(dir.path(), &names[0]);
    remove_tstore_file(dir.path(), &names[1]);
    assert_eq!(
        read_cases(&with_archive(dir.path())).await,
        baseline,
        "両方の SQLite を消した後"
    );

    // Which path read what: with day 1's raw Parquet damaged, a read whose
    // day-1 buckets are all whole comes from the 1-hour aggregate alone; one
    // whose edge bucket falls in day 1 needs day 1's raw values.
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t2", "nope", "t1"]);
    let raw1 = artifact_path(dir.path(), &day1, ArtifactKind::Raw);
    let original = damage(&raw1);
    let (from_ms, to_ms, target_bins, _, _) = cases()[0];
    let whole = query
        .read_decimated("g1", &keys, from_ms, to_ms, target_bins)
        .await
        .unwrap();
    assert_eq!(whole, baseline[0], "生の値を読まない");
    let edge = query
        .read_decimated("g1", &keys, S, S + 2 * HOUR_MS + 30 * MINUTE_MS, 2)
        .await
        .unwrap_err();
    assert!(is_archive_error(&edge), "{edge}");
    std::fs::write(&raw1, original).unwrap();

    // A damaged aggregate (same size) is an error, never a silent gap: the
    // 1-hour one for the hour reads, the 1-minute one for the minute reads.
    for (kind, case) in [(ArtifactKind::Agg1h, 0), (ArtifactKind::Agg1m, 3)] {
        let path = artifact_path(dir.path(), &day1, kind);
        let original = damage(&path);
        let (from_ms, to_ms, target_bins, _, label) = cases()[case];
        let err = query
            .read_decimated("g1", &keys, from_ms, to_ms, target_bins)
            .await
            .unwrap_err();
        assert!(is_archive_error(&err), "{label}: {err}");
        std::fs::write(&path, original).unwrap();
    }
    // Day 2's damaged 1-hour aggregate does not matter to a day-1-only read.
    let path = artifact_path(dir.path(), &day2, ArtifactKind::Agg1h);
    damage(&path);
    let day1_only = query
        .read_decimated("g1", &keys, S, S + 6 * HOUR_MS - 1, 2)
        .await
        .unwrap();
    assert_eq!(day1_only.bin_ms, 3 * HOUR_MS);
}

/// Day 1's t1 in MPa, day 2's in kPa: one bin over both days is
/// [`TsQueryError::MixedUnit`] (from SQLite, from the aggregates and from the
/// raw values); a bin per day is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_units_in_one_bin_are_refused() {
    let dir = TempDir::new("archive-agg-decimate-units");
    let clock = clock_at(S);
    for (day, unit) in [(0, "MPa"), (1, "kPa")] {
        let config = store_config(vec![group(
            "g1",
            10_000,
            vec![tag("t1", Some(unit), 1), tag("t2", None, 1)],
        )]);
        let writer = open_writer(dir.path(), config, clock.clone()).await;
        for i in 0..30 {
            writer
                .append(
                    "g1",
                    S + day * DAY_MS + i * 60_000,
                    &[Some(i as f64), Some(1.0)],
                )
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
        clock.advance_ms(DAY_MS);
    }
    let names = tstore_names(dir.path());
    assert_eq!(names.len(), 2, "{names:?}");
    let keys = tag_keys(&["t2", "t1"]);

    let check = |label: &'static str| {
        let dir = dir.path().to_path_buf();
        let keys = keys.clone();
        async move {
            let query = with_archive(&dir);
            // 1 hour-aligned bin over both days (aggregates), and one starting
            // off the grid (raw values).
            for from_ms in [S, S + 1_234] {
                let err = query
                    .read_decimated("g1", &keys, from_ms, S + DAY_MS + HOUR_MS - 1, 1)
                    .await
                    .unwrap_err();
                match err {
                    TsQueryError::MixedUnit { tag_key, units } => {
                        assert_eq!(tag_key, "t1", "{label}");
                        assert_eq!(
                            units,
                            vec![Some("MPa".to_string()), Some("kPa".to_string())],
                            "{label}"
                        );
                    }
                    other => panic!("{label}: {other}"),
                }
            }
            // A bin per day: no error; t2 (no unit on both days) never was one.
            let split = query
                .read_decimated("g1", &keys, S, S + 2 * DAY_MS - 1, 2)
                .await
                .unwrap();
            assert_eq!(split.bin_ms, DAY_MS, "{label}");
            assert_eq!(
                split.bins[1].tags[1],
                BinValue::Range {
                    min: 0.0,
                    max: 29.0
                },
                "{label}"
            );
            let t2_only = query
                .read_decimated("g1", &tag_keys(&["t2"]), S, S + DAY_MS + HOUR_MS - 1, 1)
                .await
                .unwrap();
            assert_eq!(
                t2_only.bins[0].tags[0],
                BinValue::Range { min: 1.0, max: 1.0 },
                "{label}"
            );
        }
    };

    check("tstore だけ").await;
    for name in &names {
        export(dir.path(), name, 1).await;
        remove_tstore_file(dir.path(), name);
    }
    check("2 段目").await;
}

/// A source with no usable aggregate bucket in the range (its rows are only in
/// the edge bucket) never opens the aggregate: a same-size damage there does
/// not matter. The same source over a range with whole buckets is still an
/// error (PR #1452 review).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_with_no_whole_bucket_does_not_open_its_aggregate() {
    let dir = TempDir::new("archive-agg-decimate-no-bucket");
    let names = write_hours(dir.path()).await;
    let _day1 = export(dir.path(), &names[0], 1).await;
    let day2 = export(dir.path(), &names[1], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    remove_tstore_file(dir.path(), &names[1]);
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t2", "t1"]);

    // From day 1's end to 00:30 of day 2: day 2's rows are only in the edge hour
    // (to_ms is not its end), so day 2 has no whole bucket to use.
    let from_ms = S + 3 * HOUR_MS;
    let to_ms = S + DAY_MS + 30 * MINUTE_MS - 1;
    let healthy = query
        .read_decimated("g1", &keys, from_ms, to_ms, 1)
        .await
        .unwrap();
    assert!(!healthy.bins.is_empty());

    let path = artifact_path(dir.path(), &day2, ArtifactKind::Agg1h);
    let original = damage(&path);
    let got = query
        .read_decimated("g1", &keys, from_ms, to_ms, 1)
        .await
        .unwrap();
    assert_eq!(got, healthy, "使う桶が無ければ集計は開かない");

    // The same source over whole hours uses the aggregate: an error.
    let err = query
        .read_decimated("g1", &keys, from_ms, S + DAY_MS + 2 * HOUR_MS - 1, 1)
        .await
        .unwrap_err();
    assert!(is_archive_error(&err), "{err}");
    std::fs::write(&path, original).unwrap();
}
