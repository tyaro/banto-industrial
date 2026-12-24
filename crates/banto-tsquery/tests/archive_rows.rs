//! [`TsQuery::read_rows`]（#1232 段 2a）: 任意の行の区間で集計を合わせ、積算を行の境で
//! 続ける口。締める前（SQLite だけ）・締めた後・SQLite を消した後で同じ行の値になること、夏時間の
//! 23・25 時間の行、リングカウンタの一周・行の境・欠測をまたぐ増分・さかのぼる上限、率の積算、
//! bool の 1 だった時間、読めない元、記録なし・一部欠け、正時でない境（#1628）、重なる元、グループを
//! またぐ重なり（#1437）。

mod common;

use std::path::Path;

use banto_tarchive::{ArtifactKind, PathDir};
use banto_tsquery::{
    BinValue, BinnedStats, Integration, RowRange, RowTag, TagRows, TsQuery, TsQueryError, UnitSpan,
    DEFAULT_MAX_RAW_ROWS,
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

/// 分にそろわない区間・昇順でない区間・置き場の無い読み・正しくない積算の設定は断る。
#[tokio::test]
async fn invalid_rows_are_refused() {
    let tmp = TempDir::new("rows-invalid");
    write_two_days(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let half = 30 * MIN;
    for rows in [
        vec![row(S + 1_000, S + H)],
        vec![row(S, S + half + 1)],
        vec![row(S + half, S + H), row(S + H + 30_000, S + 2 * H)],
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

/// 生の値（時刻, 値）の列。
type Samples = Vec<(i64, f64)>;

/// 生の値から独立に計算した 1 つの行の値と、行ごとの結果が同じことを確かめる。値は整数なので
/// 和は足す順によらず正確。`prev` は最初の行の前の値。
fn check_rows(
    got: &TagRows,
    samples: &[(i64, f64)],
    period_ms: i64,
    integration: Integration,
    is_bool: bool,
    prev: Option<f64>,
) {
    let mut before = prev;
    for value in &got.rows {
        // 間の空いた行の間の値は、次の行の前の値になる。
        if let Some((_, v)) = samples
            .iter()
            .rfind(|(p, _)| got.rows[0].start_ms <= *p && *p < value.start_ms)
        {
            before = Some(*v);
        }
        let inside: Vec<(i64, f64)> = samples
            .iter()
            .copied()
            .filter(|(p, _)| value.start_ms <= *p && *p < value.end_ms)
            .collect();
        let label = format!("{} [{}, {})", got.tag_key, value.start_ms, value.end_ms);
        let Some(&(first_ptime, first_value)) = inside.first() else {
            assert_eq!(value.rolled, None, "{label}");
            continue;
        };
        let &(last_ptime, last_value) = inside.last().unwrap();
        let rolled = value.rolled.as_ref().unwrap_or_else(|| panic!("{label}"));
        let sum: f64 = inside.iter().map(|s| s.1).sum();
        assert_eq!(rolled.count, inside.len() as u64, "{label}");
        assert_eq!(rolled.mean, sum / inside.len() as f64, "{label}");
        let min = inside.iter().map(|s| s.1).fold(f64::INFINITY, f64::min);
        let max = inside.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
        assert_eq!((rolled.min, rolled.max), (min, max), "{label}");
        assert_eq!(
            (rolled.first_ptime_ms, rolled.first_value),
            (first_ptime, first_value),
            "{label}"
        );
        assert_eq!(
            (rolled.last_ptime_ms, rolled.last_value),
            (last_ptime, last_value),
            "{label}"
        );
        assert_eq!(value.valid_ms(), inside.len() as i64 * period_ms, "{label}");

        let (mut delta, mut changes, mut last) = (0.0, 0, before);
        for &(_, v) in &inside {
            if let Some(a) = last {
                if let Integration::RingCounter { ring_size } = integration {
                    delta += if v < a { v - a + ring_size } else { v - a };
                }
                changes += u64::from((a != 0.0) != (v != 0.0));
            }
            last = Some(v);
        }
        before = last;
        let ones = inside.iter().filter(|s| s.1 != 0.0).count() as i64;
        assert_eq!(rolled.on_ms, is_bool.then_some(ones * period_ms), "{label}");
        assert_eq!(rolled.transitions, is_bool.then_some(changes), "{label}");
        let (integral, counter) = match integration {
            Integration::None => (None, None),
            Integration::Rate { unit_ms } => (Some(sum * period_ms as f64 / unit_ms as f64), None),
            Integration::RingCounter { .. } => (None, Some(delta)),
        };
        assert_eq!(rolled.integral, integral, "{label}");
        assert_eq!(rolled.counter_delta, counter, "{label}");
    }
}

/// `v`（率）・`c`（一周 1000 のカウンタ）・`b`（bool）を `from` から `to` まで 1 分ごとに書き、
/// 毎時 29 分 59 秒の値も足す（08:29:59 と 08:30:00 の両方がある）。7 行に 1 行は NULL、
/// `from + 5 時間 10 分` から 2 時間は行が無い。返すのは書いた NULL でない値（タグの順）。
async fn write_days(dir: &Path, from: i64, to: i64) -> [Samples; 3] {
    const DAY_OFFSET_MS: i64 = 9 * H;
    let clock = clock_at(from);
    let config = store_config(vec![group(
        "g1",
        60_000,
        vec![tag("v", None, 0), tag("c", None, 0), bit("b")],
    )]);
    let writer = open_writer_with_large_buffer(dir, config, clock.clone()).await;
    let mut times: Vec<i64> = (0..(to - from) / MIN).map(|i| from + i * MIN).collect();
    times.extend(
        (0..(to - from) / H)
            .map(|h| (from.div_euclid(H) + h) * H + 30 * MIN - 1_000)
            .filter(|t| *t >= from),
    );
    times.sort_unstable();
    let gap = from + 5 * H + 10 * MIN..from + 7 * H + 10 * MIN;
    let mut out = [Samples::new(), Samples::new(), Samples::new()];
    let day_of = |t: i64| (t + DAY_OFFSET_MS).div_euclid(DAY_MS);
    let mut day = day_of(from);
    for (i, t) in times.into_iter().enumerate() {
        if gap.contains(&t) {
            continue;
        }
        if day_of(t) != day {
            writer.flush().await.unwrap();
            clock.advance_ms(DAY_MS);
            day = day_of(t);
        }
        let i = i as i64;
        let values = [
            ((i * 37) % 101 - 50) as f64,
            ((i * 7) % 1000) as f64,
            f64::from(u8::from((i / 11) % 3 == 0)),
        ];
        let null = i % 7 == 3;
        writer
            .append("g1", t, &values.map(|v| (!null).then_some(v)))
            .await
            .unwrap();
        if !null {
            for (tag, v) in values.into_iter().enumerate() {
                out[tag].push((t, v));
            }
        }
    }
    writer.close().await.unwrap();
    assert!(tstore_names(dir).len() >= 2);
    out
}

/// #1628: 08:30 が境の行（1 時間ごとと最後の 30 分・24 時間・32 時間 30 分と 15 時間 30 分・間の
/// 空いた行・+5:30 の日）が、生の値から計算した値と同じ。締める前・締めた後・SQLite を消した後で
/// 同じ。
#[tokio::test]
async fn rows_with_minute_boundaries_match_the_raw_values() {
    // 日本の 0 時（UTC の前の日 15 時）から 2 日半。
    const MIDNIGHT: i64 = DAY1_START_MS - 9 * H;
    const OPEN: i64 = MIDNIGHT + 8 * H + 30 * MIN;
    let mut hourly = hours(OPEN, 24);
    hourly.push(row(OPEN + 24 * H, OPEN + 24 * H + 30 * MIN));
    let layouts = [
        ("1 時間ごとと最後の 30 分", hourly),
        (
            "24 時間",
            vec![
                row(OPEN - 8 * H, OPEN + 16 * H),
                row(OPEN + 16 * H, OPEN + 40 * H),
            ],
        ),
        (
            "32 時間 30 分・15 時間 30 分",
            vec![
                row(MIDNIGHT, OPEN + DAY_MS),
                row(OPEN + DAY_MS, MIDNIGHT + 2 * DAY_MS),
            ],
        ),
        (
            "間の空いた行",
            vec![
                row(OPEN, OPEN + 90 * MIN),
                row(OPEN + 5 * H + 7 * MIN, OPEN + 9 * H),
                row(OPEN + 20 * H, OPEN + 30 * H + MIN),
            ],
        ),
        (
            "+5:30 の日",
            vec![row(
                MIDNIGHT + 3 * H + 30 * MIN,
                MIDNIGHT + 27 * H + 30 * MIN,
            )],
        ),
        ("正時", hours(MIDNIGHT + 8 * H, 24)),
    ];
    let ring_size = 1000.0;
    let tags = [
        RowTag {
            tag_key: "v".to_string(),
            integration: Integration::Rate { unit_ms: 60_000 },
        },
        ring("c", ring_size),
        plain("b"),
    ];
    let tmp = TempDir::new("rows-minute");
    let samples = write_days(tmp.path(), MIDNIGHT, MIDNIGHT + 60 * H).await;
    let names = tstore_names(tmp.path());
    let mut firsts: Vec<Vec<TagRows>> = Vec::new();
    for state in ["締める前", "締めた後", "SQLite を消した後"] {
        match state {
            "締めた後" => {
                for name in &names {
                    export(tmp.path(), name, 1).await;
                }
            }
            "SQLite を消した後" => {
                for name in &names {
                    remove_tstore_file(tmp.path(), name);
                }
            }
            _ => {}
        }
        for (i, (label, rows)) in layouts.iter().enumerate() {
            let got = read(tmp.path(), &["g1"], &tags, rows, LOOKBACK_MS)
                .await
                .unwrap();
            if state == "締める前" {
                let start = rows[0].start_ms;
                let prev = samples[1].iter().rfind(|(p, _)| *p < start).copied();
                assert_eq!(
                    got[1].prev.as_ref().map(|p| (p.ptime_ms, p.value)),
                    prev,
                    "{label}"
                );
                for (t, tag) in tags.iter().enumerate() {
                    // bool の切り替わりは前の値を探さない（リングカウンタだけ）。
                    let prev = prev.filter(|_| t == 1).map(|p| p.1);
                    check_rows(&got[t], &samples[t], MIN, tag.integration, t == 2, prev);
                }
                firsts.push(got);
            } else {
                assert_eq!(firsts[i], got, "{label}: {state}");
            }
        }
    }
}

/// 境の直前（29 分 59 秒・29 分 59.999 秒）は前の行、境ちょうど（30 分 0 秒）は後ろの行。最初の
/// 行の頭の直前と最後の行の終わりちょうどは、どの行にも入らない。
#[tokio::test]
async fn values_around_a_half_past_boundary_go_to_the_right_row() {
    let tmp = TempDir::new("rows-minute-edge");
    const B: i64 = DAY1_START_MS + 30 * MIN;
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 0)])]);
    let writer = open_writer(tmp.path(), config, clock_at(B)).await;
    for (i, t) in [
        B - 1,
        B,
        B + H - 1_000,
        B + H - 1,
        B + H,
        B + 2 * H - 1,
        B + 2 * H,
    ]
    .into_iter()
    .enumerate()
    {
        writer
            .append("g1", t, &[Some(2_f64.powi(i as i32))])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let got = three_ways(tmp.path(), &["g1"], &[plain("t1")], &hours(B, 2), 0).await;
    let sums: Vec<f64> = got[0]
        .rows
        .iter()
        .map(|r| r.rolled.as_ref().unwrap())
        .map(|r| r.mean * r.count as f64)
        .collect();
    assert_eq!(sums, [2.0 + 4.0 + 8.0, 16.0 + 32.0]);
}

