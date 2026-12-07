//! Cross-file behavior: daily-rotation concatenation (both `read_range` and
//! `read_decimated`), config-change rotations leaving a `tag_key` absent
//! from one side turning into a per-file gap ("ファイル跨ぎは tag_key
//! マッチ"), and a bin that straddles a same-day rotation boundary merging
//! both files' contributions.

mod common;

use banto_tsquery::{BinValue, TsQuery};
use common::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_range_concatenates_across_a_local_midnight_rotation() {
    let dir = TempDir::new("multi-midnight-raw");
    let clock = clock_at(DAY1_START_MS);
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(dir.path(), config, clock.clone()).await;

    writer
        .append("g1", DAY1_START_MS, &[Some(1.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();

    clock.advance_ms(86_400_000);
    writer
        .append("g1", DAY1_START_MS + 86_400_000, &[Some(2.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();

    let query = TsQuery::new(dir.path());
    let result = query
        .read_range(
            "g1",
            &tag_keys(&["t1"]),
            DAY1_START_MS,
            DAY1_START_MS + 86_400_000,
            None,
        )
        .await
        .unwrap();

    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.rows[0].values, vec![Some(1.0)]);
    assert_eq!(result.rows[1].values, vec![Some(2.0)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_decimated_concatenates_across_a_local_midnight_rotation() {
    let dir = TempDir::new("multi-midnight-dec");
    let clock = clock_at(DAY1_START_MS);
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(dir.path(), config, clock.clone()).await;

    writer
        .append("g1", DAY1_START_MS, &[Some(1.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();

    clock.advance_ms(86_400_000);
    writer
        .append("g1", DAY1_START_MS + 86_400_000, &[Some(2.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();

    let query = TsQuery::new(dir.path());
    let result = query
        .read_decimated(
            "g1",
            &tag_keys(&["t1"]),
            DAY1_START_MS,
            DAY1_START_MS + 86_400_000,
            2,
        )
        .await
        .unwrap();

    assert_eq!(result.bins.len(), 2);
    assert_eq!(
        result.bins[0].tags[0],
        BinValue::Range { min: 1.0, max: 1.0 },
        "day 1's file must land in the first bin"
    );
    assert_eq!(
        result.bins[1].tags[0],
        BinValue::Range { min: 2.0, max: 2.0 },
        "day 2's file must land in the second bin"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tag_added_after_a_config_change_rotation_is_a_gap_in_the_older_files_window() {
    let dir = TempDir::new("multi-config-add-tag");
    let clock = clock_at(DAY1_START_MS);

    let writer1 = open_writer(
        dir.path(),
        store_config(vec![group(
            "g1",
            1_000,
            vec![tag("t1", None, 1), tag("t2", None, 1)],
        )]),
        clock.clone(),
    )
    .await;
    for (offset, v) in [(0i64, 0.0), (1_000, 1.0), (2_000, 2.0)] {
        writer1
            .append("g1", DAY1_START_MS + offset, &[Some(v), Some(v)])
            .await
            .unwrap();
    }
    writer1.close().await.unwrap();

    // Same day, different config (t3 added) - forces rotation to the next
    // `-NNN` sequence file rather than reusing seq 1.
    let writer2 = open_writer(
        dir.path(),
        store_config(vec![group(
            "g1",
            1_000,
            vec![tag("t1", None, 1), tag("t2", None, 1), tag("t3", None, 1)],
        )]),
        clock,
    )
    .await;
    for (offset, v) in [(3_000i64, 3.0), (4_000, 4.0), (5_000, 5.0)] {
        writer2
            .append(
                "g1",
                DAY1_START_MS + offset,
                &[Some(v), Some(v), Some(v * 10.0)],
            )
            .await
            .unwrap();
    }
    writer2.close().await.unwrap();

    let query = TsQuery::new(dir.path());
    let result = query
        .read_decimated(
            "g1",
            &tag_keys(&["t1", "t2", "t3"]),
            DAY1_START_MS,
            DAY1_START_MS + 5_000,
            5,
        )
        .await
        .unwrap();

    assert_eq!(result.bin_ms, 1_001);
    assert_eq!(result.bins.len(), 5);

    // Bins 0-1 (offsets 0..3000) come only from writer1's file, which never
    // had t3 - t3 must be a gap there, not a missing/omitted bin.
    assert_eq!(result.bins[0].tags[2], BinValue::Gap);
    assert_eq!(result.bins[1].tags[2], BinValue::Gap);
    // t1/t2 existed in both files and must have data throughout.
    assert!(matches!(result.bins[0].tags[0], BinValue::Range { .. }));
    assert!(matches!(result.bins[1].tags[0], BinValue::Range { .. }));

    // Bins 2-4 (offsets 3000..5000) come only from writer2's file, where t3
    // exists.
    for i in 2..5 {
        assert!(
            matches!(result.bins[i].tags[2], BinValue::Range { .. }),
            "bin {i} should have t3 data, got {:?}",
            result.bins[i].tags[2]
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tag_removed_after_a_config_change_rotation_is_a_gap_in_the_newer_files_window() {
    let dir = TempDir::new("multi-config-remove-tag");
    let clock = clock_at(DAY1_START_MS);

    let writer1 = open_writer(
        dir.path(),
        store_config(vec![group(
            "g1",
            1_000,
            vec![tag("t1", None, 1), tag("t2", None, 1)],
        )]),
        clock.clone(),
    )
    .await;
    for (offset, v) in [(0i64, 0.0), (1_000, 1.0), (2_000, 2.0)] {
        writer1
            .append("g1", DAY1_START_MS + offset, &[Some(v), Some(v)])
            .await
            .unwrap();
    }
    writer1.close().await.unwrap();

    // t2 removed - same day, forces rotation.
    let writer2 = open_writer(
        dir.path(),
        store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]),
        clock,
    )
    .await;
    for (offset, v) in [(3_000i64, 3.0), (4_000, 4.0), (5_000, 5.0)] {
        writer2
            .append("g1", DAY1_START_MS + offset, &[Some(v)])
            .await
            .unwrap();
    }
    writer2.close().await.unwrap();

    let query = TsQuery::new(dir.path());
    let result = query
        .read_decimated(
            "g1",
            &tag_keys(&["t1", "t2"]),
            DAY1_START_MS,
            DAY1_START_MS + 5_000,
            5,
        )
        .await
        .unwrap();

    assert_eq!(result.bins.len(), 5);
    // writer1's window: t2 present.
    assert!(matches!(result.bins[0].tags[1], BinValue::Range { .. }));
    assert!(matches!(result.bins[1].tags[1], BinValue::Range { .. }));
    // writer2's window: t2 gone -> gap, not an omitted bin.
    for i in 2..5 {
        assert_eq!(
            result.bins[i].tags[1],
            BinValue::Gap,
            "bin {i} should be a gap for the removed tag"
        );
        assert!(matches!(result.bins[i].tags[0], BinValue::Range { .. }));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_bin_straddling_a_same_day_rotation_boundary_merges_both_files() {
    let dir = TempDir::new("multi-straddle");
    let clock = clock_at(DAY1_START_MS);

    let writer1 = open_writer(
        dir.path(),
        store_config(vec![group("g1", 100, vec![tag("t1", None, 1)])]),
        clock.clone(),
    )
    .await;
    for i in 0..10i64 {
        let offset = i * 100;
        writer1
            .append("g1", DAY1_START_MS + offset, &[Some(offset as f64 / 100.0)])
            .await
            .unwrap();
    }
    writer1.close().await.unwrap();

    // Different config (extra unused-here tag) forces a same-day rotation;
    // both files share period_ms=100 so the group's clamp floor is
    // unaffected.
    let writer2 = open_writer(
        dir.path(),
        store_config(vec![group(
            "g1",
            100,
            vec![tag("t1", None, 1), tag("t_extra", None, 1)],
        )]),
        clock,
    )
    .await;
    for i in 10..20i64 {
        let offset = i * 100;
        writer2
            .append(
                "g1",
                DAY1_START_MS + offset,
                &[Some(offset as f64 / 100.0), None],
            )
            .await
            .unwrap();
    }
    writer2.close().await.unwrap();

    let query = TsQuery::new(dir.path());
    // target_bins=1 over [0, 1900] -> a single bin wide enough to contain
    // every row from both files.
    let result = query
        .read_decimated(
            "g1",
            &tag_keys(&["t1"]),
            DAY1_START_MS,
            DAY1_START_MS + 1_900,
            1,
        )
        .await
        .unwrap();

    assert_eq!(result.bins.len(), 1);
    assert_eq!(
        result.bins[0].tags[0],
        BinValue::Range {
            min: 0.0,
            max: 19.0
        },
        "the envelope must merge contributions from both the pre- and \
         post-rotation files, not just the last one queried"
    );
}

// ---- 置き場なしの read_range の単位の区間（#1306 のオーナーのレビュー 2026-12-07） ----
//
// ファイルの順に連結した行は、時計の補正や連番のファイルの重なりで時刻が戻ったり重なったり
// する。どの場合も、返したすべての値の時刻が、その値の単位の区間に入ること。

/// `DAY1_START_MS + i` seconds.
fn ts(i: i64) -> i64 {
    DAY1_START_MS + i * 1_000
}

/// 1 つ目のファイル（t1 の単位 `first_unit`、`first` の秒）と、構成を変えて切り替えた 2 つ目の
/// ファイル（t1 の単位 `second_unit`、t2 を足す、`second` の秒）。t1 の値は 1 つ目が秒、2 つ目が
/// 100 + 秒（値でどちらのファイルか分かる）。
async fn write_two_files(
    dir: &std::path::Path,
    (first_unit, first): (&str, &[i64]),
    (second_unit, second): (&str, &[i64]),
) {
    let config = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", Some(first_unit), 1)],
    )]);
    let writer = open_writer(dir, config, clock_at(DAY1_START_MS)).await;
    for &i in first {
        writer.append("g1", ts(i), &[Some(i as f64)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let config = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", Some(second_unit), 1), tag("t2", None, 1)],
    )]);
    let writer = open_writer(dir, config, clock_at(DAY1_START_MS + 60_000)).await;
    for &i in second {
        writer
            .append("g1", ts(i), &[Some(100.0 + i as f64), Some(1.0)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
}

/// 返した t1 の値すべてについて、その値のファイルの単位（値 < 100 なら `first_unit`）の区間に
/// 時刻が入ること。区間は昇順。返した値の数を返す。
fn assert_every_value_in_its_unit_span(
    result: &banto_tsquery::RawRange,
    first_unit: &str,
    second_unit: &str,
) -> usize {
    let spans = &result.unit_spans[0];
    assert!(
        spans.windows(2).all(|w| w[0].from_ms <= w[1].from_ms),
        "{spans:?}"
    );
    let mut checked = 0;
    for row in &result.rows {
        let Some(value) = row.values[0] else { continue };
        let unit = if value < 100.0 {
            first_unit
        } else {
            second_unit
        };
        assert!(
            spans.iter().any(|s| s.unit.as_deref() == Some(unit)
                && s.from_ms <= row.ptime_ms
                && row.ptime_ms <= s.to_ms),
            "{} ({value}, {unit}) が区間の外: {spans:?}",
            row.ptime_ms
        );
        checked += 1;
    }
    checked
}

async fn read_t1(dir: &std::path::Path) -> banto_tsquery::RawRange {
    TsQuery::new(dir)
        .read_range("g1", &tag_keys(&["t1"]), ts(0), ts(59), None)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_range_unit_spans_cover_rows_whose_time_goes_back_across_files() {
    let dir = TempDir::new("multi-units-reverse");
    // 先のファイルが 20、次が 10（同じ単位）: 区間が [20,20] のままにならない。
    write_two_files(dir.path(), ("MPa", &[20]), ("MPa", &[10])).await;
    let result = read_t1(dir.path()).await;
    assert_eq!(
        assert_every_value_in_its_unit_span(&result, "MPa", "MPa"),
        2
    );
    assert_eq!(result.unit_spans[0].len(), 1, "{:?}", result.unit_spans);
    assert_eq!(
        (
            result.unit_spans[0][0].from_ms,
            result.unit_spans[0][0].to_ms
        ),
        (ts(10), ts(20))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_range_unit_spans_cover_rows_at_the_same_time_in_two_files() {
    let dir = TempDir::new("multi-units-same-time");
    write_two_files(dir.path(), ("MPa", &[0, 1, 2, 3]), ("MPa", &[2, 3, 4])).await;
    let result = read_t1(dir.path()).await;
    // 置き場なしは連結（重なった時刻は両方の行を返す）。
    assert_eq!(
        assert_every_value_in_its_unit_span(&result, "MPa", "MPa"),
        7
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_range_unit_spans_cover_overlapping_rows_of_different_units() {
    let dir = TempDir::new("multi-units-mixed-overlap");
    // 重なり（2・3）と逆順（次のファイルの 1）の中で単位が違う。
    write_two_files(dir.path(), ("MPa", &[0, 2, 3, 5]), ("kPa", &[1, 2, 3, 4])).await;
    let result = read_t1(dir.path()).await;
    assert_eq!(
        assert_every_value_in_its_unit_span(&result, "MPa", "kPa"),
        8
    );
}
