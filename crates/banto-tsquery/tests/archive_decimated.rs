//! `read_decimated` with the second tier (#1306 読み出し ③a,
//! `TsQuery::with_archive`): a closed day decimates the same without the
//! archive, with it before the export, after the export (SQLite still there)
//! and after its SQLite file is removed - wide binned ranges, a bin across the
//! file boundary, the near-native passthrough and the `period_ms` clamp
//! (bin width, bin times, min/max and `Gap`). Overlapping sources bin the
//! later source's whole rows; a Missing source that would hide an older row
//! is an error, one that hides nothing is in `gaps` with `Gap` bins.
//!
//! The value budgets' errors are the crate's own unit tests
//! (`archive_decimate::tests`), which can pass small budgets.

mod common;

use std::path::Path;

use banto_tarchive::PathDir;
use banto_tsquery::{BinValue, DecimatedRange, TsQuery, TsQueryError};
use common::archive::*;
use common::*;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

/// Day 1: 800 rows every 250 ms (closer than the 1 s period, so the clamp can
/// engage without the passthrough); day 2: 200 rows every second. `t1` has a
/// value everywhere, `t2` is NULL on every third row. Returns the file names.
async fn write_dense_two_days(dir: &Path) -> Vec<String> {
    let clock = clock_at(DAY1_START_MS);
    let config = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", None, 1)],
    )]);
    let writer = open_writer(dir, config, clock.clone()).await;
    let value = |i: i64| ((i * 37) % 101) as f64 - 50.0;
    for i in 0..800 {
        writer
            .append(
                "g1",
                DAY1_START_MS + i * 250,
                &[Some(value(i)), (i % 3 != 0).then_some(value(i) * 2.0)],
            )
            .await
            .unwrap();
    }
    writer.flush().await.unwrap();
    clock.advance_ms(DAY_MS);
    for i in 0..200 {
        writer
            .append(
                "g1",
                DAY1_START_MS + DAY_MS + i * 1_000,
                &[Some(1_000.0 + value(i)), (i % 3 != 0).then_some(-value(i))],
            )
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2, "{names:?}");
    names
}

/// `(from_ms, to_ms, target_bins, label)` of every compared read.
fn dense_cases() -> Vec<(i64, i64, usize, &'static str)> {
    let s = DAY1_START_MS;
    vec![
        (s - DAY_MS, s + 3 * DAY_MS, 50, "広い範囲（空の区間を含む）"),
        (s, s + DAY_MS + 199_000, 1, "1 つの区間が日の境目をまたぐ"),
        (s + 100_000, s + DAY_MS + 100_000, 7, "日の境目をまたぐ範囲"),
        (s + 10_000, s + 12_000, 100, "素通し（狭い範囲）"),
        (s, s + 199_750, 300, "周期の下げ止め（素通しにならない）"),
        (s + 150_000, s + DAY_MS + 5_000, 2_000, "両方の日の生の値"),
    ]
}

