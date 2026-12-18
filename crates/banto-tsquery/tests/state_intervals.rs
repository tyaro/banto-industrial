//! #1554 記録した状態の時間。実際の書き手と 2 段目の書き出しを通して確かめる。
mod common;

use banto_tarchive::PathDir;
use banto_tsquery::{StateIntervals, TsQuery, TsQueryError};
use banto_tstore::TagColumn;
use common::{archive::*, *};
use std::path::Path;

const S: i64 = DAY1_START_MS;

async fn write(dir: &Path, kind: &str, period: u32, rows: &[(i64, Option<f64>)]) {
    let column = TagColumn {
        data_type: kind.into(),
        ..tag("state", None, 0)
    };
    let config = store_config(vec![group("g1", period, vec![column])]);
    let writer = open_writer(dir, config, clock_at(S + rows[0].0)).await;
    for &(offset, value) in rows {
        writer.append("g1", S + offset, &[value]).await.unwrap();
    }
    writer.close().await.unwrap();
}

fn durations(result: &StateIntervals) -> Vec<(Option<i64>, i64)> {
    let mut time = result.from_ms;
    let mut out = Vec::new();
    for row in &result.intervals {
        assert_eq!(row.from_ms, time);
        assert!(row.duration_ms > 0);
        time += row.duration_ms;
        assert_eq!(row.to_ms, time);
        out.push((row.value, row.duration_ms));
    }
    assert_eq!(time, result.to_ms);
    assert_eq!(
        result.running_ms + result.stopped_ms + result.unknown_ms,
        result.to_ms - result.from_ms
    );
    out
}

#[tokio::test]
async fn rejects_zero_or_understated_max_period() {
    let tmp = TempDir::new("state-bad-period");
    let query = TsQuery::new(tmp.path());
    write(tmp.path(), "bit", 120_000, &[(0, Some(1.0))]).await;
    for bound in [0, 119_999] {
        assert!(matches!(
            query
                .read_state_intervals("g1", "state", S, S + 1, &[1], bound)
                .await,
            Err(TsQueryError::InvalidInput(_))
        ));
    }
}

#[tokio::test]
async fn long_period_carries_in_a_sample_over_ninety_seconds_before_start() {
    let tmp = TempDir::new("state-long-lookback");
    write(
        tmp.path(),
        "bit",
        120_000,
        &[(0, Some(1.0)), (120_000, Some(0.0))],
    )
    .await;
    let result = TsQuery::new(tmp.path())
        .read_state_intervals("g1", "state", S + 100_000, S + 130_000, &[1], 120_000)
        .await
        .unwrap();
    assert_eq!(durations(&result), [(Some(1), 20_000), (Some(0), 10_000)]);
}

#[tokio::test]
async fn long_period_jitter_needs_a_sample_over_ninety_seconds_after_end() {
    let tmp = TempDir::new("state-long-lookahead");
    // 240 秒周期の 1.5 倍未満。終了の 100 秒後の記録も見ないと末尾 10 秒が欠測になる。
    write(
        tmp.path(),
        "bit",
        240_000,
        &[(0, Some(1.0)), (350_000, Some(0.0))],
    )
    .await;
    let result = TsQuery::new(tmp.path())
        .read_state_intervals("g1", "state", S, S + 250_000, &[1], 240_000)
        .await
        .unwrap();
    assert_eq!(durations(&result), [(Some(1), 250_000)]);
}

#[tokio::test]
async fn jitter_null_exact_cutoff_and_final_sample() {
    let tmp = TempDir::new("state-time");
    write(
        tmp.path(),
        "i16",
        1000,
        &[
            (0, Some(1.0)),
            (1001, Some(1.0)),
            (2501, Some(0.0)),
            (3001, None),
            (3500, Some(2.0)),
        ],
    )
    .await;
    let query = TsQuery::new(tmp.path());
    let result = query
        .read_state_intervals("g1", "state", S + 500, S + 5150, &[2, 1, 2], 60_000)
        .await
        .unwrap();
    assert_eq!(
        durations(&result),
        [
            (Some(1), 1501),
            (None, 500),
            (Some(0), 500),
            (None, 499),
            (Some(2), 1000),
            (None, 650),
        ]
    );
    assert_eq!(
        (result.running_ms, result.stopped_ms, result.unknown_ms),
        (2501, 500, 1649)
    );
    assert_eq!(
        serde_json::to_value(&result).unwrap()["totals"],
        serde_json::json!([
            {"value":0,"durationMs":500},{"value":1,"durationMs":1501},{"value":2,"durationMs":1000}
        ])
    );
}

