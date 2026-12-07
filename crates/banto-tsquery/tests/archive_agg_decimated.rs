//! `read_decimated` with the second tier from the 1-minute / 1-hour aggregates
//! (#1306 読み出し ③b-1, `TsQuery::with_archive`): when the bins line up with
//! the aggregate grid, a lone Parquet source's whole buckets come from the
//! aggregate and its edge bucket from the raw values - the bins are the same
//! as those of the same width from the raw values (SQLite before the export,
//! SQLite still there, SQLite removed); the bin width is rounded up to the
//! grid only with the archive; mixed units in one bin keep their values and
//! give both unit spans (never refused); a damaged
//! aggregate is an error.

mod common;

use std::path::Path;

use banto_tarchive::{ArtifactKind, Manifest, PathDir};
use banto_tsquery::{BinValue, DecimatedRange, TsQuery, TsQueryError, UnitSpan};
use common::archive::*;
use common::*;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const S: i64 = DAY1_START_MS;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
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
            "格子にそろわない始め（区間の始まりを 1 時間に切り下げる）",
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
        assert_eq!(range.from_ms, from_ms, "{label}: 要求の始まりを返す");
        let times: Vec<i64> = range.bins.iter().map(|b| b.ptime_ms).collect();
        // 区間の頭は from_ms を集計の格子へ切り下げたところから（#1306 読み出し ③c-2a）。
        let grid = if bin_ms >= HOUR_MS {
            HOUR_MS
        } else {
            MINUTE_MS
        };
        let origin = from_ms - from_ms.rem_euclid(grid);
        let want: Vec<i64> = (0..)
            .map(|i| origin + i * bin_ms)
            .take_while(|t| *t <= to_ms)
            .collect();
        assert_eq!(times, want, "{label}: 区間の頭は格子にそろう");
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
    // 格子にそろわない始め（S + 1.234 秒）も、始まりを 1 時間へ切り下げるので 1 日目は集計だけ
    // から読む（#1306 読み出し ③c-2a）。
    let (from_ms, to_ms, target_bins, _, label) = cases()[5];
    let off_grid = query
        .read_decimated("g1", &keys, from_ms, to_ms, target_bins)
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    assert_eq!(off_grid, baseline[5], "{label}: 生の値を読まない");
    assert_eq!(off_grid.bins[0].ptime_ms, S, "{label}");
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

/// Day 1's t1 in MPa, day 2's in kPa: one bin over both days is no error and
/// keeps t1's values as stored (#1306 読み出し ③c-2 owner re-review: a unit
/// change is usually a relabel - no conversion, nothing dropped), its point in
/// both units' spans, from SQLite, from the aggregates and from the raw values;
/// a bin per day keeps both values and gives two unit spans.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_units_in_one_bin_keep_the_values_and_give_both_unit_spans() {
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
            // 1 hour-aligned bin over both days (aggregates), one ending inside
            // an hour (day 2's edge bucket from the raw values) and one starting
            // off the grid (floored to the hour).
            for (from_ms, to_ms) in [
                (S, S + DAY_MS + HOUR_MS - 1),
                (S, S + DAY_MS + 20 * 60_000 + 30_000),
                (S + 1_234, S + DAY_MS + HOUR_MS - 1),
            ] {
                let range = query
                    .read_decimated("g1", &keys, from_ms, to_ms, 1)
                    .await
                    .unwrap_or_else(|err| panic!("{label}: {err}"));
                assert_eq!(range.bins.len(), 1, "{label}");
                // 両日の保存した値のまま（MPa の 0〜29 と kPa の 0〜29、換算しない）。
                assert_eq!(
                    range.bins[0].tags[1],
                    BinValue::Range {
                        min: 0.0,
                        max: 29.0
                    },
                    "{label}: t1"
                );
                assert_eq!(
                    range.bins[0].tags[0],
                    BinValue::Range { min: 1.0, max: 1.0 },
                    "{label}: t2"
                );
                assert_eq!(
                    range.unit_spans[1],
                    vec![
                        UnitSpan {
                            from_ms: S,
                            to_ms: S,
                            unit: Some("MPa".to_string())
                        },
                        UnitSpan {
                            from_ms: S,
                            to_ms: S,
                            unit: Some("kPa".to_string())
                        },
                    ],
                    "{label}: 同じ区間に両方の単位"
                );
                assert_eq!(
                    range.unit_spans[0],
                    vec![UnitSpan {
                        from_ms: S,
                        to_ms: S,
                        unit: None
                    }],
                    "{label}"
                );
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
            // 単位が日の境で変わる: t1 は 2 つの区間、t2 は単位なしの 1 つ。
            assert_eq!(
                split.unit_spans[1],
                vec![
                    UnitSpan {
                        from_ms: S,
                        to_ms: S,
                        unit: Some("MPa".to_string())
                    },
                    UnitSpan {
                        from_ms: S + DAY_MS,
                        to_ms: S + DAY_MS,
                        unit: Some("kPa".to_string())
                    },
                ],
                "{label}"
            );
            assert_eq!(split.unit_spans[0].len(), 1, "{label}");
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

    // 置き場の無い読みも単位の区間を返し、1 つの区間の中の違う単位も値はそのまま（断らない）。
    let plain = TsQuery::new(dir.path());
    let one = plain
        .read_decimated("g1", &keys, S + 1_234, S + DAY_MS + HOUR_MS - 1, 1)
        .await
        .unwrap();
    assert_eq!(
        one.bins[0].ptime_ms,
        S + 1_234,
        "置き場の無い読みは切り下げない"
    );
    assert_eq!(
        one.bins[0].tags[1],
        BinValue::Range {
            min: 0.0,
            max: 29.0
        }
    );
    let one_units: Vec<(i64, Option<String>)> = one.unit_spans[1]
        .iter()
        .map(|s| (s.from_ms, s.unit.clone()))
        .collect();
    assert_eq!(
        one_units,
        vec![
            (S + 1_234, Some("MPa".to_string())),
            (S + 1_234, Some("kPa".to_string()))
        ]
    );
    let split = plain
        .read_decimated("g1", &keys, S, S + 2 * DAY_MS - 1, 2)
        .await
        .unwrap();
    let units: Vec<Option<String>> = split.unit_spans[1].iter().map(|s| s.unit.clone()).collect();
    assert_eq!(
        units,
        vec![Some("MPa".to_string()), Some("kPa".to_string())]
    );
    // 素通し（1 区間 1 行）: 点の時刻で区間を作る。
    for (label, query) in [
        ("置き場なし", plain),
        ("置き場あり", with_archive(dir.path())),
    ] {
        let passthrough = query
            .read_decimated("g1", &keys, S, S + 5 * 60_000, 1_000)
            .await
            .unwrap();
        assert_eq!(passthrough.bin_ms, 10_000, "{label}");
        assert_eq!(passthrough.bins.len(), 6, "{label}: 素通し");
        assert_eq!(
            passthrough.unit_spans[1],
            vec![UnitSpan {
                from_ms: S,
                to_ms: S + 5 * 60_000,
                unit: Some("MPa".to_string())
            }],
            "{label}"
        );
    }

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