async fn read_cases(query: &TsQuery) -> Vec<DecimatedRange> {
    let mut got = Vec::new();
    for (from_ms, to_ms, target_bins, label) in dense_cases() {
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

fn has_values(range: &DecimatedRange) -> bool {
    range
        .bins
        .iter()
        .any(|b| b.tags.iter().any(|v| matches!(v, BinValue::Range { .. })))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_day_decimates_the_same_from_sqlite_and_from_parquet() {
    let dir = TempDir::new("archive-decimate-same");
    let names = write_dense_two_days(dir.path()).await;
    // 置き場ありの経路は 1 分以上の幅を 1 分・1 時間の倍数へ切り上げる（読み出し ③b-1）ので、
    // 比べる基準は置き場ありで印が無い（tstore だけ）読み。置き場なしの経路は幅を変えず、丸めの
    // 要らない読みは同じ結果。
    let plain = read_cases(&TsQuery::new(dir.path())).await;
    let baseline = read_cases(&with_archive(dir.path())).await;
    for ((p, b), (_, _, target_bins, label)) in plain.iter().zip(&baseline).zip(dense_cases()) {
        if p.bin_ms < 60_000 {
            assert_eq!(p, b, "{label}");
        } else {
            let unit = if p.bin_ms >= 3_600_000 {
                3_600_000
            } else {
                60_000
            };
            assert_eq!(b.bin_ms % unit, 0, "{label}: {}", b.bin_ms);
            assert!(
                b.bin_ms >= p.bin_ms && b.bin_ms - p.bin_ms < unit,
                "{label}"
            );
            assert!(b.bins.len() <= target_bins, "{label}");
        }
    }

    // The baseline exercises what it claims to.
    let labels: Vec<&str> = dense_cases().iter().map(|c| c.3).collect();
    for (range, label) in baseline.iter().zip(&labels) {
        assert!(has_values(range), "{label}");
    }
    let straddle = &baseline[1];
    assert_eq!(straddle.bins.len(), 1);
    assert_eq!(
        straddle.bins[0].tags[2],
        BinValue::Range {
            min: -50.0,
            max: 1_050.0
        },
        "1 日目と 2 日目の値を 1 つの区間に"
    );
    let passthrough = &baseline[3];
    assert_eq!(passthrough.bin_ms, 1_000);
    assert_eq!(passthrough.bins.len(), 9, "250 ms ごとの生の行");
    assert_eq!(passthrough.bins[1].ptime_ms, DAY1_START_MS + 10_250);
    let clamped = &baseline[4];
    assert_eq!(clamped.bin_ms, 1_000, "下げ止め");
    assert_eq!(clamped.bins.len(), 200, "素通しでない区間の並び");
    assert_eq!(baseline[2].bins.len(), 7);

    export(dir.path(), &names[0], 1).await;
    export(dir.path(), &names[1], 1).await;
    assert_eq!(
        read_cases(&with_archive(dir.path())).await,
        baseline,
        "SQLite あり（2 段目から読む）"
    );
    remove_tstore_file(dir.path(), &names[0]);
    assert_eq!(
        read_cases(&with_archive(dir.path())).await,
        baseline,
        "1 日目の SQLite を消した後"
    );
    remove_tstore_file(dir.path(), &names[1]);
    assert_eq!(
        read_cases(&with_archive(dir.path())).await,
        baseline,
        "両方の SQLite を消した後"
    );
    let plain = read_cases(&TsQuery::new(dir.path())).await;
    assert!(!has_values(&plain[0]), "置き場なしでは何も無い");
}

/// `-001` (T0..T4: t1 = i, t2 = 10i) and the later `-002` (T2..T6: t1 =
/// 100 + i, t2 NULL): over T2..T4 the bins are `-002`'s whole rows - t1 is
/// 102..104 and t2 a gap (the earlier 20..40 do not show), whichever tier
/// each source is read from; the passthrough is the same merged rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_sources_bin_the_later_sources_whole_rows() {
    let dir = TempDir::new("archive-decimate-overlap");
    let names = write_overlapping(dir.path()).await;
    let keys = tag_keys(&["t1", "t2"]);

    let check = |label: &'static str| {
        let dir = dir.path().to_path_buf();
        let keys = keys.clone();
        async move {
            let query = with_archive(&dir);
            let one = query
                .read_decimated("g1", &keys, t(2), t(4), 1)
                .await
                .unwrap();
            assert_eq!(one.bin_ms, 2_001, "{label}");
            assert_eq!(
                one.bins[0].tags,
                vec![
                    BinValue::Range {
                        min: 102.0,
                        max: 104.0
                    },
                    BinValue::Gap
                ],
                "{label}"
            );
            let all = query
                .read_decimated("g1", &keys, t(0), t(6), 2)
                .await
                .unwrap();
            assert_eq!(all.bin_ms, 3_001, "{label}");
            assert_eq!(
                all.bins[0].tags,
                vec![
                    BinValue::Range {
                        min: 0.0,
                        max: 103.0
                    },
                    BinValue::Range {
                        min: 0.0,
                        max: 10.0
                    }
                ],
                "{label}: T0..T3"
            );
            let raw = query
                .read_decimated("g1", &keys, t(0), t(6), 100)
                .await
                .unwrap();
            let times: Vec<i64> = raw.bins.iter().map(|b| b.ptime_ms).collect();
            assert_eq!(times, (0..7).map(t).collect::<Vec<_>>(), "{label}");
            assert_eq!(
                raw.bins[3].tags,
                vec![
                    BinValue::Range {
                        min: 103.0,
                        max: 103.0
                    },
                    BinValue::Gap
                ],
                "{label}: 素通し"
            );
        }
    };

    check("両方 tstore").await;
    export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    check("前が 2 段目、後が tstore").await;
    export(dir.path(), &names[1], 1).await;
    check("両方 2 段目（後の SQLite あり）").await;
    remove_tstore_file(dir.path(), &names[1]);
    check("両方 2 段目").await;
}

fn is_gap_error(err: &TsQueryError) -> bool {
    matches!(err, TsQueryError::Archive { message, .. } if message.contains("確かめられません"))
}

/// The newer `-002` is Missing: `-001`'s T2..T4 would pass for the newest
/// values, so decimating over them is an error (binned and passthrough,
/// `-001` from tstore or from Parquet); T0..T1 reads as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_sources_rows_under_a_newer_missing_source_are_an_error() {
    let dir = TempDir::new("archive-decimate-gap-newer");
    let names = write_overlapping(dir.path()).await;
    make_missing(dir.path(), &names[1]).await;
    let keys = tag_keys(&["t1"]);

    for label in ["前の元が tstore", "前の元も 2 段目"] {
        let query = with_archive(dir.path());
        for target_bins in [1, 100] {
            let err = query
                .read_decimated("g1", &keys, t(0), t(10), target_bins)
                .await
                .unwrap_err();
            assert!(is_gap_error(&err), "{label} {target_bins}: {err}");
        }
        let ok = query
            .read_decimated("g1", &keys, t(0), t(1), 1)
            .await
            .unwrap();
        assert_eq!(
            ok.bins[0].tags,
            vec![BinValue::Range { min: 0.0, max: 1.0 }],
            "{label}"
        );
        assert!(ok.gaps.is_empty(), "{label}: {:?}", ok.gaps);

        if label == "前の元が tstore" {
            export(dir.path(), &names[0], 1).await;
            remove_tstore_file(dir.path(), &names[0]);
        }
    }
}

