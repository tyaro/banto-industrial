//! A broken Parquet footer at a day boundary (#1306, before ⑤b): only the
//! reads that meet the broken day are a [`TsQueryError::Archive`] error; the
//! next day's reads - trend decimation (aggregates, passthrough), interval
//! stats, raw rows - read the same as before. The periods floor the bin width
//! only from sources whose span of the group meets the range, the same with
//! the SQLite files, after the export and after they are removed (the
//! neighbouring day's longer period no longer widens the next day's
//! passthrough).

mod common;

use std::path::Path;

use banto_tarchive::PathDir;
use banto_tsquery::{BinnedStats, DecimatedRange, RawRange, TsQuery, TsQueryError};
use common::archive::*;
use common::*;

const HOUR_MS: i64 = 3_600_000;
/// Local midnight (`OFFSET_MS` = +09:00) between day 1 and day 2.
const M: i64 = DAY1_START_MS + 15 * HOUR_MS;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

/// Day 1 (period 10 s): `M - 2h ..= M - 10 s`; day 2 (period 1 s, a new
/// config): `M ..= M + 2h - 1 s`. Returns the file names (day 1 first).
async fn write_boundary(dir: &Path) -> Vec<String> {
    let value = |i: i64| ((i * 37) % 101) as f64 - 50.0;
    let day1 = store_config(vec![group("g1", 10_000, vec![tag("t1", Some("℃"), 1)])]);
    let writer = open_writer_with_large_buffer(dir, day1, clock_at(M - 2 * HOUR_MS)).await;
    for i in 0..720 {
        writer
            .append("g1", M - 2 * HOUR_MS + i * 10_000, &[Some(value(i))])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let day2 = store_config(vec![group("g1", 1_000, vec![tag("t1", Some("℃"), 1)])]);
    let writer = open_writer_with_large_buffer(dir, day2, clock_at(M)).await;
    for i in 0..7_200 {
        writer
            .append("g1", M + i * 1_000, &[Some(1_000.0 + value(i))])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2, "{names:?}");
    names
}

#[derive(Debug, PartialEq)]
struct Reads {
    decimated: Vec<DecimatedRange>,
    stats: Vec<BinnedStats>,
    raw: Vec<RawRange>,
}

/// `(from_ms, to_ms, target_bins)` of the trend reads of day 2 only.
const DAY2_DECIMATED: [(i64, i64, usize); 3] = [
    (M, M + 2 * HOUR_MS - 1, 100), // 2 分の幅（1 分の集計）
    (M, M + DAY_MS - 1, 24),       // 1 時間の集計（日報と同じ 0:00〜翌 0:00 - 1）
    (M + 60_000, M + 70_000, 100), // 素通し（1 日目の 10 秒に広げない）
];
/// `(from_ms, to_ms, bin_ms)` of the interval / daily-report reads of day 2.
const DAY2_STATS: [(i64, i64, i64); 3] = [
    (M, M + DAY_MS - 1, HOUR_MS),
    (M, M + 2 * HOUR_MS - 1, 60_000),
    (M - 1, M + HOUR_MS, 1_000), // 1 日目の最後の行（M - 10 s）より後から
];
/// `(from_ms, to_ms)` of the raw reads of day 2.
const DAY2_RAW: [(i64, i64); 2] = [(M, M + DAY_MS - 1), (M - 9_999, M + 5_000)];

async fn read_day2(query: &TsQuery) -> Result<Reads, TsQueryError> {
    let keys = tag_keys(&["t1"]);
    let mut reads = Reads {
        decimated: Vec::new(),
        stats: Vec::new(),
        raw: Vec::new(),
    };
    for (from_ms, to_ms, target_bins) in DAY2_DECIMATED {
        reads.decimated.push(
            query
                .read_decimated("g1", &keys, from_ms, to_ms, target_bins)
                .await?,
        );
    }
    for (from_ms, to_ms, bin_ms) in DAY2_STATS {
        reads.stats.push(
            query
                .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
                .await?,
        );
    }
    for (from_ms, to_ms) in DAY2_RAW {
        reads
            .raw
            .push(query.read_range("g1", &keys, from_ms, to_ms, None).await?);
    }
    Ok(reads)
}

/// Every kind of read over `[from_ms, to_ms]`: each must be an Archive error.
async fn assert_all_archive_errors(query: &TsQuery, from_ms: i64, to_ms: i64, label: &str) {
    let keys = tag_keys(&["t1"]);
    let is_archive = |err: TsQueryError| matches!(err, TsQueryError::Archive { .. });
    let err = query
        .read_decimated("g1", &keys, from_ms, to_ms, 50)
        .await
        .unwrap_err();
    assert!(is_archive(err), "{label}: 間引き");
    let err = query
        .read_binned_stats("g1", &keys, from_ms, to_ms, HOUR_MS)
        .await
        .unwrap_err();
    assert!(is_archive(err), "{label}: 統計");
    let err = query
        .read_range("g1", &keys, from_ms, to_ms, None)
        .await
        .unwrap_err();
    assert!(is_archive(err), "{label}: 生の値");
}

/// Break the Parquet footer (its length and magic, the last 8 bytes) at the
/// same size, so the marker still accepts the file.
fn break_footer(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let len = bytes.len();
    bytes[len - 8..].fill(0);
    std::fs::write(path, &bytes).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_footer_fails_only_the_reads_that_meet_its_day() {
    let dir = TempDir::new("archive-footer");
    let names = write_boundary(dir.path()).await;
    let baseline = read_day2(&with_archive(dir.path())).await.unwrap();

    // The baseline exercises what it claims to.
    let passthrough = &baseline.decimated[2];
    assert_eq!(passthrough.bin_ms, 1_000, "2 日目の周期だけで下げ止める");
    assert_eq!(passthrough.bins.len(), 11, "1 秒ごとの生の行");
    assert_eq!(baseline.decimated[1].bin_ms, HOUR_MS);
    assert_eq!(baseline.decimated[0].bin_ms, 120_000);
    let first_hour = baseline.stats[0].bins[0].tags[0].unwrap();
    assert_eq!(first_hour.count, 3_600, "翌 0:00 ちょうどの行から");
    assert_eq!(baseline.raw[0].rows.len(), 7_200);
    assert_eq!(baseline.raw[1].rows[0].ptime_ms, M, "1 日目の行は入らない");
    // Without the archive the same rule (the day-1 file does not floor it).
    let plain = read_day2(&TsQuery::new(dir.path())).await.unwrap();
    assert_eq!(
        plain.decimated[2], baseline.decimated[2],
        "置き場なしの素通し"
    );
    assert_eq!(plain.stats, baseline.stats);
    assert_eq!(plain.raw, baseline.raw);

    let day1 = export(dir.path(), &names[0], 1).await;
    export(dir.path(), &names[1], 1).await;
    assert_eq!(
        read_day2(&with_archive(dir.path())).await.unwrap(),
        baseline,
        "SQLite あり（2 段目から読む）"
    );
    remove_tstore_file(dir.path(), &names[0]);
    remove_tstore_file(dir.path(), &names[1]);
    let query = with_archive(dir.path());
    assert_eq!(
        read_day2(&query).await.unwrap(),
        baseline,
        "両方の SQLite を消した後"
    );
    // Day 1 reads before the footer is broken.
    query
        .read_binned_stats("g1", &tag_keys(&["t1"]), M - DAY_MS, M - 1, HOUR_MS)
        .await
        .unwrap();

    break_footer(&raw_entry_path(dir.path(), &day1));
    assert_eq!(
        read_day2(&query).await.unwrap(),
        baseline,
        "1 日目のフッターが壊れても 2 日目は同じ"
    );
    assert_all_archive_errors(&query, M - DAY_MS, M - 1, "1 日目（0:00〜翌 0:00 - 1）").await;
    assert_all_archive_errors(&query, M - HOUR_MS, M + HOUR_MS, "両方の日にまたがる").await;
    assert_all_archive_errors(&query, M - 10_000, M + HOUR_MS, "1 日目の最後の行から").await;
}

/// A fixed offset of +05:30 (not a whole hour). Local midnight `L` is 18:30Z,
/// so flooring `L` to the aggregate's UTC hour grid lands 30 minutes before
/// it - inside the previous local day's last 30 minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_minute_offset_day_boundary_reads_the_previous_day_only_on_the_hour_grid() {
    const OFFSET_530_MS: i64 = 5 * HOUR_MS + 1_800_000;
    // Local midnight (+05:30) between day 1 and day 2: 18:30Z.
    const L: i64 = DAY1_START_MS - OFFSET_530_MS;
    let clock =
        |now_ms: i64| std::sync::Arc::new(banto_tstore::ManualClock::new(now_ms, OFFSET_530_MS));

    let dir = TempDir::new("archive-footer-530");
    let day1 = store_config(vec![group("g1", 10_000, vec![tag("t1", Some("℃"), 1)])]);
    let writer = open_writer_with_large_buffer(dir.path(), day1, clock(L - 2 * HOUR_MS)).await;
    for i in 0..720 {
        writer
            .append("g1", L - 2 * HOUR_MS + i * 10_000, &[Some(i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let day2 = store_config(vec![group("g1", 1_000, vec![tag("t1", Some("℃"), 1)])]);
    let writer = open_writer_with_large_buffer(dir.path(), day2, clock(L)).await;
    for i in 0..7_200 {
        writer
            .append("g1", L + i * 1_000, &[Some(1_000.0 + i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir.path());
    assert_eq!(names.len(), 2, "{names:?}");

    let day1_manifest = export(dir.path(), &names[0], 1).await;
    export(dir.path(), &names[1], 1).await;
    remove_tstore_file(dir.path(), &names[0]);
    remove_tstore_file(dir.path(), &names[1]);
    let query = with_archive(dir.path());
    let keys = tag_keys(&["t1"]);
    // 1 分の格子に収まる要求（2 時間・100 区間 = 2 分の幅）: L は分にそろう。
    let minute_to = L + 2 * HOUR_MS - 1;
    let before = query
        .read_decimated("g1", &keys, L, minute_to, 100)
        .await
        .unwrap();
    assert_eq!(before.bin_ms, 120_000);

    break_footer(&raw_entry_path(dir.path(), &day1_manifest));

    // 1 分の格子: 始まりは L のまま、前の日の元は範囲に掛からず読める。
    assert_eq!(
        query
            .read_decimated("g1", &keys, L, minute_to, 100)
            .await
            .unwrap(),
        before
    );
    // 1 時間の格子（1 日・24 区間 = 1 時間の幅）: 始まりが UTC の 1 時間へ切り下がり
    // L - 30 分になるので、前の日の最後の 30 分に掛かり、壊れた元は誤りになる。
    // 今の約束として固定する（丸めた後の実際の読みの窓で切り分ける）。
    let err = query
        .read_decimated("g1", &keys, L, L + DAY_MS - 1, 24)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
}