/// 時刻の重なる元（後から書かれた元の行を採る）が、行の境（1 分の桶）と、1 分の桶と 1 時間の桶の
/// 境に掛かる。
#[tokio::test]
async fn overlapping_sources_across_a_minute_boundary_match_the_merged_values() {
    const S: i64 = DAY1_START_MS;
    const OPEN: i64 = S + 30 * MIN;
    for center in [OPEN, S + H] {
        let tmp = TempDir::new("rows-minute-overlap");
        let c = tag("c", None, 0);
        let first = store_config(vec![group("g1", 10_000, vec![c.clone()])]);
        let second = store_config(vec![group("g1", 10_000, vec![c, tag("x", None, 0)])]);
        let mut merged: std::collections::BTreeMap<i64, f64> = Default::default();
        let writer = open_writer(tmp.path(), first, clock_at(S)).await;
        for i in -120..30 {
            let (t, v) = (center + i * 10_000, (900 + i) as f64);
            writer.append("g1", t, &[Some(v)]).await.unwrap();
            merged.insert(t, v);
        }
        writer.close().await.unwrap();
        let writer = open_writer(tmp.path(), second, clock_at(S + 2 * H)).await;
        for i in -9..60 {
            let (t, v) = (center + i * 10_000, ((950 + 5 * i) % 1000) as f64);
            writer.append("g1", t, &[Some(v), None]).await.unwrap();
            merged.insert(t, v);
        }
        writer.close().await.unwrap();
        assert_eq!(tstore_names(tmp.path()).len(), 2);
        let samples: Samples = merged.into_iter().collect();
        let tags = [ring("c", 1000.0)];
        let rows = [row(OPEN - H, OPEN), row(OPEN, OPEN + 2 * H)];
        let got = three_ways(tmp.path(), &["g1"], &tags, &rows, LOOKBACK_MS).await;
        assert!(got[0].prev_not_found);
        check_rows(&got[0], &samples, 10_000, tags[0].integration, false, None);
    }
}

