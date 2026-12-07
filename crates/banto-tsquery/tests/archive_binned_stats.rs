//! `read_binned_stats` with the second tier (#1306 読み出し ③b-3,
//! `TsQuery::with_archive`): the per-bin min/max/sum/count/avg at the caller's
//! own width are the same before the export, with the SQLite still there and
//! after it is removed - from the 1-hour / 1-minute aggregates when the bins
//! line up with them, from the raw values otherwise; mixed units in one bin are
//! refused; a Missing source that hides nothing is in `gaps`, one that hides an
//! older value is an error.

mod common;

use std::path::Path;

use banto_tarchive::{ArtifactKind, Manifest, PathDir};
use banto_tsquery::{BinnedStats, TsQuery, TsQueryError};
use common::archive::*;
use common::*;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const S: i64 = DAY1_START_MS;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

/// `(from_ms, to_ms, bin_ms, label)` over [`write_hours`]'s two days.
fn cases() -> Vec<(i64, i64, i64, &'static str)> {
    vec![
        (
            S + HOUR_MS - 10 * MINUTE_MS,
            S + HOUR_MS + 10 * MINUTE_MS,
            1_000,
            "1 秒（生の値）",
        ),
        (
            S + 5 * MINUTE_MS,
            S + 2 * HOUR_MS + 17_000,
            MINUTE_MS,
            "1 分の集計（終わりが桶の途中）",
        ),
        (
            S + 30 * MINUTE_MS,
            S + 2 * HOUR_MS + 29 * MINUTE_MS + 59_999,
            2 * MINUTE_MS,
            "1 分の集計（1 時間にそろわない始め）",
        ),
        (
            S,
            S + DAY_MS + 3 * HOUR_MS - 1,
            HOUR_MS,
            "1 時間の集計（両方の日、端がそろう）",
        ),
        (
            S,
            S + DAY_MS + 90 * MINUTE_MS + 7_000,
            2 * HOUR_MS,
            "1 時間の集計（終わりが桶の途中）",
        ),
        (
            S + 2 * HOUR_MS,
            S + DAY_MS + HOUR_MS,
            24 * HOUR_MS,
            "1 時間の集計（日をまたぐ区間）",
        ),
        (
            S + 1_234,
            S + DAY_MS + HOUR_MS,
            HOUR_MS,
            "格子にそろわない始め（生の値）",
        ),
    ]
}

