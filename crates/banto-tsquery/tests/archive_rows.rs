//! [`TsQuery::read_rows`]（#1232 段 2a）: 任意の行の区間で 1 時間の集計を合わせ、積算を行の境で
//! 続ける口。締める前（SQLite だけ）・締めた後・SQLite を消した後で同じ行の値になること、夏時間の
//! 23・25 時間の行、リングカウンタの一周・行の境・欠測をまたぐ増分・さかのぼる上限、率の積算、
//! bool の 1 だった時間、読めない元、記録なし・一部欠け、正時でない区間、重なる元、グループを
//! またぐ重なり（#1437）。

mod common;

use std::path::Path;

use banto_tarchive::{ArtifactKind, PathDir};
use banto_tsquery::{
    Integration, RowRange, RowTag, TagRows, TsQuery, TsQueryError, DEFAULT_MAX_RAW_ROWS,
};
use banto_tstore::TagColumn;
use common::archive::*;
use common::*;

const H: i64 = 3_600_000;
const MIN: i64 = 60_000;
/// 帳票の上限と同じ 31 日。
const LOOKBACK_MS: i64 = 31 * DAY_MS;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

fn plain(key: &str) -> RowTag {
    RowTag {
        tag_key: key.to_string(),
        integration: Integration::None,
    }
}

fn ring(key: &str, ring_size: f64) -> RowTag {
    RowTag {
        tag_key: key.to_string(),
        integration: Integration::RingCounter { ring_size },
    }
}

fn row(start_ms: i64, end_ms: i64) -> RowRange {
    RowRange { start_ms, end_ms }
}

fn hours(start_ms: i64, n: i64) -> Vec<RowRange> {
    (0..n)
        .map(|i| row(start_ms + i * H, start_ms + (i + 1) * H))
        .collect()
}

fn bit(key: &str) -> TagColumn {
    TagColumn {
        data_type: "bit".to_string(),
        ..tag(key, None, 0)
    }
}

async fn read(
    dir: &Path,
    groups: &[&str],
    tags: &[RowTag],
    rows: &[RowRange],
    lookback_ms: i64,
) -> Result<Vec<TagRows>, TsQueryError> {
    let groups: Vec<String> = groups.iter().map(|g| g.to_string()).collect();
    with_archive(dir)
        .read_rows(&groups, tags, rows, lookback_ms)
        .await
}

/// 締める前（SQLite だけ）・全部を書き出した後・SQLite を消した後で同じ値になることを確かめ、
/// その値を返す。
async fn three_ways(
    dir: &Path,
    groups: &[&str],
    tags: &[RowTag],
    rows: &[RowRange],
    lookback_ms: i64,
) -> Vec<TagRows> {
    let names = tstore_names(dir);
    let before = read(dir, groups, tags, rows, lookback_ms).await.unwrap();
    for name in &names {
        export(dir, name, 1).await;
    }
    let exported = read(dir, groups, tags, rows, lookback_ms).await.unwrap();
    assert_eq!(before, exported, "締めた後");
    for name in &names {
        remove_tstore_file(dir, name);
    }
    let removed = read(dir, groups, tags, rows, lookback_ms).await.unwrap();
    assert_eq!(before, removed, "SQLite を消した後");
    before
}