/// 重なりの区切りの試験の周期。
const STEP: i64 = 10_000;

/// 突き合わせた後の行の期待値: 時刻 → （勝った元の番号、タグの順の値）。
type MergedRows = std::collections::BTreeMap<i64, (usize, [Option<f64>; 4])>;

/// `v`（単位が元ごとに違う整数）・`c`（一周 1000）・`b`（bool）・`f`（2 進で割り切れない小数）の
/// 元を `times` の順に書く（後ほど新しい。ファイルを分けるため `x<番号>` の列を足す）。7 行に 1 行は
/// NULL の行。2 番目の元には `b` の列が無い。返すのは後から書かれた元の行をまるごと採った期待値。
async fn write_sources(dir: &Path, times: &[Vec<i64>]) -> MergedRows {
    let mut merged = MergedRows::new();
    for (k, times) in times.iter().enumerate() {
        let unit = ["MPa", "kPa", "bar"][k];
        let has_bit = k != 1;
        let mut columns = vec![
            tag("v", Some(unit), 0),
            tag("c", None, 0),
            tag("f", None, 3),
        ];
        if has_bit {
            columns.push(bit("b"));
        }
        columns.push(tag(&format!("x{k}"), None, 0));
        let width = columns.len();
        let config = store_config(vec![group("g1", STEP as u32, columns)]);
        let clock = clock_at(DAY1_START_MS + k as i64 * MIN);
        let writer = open_writer_with_large_buffer(dir, config, clock).await;
        for (i, &ptime_ms) in times.iter().enumerate() {
            let i = i as i64;
            let some = |v: f64| (i % 7 != 3).then_some(v);
            let v = some(((i * 37) % 101 - 50 + 1_000 * k as i64) as f64);
            let c = some(((i * 7 + 400 * k as i64) % 1_000) as f64);
            let b = some(f64::from(u8::from((i / 11) % 3 == k as i64))).filter(|_| has_bit);
            let f = some((i % 97) as f64 * 0.1 + if i % 13 == 0 { 1.0e9 / 3.0 } else { 1.0 / 7.0 });
            let mut row = vec![v, c, f];
            if has_bit {
                row.push(b);
            }
            row.resize(width, None);
            writer.append("g1", ptime_ms, &row).await.unwrap();
            merged.insert(ptime_ms, (k, [v, c, b, f]));
        }
        writer.close().await.unwrap();
    }
    assert_eq!(tstore_names(dir).len(), times.len());
    merged
}