#[tokio::test]
async fn both_margins_keep_subwindows_consistent_and_ignore_irrelevant_old_types() {
    let tmp = TempDir::new("state-split");
    write(tmp.path(), "f32", 1000, &[(0, Some(1.0))]).await;
    write(
        tmp.path(),
        "bit",
        60_000,
        &[(10_000, Some(1.0)), (99_999, Some(0.0))],
    )
    .await;
    let query = TsQuery::new(tmp.path());
    for (a, b) in [(10_000, 99_999), (70_001, 85_000), (85_000, 99_999)] {
        let result = query
            .read_state_intervals("g1", "state", S + a, S + b, &[1], 60_000)
            .await
            .unwrap();
        assert_eq!(durations(&result), [(Some(1), b - a)]);
    }
    assert!(matches!(
        query
            .read_state_intervals("g1", "state", S, S + 1000, &[1], 60_000)
            .await,
        Err(TsQueryError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn overlap_winner_sets_period_and_overrides_even_with_null_across_tiers() {
    let tmp = TempDir::new("state-tiers");
    let dir = tmp.path();
    write(
        dir,
        "u16",
        1000,
        &[(0, Some(2.0)), (1000, Some(2.0)), (2000, Some(2.0))],
    )
    .await;
    write(
        dir,
        "bit",
        500,
        &[(1000, Some(1.0)), (2000, None), (2500, Some(0.0))],
    )
    .await;
    let query = TsQuery::new(dir).with_archive(PathDir::shared(dir));
    let expected = query
        .read_state_intervals("g1", "state", S, S + 4000, &[1], 60_000)
        .await
        .unwrap();
    assert_eq!(
        durations(&expected),
        [
            (Some(2), 1000),
            (Some(1), 500),
            (None, 1000),
            (Some(0), 500),
            (None, 1000)
        ]
    );
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2);
    for name in &names {
        export(dir, name, 1).await;
        remove_tstore_file(dir, name);
        assert_eq!(
            query
                .read_state_intervals("g1", "state", S, S + 4000, &[1], 60_000)
                .await
                .unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn single_parquet_stream_keeps_nulls_and_jitter() {
    let tmp = TempDir::new("state-parquet");
    let dir = tmp.path();
    let rows = [
        (0, Some(1.0)),
        (1001, Some(1.0)),
        (1500, None),
        (2500, Some(0.0)),
    ];
    write(dir, "bit", 1000, &rows).await;
    let name = &tstore_names(dir)[0];
    export(dir, name, 1).await;
    remove_tstore_file(dir, name);
    let result = TsQuery::new(dir)
        .with_archive(PathDir::shared(dir))
        .read_state_intervals("g1", "state", S, S + 3500, &[1], 60_000)
        .await
        .unwrap();
    assert_eq!(
        durations(&result),
        [(Some(1), 1500), (None, 1000), (Some(0), 1000)]
    );
}

#[tokio::test]
async fn a_missing_archive_does_not_revive_an_older_value() {
    let tmp = TempDir::new("state-gap");
    let dir = tmp.path();
    write(dir, "bit", 1000, &[(0, Some(1.0)), (1000, Some(1.0))]).await;
    write(dir, "i16", 1000, &[(500, Some(0.0)), (1000, Some(0.0))]).await;
    make_missing(dir, &tstore_names(dir)[1]).await;
    let result = TsQuery::new(dir)
        .with_archive(PathDir::shared(dir))
        .read_state_intervals("g1", "state", S, S + 3000, &[1], 60_000)
        .await
        .unwrap();
    assert_eq!(durations(&result), [(Some(1), 500), (None, 2500)]);
}

#[tokio::test]
async fn rejects_inexact_states_and_bad_ranges_but_reports_unrecorded_time() {
    let tmp = TempDir::new("state-invalid");
    let query = TsQuery::new(tmp.path());
    let empty = query
        .read_state_intervals("g1", "state", S, S + 31 * DAY_MS, &[], 60_000)
        .await
        .unwrap();
    assert_eq!(durations(&empty), [(None, 31 * DAY_MS)]);
    write(
        tmp.path(),
        "i64",
        1000,
        &[(0, Some(0.5)), (1000, Some(9_007_199_254_740_992.0))],
    )
    .await;
    for (a, b) in [
        (S, S + 1000),
        (S + 1000, S + 2000),
        (S, S),
        (S, S + 31 * DAY_MS + 1),
        (i64::MIN, i64::MAX),
    ] {
        assert!(matches!(
            query
                .read_state_intervals("g1", "state", a, b, &[], 60_000)
                .await,
            Err(TsQueryError::InvalidInput(_))
        ));
    }
}

#[tokio::test]
async fn a_day_at_100_ms_streams_beyond_the_raw_limit_and_caps_the_output() {
    let tmp = TempDir::new("state-day");
    let columns = ["steady", "toggle"].map(|key| TagColumn {
        data_type: "bit".into(),
        ..tag(key, None, 0)
    });
    let config = store_config(vec![group("g1", 100, columns.to_vec())]);
    let writer = open_writer_with_large_buffer(tmp.path(), config, clock_at(S)).await;
    for n in 0..DAY_MS / 100 {
        writer
            .append(
                "g1",
                S + n * 100 + n % 2,
                &[Some(1.0), Some((n % 2) as f64)],
            )
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let query = TsQuery::new(tmp.path());
    let result = query
        .read_state_intervals("g1", "steady", S, S + DAY_MS, &[1], 60_000)
        .await
        .unwrap();
    assert_eq!(durations(&result), [(Some(1), DAY_MS)]);
    assert!(matches!(
        query
            .read_state_intervals("g1", "toggle", S, S + DAY_MS, &[1], 60_000)
            .await,
        Err(TsQueryError::InvalidInput(_))
    ));
}
