//! `read_binned_stats` / `read_binned_min_max` with the second tier (#1306
//! 読み出し ③b-3, `TsQuery::with_archive`): the per-bin min/max/sum/count/avg
//! at the caller's own width are the same before the export, with the SQLite
//! still there and after it is removed - the sums always from the raw values
//! (a compensated sum, so cancelling values average the same on every path),
//! `read_binned_min_max` from the 1-hour / 1-minute aggregates when the bins
//! line up with them; two units of one tag anywhere in the range are refused
//! (also across bins) and the stored unit is returned per tag; a Missing source
//! that hides nothing is in `gaps`, one that hides an older value is an error.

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

    // `read_binned_min_max`: the same min/max/count on every case, no sums.
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t2", "nope", "t1"]);
    for ((from_ms, to_ms, bin_ms, label), want) in cases().into_iter().zip(&baseline) {
        let got = query
            .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        assert_eq!(min_max_count(&got), min_max_count(want), "{label}");
        assert_eq!(got.unit_spans, want.unit_spans, "{label}");
        assert!(got
            .bins
            .iter()
            .flat_map(|b| b.tags.iter().flatten())
            .all(|s| s.sum.is_nan() && s.avg.is_nan()));
    }

    // Which path read what: with day 1's raw Parquet damaged, the min/max of
    // whole hours come from the 1-hour aggregate alone, but the sums never do
    // (an error); a read with an edge bucket (or off the grid) in day 1 needs
    // day 1's raw values either way.
    let raw1 = artifact_path(dir.path(), &day1, ArtifactKind::Raw);
    let original = damage(&raw1);
    let (from_ms, to_ms, bin_ms, label) = cases()[3];
    let whole = query
        .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap_or_else(|err| panic!("{label}: {err}"));
    assert_eq!(
        min_max_count(&whole),
        min_max_count(&baseline[3]),
        "生の値を読まない"
    );
    let err = query
        .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap_err();
    assert!(
        matches!(err, TsQueryError::Archive { .. }),
        "和は集計を使わない: {err}"
    );
    for case in [0, 1, 6] {
        let (from_ms, to_ms, bin_ms, label) = cases()[case];
        let err = query
            .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
            .await
            .unwrap_err();
        assert!(
            matches!(err, TsQueryError::Archive { .. }),
            "{label}: {err}"
        );
    }
    std::fs::write(&raw1, original).unwrap();

    // A damaged 1-hour aggregate is an error for the hour read of min/max,
    // and is not read at all for the sums.
    let agg = artifact_path(dir.path(), &day1, ArtifactKind::Agg1h);
    let original = damage(&agg);
    let err = query
        .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err}");
    let sums = query
        .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap();
    assert_eq!(sums, baseline[3], "集計を開かない");
    std::fs::write(&agg, original).unwrap();
}

/// Each bin's `(min, max, count)` per tag (`sum`/`avg` left out).
fn min_max_count(stats: &BinnedStats) -> Vec<Vec<Option<(f64, f64, i64)>>> {
    stats
        .bins
        .iter()
        .map(|b| {
            b.tags
                .iter()
                .map(|s| s.map(|s| (s.min, s.max, s.count)))
                .collect()
        })
        .collect()
}