/// 重なりを区切った読みの、統計・min/max・間引きを期待値 `merged` から素朴に計算した値と比べる。
/// 返すのは状態の間で（和のビットまで）比べるための結果。
async fn check_bins(dir: &Path, merged: &MergedRows, label: &str) -> Vec<BinnedStats> {
    const S: i64 = DAY1_START_MS;
    let query = with_archive(dir);
    let keys = tag_keys(&["v", "c", "b", "f"]);
    // 1 つのタグの、`[lo, hi)` の値と単位。
    let naive = |tag: usize, lo: i64, hi: i64| {
        let mut values = Vec::new();
        let mut units = std::collections::BTreeSet::new();
        for (k, row) in merged.range(lo..hi).map(|(_, row)| row) {
            if let Some(v) = row[tag] {
                values.push(v);
                units.insert((tag == 0).then_some(["MPa", "kPa", "bar"][*k].to_string()));
            }
        }
        (values, units)
    };
    let range_of = |values: &[f64]| {
        let min = values.iter().copied().fold(f64::INFINITY, f64::min);
        let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (min, max)
    };
    let units_at = |spans: &[UnitSpan], t: i64| -> std::collections::BTreeSet<Option<String>> {
        let here = spans.iter().filter(|s| s.from_ms <= t && t <= s.to_ms);
        here.map(|s| s.unit.clone()).collect()
    };
    let mut out = Vec::new();
    for (from_ms, to_ms, bin_ms) in [
        (S, S + 6 * H - 1, H),
        (S, S + 6 * H - 1, MIN),
        (S + 30 * MIN, S + 5 * H + 17 * MIN + 23_000, 30 * MIN),
        (S + 7_000, S + 5 * H + 12_345, 90_000),
    ] {
        for sums in [true, false] {
            let got = if sums {
                query
                    .read_binned_stats("g1", &keys, from_ms, to_ms, bin_ms)
                    .await
            } else {
                query
                    .read_binned_min_max("g1", &keys, from_ms, to_ms, bin_ms)
                    .await
            }
            .unwrap();
            for bin in &got.bins {
                let hi = (bin.ptime_ms + bin_ms).min(to_ms + 1);
                for (tag, stat) in bin.tags.iter().enumerate() {
                    let label = format!("{label}: {bin_ms} {} {tag} {sums}", bin.ptime_ms - S);
                    let (values, units) = naive(tag, bin.ptime_ms, hi);
                    let Some(stat) = stat else {
                        assert!(values.is_empty(), "{label}");
                        continue;
                    };
                    assert_eq!(stat.count as usize, values.len(), "{label}");
                    assert_eq!((stat.min, stat.max), range_of(&values), "{label}");
                    if sums && tag != 3 {
                        assert_eq!(stat.sum, values.iter().sum::<f64>(), "{label}");
                    }
                    assert_eq!(
                        units_at(&got.unit_spans[tag], bin.ptime_ms),
                        units,
                        "{label}"
                    );
                }
            }
            if sums {
                out.push(got);
            }
        }
    }
    for (from_ms, to_ms, target_bins) in [
        (S, S + 6 * H - 1, 6),
        (S, S + 6 * H - 1, 360),
        (S + 12 * MIN + 34_567, S + 5 * H + 17 * MIN + 23_000, 50),
        (S + 12 * MIN + 34_567, S + 5 * H + 17 * MIN + 23_000, 700),
    ] {
        let got = query
            .read_decimated("g1", &keys, from_ms, to_ms, target_bins)
            .await
            .unwrap();
        assert!(got.bin_ms > STEP, "素通しでない");
        for bin in &got.bins {
            let hi = (bin.ptime_ms + got.bin_ms).min(to_ms + 1);
            for (tag, value) in bin.tags.iter().enumerate() {
                let label = format!("{label}: 間引き {} {} {tag}", got.bin_ms, bin.ptime_ms - S);
                let (values, units) = naive(tag, bin.ptime_ms, hi);
                let want = match range_of(&values) {
                    _ if values.is_empty() => BinValue::Gap,
                    (min, max) => BinValue::Range { min, max },
                };
                assert_eq!(*value, want, "{label}");
                if !values.is_empty() {
                    assert_eq!(
                        units_at(&got.unit_spans[tag], bin.ptime_ms),
                        units,
                        "{label}"
                    );
                }
            }
        }
    }
    out
}