/// 件数・最小・最大・和が、生の値からの区間の統計（`read_binned_stats`）と同じ。記録なしの行は
/// `None`、一部欠けの行は有効な時間が行の長さより短い。行の間が空いていてもよい。
#[tokio::test]
async fn rows_match_the_binned_stats_before_and_after_closing() {
    let tmp = TempDir::new("rows-basic");
    write_hours(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let mut rows = hours(S, 3);
    rows.extend(hours(S + DAY_MS, 2));
    let tags = [plain("t1"), plain("t2")];

    let stats = TsQuery::new(tmp.path())
        .read_binned_stats("g1", &tag_keys(&["t1", "t2"]), S, S + 3 * H - 1, H)
        .await
        .unwrap();
    let got = three_ways(tmp.path(), &["g1"], &tags, &rows, 0).await;
    assert_eq!(got.len(), 2);
    for (t, tag_rows) in got.iter().enumerate() {
        assert_eq!(tag_rows.rows.len(), 5);
        for (h, bin) in stats.bins.iter().enumerate() {
            let value = &tag_rows.rows[h];
            match (bin.tags[t], &value.rolled) {
                (None, None) => {}
                (Some(stat), Some(rolled)) => {
                    assert_eq!(rolled.count as i64, stat.count);
                    assert_eq!(rolled.min, stat.min);
                    assert_eq!(rolled.max, stat.max);
                    let sum = rolled.mean * rolled.count as f64;
                    assert!((sum - stat.sum).abs() < 1e-9, "{sum} {}", stat.sum);
                }
                other => panic!("タグ {t} の {h} 時: {other:?}"),
            }
        }
        assert!(!tag_rows.prev_not_found);
        assert!(tag_rows.unreadable.is_empty());
    }
    let t1 = &got[0];
    assert_eq!(t1.rows[0].rolled.as_ref().unwrap().count, 360);
    assert_eq!(t1.rows[0].valid_ms(), H);
    assert_eq!(t1.rows[3].rolled.as_ref().unwrap().count, 360);
    assert_eq!(t1.unit_spans.len(), 1);
    assert_eq!(t1.unit_spans[0].unit.as_deref(), Some("MPa"));
    let t2 = &got[1];
    // 2 時間目は記録なし、1 時間目は 7 件に 1 件が欠けた一部欠け。
    assert_eq!(t2.rows[1].rolled, None);
    assert_eq!(t2.rows[1].valid_ms(), 0);
    let partial = t2.rows[0].valid_ms();
    assert!(0 < partial && partial < t2.rows[0].length_ms(), "{partial}");
}

/// 2026 年の `America/New_York` の夏時間の日（3 月 8 日は 23 時間、11 月 1 日は 25 時間）を、
/// ローカルの 0 時を個別に UTC にした行で読む。件数・和は前後の行に漏れない。
#[tokio::test]
async fn daylight_saving_days_keep_their_23_and_25_hours() {
    // ローカルの 0 時（UTC）と、その日の長さ。
    for (midnight, day_hours) in [(1_772_946_000_000_i64, 23_i64), (1_793_505_600_000, 25)] {
        let tmp = TempDir::new("rows-dst");
        let config = store_config(vec![group("g1", 60_000, vec![tag("c", None, 0)])]);
        let writer = open_writer(tmp.path(), config, clock_at(midnight)).await;
        let first = midnight - 2 * H;
        let last = midnight + (day_hours + 2) * H;
        let mut p = first;
        while p < last {
            writer.append("g1", p, &[Some(1.0)]).await.unwrap();
            p += MIN;
        }
        writer.close().await.unwrap();
        let rows = [
            row(first, midnight),
            row(midnight, midnight + day_hours * H),
            row(midnight + day_hours * H, last),
        ];
        let got = three_ways(tmp.path(), &["g1"], &[plain("c")], &rows, 0).await;
        let counts: Vec<u64> = got[0]
            .rows
            .iter()
            .map(|r| r.rolled.as_ref().unwrap().count)
            .collect();
        assert_eq!(counts, [120, day_hours as u64 * 60, 120], "{day_hours}");
        let day = &got[0].rows[1];
        assert_eq!(day.length_ms(), day_hours * H);
        assert_eq!(day.valid_ms(), day_hours * H);
        assert_eq!(day.rolled.as_ref().unwrap().mean, 1.0);
    }
}

/// リングカウンタ（一周 1000、周期 1 分）: 前の日の値から続け、時間の中で一周し、行の境ちょうどの
/// 増分は後ろの行に、欠測をまたぐ増分は戻った行に 1 度だけ載る。
#[tokio::test]
async fn a_ring_counter_continues_across_rows_wraps_and_gaps() {
    let tmp = TempDir::new("rows-ring");
    const B: i64 = DAY1_START_MS;
    let config = store_config(vec![group("g1", 60_000, vec![tag("c", None, 0)])]);
    let writer = open_writer(tmp.path(), config, clock_at(B)).await;
    // 最初の行より 5 時間前の値（さかのぼる上限の中）。
    writer
        .append("g1", B - 5 * H, &[Some(890.0)])
        .await
        .unwrap();
    // 0 時台: 900, 902, … と 2 ずつ増え、998 の次に 0 へ一周する（i = 0..90 は 1 時 29 分まで）。
    for i in 0..90 {
        let v = ((900 + 2 * i) % 1000) as f64;
        writer.append("g1", B + i * MIN, &[Some(v)]).await.unwrap();
    }
    // 1 時 30 分〜3 時 10 分は欠測。3 時 10 分から 500 で戻り、1 ずつ増える。
    for i in 0..20 {
        let v = 500.0 + i as f64;
        writer
            .append("g1", B + 3 * H + 10 * MIN + i * MIN, &[Some(v)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();

    let rows = hours(B, 4);
    let got = three_ways(
        tmp.path(),
        &["g1"],
        &[ring("c", 1000.0)],
        &rows,
        LOOKBACK_MS,
    )
    .await;
    let c = &got[0];
    assert!(!c.prev_not_found);
    assert_eq!(
        c.prev.as_ref().map(|p| (p.ptime_ms, p.value)),
        Some((B - 5 * H, 890.0))
    );
    let deltas: Vec<Option<f64>> = c
        .rows
        .iter()
        .map(|r| r.rolled.as_ref().and_then(|r| r.counter_delta))
        .collect();
    // 0 時: 前の値 890 → 900 の 10 + 時間の中の 59 回 × 2（一周を含む）= 128。
    // 1 時: 境ちょうど（0:59 の 18 → 1:00 の 20）の 2 + 29 回 × 2 = 60。
    // 2 時: 記録なし。3 時: 欠測をまたぐ 78 → 500 の 422 + 19 回 × 1 = 441。
    assert_eq!(deltas, [Some(128.0), Some(60.0), None, Some(441.0)]);
}

/// 前の値が 31 日より前にしか無ければ印が立ち、最初の行は行の中の増分だけ。上限を広げれば
/// その値から続ける。
#[tokio::test]
async fn a_ring_counter_without_a_previous_value_within_the_lookback_is_flagged() {
    let tmp = TempDir::new("rows-ring-old");
    const B: i64 = DAY1_START_MS;
    let config = store_config(vec![group("g1", 60_000, vec![tag("c", None, 0)])]);
    let old = B - 40 * DAY_MS;
    let writer = open_writer(tmp.path(), config.clone(), clock_at(old)).await;
    writer.append("g1", old, &[Some(100.0)]).await.unwrap();
    writer.close().await.unwrap();
    let writer = open_writer(tmp.path(), config, clock_at(B)).await;
    for i in 0..60 {
        let v = ((900 + 2 * i) % 1000) as f64;
        writer.append("g1", B + i * MIN, &[Some(v)]).await.unwrap();
    }
    writer.close().await.unwrap();

    let rows = hours(B, 1);
    let got = three_ways(
        tmp.path(),
        &["g1"],
        &[ring("c", 1000.0)],
        &rows,
        LOOKBACK_MS,
    )
    .await;
    let c = &got[0];
    assert!(c.prev_not_found);
    assert_eq!(c.prev, None);
    assert_eq!(
        c.rows[0].rolled.as_ref().unwrap().counter_delta,
        Some(118.0)
    );

    let wider = read(
        tmp.path(),
        &["g1"],
        &[ring("c", 1000.0)],
        &rows,
        41 * DAY_MS,
    )
    .await
    .unwrap();
    assert!(!wider[0].prev_not_found);
    // 100 → 900 の 800 + 118。
    assert_eq!(
        wider[0].rows[0].rolled.as_ref().unwrap().counter_delta,
        Some(918.0)
    );
}

/// 率の積算（毎分の率を 1 分周期で）と、bool の 1 だった時間・切り替わり（行の境の切り替わりは
/// 後ろの行）。
#[tokio::test]
async fn rate_integral_and_bool_on_time() {
    let tmp = TempDir::new("rows-rate-bool");
    const B: i64 = DAY1_START_MS;
    let config = store_config(vec![group("g1", 60_000, vec![tag("f", None, 1), bit("b")])]);
    let writer = open_writer(tmp.path(), config, clock_at(B)).await;
    for i in 0..120 {
        let on = i < 60 && !(15..45).contains(&i);
        writer
            .append(
                "g1",
                B + i * MIN,
                &[Some(2.0), Some(f64::from(u8::from(on)))],
            )
            .await
            .unwrap();
    }
    writer.close().await.unwrap();

    let tags = [
        RowTag {
            tag_key: "f".to_string(),
            integration: Integration::Rate { unit_ms: 60_000 },
        },
        plain("b"),
    ];
    let got = three_ways(tmp.path(), &["g1"], &tags, &hours(B, 2), 0).await;
    let f = &got[0];
    assert_eq!(f.rows[0].rolled.as_ref().unwrap().integral, Some(120.0));
    assert_eq!(f.rows[1].rolled.as_ref().unwrap().integral, Some(120.0));
    let b = &got[1];
    let first = b.rows[0].rolled.as_ref().unwrap();
    assert_eq!(first.on_ms, Some(30 * MIN));
    assert_eq!(first.transitions, Some(2));
    let second = b.rows[1].rolled.as_ref().unwrap();
    assert_eq!(second.on_ms, Some(0));
    // 0 時台の最後（1）→ 1 時の最初（0）の切り替わりは後ろの行。
    assert_eq!(second.transitions, Some(1));
    // bool に積算は当たらない。
    assert_eq!(first.integral, None);
}

/// 壊れた 1 時間の集計は誤り（読めない元）、生の値が無くなった元（古い値を隠さない）は
/// `unreadable` に出て、その日の行は記録なし。
#[tokio::test]
async fn unreadable_sources_are_an_error_or_listed() {
    let tmp = TempDir::new("rows-unreadable");
    let names = write_two_days(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let rows = [row(S, S + H), row(S + DAY_MS, S + DAY_MS + H)];

    // 1 日目の生の値を消す（印は読めるが一覧がそろわない = 欠測）。2 日目は SQLite のまま。
    make_missing(tmp.path(), &names[0]).await;
    let got = read(tmp.path(), &["g1"], &[plain("t1")], &rows, 0)
        .await
        .unwrap();
    assert_eq!(got[0].unreadable.len(), 1, "{:?}", got[0].unreadable);
    assert_eq!(got[0].rows[0].rolled, None);
    assert_eq!(got[0].rows[1].rolled.as_ref().unwrap().count, 5);

    // 2 日目を締めて SQLite を消し、1 時間の集計の中身を壊す（大きさは同じで SHA-256 が印と
    // 合わない。大きさの違いは読み分けで欠測になる）。
    let manifest = export(tmp.path(), &names[1], 1).await;
    remove_tstore_file(tmp.path(), &names[1]);
    let agg = manifest
        .files
        .iter()
        .find(|e| e.kind == ArtifactKind::Agg1h)
        .unwrap();
    let path = month_path(tmp.path(), &manifest).join(&agg.path);
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
    let err = read(tmp.path(), &["g1"], &[plain("t1")], &rows, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
}

/// 正時にそろわない区間・昇順でない区間・置き場の無い読み・正しくない積算の設定は断る。
#[tokio::test]
async fn invalid_rows_are_refused() {
    let tmp = TempDir::new("rows-invalid");
    write_two_days(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let half = 30 * MIN;
    for rows in [
        vec![row(S + half, S + H + half)],
        vec![row(S, S + half)],
        vec![row(S, S + H), row(S, S + H)],
        vec![row(S + H, S)],
    ] {
        let err = read(tmp.path(), &["g1"], &[plain("t1")], &rows, 0)
            .await
            .unwrap_err();
        assert!(matches!(err, TsQueryError::InvalidInput(_)), "{err:?}");
    }
    // 前の値の上限は 1 時間の倍数だけ（30 分は断る）。
    let err = read(
        tmp.path(),
        &["g1"],
        &[ring("t1", 100.0)],
        &hours(S, 1),
        half,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, TsQueryError::InvalidInput(_)), "{err:?}");
    let err = TsQuery::new(tmp.path())
        .read_rows(&tag_keys(&["g1"]), &[plain("t1")], &hours(S, 1), 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::InvalidInput(_)), "{err:?}");
    let err = read(tmp.path(), &["g1"], &[ring("t1", 0.0)], &hours(S, 1), 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Rollup { .. }), "{err:?}");
}

/// 同じグループで時刻の重なる元（`-001` と `-002`）は、生の値を後から書かれた元の行で突き合わせて
/// から集計する（`read_range` と同じ値）。
#[tokio::test]
async fn overlapping_sources_are_rolled_up_from_the_merged_rows() {
    let tmp = TempDir::new("rows-overlap");
    write_overlapping(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let raw = with_archive(tmp.path())
        .read_range(
            "g1",
            &tag_keys(&["t1", "t2"]),
            S,
            S + H - 1,
            Some(DEFAULT_MAX_RAW_ROWS),
        )
        .await
        .unwrap();
    let got = three_ways(
        tmp.path(),
        &["g1"],
        &[plain("t1"), plain("t2")],
        &hours(S, 1),
        0,
    )
    .await;
    for (t, tag_rows) in got.iter().enumerate() {
        let values: Vec<f64> = raw.rows.iter().filter_map(|r| r.values[t]).collect();
        let rolled = tag_rows.rows[0].rolled.as_ref().unwrap();
        assert_eq!(rolled.count as usize, values.len());
        let sum = rolled.mean * rolled.count as f64;
        assert!((sum - values.iter().sum::<f64>()).abs() < 1e-9, "{sum}");
    }
    // t1: 0, 1（-001）と 102〜106（-002 が後勝ち）。
    let t1 = got[0].rows[0].rolled.as_ref().unwrap();
    assert_eq!((t1.count, t1.min, t1.max), (7, 0.0, 106.0));
    // t2: -002 の行（NULL）が 2〜4 秒をまるごと取るので 0 秒・1 秒の 2 件だけ。
    assert_eq!(got[1].rows[0].rolled.as_ref().unwrap().count, 2);
}

/// #1437: 同じタグが別の鍵のグループへ移った後に時計が戻り、旧（g1、周期 1 秒）・新（g2、周期
/// 2 秒）に同じ時刻の値がある。グループの鍵を両方渡せば、同じ時刻は後から書かれた元の値を採り、
/// 有効な時間はその元の周期で数える。片方だけでは、そのグループの値だけ（今のほかの読みと同じ）。
#[tokio::test]
async fn a_tag_moved_to_another_group_uses_the_later_value_and_its_period() {
    let tmp = TempDir::new("rows-1437");
    const S: i64 = DAY1_START_MS;
    let old = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(tmp.path(), old, clock_at(S)).await;
    for i in 0..5 {
        writer.append("g1", t(i), &[Some(i as f64)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let new = store_config(vec![group("g2", 2_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(tmp.path(), new, clock_at(S + 60_000)).await;
    for i in 2..7 {
        writer
            .append("g2", t(i), &[Some(100.0 + i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    assert_eq!(tstore_names(tmp.path()).len(), 2);

    let rows = hours(S, 1);
    let only_old = read(tmp.path(), &["g1"], &[plain("t1")], &rows, 0)
        .await
        .unwrap();
    assert_eq!(only_old[0].rows[0].rolled.as_ref().unwrap().count, 5);
    let only_new = read(tmp.path(), &["g2"], &[plain("t1")], &rows, 0)
        .await
        .unwrap();
    assert_eq!(only_new[0].rows[0].rolled.as_ref().unwrap().count, 5);

    let got = three_ways(tmp.path(), &["g1", "g2"], &[plain("t1")], &rows, 0).await;
    let rolled = got[0].rows[0].rolled.as_ref().unwrap();
    // 0, 1（g1）と 102〜106（g2 が後勝ち）。
    assert_eq!(rolled.count, 7);
    let sum = rolled.mean * 7.0;
    assert!((sum - 521.0).abs() < 1e-9, "{sum}");
    // 有効な時間: g1 の 2 件 × 1 秒 + g2 の 5 件 × 2 秒。
    assert_eq!(rolled.valid_ms, 2 * 1_000 + 5 * 2_000);
}

/// 後から書かれた元が読めない（生の値が無い）とき、その範囲の古い元の値は正しい値と限らないので
/// 誤り（SQLite から読んでも、締めた 1 時間の集計から読んでも。集計は隠されうる桶だけ生の値で
/// 確かめる）。
#[tokio::test]
async fn a_newer_unreadable_source_hiding_older_values_is_an_error() {
    let tmp = TempDir::new("rows-hidden");
    let names = write_overlapping(tmp.path()).await;
    make_missing(tmp.path(), &names[1]).await;
    let rows = hours(DAY1_START_MS, 1);
    let err = read(tmp.path(), &["g1"], &[plain("t1")], &rows, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
    export(tmp.path(), &names[0], 1).await;
    remove_tstore_file(tmp.path(), &names[0]);
    let err = read(tmp.path(), &["g1"], &[plain("t1")], &rows, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
}

/// タグが g1 → g2 へ移り、g2 だけを持つ新しい元を書く（g1 の値は `S + 0〜4 秒`、g2 の値は
/// `S + offset_ms` から 5 件）。返すのは（古い元, 新しい元）の名前。
async fn write_moved(dir: &Path, offset_ms: i64) -> (String, String) {
    const S: i64 = DAY1_START_MS;
    let old = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(dir, old, clock_at(S)).await;
    for i in 0..5 {
        writer.append("g1", t(i), &[Some(i as f64)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let old_names = tstore_names(dir);
    let new = store_config(vec![group("g2", 2_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(dir, new, clock_at(S + 60_000)).await;
    for i in 0..5 {
        writer
            .append("g2", S + offset_ms + i * 1_000, &[Some(100.0 + i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(dir);
    assert_eq!(names.len(), 2);
    let new_name = names.iter().find(|n| !old_names.contains(n)).unwrap();
    (old_names[0].clone(), new_name.clone())
}

/// #1437: g2 だけを持つ新しい元が読めず、その範囲に古い g1 の値があれば、グループをまたいで
/// 読んでも誤り（SQLite から読んでも、締めた 1 時間の集計から読んでも）。
#[tokio::test]
async fn a_newer_unreadable_source_of_another_group_hiding_older_values_is_an_error() {
    let tmp = TempDir::new("rows-hidden-cross");
    let (old, new) = write_moved(tmp.path(), 2_000).await;
    make_missing(tmp.path(), &new).await;
    let rows = hours(DAY1_START_MS, 1);
    let err = read(tmp.path(), &["g1", "g2"], &[plain("t1")], &rows, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
    export(tmp.path(), &old, 1).await;
    remove_tstore_file(tmp.path(), &old);
    let err = read(tmp.path(), &["g1", "g2"], &[plain("t1")], &rows, 0)
        .await
        .unwrap_err();
    assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
}

/// 対照: 読めない新しい g2 の元が古い g1 の値と時刻で重ならなければ、誤りにせず `unreadable` に
/// 並べる（SQLite から読んでも、締めた 1 時間の集計から読んでも）。
#[tokio::test]
async fn a_newer_unreadable_source_of_another_group_not_overlapping_is_listed() {
    let tmp = TempDir::new("rows-hidden-cross-apart");
    let (old, new) = write_moved(tmp.path(), 10 * MIN).await;
    make_missing(tmp.path(), &new).await;
    let rows = hours(DAY1_START_MS, 1);
    let before = read(tmp.path(), &["g1", "g2"], &[plain("t1")], &rows, 0)
        .await
        .unwrap();
    assert_eq!(before[0].unreadable.len(), 1, "{:?}", before[0].unreadable);
    assert_eq!(before[0].rows[0].rolled.as_ref().unwrap().count, 5);
    export(tmp.path(), &old, 1).await;
    remove_tstore_file(tmp.path(), &old);
    let after = read(tmp.path(), &["g1", "g2"], &[plain("t1")], &rows, 0)
        .await
        .unwrap();
    assert_eq!(before, after);
}

/// セッション（#1232 年報の計測）: 1 つのセッションで何度か読んだ結果が、同じ入力で別々に
/// `read_rows` を呼んだ結果と同じ。窓の元の一覧は範囲ごとに 1 回だけ集める。グループの移動と
/// 時計の戻り（#1437: g1 → g2 へ移ったタグの旧・新が同じ時刻を持つ）で、締める前・旧い元だけ
/// 締めた後・全部締めて SQLite を消した後のどれでも同じ。
#[tokio::test]
async fn a_session_reads_the_same_as_separate_calls_and_loads_each_window_once() {
    let tmp = TempDir::new("rows-session");
    let (old, new) = write_moved(tmp.path(), 2_000).await;
    let rows = hours(DAY1_START_MS, 2);
    let calls: [(&[&str], RowTag); 4] = [
        (&["g1", "g2"], ring("t1", 1000.0)),
        (&["g1"], plain("t1")),
        (&["g2"], ring("t1", 1000.0)),
        (&["g1", "g2"], plain("t1")),
    ];
    for state in [
        "締める前",
        "旧い元だけ締めた後",
        "全部締めて SQLite を消した後",
    ] {
        match state {
            "旧い元だけ締めた後" => {
                export(tmp.path(), &old, 1).await;
                remove_tstore_file(tmp.path(), &old);
            }
            "全部締めて SQLite を消した後" => {
                export(tmp.path(), &new, 1).await;
                remove_tstore_file(tmp.path(), &new);
            }
            _ => {}
        }
        let query = with_archive(tmp.path());
        let session = query.rows_session();
        for (groups, tag) in &calls {
            let keys: Vec<String> = groups.iter().map(|g| g.to_string()).collect();
            let tags = [tag.clone()];
            let separate = read(tmp.path(), groups, &tags, &rows, LOOKBACK_MS)
                .await
                .unwrap();
            let shared = session
                .read_rows(&keys, &tags, &rows, LOOKBACK_MS)
                .await
                .unwrap();
            assert_eq!(separate, shared, "{state}: {groups:?}");
        }
        // 主の窓 1 つ + 前の値が見つからないリングカウンタのさかのぼり 31 日分（1 日ずつ）。
        assert_eq!(session.loads(), 1 + 31, "{state}");
        let merged = session
            .read_rows(&tag_keys(&["g1", "g2"]), &[plain("t1")], &rows, 0)
            .await
            .unwrap();
        // 0, 1（g1）と 102〜106（g2 が後勝ち）。
        assert_eq!(
            merged[0].rows[0].rolled.as_ref().unwrap().count,
            7,
            "{state}"
        );
        assert_eq!(session.loads(), 1 + 31, "{state}");
    }
}

/// 時計の戻り: 締めた日の SQLite に後から書かれて版が変わると、**新しいセッション**（と
/// `read_rows`）は古い印を採らず SQLite から読む。最初に集めた時の様子で読むのは、同じ
/// セッションを使い回したときだけ（rows の「セッションと鮮度」）。
#[tokio::test]
async fn a_new_session_does_not_take_a_stale_marker_after_the_closed_day_is_written_to() {
    let tmp = TempDir::new("rows-session-stale");
    const S: i64 = DAY1_START_MS;
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(tmp.path(), config.clone(), clock_at(S)).await;
    for i in 0..5 {
        writer.append("g1", t(i), &[Some(i as f64)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(tmp.path());
    export(tmp.path(), &names[0], 1).await;

    let rows = hours(S, 1);
    let tags = [plain("t1")];
    let groups = tag_keys(&["g1"]);
    let count = |got: &[TagRows]| got[0].rows[0].rolled.as_ref().unwrap().count;
    let query = with_archive(tmp.path());
    let kept = query.rows_session();
    let first = kept.read_rows(&groups, &tags, &rows, 0).await.unwrap();
    assert_eq!(count(&first), 5);

    // 時計が戻って、締めた日の同じファイルへ書き足す（版が変わり、印は古くなる）。
    let writer = open_writer(tmp.path(), config, clock_at(S)).await;
    writer.append("g1", t(10), &[Some(10.0)]).await.unwrap();
    writer.close().await.unwrap();
    assert_eq!(tstore_names(tmp.path()), names, "同じファイルへ書き足す");

    let fresh = query
        .rows_session()
        .read_rows(&groups, &tags, &rows, 0)
        .await
        .unwrap();
    assert_eq!(count(&fresh), 6, "新しいセッションは SQLite から");
    let separate = read(tmp.path(), &["g1"], &tags, &rows, 0).await.unwrap();
    assert_eq!(fresh, separate);
    // 使い回したセッションだけが、最初に集めた時の様子（古い印）で読む。
    let reused = kept.read_rows(&groups, &tags, &rows, 0).await.unwrap();
    assert_eq!(reused, first);
    assert_eq!(kept.loads(), 1);
}