/// Cancelling values (minute 0: `1e16`, minute 1: `-1e16, 1`): one 2-minute
/// bin lined up with the 1-minute aggregate. The aggregate's per-bucket sums
/// (`1e16`, `-1e16` rounded) would give 0; the sums come from the raw values
/// with a compensated sum, so the average is 1/3 without the archive, from the
/// SQLite and from the Parquet (with the SQLite there and after removing it).
/// `read_binned_min_max` (from the aggregates) gives the same min/max/count.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_values_average_the_same_on_every_path() {
    let dir = TempDir::new("archive-binned-stats-cancel");
    let clock = clock_at(S);
    let config = store_config(vec![group("g1", 10_000, vec![tag("t1", Some("kWh"), 1)])]);
    let writer = open_writer(dir.path(), config, clock.clone()).await;
    for (ptime, value) in [(S, 1e16), (S + MINUTE_MS, -1e16), (S + 90_000, 1.0)] {
        writer.append("g1", ptime, &[Some(value)]).await.unwrap();
    }
    writer.close().await.unwrap();
    clock.advance_ms(DAY_MS);
    let names = tstore_names(dir.path());
    assert_eq!(names.len(), 1, "{names:?}");
    let keys = tag_keys(&["t1"]);
    let (from_ms, to_ms, bin_ms) = (S, S + 2 * MINUTE_MS - 1, 2 * MINUTE_MS);

    let check = async |query: TsQuery, label: &str| {
        let stats = query
            .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        let s = stats.bins[0].tags[0].unwrap();
        assert_eq!((s.sum, s.count), (1.0, 3), "{label}");
        assert_eq!(s.avg, 1.0 / 3.0, "{label}");
        assert_eq!(
            span_units(&stats.unit_spans),
            vec![vec![Some("kWh".to_string())]],
            "{label}"
        );
        let min_max = query
            .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        let m = min_max.bins[0].tags[0].unwrap();
        assert_eq!((m.min, m.max, m.count), (-1e16, 1e16, 3), "{label}");
    };
    check(TsQuery::new(dir.path()), "置き場なし").await;
    check(with_archive(dir.path()), "書き出す前（置き場あり）").await;
    let manifest = export(dir.path(), &names[0], 1).await;
    check(with_archive(dir.path()), "SQLite あり（2 段目から読む）").await;
    remove_tstore_file(dir.path(), &names[0]);
    check(with_archive(dir.path()), "SQLite を消した後").await;

    // The min/max did come from the 1-minute aggregate (a damaged one is an
    // error for them) and the sums did not (they still read).
    let agg = artifact_path(dir.path(), &manifest, ArtifactKind::Agg1m);
    damage(&agg);
    let query = with_archive(dir.path());
    let err = query
        .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err}");
    check_sum_only(&query, &keys, (from_ms, to_ms, bin_ms)).await;
}

/// Cancelling values across a tstore file boundary (#1306 読み出し ③b-3 の
/// 再レビュー): `1e16` just before local midnight (day 1's file), `-1e16, 1`
/// just after (day 2's), all in one 2-minute bin. SQLite's per-file `SUM`
/// would round day 2's sum to `-1e16` and give 0; every path adds the raw
/// values one by one in time order, so the sum is 1 and the average 1/3 from
/// SQLite only, with either day from the Parquet (mixed), with both from the
/// Parquet and after removing both SQLite files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_values_across_a_file_boundary_average_the_same_on_every_path() {
    let dir = TempDir::new("archive-binned-stats-cancel-files");
    // Local midnight between day 1 and day 2 (`OFFSET_MS`).
    let midnight = S + DAY_MS - OFFSET_MS;
    let clock = clock_at(S);
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", Some("kWh"), 1)])]);
    let writer = open_writer(dir.path(), config, clock.clone()).await;
    writer
        .append("g1", midnight - 1_000, &[Some(1e16)])
        .await
        .unwrap();
    writer.flush().await.unwrap();
    clock.advance_ms(DAY_MS);
    for (ptime, value) in [(midnight, -1e16), (midnight + 1_000, 1.0)] {
        writer.append("g1", ptime, &[Some(value)]).await.unwrap();
    }
    writer.close().await.unwrap();
    clock.advance_ms(DAY_MS);
    let names = tstore_names(dir.path());
    assert_eq!(names.len(), 2, "{names:?}");
    let keys = tag_keys(&["t1"]);
    let (from_ms, to_ms, bin_ms) = (
        midnight - MINUTE_MS,
        midnight + MINUTE_MS - 1,
        2 * MINUTE_MS,
    );

    let check = async |query: TsQuery, label: &str| {
        let stats = query
            .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        assert_eq!(stats.bins.len(), 1, "{label}");
        let s = stats.bins[0].tags[0].unwrap();
        assert_eq!((s.sum, s.count), (1.0, 3), "{label}");
        assert_eq!(s.avg, 1.0 / 3.0, "{label}");
        assert_eq!((s.min, s.max), (-1e16, 1e16), "{label}");
        assert_eq!(
            span_units(&stats.unit_spans),
            vec![vec![Some("kWh".to_string())]],
            "{label}"
        );
    };
    check(TsQuery::new(dir.path()), "置き場なし").await;
    check(with_archive(dir.path()), "書き出す前（置き場あり）").await;
    export(dir.path(), &names[1], 1).await;
    check(
        with_archive(dir.path()),
        "混在（1 日目 SQLite・2 日目 Parquet）",
    )
    .await;
    export(dir.path(), &names[0], 1).await;
    check(with_archive(dir.path()), "両方 Parquet（SQLite あり）").await;
    remove_tstore_file(dir.path(), &names[0]);
    check(with_archive(dir.path()), "1 日目の SQLite を消した後").await;
    remove_tstore_file(dir.path(), &names[1]);
    check(with_archive(dir.path()), "両方の SQLite を消した後").await;
}