/// 重なる元は、覆う元の集合が変わる時刻で区切って読む（#1306）。切れ目が 1 分・1 時間の桶の途中・
/// 境ちょうど、入れ子（中の元の前後が外の元）、3 つの連鎖、1 点の重なり、交互の時刻で、帳票の行・
/// 統計・min/max・間引きが、後から書かれた元の行を採った値から素朴に計算した値と同じ。締める前・
/// 最初の元だけ締めた混在・締めた後・SQLite を消した後で（小数の和のビットまで）同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_sources_split_into_segments_match_the_merged_values() {
    const S: i64 = DAY1_START_MS;
    // `[from, to]`（S からの ms）を 10 秒ごとに。`to` の時刻の行も必ず書く。
    let every = |from: i64, to: i64| -> Vec<i64> {
        let mut times: Vec<i64> = (0..=(to - from) / STEP)
            .map(|i| S + from + i * STEP)
            .collect();
        if times.last() != Some(&(S + to)) {
            times.push(S + to);
        }
        times
    };
    let (m, s) = (MIN, 1_000);
    let layouts = [
        (
            "桶の途中",
            vec![
                every(0, 2 * H + 10 * m + 20 * s),
                every(2 * H + 7 * m + 30 * s, 5 * H + 50 * s),
            ],
        ),
        (
            "1 時間の境ちょうど",
            vec![every(0, 3 * H - 1), every(2 * H, 5 * H)],
        ),
        (
            "1 分の境ちょうど",
            vec![every(0, 2 * H + 45 * m - 1), every(2 * H + 15 * m, 5 * H)],
        ),
        (
            "入れ子",
            vec![
                every(0, 6 * H - STEP),
                every(2 * H + 13 * m + 20 * s, 3 * H + 41 * m + 10 * s),
            ],
        ),
        (
            "1 つの分の中の入れ子",
            vec![
                every(0, 6 * H - STEP),
                every(2 * H + 13 * m + 20 * s, 2 * H + 13 * m + 40 * s),
            ],
        ),
        (
            "外の元が後から書かれた入れ子",
            vec![
                every(2 * H + 13 * m + 20 * s, 3 * H + 41 * m + 10 * s),
                every(0, 6 * H - STEP),
            ],
        ),
        // 2 時間 9 分に始まる窓では、前の元の範囲の始まりが SQLite（2 時間 15 分 20 秒の行）と
        // 締めた元（印の範囲なので窓の頭）で違い、区切る時刻も違う。
        (
            "窓の中で行が遅れて始まる前の元",
            vec![
                [
                    every(H, H + 50 * m),
                    every(2 * H + 15 * m + 20 * s, 3 * H + 20 * s),
                ]
                .concat(),
                every(0, 6 * H - STEP),
            ],
        ),
        (
            "3 つの連鎖",
            vec![
                every(0, 2 * H + 10 * m),
                every(2 * H + 40 * s, 4 * H + 30 * m),
                every(4 * H + 10 * m + 10 * s, 6 * H - STEP),
            ],
        ),
        (
            "1 点の重なり",
            vec![every(0, 2 * H + 20 * s), every(2 * H + 20 * s, 5 * H)],
        ),
        (
            "交互の時刻",
            vec![
                every(0, 2 * H + 10 * m),
                every(2 * H - 5 * m + 5 * s, 4 * H + 5 * s),
            ],
        ),
    ];
    let tags = [
        RowTag {
            tag_key: "v".to_string(),
            integration: Integration::Rate { unit_ms: STEP },
        },
        ring("c", 1000.0),
        plain("b"),
        RowTag {
            tag_key: "f".to_string(),
            integration: Integration::Rate { unit_ms: H },
        },
    ];
    let half = 30 * m;
    let row_sets = [
        hours(S, 6),
        vec![
            row(S + half, S + 2 * H + half),
            row(S + 2 * H + half, S + 3 * H + 17 * m),
            row(S + 4 * H, S + 5 * H + half),
        ],
        // 重なりの途中で始まる窓。
        vec![
            row(S + 2 * H + 9 * m, S + 2 * H + 30 * m),
            row(S + 3 * H, S + 4 * H),
        ],
    ];
    for (label, times) in &layouts {
        let tmp = TempDir::new("rows-segments");
        let merged = write_sources(tmp.path(), times).await;
        let raw = with_archive(tmp.path())
            .read_range("g1", &tag_keys(&["v", "c", "b", "f"]), S, S + 6 * H, None)
            .await
            .unwrap();
        let raw: Vec<_> = raw
            .rows
            .into_iter()
            .map(|r| (r.ptime_ms, r.values))
            .collect();
        let want: Vec<_> = merged.iter().map(|(t, r)| (*t, r.1.to_vec())).collect();
        assert_eq!(raw, want, "{label}: 期待値は `read_range` の行と同じ");
        let samples: Vec<Samples> = (0..4)
            .map(|tag| {
                let values = merged.iter().filter_map(|(t, r)| Some((*t, r.1[tag]?)));
                values.collect()
            })
            .collect();

        let names = tstore_names(tmp.path());
        let mut first = None;
        for state in [
            "締める前",
            "最初の元だけ締めた",
            "締めた後",
            "SQLite を消した後",
        ] {
            match state {
                "最初の元だけ締めた" => {
                    export(tmp.path(), &names[0], 1).await;
                    remove_tstore_file(tmp.path(), &names[0]);
                }
                "締めた後" => {
                    for name in &names[1..] {
                        export(tmp.path(), name, 1).await;
                    }
                }
                "SQLite を消した後" => {
                    for name in &names[1..] {
                        remove_tstore_file(tmp.path(), name);
                    }
                }
                _ => {}
            }
            let label = format!("{label}・{state}");
            let mut all_rows = Vec::new();
            for rows in &row_sets {
                let got = read(tmp.path(), &["g1"], &tags, rows, DAY_MS)
                    .await
                    .unwrap();
                let start = rows[0].start_ms;
                let prev = samples[1].iter().rfind(|(p, _)| *p < start).map(|p| p.1);
                assert_eq!(got[1].prev.as_ref().map(|p| p.value), prev, "{label}");
                for t in 0..3 {
                    let prev = prev.filter(|_| t == 1);
                    check_rows(
                        &got[t],
                        &samples[t],
                        STEP,
                        tags[t].integration,
                        t == 2,
                        prev,
                    );
                }
                // 単位は値を採った元のもの。
                for (ptime_ms, (k, values)) in &merged {
                    let inside = rows
                        .iter()
                        .any(|r| r.start_ms <= *ptime_ms && *ptime_ms < r.end_ms);
                    if inside && values[0].is_some() {
                        let unit = ["MPa", "kPa", "bar"][*k];
                        let mut spans = got[0].unit_spans.iter();
                        assert!(
                            spans.any(|s| s.from_ms <= *ptime_ms
                                && *ptime_ms <= s.to_ms
                                && s.unit.as_deref() == Some(unit)),
                            "{label}: {ptime_ms} {unit}"
                        );
                    }
                }
                all_rows.push(got);
            }
            let bins = check_bins(tmp.path(), &merged, &label).await;
            match &first {
                None => first = Some((all_rows, bins)),
                Some((rows, stats)) => {
                    assert_eq!(rows, &all_rows, "{label}: 帳票の行");
                    assert_eq!(stats, &bins, "{label}: 統計");
                }
            }
        }
    }
}