/// A Missing day hides nothing: `gaps` names it and its bins are `Gap`; a
/// range it cannot touch has no gaps.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_source_that_hides_nothing_is_returned_in_gaps() {
    let dir = TempDir::new("archive-decimate-gap-report");
    let names = write_two_days(dir.path()).await;
    make_missing(dir.path(), &names[0]).await;
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t1", "t2"]);

    for target_bins in [2, 100] {
        let got = query
            .read_decimated(
                "g1",
                &keys,
                DAY1_START_MS,
                DAY1_START_MS + 4_000,
                target_bins,
            )
            .await
            .unwrap();
        assert_eq!(got.gaps.len(), 1, "{target_bins}: {:?}", got.gaps);
        assert!(got.gaps[0]
            .source
            .contains(names[0].trim_end_matches(".sqlite3")));
        assert!(
            got.bins
                .iter()
                .all(|b| b.tags.iter().all(|v| *v == BinValue::Gap)),
            "{target_bins}"
        );
    }
    let both = query
        .read_decimated(
            "g1",
            &keys,
            DAY1_START_MS,
            DAY1_START_MS + DAY_MS + 4_000,
            1,
        )
        .await
        .unwrap();
    assert_eq!(both.gaps.len(), 1);
    assert_eq!(
        both.bins[0].tags,
        vec![
            BinValue::Range {
                min: 100.0,
                max: 104.0
            },
            BinValue::Gap
        ],
        "2 日目だけ"
    );

    let day2 = query
        .read_decimated(
            "g1",
            &keys,
            DAY1_START_MS + DAY_MS,
            DAY1_START_MS + DAY_MS + 4_000,
            1,
        )
        .await
        .unwrap();
    assert!(day2.gaps.is_empty(), "{:?}", day2.gaps);
}