/// The same across the boundary with only day 1 from the Parquet (the other
/// mixed order: day 1 Parquet, day 2 SQLite).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_values_across_a_file_boundary_day1_from_the_parquet() {
    let dir = TempDir::new("archive-binned-stats-cancel-files-day1");
    let midnight = S + DAY_MS - OFFSET_MS;
    let clock = clock_at(S);
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(dir.path(), config, clock.clone()).await;
    writer
        .append("g1", midnight - 1_000, &[Some(1e16)])
        .await
        .unwrap();
    writer.flush().await.unwrap();
    clock.advance_ms(DAY_MS);
    for (ptime, value) in [(midnight, -1e16), (midnight + 1_000, 1.0)] {
        writer.append("g1", ptime, &[Some(value)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir.path());
    assert_eq!(names.len(), 2, "{names:?}");
    let keys = tag_keys(&["t1"]);
    export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    let stats = with_archive(dir.path())
        .read_binned_stats(
            "g1",
            &keys,
            midnight - MINUTE_MS,
            midnight + MINUTE_MS - 1,
            2 * MINUTE_MS,
        )
        .await
        .unwrap();
    let s = stats.bins[0].tags[0].unwrap();
    assert_eq!((s.sum, s.count, s.avg), (1.0, 3, 1.0 / 3.0));
}

/// More rows than one page of the tstore row stream (10,000 rows at 1 s, read
/// 4,096 at a time): every row is added once, from SQLite with and without the
/// archive and from the Parquet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tstore_row_stream_reads_every_page() {
    let dir = TempDir::new("archive-binned-stats-pages");
    let clock = clock_at(S);
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer_with_large_buffer(dir.path(), config, clock.clone()).await;
    for i in 0..10_000_i64 {
        writer
            .append("g1", S + i * 1_000, &[Some(i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir.path());
    let keys = tag_keys(&["t1"]);
    let check = async |query: TsQuery, label: &str| {
        let stats = query
            .read_binned_stats("g1", &keys, S, S + 3 * HOUR_MS - 1, HOUR_MS)
            .await
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        let got: Vec<(i64, f64)> = stats
            .bins
            .iter()
            .map(|b| b.tags[0].map_or((0, 0.0), |s| (s.count, s.sum)))
            .collect();
        // Hours 0 and 1: 3,600 rows each; hour 2: rows 7,200..9,999.
        let sum = |a: i64, b: i64| (a..b).sum::<i64>() as f64;
        assert_eq!(
            got,
            vec![
                (3_600, sum(0, 3_600)),
                (3_600, sum(3_600, 7_200)),
                (2_800, sum(7_200, 10_000)),
            ],
            "{label}"
        );
    };
    check(TsQuery::new(dir.path()), "置き場なし").await;
    check(with_archive(dir.path()), "置き場あり").await;
    export(dir.path(), &names[0], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    check(with_archive(dir.path()), "Parquet").await;
}

async fn check_sum_only(
    query: &TsQuery,
    keys: &[String],
    (from_ms, to_ms, bin_ms): (i64, i64, i64),
) {
    let stats = query
        .read_binned_stats("g1", keys, from_ms, to_ms, bin_ms)
        .await
        .unwrap();
    assert_eq!(stats.bins[0].tags[0].unwrap().avg, 1.0 / 3.0);
}

/// Each tag's stored units in its spans' order (`unit_spans`).
fn span_units(spans: &[Vec<banto_tsquery::UnitSpan>]) -> Vec<Vec<Option<String>>> {
    spans
        .iter()
        .map(|tag| tag.iter().map(|span| span.unit.clone()).collect())
        .collect()
}

/// Day 1's t1 in MPa, day 2's in kPa (the change is at a file boundary, not
/// inside a bin): a read whose range has t1 values of both days is **not**
/// refused (#1306, owner decision 2026-12-07: a unit change is usually a
/// relabel) - one bin over both days or a bin per day, hour-aligned (the
/// aggregates for `read_binned_min_max`) or off the grid, `read_range` too,
/// from SQLite (with and without the archive) and from Parquet. The values
/// are as stored and t1's unit spans give MPa then kPa. A range of one day
/// has that day's unit only; t2 (no unit) has one `None` span.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_units_in_the_range_are_returned_as_unit_spans() {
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
    let mixed = vec![
        vec![None],
        vec![Some("MPa".to_string()), Some("kPa".to_string())],
    ];
    let end = S + DAY_MS + HOUR_MS - 1;

    for label in ["置き場なし", "tstore だけ", "2 段目"] {
        if label == "2 段目" {
            for name in &names {
                export(dir.path(), name, 1).await;
                remove_tstore_file(dir.path(), name);
            }
        }
        let query = if label == "置き場なし" {
            TsQuery::new(dir.path())
        } else {
            with_archive(dir.path())
        };
        for (from_ms, bin_ms) in [
            (S, 2 * DAY_MS),
            (S, DAY_MS),
            (S, HOUR_MS),
            (S + 1_234, HOUR_MS),
        ] {
            let what = format!("{label} {from_ms} {bin_ms}");
            let stats = query
                .read_binned_stats("g1", &keys, from_ms, end, bin_ms)
                .await
                .unwrap_or_else(|err| panic!("stats {what}: {err}"));
            assert_eq!(span_units(&stats.unit_spans), mixed, "stats {what}");
            // The values as stored (not converted): both days' 0..29 (the
            // off-grid start drops day 1's first value, 0).
            let (sum, count) = stats
                .bins
                .iter()
                .filter_map(|bin| bin.tags[1])
                .fold((0.0, 0), |(s, c), t| (s + t.sum, c + t.count));
            let want_count = if from_ms == S { 60 } else { 59 };
            assert_eq!((sum, count), (870.0, want_count), "stats {what}");
            let min_max = query
                .read_binned_min_max("g1", &keys, from_ms, end, bin_ms)
                .await
                .unwrap_or_else(|err| panic!("min_max {what}: {err}"));
            assert_eq!(span_units(&min_max.unit_spans), mixed, "min_max {what}");
        }
        let raw = query
            .read_range("g1", &keys, S, end, None)
            .await
            .unwrap_or_else(|err| panic!("raw {label}: {err}"));
        assert_eq!(raw.rows.len(), 60, "{label}");
        assert_eq!(span_units(&raw.unit_spans), mixed, "raw {label}");
        let t1 = &raw.unit_spans[1];
        assert_eq!(
            (t1[0].from_ms, t1[0].to_ms, t1[1].from_ms, t1[1].to_ms),
            (S, S + 29 * 60_000, S + DAY_MS, S + DAY_MS + 29 * 60_000),
            "raw {label}"
        );
        assert_eq!(
            (raw.unit_spans[0][0].from_ms, raw.unit_spans[0][0].to_ms),
            (S, S + DAY_MS + 29 * 60_000),
            "raw {label}"
        );

        // One day: its own unit.
        for (from_ms, to_ms, unit) in [
            (S, S + DAY_MS - 1, "MPa"),
            (S + DAY_MS, S + 2 * DAY_MS - 1, "kPa"),
        ] {
            let want = vec![vec![None], vec![Some(unit.to_string())]];
            let stats = query
                .read_binned_stats("g1", &keys, from_ms, to_ms, HOUR_MS)
                .await
                .unwrap();
            assert_eq!(span_units(&stats.unit_spans), want, "{label} stats {unit}");
            let first = stats.bins[0].tags[1].unwrap();
            assert_eq!((first.sum, first.count), (435.0, 30), "{label}");
            let min_max = query
                .read_binned_min_max("g1", &keys, from_ms, to_ms, HOUR_MS)
                .await
                .unwrap();
            assert_eq!(
                span_units(&min_max.unit_spans),
                want,
                "{label} min_max {unit}"
            );
            let raw = query
                .read_range("g1", &keys, from_ms, to_ms, None)
                .await
                .unwrap();
            assert_eq!(span_units(&raw.unit_spans), want, "{label} raw {unit}");
            assert_eq!(raw.rows.len(), 30, "{label}");
        }
        // t2 alone (no unit on either day) over both days.
        let t2 = query
            .read_binned_stats("g1", &tag_keys(&["t2"]), S, end, 2 * DAY_MS)
            .await
            .unwrap();
        assert_eq!(t2.bins[0].tags[0].unwrap().count, 60, "{label}");
        assert_eq!(span_units(&t2.unit_spans), vec![vec![None]], "{label}");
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