/// 重なる元の組でも、読めない元（欠測）が隠しうる行の誤りは変わらない: 欠測が 1 つの元だけの区間に
/// 掛かれば誤り、欠測より後に書かれた元の行が勝っている重なりの中だけなら誤りにせず `unreadable` に
/// 出る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gap_over_a_segment_is_an_error_only_if_it_hides_a_row() {
    const S: i64 = DAY1_START_MS;
    let every = |from: i64, to: i64| -> Vec<i64> {
        (from / STEP..=to / STEP).map(|i| S + i * STEP).collect()
    };
    let keys = tag_keys(&["v"]);
    for (gap, hides) in [
        // 重なり [2h, 3h] の中（後の元の行が勝つ）。
        ((2 * H + 10 * MIN, 2 * H + 20 * MIN), false),
        // 前の元だけの区間から重なりへ掛かる。
        ((2 * H - 10 * MIN, 2 * H + 10 * MIN), true),
        // 前の元だけの区間の中。
        ((H + 10 * MIN, H + 20 * MIN), true),
    ] {
        let tmp = TempDir::new("rows-segment-gap");
        let sources = [every(0, 3 * H), every(gap.0, gap.1), every(2 * H, 4 * H)];
        write_sources(tmp.path(), &sources).await;
        let names = tstore_names(tmp.path());
        make_missing(tmp.path(), &names[1]).await;
        for state in ["締める前", "SQLite を消した後"] {
            if state != "締める前" {
                for name in [&names[0], &names[2]] {
                    export(tmp.path(), name, 1).await;
                    remove_tstore_file(tmp.path(), name);
                }
            }
            let query = with_archive(tmp.path());
            let to_ms = S + 5 * H - 1;
            let rows = read(tmp.path(), &["g1"], &[plain("v")], &hours(S, 5), 0).await;
            let stats = query.read_binned_stats("g1", &keys, S, to_ms, H).await;
            let min_max = query.read_binned_min_max("g1", &keys, S, to_ms, H).await;
            let decimated = query.read_decimated("g1", &keys, S, to_ms, 5).await;
            if hides {
                let errors = [rows.err(), stats.err(), min_max.err(), decimated.err()];
                for err in errors {
                    assert!(
                        matches!(&err, Some(TsQueryError::Archive { message, .. })
                            if message.contains("確かめられません")),
                        "{state} {gap:?}: {err:?}"
                    );
                }
            } else {
                assert_eq!(rows.unwrap()[0].unreadable.len(), 1, "{state}");
                assert_eq!(stats.unwrap().gaps.len(), 1, "{state}");
                assert_eq!(min_max.unwrap().gaps.len(), 1, "{state}");
                assert_eq!(decimated.unwrap().gaps.len(), 1, "{state}");
            }
        }
    }
}

/// 読めない後の元（欠測）が隠しうる範囲が、行の境と、1 分・1 時間の桶の境に掛かる。隠される値が
/// 無ければ同じ桶のほかの値を落とさず 2 度数えず、あれば誤り。
#[tokio::test]
async fn an_unreadable_source_across_a_minute_boundary_hides_only_its_range() {
    const S: i64 = DAY1_START_MS;
    const OPEN: i64 = S + 30 * MIN;
    for (center, hidden) in [(OPEN, false), (OPEN, true), (S + H, false), (S + H, true)] {
        let tmp = TempDir::new("rows-minute-hidden");
        let t1 = tag("t1", None, 0);
        let first = store_config(vec![group("g1", 10_000, vec![t1.clone()])]);
        let second = store_config(vec![group("g1", 10_000, vec![t1, tag("x", None, 0)])]);
        // 読めない元の範囲は center の前後 25 秒。古い元はその外（同じ分の中にも値がある）。
        let mut samples = Samples::new();
        let writer = open_writer(tmp.path(), first, clock_at(S)).await;
        for i in -60..400_i64 {
            if i.abs() < 3 && !(hidden && i == 0) {
                continue;
            }
            let (t, v) = (center + i * 10_000, (i * 3) as f64);
            writer.append("g1", t, &[Some(v)]).await.unwrap();
            samples.push((t, v));
        }
        writer.close().await.unwrap();
        let old = tstore_names(tmp.path())[0].clone();
        let writer = open_writer(tmp.path(), second, clock_at(S + 2 * H)).await;
        for t in [center - 25_000, center + 25_000] {
            writer.append("g1", t, &[Some(1.0), None]).await.unwrap();
        }
        writer.close().await.unwrap();
        let names = tstore_names(tmp.path());
        assert_eq!(names.len(), 2);
        make_missing(tmp.path(), &names[1]).await;

        let rows = [row(OPEN - H, OPEN), row(OPEN, OPEN + 2 * H)];
        let tags = [plain("t1")];
        let before = read(tmp.path(), &["g1"], &tags, &rows, 0).await;
        export(tmp.path(), &old, 1).await;
        remove_tstore_file(tmp.path(), &old);
        let after = read(tmp.path(), &["g1"], &tags, &rows, 0).await;
        if hidden {
            for err in [before.unwrap_err(), after.unwrap_err()] {
                assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
            }
            continue;
        }
        let before = before.unwrap();
        assert_eq!(before, after.unwrap());
        assert_eq!(before[0].unreadable.len(), 1);
        check_rows(&before[0], &samples, 10_000, Integration::None, false, None);
    }
}