async fn read_cases(query: &TsQuery) -> Vec<BinnedStats> {
    let mut got = Vec::new();
    for (from_ms, to_ms, bin_ms, label) in cases() {
        let stats = query
            .read_binned_stats(
                "g1",
                &tag_keys(&["t2", "nope", "t1"]),
                from_ms,
                to_ms,
                bin_ms,
            )
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        assert!(stats.gaps.is_empty(), "{label}: {:?}", stats.gaps);
        got.push(stats);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn binned_stats_from_the_archive_match_the_tstore() {
    let dir = TempDir::new("archive-binned-stats-same");
    let names = write_hours(dir.path()).await;
    let baseline = read_cases(&TsQuery::new(dir.path())).await;

    // The baseline exercises what it claims to: every bin from from_ms at the
    // caller's own width, values on both days, the empty hour of t2 is None.
    for (stats, (from_ms, to_ms, bin_ms, label)) in baseline.iter().zip(cases()) {
        assert_eq!(stats.bin_ms, bin_ms, "{label}: 幅は呼ぶ側のまま");
        let times: Vec<i64> = stats.bins.iter().map(|b| b.ptime_ms).collect();
        let want: Vec<i64> = (0..)
            .map(|i| from_ms + i * bin_ms)
            .take_while(|t| *t <= to_ms)
            .collect();
        assert_eq!(times, want, "{label}");
        assert!(stats.bins.iter().any(|b| b.tags[2].is_some()), "{label}");
        assert!(stats.bins.iter().all(|b| b.tags[1].is_none()), "{label}");
    }
    let hours = &baseline[3];
    assert!(
        hours.bins[1].tags[0].is_none(),
        "1 日目の 2 時間目に t2 は無い"
    );
    let day2 = hours
        .bins
        .iter()
        .find(|b| b.ptime_ms == S + DAY_MS)
        .unwrap()
        .tags[2]
        .unwrap();
    assert_eq!(day2.count, 360);
    assert_eq!(day2.avg, day2.sum / 360.0);
    let across = baseline[5].bins[0].tags[2].unwrap();
    // 1 日目の 3 時間目（360 件）と、2 日目の頭から to_ms ちょうどまで（361 件）。
    assert_eq!(
        across.count,
        360 + 361,
        "日をまたぐ区間は両方の日を合わせる"
    );

    assert_eq!(
        read_cases(&with_archive(dir.path())).await,
        baseline,
        "書き出す前（置き場あり）"
    );
    let day1 = export(dir.path(), &names[0], 1).await;
    export(dir.path(), &names[1], 1).await;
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

    // Which path read what: with day 1's raw Parquet damaged, whole hours come
    // from the 1-hour aggregate alone; a read with an edge bucket (or off the
    // grid) in day 1 needs day 1's raw values.
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t2", "nope", "t1"]);
    let raw1 = artifact_path(dir.path(), &day1, ArtifactKind::Raw);
    let original = damage(&raw1);
    let (from_ms, to_ms, bin_ms, label) = cases()[3];
    let whole = query
        .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    assert_eq!(whole, baseline[3], "生の値を読まない");
    for case in [0, 1, 6] {
        let (from_ms, to_ms, bin_ms, label) = cases()[case];
        let err = query
            .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
            .await
            .unwrap_err();
        assert!(
            matches!(err, TsQueryError::Archive { .. }),
            "{label}: {err}"
        );
    }
    std::fs::write(&raw1, original).unwrap();

    // A damaged 1-hour aggregate is an error for the hour read.
    let agg = artifact_path(dir.path(), &day1, ArtifactKind::Agg1h);
    let original = damage(&agg);
    let err = query
        .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err}");
    std::fs::write(&agg, original).unwrap();
}

/// Day 1's t1 in MPa, day 2's in kPa: one bin over both days is
/// [`TsQueryError::MixedUnit`] (from SQLite, from the aggregates and from the
/// raw values); a bin per day is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_units_in_one_bin_are_refused() {
    let dir = TempDir::new("archive-binned-stats-units");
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

    for label in ["tstore だけ", "2 段目"] {
        if label == "2 段目" {
            for name in &names {
                export(dir.path(), name, 1).await;
                remove_tstore_file(dir.path(), name);
            }
        }
        let query = with_archive(dir.path());
        // One bin over both days: hour-aligned (aggregates) and off the grid
        // (raw values).
        for from_ms in [S, S + 1_234] {
            let err = query
                .read_binned_stats("g1", &keys, from_ms, S + DAY_MS + HOUR_MS - 1, 2 * DAY_MS)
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
        // A bin per day: no error.
        let split = query
            .read_binned_stats("g1", &keys, S, S + 2 * DAY_MS - 1, DAY_MS)
            .await
            .unwrap();
        let day2 = split.bins[1].tags[1].unwrap();
        assert_eq!(
            (day2.min, day2.max, day2.sum, day2.count),
            (0.0, 29.0, 435.0, 30),
            "{label}"
        );
        let t2 = query
            .read_binned_stats("g1", &tag_keys(&["t2"]), S, S + 2 * DAY_MS - 1, 2 * DAY_MS)
            .await
            .unwrap();
        assert_eq!(t2.bins[0].tags[0].unwrap().count, 60, "{label}");
    }
}

/// A Missing day hides nothing: `gaps` names it and its bins are `None`; a
/// range it cannot touch has no gaps. Without the archive `gaps` is empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_source_that_hides_nothing_is_returned_in_gaps() {
    let dir = TempDir::new("archive-binned-stats-gap");
    let names = write_two_days(dir.path()).await;
    make_missing(dir.path(), &names[0]).await;
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t1", "t2"]);

    let day1 = query
        .read_binned_stats("g1", &keys, S, S + 4_000, 1_000)
        .await
        .unwrap();
    assert_eq!(day1.gaps.len(), 1, "{:?}", day1.gaps);
    assert!(day1.gaps[0]
        .source
        .contains(names[0].trim_end_matches(".sqlite3")));
    assert_eq!(day1.bins.len(), 5);
    assert!(day1.bins.iter().all(|b| b.tags.iter().all(Option::is_none)));

    let both = query
        .read_binned_stats("g1", &keys, S, S + DAY_MS + 4_000, DAY_MS + 4_001)
        .await
        .unwrap();
    assert_eq!(both.gaps.len(), 1);
    let t1 = both.bins[0].tags[0].unwrap();
    assert_eq!((t1.min, t1.max, t1.sum, t1.count), (100.0, 104.0, 510.0, 5));
    assert!(both.bins[0].tags[1].is_none());

    let day2 = query
        .read_binned_stats("g1", &keys, S + DAY_MS, S + DAY_MS + 4_000, 1_000)
        .await
        .unwrap();
    assert!(day2.gaps.is_empty(), "{:?}", day2.gaps);

    let plain = TsQuery::new(dir.path())
        .read_binned_stats("g1", &keys, S, S + DAY_MS + 4_000, DAY_MS + 4_001)
        .await
        .unwrap();
    assert!(plain.gaps.is_empty());
}

/// The newer `-002` is Missing: `-001`'s T2..T4 would pass for the newest
/// values, so binning over them is an error (`-001` from tstore or from
/// Parquet); T0..T1 reads as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_sources_rows_under_a_newer_missing_source_are_an_error() {
    let dir = TempDir::new("archive-binned-stats-hidden");
    let names = write_overlapping(dir.path()).await;
    make_missing(dir.path(), &names[1]).await;
    let keys = tag_keys(&["t1"]);

    for label in ["前の元が tstore", "前の元も 2 段目"] {
        let query = with_archive(dir.path());
        for bin_ms in [1_000, 60_000] {
            let err = query
                .read_binned_stats("g1", &keys, t(0), t(10), bin_ms)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, TsQueryError::Archive { message, .. } if message.contains("確かめられません")),
                "{label} {bin_ms}: {err}"
            );
        }
        let ok = query
            .read_binned_stats("g1", &keys, t(0), t(1), 2_000)
            .await
            .unwrap();
        let s = ok.bins[0].tags[0].unwrap();
        assert_eq!(
            (s.min, s.max, s.sum, s.count),
            (0.0, 1.0, 1.0, 2),
            "{label}"
        );
        assert!(ok.gaps.is_empty(), "{label}: {:?}", ok.gaps);

        if label == "前の元が tstore" {
            export(dir.path(), &names[0], 1).await;
            remove_tstore_file(dir.path(), &names[0]);
        }
    }
}