/// #1437・#1628: タグが g1（1 秒周期）→ g2（2 秒周期）へ移った後に時計が戻り、同じ時刻の値が
/// 08:30 の行の境（1 分の桶）と、1 分の桶と 1 時間の桶の境の前後に両方ある。同じ時刻は後の g2 の
/// 値を採り、前の値も後の元から続ける。率の積算と有効な時間は、行ごとに採った元の周期で数える。
#[tokio::test]
async fn a_moved_tag_across_a_minute_boundary_uses_the_later_value_and_its_period() {
    const S: i64 = DAY1_START_MS;
    const OPEN: i64 = S + 30 * MIN;
    for center in [OPEN, S + H] {
        let tmp = TempDir::new("rows-minute-moved");
        let c = tag("c", None, 0);
        let old = store_config(vec![group("g1", 1_000, vec![c.clone()])]);
        let new = store_config(vec![group("g2", 2_000, vec![c])]);
        // 時刻 → (値, 採った元の周期)。
        let mut merged: std::collections::BTreeMap<i64, (f64, i64)> = Default::default();
        let writer = open_writer(tmp.path(), old, clock_at(S)).await;
        for i in -90..40 {
            let (t, v) = (center + i * 1_000, (900 + i) as f64);
            writer.append("g1", t, &[Some(v)]).await.unwrap();
            merged.insert(t, (v, 1_000));
        }
        writer.close().await.unwrap();
        let writer = open_writer(tmp.path(), new, clock_at(S + 2 * H)).await;
        for i in -10..50 {
            let (t, v) = (center + i * 2_000, ((950 + 7 * i) % 1000) as f64);
            writer.append("g2", t, &[Some(v)]).await.unwrap();
            merged.insert(t, (v, 2_000));
        }
        writer.close().await.unwrap();
        assert_eq!(tstore_names(tmp.path()).len(), 2);

        let rows = [row(OPEN - H, OPEN), row(OPEN, OPEN + 2 * H)];
        let rate = [RowTag {
            tag_key: "c".to_string(),
            integration: Integration::Rate { unit_ms: 1_000 },
        }];
        let mut before = None;
        let mut deltas = Vec::new();
        for (r, bounds) in rows.iter().enumerate() {
            let inside: Vec<(f64, i64)> = merged
                .range(bounds.start_ms..bounds.end_ms)
                .map(|(_, v)| *v)
                .collect();
            let mut delta = 0.0;
            for &(v, _) in &inside {
                if let Some(b) = before {
                    delta += if v < b { v - b + 1000.0 } else { v - b };
                }
                before = Some(v);
            }
            let sum: f64 = inside.iter().map(|v| v.0).sum();
            let integral: f64 = inside.iter().map(|(v, p)| v * *p as f64 / 1_000.0).sum();
            let valid: i64 = inside.iter().map(|v| v.1).sum();
            deltas.push((r, inside.len() as u64, sum, delta, integral, valid));
        }
        let ring_rows = [ring("c", 1000.0)];
        let groups = ["g1", "g2"];
        // 率は別の読みにする（1 つの読みに同じタグは 1 度だけ）。
        let integral = read(tmp.path(), &groups, &rate, &rows, 0).await.unwrap();
        let counter = three_ways(tmp.path(), &groups, &ring_rows, &rows, LOOKBACK_MS).await;
        let closed = read(tmp.path(), &groups, &rate, &rows, 0).await.unwrap();
        assert_eq!(integral, closed, "率も SQLite を消した後で同じ");
        for (r, count, sum, delta, wanted, valid) in deltas {
            let Some(got) = counter[0].rows[r].rolled.as_ref() else {
                assert_eq!(count, 0, "{r}");
                continue;
            };
            assert_eq!(got.count, count, "{r}");
            assert_eq!(got.mean, sum / count as f64, "{r}");
            assert_eq!(got.counter_delta, Some(delta), "{r}");
            assert_eq!(got.valid_ms, valid, "{r}");
            let rate = integral[0].rows[r].rolled.as_ref().unwrap();
            assert_eq!(rate.integral, Some(wanted), "{r}");
        }
    }
}

/// 2 進で割り切れない小数値でも、締める前・締めた後・SQLite を消した後で、和・平均・積算が
/// ビットまで同じ（`three_ways` は等しさで比べる）。生の値から計算した値とは丸めの範囲で合う。
#[tokio::test]
async fn fractional_values_are_the_same_before_and_after_closing() {
    let tmp = TempDir::new("rows-minute-fraction");
    const S: i64 = DAY1_START_MS;
    const OPEN: i64 = S + 30 * MIN;
    let config = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("v", None, 3), tag("c", None, 3)],
    )]);
    let writer = open_writer_with_large_buffer(tmp.path(), config, clock_at(S)).await;
    let mut samples = Vec::new();
    for i in 0..3 * 3_600_i64 {
        // 桁の大きく違う値を混ぜ、足す順で和の丸めが変わるようにする。
        let v = (i % 97) as f64 * 0.1 + if i % 13 == 0 { 1.0e9 / 3.0 } else { 1.0 / 7.0 };
        let c = (i as f64 * 0.37) % 1000.0;
        writer
            .append("g1", S + i * 1_000, &[Some(v), Some(c)])
            .await
            .unwrap();
        samples.push((S + i * 1_000, v, c));
    }
    writer.close().await.unwrap();
    let rows = [
        row(OPEN, OPEN + H),
        row(OPEN + H, OPEN + H + 7 * MIN),
        row(OPEN + H + 7 * MIN, S + 3 * H),
    ];
    let tags = [
        RowTag {
            tag_key: "v".to_string(),
            integration: Integration::Rate { unit_ms: H },
        },
        ring("c", 1000.0),
    ];
    let got = three_ways(tmp.path(), &["g1"], &tags, &rows, LOOKBACK_MS).await;
    let close = |a: f64, b: f64| assert!((a - b).abs() <= b.abs() * 1e-12 + 1e-9, "{a} {b}");
    let mut before = samples.iter().rfind(|s| s.0 < OPEN).map(|s| s.2);
    for (r, bounds) in rows.iter().enumerate() {
        let inside: Vec<_> = samples
            .iter()
            .filter(|s| (bounds.start_ms..bounds.end_ms).contains(&s.0))
            .collect();
        let sum: f64 = inside.iter().map(|s| s.1).sum();
        let v = got[0].rows[r].rolled.as_ref().unwrap();
        assert_eq!(v.count, inside.len() as u64);
        close(v.mean, sum / inside.len() as f64);
        close(v.integral.unwrap(), sum * 1_000.0 / H as f64);
        let mut delta = 0.0;
        for s in &inside {
            let b = before.unwrap();
            delta += if s.2 < b { s.2 - b + 1000.0 } else { s.2 - b };
            before = Some(s.2);
        }
        let c = got[1].rows[r].rolled.as_ref().unwrap();
        close(c.counter_delta.unwrap(), delta);
    }
}

/// リングカウンタの前の値の下限は、最初の行の頭のちょうど 31 日前（30 分 0 秒は使い、29 分 59 秒は
/// 使わない）。その間の一周と、行の境をまたぐ一周も数える。最初の行の頭の値は前の値にしない。
#[tokio::test]
async fn the_lookback_limit_is_exact_at_half_past() {
    const B: i64 = DAY1_START_MS + 30 * MIN;
    let config = store_config(vec![group("g1", 60_000, vec![tag("c", None, 0)])]);
    for with_limit in [false, true] {
        let tmp = TempDir::new("rows-minute-lookback");
        let old = B - LOOKBACK_MS;
        let writer = open_writer(tmp.path(), config.clone(), clock_at(old)).await;
        writer
            .append("g1", old - 1_000, &[Some(700.0)])
            .await
            .unwrap();
        if with_limit {
            writer.append("g1", old, &[Some(900.0)]).await.unwrap();
        }
        writer.close().await.unwrap();
        let writer = open_writer(tmp.path(), config.clone(), clock_at(B)).await;
        let mut samples = Samples::new();
        // 最初の値は 10（900 から一周）。行の境 B + 1 時間で 990 → 0 の一周。
        for i in 0..120 {
            let v = if i < 60 {
                10.0 + (i * 980 / 59) as f64
            } else {
                (i - 60) as f64
            };
            writer.append("g1", B + i * MIN, &[Some(v)]).await.unwrap();
            samples.push((B + i * MIN, v));
        }
        writer.close().await.unwrap();

        let rows = hours(B, 2);
        let tags = [ring("c", 1000.0)];
        let got = three_ways(tmp.path(), &["g1"], &tags, &rows, LOOKBACK_MS).await;
        let expected = with_limit.then_some((old, 900.0));
        assert_eq!(
            got[0].prev.as_ref().map(|p| (p.ptime_ms, p.value)),
            expected
        );
        assert_eq!(got[0].prev_not_found, !with_limit);
        let prev = expected.map(|p| p.1);
        check_rows(&got[0], &samples, MIN, tags[0].integration, false, prev);
        let deltas: Vec<f64> = got[0]
            .rows
            .iter()
            .map(|r| r.rolled.as_ref().unwrap().counter_delta.unwrap())
            .collect();
        let first = if with_limit { 110.0 + 980.0 } else { 980.0 };
        assert_eq!(deltas, [first, 10.0 + 59.0]);

        // さかのぼる窓は正時の行と同じ数（主の窓 1 つ + 31）を超えない。
        let query = with_archive(tmp.path());
        let session = query.rows_session();
        session
            .read_rows(&tag_keys(&["g1"]), &tags, &rows, LOOKBACK_MS)
            .await
            .unwrap();
        assert_eq!(session.loads(), 1 + 31);
    }
}

/// `kind` の集計の成果物の中身を壊す（大きさは同じで SHA-256 が印と合わない）。
fn corrupt(dir: &Path, manifest: &banto_tarchive::Manifest, kind: ArtifactKind) {
    let entry = manifest.files.iter().find(|e| e.kind == kind).unwrap();
    let path = month_path(dir, manifest).join(&entry.path);
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&path, bytes).unwrap();
}

/// 開くのは使う桶のある集計だけ: 1 分の集計が壊れていても正時の行は同じ値、境が正時でない行は
/// 誤り。1 時間の集計が壊れていても、1 分の桶だけの行は同じ値。
#[tokio::test]
async fn only_the_needed_aggregates_are_opened() {
    const S: i64 = DAY1_START_MS;
    let whole = hours(S, 3);
    let halves = vec![
        row(S, S + 30 * MIN),
        row(S + 30 * MIN, S + 90 * MIN),
        row(S + 90 * MIN, S + 150 * MIN),
    ];
    let tags = [plain("t1"), plain("t2")];
    for (kind, fine, broken) in [
        (ArtifactKind::Agg1m, &whole, &halves),
        (ArtifactKind::Agg1h, &halves, &whole),
    ] {
        let tmp = TempDir::new("rows-minute-needed");
        let names = write_hours(tmp.path()).await;
        let before = read(tmp.path(), &["g1"], &tags, fine, 0).await.unwrap();
        let manifest = export(tmp.path(), &names[0], 1).await;
        remove_tstore_file(tmp.path(), &names[0]);
        read(tmp.path(), &["g1"], &tags, broken, 0).await.unwrap();
        corrupt(tmp.path(), &manifest, kind);
        let after = read(tmp.path(), &["g1"], &tags, fine, 0).await.unwrap();
        assert_eq!(before, after, "{kind:?}");
        let err = read(tmp.path(), &["g1"], &tags, broken, 0)
            .await
            .unwrap_err();
        assert!(matches!(err, TsQueryError::Archive { .. }), "{err:?}");
    }
}
