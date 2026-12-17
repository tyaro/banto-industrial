//! 日報の読み出し（#1207 R3）のテスト。データファイルは期間 CSV のテストと同じ道具
//! （`TsWriter` + `ManualClock`）で作る。

use std::sync::Arc;

use banto_tstore::{ManualClock, StoreConfig, TsWriter};

use super::*;
use crate::collect::history::tests::{connection, group, group_config, tag, BASE_MS, OFFSET_MS};
use crate::db::init_db_memory;
use crate::test_support::TempDir;

fn field_names(err: BantoError) -> Vec<String> {
    match err {
        BantoError::Validation { field_errors } => {
            field_errors.into_iter().map(|e| e.field).collect()
        }
        other => panic!("Validation を期待したが {other:?}"),
    }
}

const H: i64 = DAILY_REPORT_BIN_MS;

#[test]
fn validation_table() {
    let req = validate_daily_report_request(&[3, 1, 3], 0, 24 * H).unwrap();
    assert_eq!(req.tag_ids(), &[3, 1], "重複は除き、順は保つ");
    assert!(validate_daily_report_request(&[1], 0, H).is_ok(), "1 時間");
    assert!(
        validate_daily_report_request(&[1], 0, 25 * H).is_ok(),
        "25 時間"
    );
    assert!(validate_daily_report_request(&[1, 2, 3, 4, 5, 6, 7, 8], 0, 24 * H).is_ok());

    let cases: Vec<(Result<DailyReportRequest, BantoError>, Vec<&str>)> = vec![
        (
            validate_daily_report_request(&[], 0, 24 * H),
            vec!["tagIds"],
        ),
        (
            validate_daily_report_request(&[1, 2, 3, 4, 5, 6, 7, 8, 9], 0, 24 * H),
            vec!["tagIds"],
        ),
        (validate_daily_report_request(&[1], 5, 5), vec!["toMs"]),
        (validate_daily_report_request(&[1], 10, 5), vec!["toMs"]),
        (validate_daily_report_request(&[1], 0, H - 1), vec!["toMs"]),
        (
            validate_daily_report_request(&[1], 0, 25 * H + 1),
            vec!["toMs"],
        ),
        (
            validate_daily_report_request(&[1], i64::MIN, i64::MAX),
            vec!["toMs"],
        ),
        (
            validate_daily_report_request(&[], 2, 1),
            vec!["tagIds", "toMs"],
        ),
    ];
    for (i, (result, expected)) in cases.into_iter().enumerate() {
        assert_eq!(
            field_names(result.expect_err(&format!("ケース {i} が通っている"))),
            expected,
            "ケース {i}"
        );
    }
}

#[test]
fn wire_shape() {
    let stat = DailyReportStat {
        min: 1.0,
        max: 3.0,
        avg: 2.0,
        count: 3,
    };
    let readout = Readout::Ready {
        data: CollectDailyReport {
            from_ms: 1,
            to_ms: 2,
            interval_ms: DAILY_REPORT_BIN_MS,
            tags: vec![DailyReportTag {
                tag_id: 7,
                simulation: true,
                unit: Some("kPa".to_string()),
                unit_spans: vec![HistoryUnitSpan {
                    from_ms: 1,
                    to_ms: 1,
                    unit: None,
                }],
            }],
            unknown_tag_ids: vec![9],
            hours: vec![DailyReportHour {
                t_ms: 1,
                values: vec![Some(stat), None],
            }],
            day: vec![Some(stat)],
        },
    };
    assert_eq!(
        serde_json::to_value(&readout).unwrap(),
        serde_json::json!({
            "state": "ready",
            "data": {
                "fromMs": 1, "toMs": 2, "intervalMs": 3_600_000,
                "tags": [{ "tagId": 7, "simulation": true, "unit": "kPa",
                           "unitSpans": [{ "fromMs": 1, "toMs": 1, "unit": null }] }],
                "unknownTagIds": [9],
                "hours": [{ "tMs": 1, "values": [
                    { "min": 1.0, "max": 3.0, "avg": 2.0, "count": 3 }, null
                ] }],
                "day": [{ "min": 1.0, "max": 3.0, "avg": 2.0, "count": 3 }]
            }
        })
    );
}

// --- データファイルを読む ---------------------------------------------------

struct Fixture {
    pool: SqlitePool,
    svc: CollectorService,
    _dir: TempDir,
    a1: i64,
    b1: i64,
    s1: i64,
}

/// グループ A（`a1`）: +0h=10、+30m=20、+1h=30、+2h=40、**+3h ちょうど=999**、
/// **+4h ちょうど=+∞**。グループ B（`b1`）は +1h に 5 だけ。グループ S（シミュ）は無記録。
async fn fixture() -> Fixture {
    let dir = TempDir::new();
    let data_dir = dir.path().join("data");
    let pool = init_db_memory().await.expect("init_db_memory");
    let real = connection(&pool, "real", false).await;
    let sim = connection(&pool, "sim", true).await;
    let grp_a = group(&pool, "A", real, 1000).await;
    let grp_b = group(&pool, "B", real, 2000).await;
    let grp_s = group(&pool, "S", sim, 1000).await;
    let a1 = tag(&pool, "a1", grp_a).await;
    let b1 = tag(&pool, "b1", grp_b).await;
    let s1 = tag(&pool, "s1", grp_s).await;

    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    let writer = TsWriter::open(
        &data_dir,
        StoreConfig {
            groups: vec![
                group_config(grp_a, 1000, &[a1]),
                group_config(grp_b, 2000, &[b1]),
            ],
        },
        clock,
    )
    .await
    .expect("writer を開ける");
    for (offset, value) in [
        (0, 10.0),
        (30 * 60_000, 20.0),
        (H, 30.0),
        (2 * H, 40.0),
        (3 * H, 999.0),
        (4 * H, f64::INFINITY),
    ] {
        writer
            .append(&format!("grp:{grp_a}"), BASE_MS + offset, &[Some(value)])
            .await
            .unwrap();
    }
    writer
        .append(&format!("grp:{grp_b}"), BASE_MS + H, &[Some(5.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();
    let svc = CollectorService::new(pool.clone(), data_dir, crate::test_support::drivers());
    Fixture {
        pool,
        svc,
        _dir: dir,
        a1,
        b1,
        s1,
    }
}

fn st(min: f64, max: f64, avg: f64, count: i64) -> Option<DailyReportStat> {
    Some(DailyReportStat {
        min,
        max,
        avg,
        count,
    })
}

async fn ready(svc: &CollectorService, request: &DailyReportRequest) -> CollectDailyReport {
    match svc.daily_report(request).await.expect("検証エラーではない") {
        Readout::Ready { data } => data,
        other => panic!("ready を期待したが {other:?}"),
    }
}

/// 3 時間の「日」`[BASE, BASE+3h)`: 時間ごとの統計量と日の合計。`toMs` ちょうどの
/// サンプル（999）は合計にも 4 本目の区間にも入らない。B（別グループ）・
/// シミュレーション・居ないタグもそれぞれ期待どおり。
///
/// 反証: tsquery に `toMs` をそのまま渡すと、999 が a1 の max に入り、区間も
/// 4 本になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hours_and_day_exclude_the_end_instant() {
    let f = fixture().await;
    let unknown = 999_999;
    let request =
        validate_daily_report_request(&[f.b1, unknown, f.a1, f.s1], BASE_MS, BASE_MS + 3 * H)
            .unwrap();
    let data = ready(&f.svc, &request).await;

    assert_eq!(data.interval_ms, H);
    assert_eq!(data.unknown_tag_ids, vec![unknown]);
    let cols: Vec<(i64, bool)> = data.tags.iter().map(|t| (t.tag_id, t.simulation)).collect();
    assert_eq!(cols, vec![(f.b1, false), (f.a1, false), (f.s1, true)]);

    assert_eq!(data.hours.len(), 3, "toMs ちょうどの時刻の 4 本目は出ない");
    for (i, hour) in data.hours.iter().enumerate() {
        assert_eq!(hour.t_ms, BASE_MS + i as i64 * H);
    }
    assert_eq!(
        data.hours[0].values,
        vec![None, st(10.0, 20.0, 15.0, 2), None]
    );
    assert_eq!(
        data.hours[1].values,
        vec![st(5.0, 5.0, 5.0, 1), st(30.0, 30.0, 30.0, 1), None]
    );
    assert_eq!(
        data.hours[2].values,
        vec![None, st(40.0, 40.0, 40.0, 1), None]
    );

    // 日の合計: 999（toMs ちょうど）は入らない。
    assert_eq!(
        data.day,
        vec![st(5.0, 5.0, 5.0, 1), st(10.0, 40.0, 25.0, 4), None]
    );
    f.pool.close().await;
}

/// 日の合計は時間の行と同じ 1 回の読み出しから組むので、必ず一致する:
/// 件数は時間の件数の和、最小・最大は時間の最小の最小・最大の最大、平均は件数の重みつき。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn day_totals_agree_with_hour_rows() {
    let f = fixture().await;
    let request = validate_daily_report_request(&[f.a1, f.b1], BASE_MS, BASE_MS + 3 * H).unwrap();
    let data = ready(&f.svc, &request).await;
    for (column, day) in data.day.iter().enumerate() {
        let hours: Vec<DailyReportStat> =
            data.hours.iter().filter_map(|h| h.values[column]).collect();
        let day = day.expect("サンプルがある");
        assert_eq!(day.count, hours.iter().map(|h| h.count).sum::<i64>());
        assert_eq!(
            day.min,
            hours.iter().map(|h| h.min).fold(f64::INFINITY, f64::min)
        );
        assert_eq!(
            day.max,
            hours
                .iter()
                .map(|h| h.max)
                .fold(f64::NEG_INFINITY, f64::max)
        );
        let weighted = hours.iter().map(|h| h.avg * h.count as f64).sum::<f64>() / day.count as f64;
        assert!(
            (day.avg - weighted).abs() < 1e-9,
            "{} vs {weighted}",
            day.avg
        );
    }
    // a1 は 3 つの時間にまたがる（10,20 / 30 / 40）。
    assert_eq!(data.day[0], st(10.0, 40.0, 25.0, 4));
    f.pool.close().await;
}

/// 非有限は欠測と同じ `null`: +∞ を含む区間と、それを含む日の合計。+∞ が
/// `toMs` ちょうどなら入らない（4 時間の日は有限、5 時間の日は `null`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_finite_is_null_and_end_instant_is_excluded() {
    let f = fixture().await;
    let four = validate_daily_report_request(&[f.a1], BASE_MS, BASE_MS + 4 * H).unwrap();
    let data = ready(&f.svc, &four).await;
    assert_eq!(data.hours.len(), 4);
    assert_eq!(data.hours[3].values, vec![st(999.0, 999.0, 999.0, 1)]);
    assert_eq!(
        data.day,
        vec![st(
            10.0,
            999.0,
            (10.0 + 20.0 + 30.0 + 40.0 + 999.0) / 5.0,
            5
        )]
    );

    let five = validate_daily_report_request(&[f.a1], BASE_MS, BASE_MS + 5 * H).unwrap();
    let data = ready(&f.svc, &five).await;
    assert_eq!(data.hours.len(), 5);
    assert_eq!(data.hours[4].values, vec![None], "+∞ だけの区間は null");
    assert_eq!(data.day, vec![None], "+∞ を含む合計は null");
    f.pool.close().await;
}

/// 23 時間・25 時間・半端な幅: 区間は `ceil(幅 / 1 時間)` 本。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bin_count_follows_the_window() {
    let f = fixture().await;
    for (width, bins) in [
        (23 * H, 23),
        (25 * H, 25),
        (H, 1),
        (H + 1, 2),
        (90 * 60_000, 2),
    ] {
        let request = validate_daily_report_request(&[f.a1], BASE_MS, BASE_MS + width).unwrap();
        let data = ready(&f.svc, &request).await;
        assert_eq!(data.hours.len(), bins, "幅 {width}");
    }
    f.pool.close().await;
}

/// データファイルが無い・タグが全部居ない: `ready`（時間の行は全部 `null`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_data_is_ready_with_null_rows() {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let t = tag(&pool, "t", grp).await;
    let svc = CollectorService::new(
        pool.clone(),
        dir.path().join("never-created"),
        crate::test_support::drivers(),
    );
    let request = validate_daily_report_request(&[t], BASE_MS, BASE_MS + 24 * H).unwrap();
    let data = ready(&svc, &request).await;
    assert_eq!(data.hours.len(), 24);
    assert!(data.hours.iter().all(|h| h.values == vec![None]));
    assert_eq!(data.day, vec![None]);

    let unknown = validate_daily_report_request(&[424_242], BASE_MS, BASE_MS + 24 * H).unwrap();
    let data = ready(&svc, &unknown).await;
    assert!(data.tags.is_empty() && data.day.is_empty());
    assert_eq!(data.hours.len(), 24);
    assert!(data.hours.iter().all(|h| h.values.is_empty()));
    assert_eq!(data.unknown_tag_ids, vec![424_242]);
    pool.close().await;
}

/// 日の途中でタグの単位を変えた日（`MPa` の後に設定を変えて `kPa`、同じ日の 2 つのファイル。
/// 今のタグの単位は `kPa`）の日報は断らず（200）、値は保存したまま（1 と 1000 を換算せずに
/// 集計）、`tags[].unit` は今の単位、`unitSpans` に `MPa`（0 時の区間）・`kPa`（2 時の区間）が
/// 出る（画面の注記の材料。#1306、2026-12-07 オーナー決定）。変える前だけの窓は `MPa` だけ。
///
/// 反証: 範囲全体で単位を確かめて断る（前の約束）と、422 になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_unit_changed_within_the_day_is_reported_with_unit_spans() {
    let dir = TempDir::new();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let tag_id = tag(&pool, "a1", grp).await;
    sqlx::query("UPDATE tags SET unit = 'kPa' WHERE id = ?")
        .bind(tag_id)
        .execute(&pool)
        .await
        .unwrap();
    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    for (start, unit, value) in [(0_i64, "MPa", 1.0), (2 * H, "kPa", 1000.0)] {
        let mut config = group_config(grp, 1000, &[tag_id]);
        config.tags[0].unit = Some(unit.to_string());
        let writer = TsWriter::open(
            &data,
            StoreConfig {
                groups: vec![config],
            },
            clock.clone(),
        )
        .await
        .expect("writer を開ける");
        for k in 0..3_i64 {
            writer
                .append(
                    &format!("grp:{grp}"),
                    BASE_MS + start + k * 1000,
                    &[Some(value)],
                )
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
        clock.advance_ms(2 * H);
    }
    let svc = CollectorService::new(pool.clone(), data, crate::test_support::drivers());
    let kpa = Some("kPa".to_string());

    let day = validate_daily_report_request(&[tag_id], BASE_MS, BASE_MS + 3 * H).unwrap();
    let report = ready(&svc, &day).await;
    assert_eq!(report.tags[0].unit, kpa);
    assert_eq!(
        report.tags[0].unit_spans,
        vec![
            HistoryUnitSpan {
                from_ms: BASE_MS,
                to_ms: BASE_MS,
                unit: Some("MPa".to_string()),
            },
            HistoryUnitSpan {
                from_ms: BASE_MS + 2 * H,
                to_ms: BASE_MS + 2 * H,
                unit: kpa.clone(),
            },
        ]
    );
    assert_eq!(report.hours[0].values, vec![st(1.0, 1.0, 1.0, 3)]);
    assert_eq!(report.hours[2].values, vec![st(1000.0, 1000.0, 1000.0, 3)]);
    assert_eq!(report.day, vec![st(1.0, 1000.0, 500.5, 6)]);

    let before = validate_daily_report_request(&[tag_id], BASE_MS, BASE_MS + H).unwrap();
    let report = ready(&svc, &before).await;
    assert_eq!(report.day, vec![st(1.0, 1.0, 1.0, 3)]);
    assert_eq!(report.tags[0].unit, kpa);
    assert_eq!(report.tags[0].unit_spans.len(), 1);
    assert_eq!(report.tags[0].unit_spans[0].unit.as_deref(), Some("MPa"));
    pool.close().await;
}

// --- 2 段目（#1306 読み出し ④）-------------------------------------------------

/// 締める巡回の時刻（BASE_MS の日の翌日 1 時）。
const CLOSE_AT_MS: i64 = BASE_MS + 13 * H;

/// BASE_MS の日の 1 グループ（1s 周期）の置き場。`svc` は置き場の種類に合わせて作る。
struct Archived {
    pool: SqlitePool,
    svc: CollectorService,
    place: banto_tstore::DataPlace,
    data: std::path::PathBuf,
    tag_id: i64,
    group_id: i64,
    _keep: (TempDir, Option<banto_safe_root::SafeRoot>),
}

/// BASE_MS の日に 1 グループ（1s 周期）へ、`files` の要素ごとに書き手を開き直して 1 つの
/// ファイル（2 つ目以降は時計を 1 時間ずつ進め、単位を `u<番号>` に変えて別のファイルにする）に
/// `(BASE_MS からのミリ秒, 値)` を書く。
/// 締めるのは [`Archived::close`]。`managed` が `Some` ならサービスの置き場（握ったフォルダ）。
async fn written(managed: Option<banto_safe_root::Mode>, files: &[&[(i64, f64)]]) -> Archived {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let tag_id = tag(&pool, "a1", grp).await;
    let (data, place, root) = match managed {
        None => {
            let data = dir.path().join("data");
            std::fs::create_dir_all(&data).unwrap();
            let place = banto_tstore::DataPlace::Path(data.clone());
            (data, place, None)
        }
        Some(mode) => {
            let (root, held) = banto_historian::test_support::held_data(dir.path(), mode);
            let data = held.final_path().to_path_buf();
            let place = banto_tstore::DataPlace::Managed {
                dir: held,
                expected: None,
            };
            (data, place, Some(root))
        }
    };
    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    for (index, rows) in files.iter().enumerate() {
        let mut config = group_config(grp, 1000, &[tag_id]);
        if index > 0 {
            clock.advance_ms(H);
            // 構成が同じだと書き手は同じファイルへ続けて書く（同じ時刻は置き換わる）ので、
            // 単位を変えて別のファイル（連番）にする。
            config.tags[0].unit = Some(format!("u{index}"));
        }
        let writer = TsWriter::open(
            &data,
            StoreConfig {
                groups: vec![config],
            },
            clock.clone(),
        )
        .await
        .expect("writer を開ける");
        for &(offset, value) in rows.iter() {
            writer
                .append(&format!("grp:{grp}"), BASE_MS + offset, &[Some(value)])
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
    }

    let drivers = crate::test_support::drivers();
    let svc = match &place {
        banto_tstore::DataPlace::Path(_) => {
            CollectorService::new(pool.clone(), data.clone(), drivers)
        }
        banto_tstore::DataPlace::Managed { dir, .. } => CollectorService::new_for_service(
            pool.clone(),
            data.clone(),
            drivers,
            dir.clone(),
            None,
        ),
    };
    Archived {
        pool,
        svc,
        place,
        data,
        tag_id,
        group_id: grp,
        _keep: (dir, root),
    }
}

impl Archived {
    /// 翌日 1 時に締めて、BASE_MS の日を 2 段目へ書き出す。
    async fn close(&self) {
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let report = banto_historian::archive::close_pass(
            &self.place,
            &ManualClock::new(CLOSE_AT_MS, OFFSET_MS),
            &[],
            &stop,
        )
        .await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(!report.exported.is_empty(), "締めた日が 2 段目へ出る");
    }

    fn day_request(&self) -> DailyReportRequest {
        validate_daily_report_request(&[self.tag_id], BASE_MS, BASE_MS + 3 * H).unwrap()
    }

    /// tstore の日付ファイル（SQLite 本体・`-wal`・`-shm`）を消す。2 段目（`archive/`）は残す。
    fn delete_sqlite(&self) {
        for entry in std::fs::read_dir(&self.data).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    /// 2 段目の生の値の Parquet すべてに `f` を当て、当てた数を返す。
    fn each_parquet(&self, mut f: impl FnMut(&std::path::Path)) -> usize {
        let mut count = 0;
        let mut stack = vec![self.data.join(banto_historian::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    f(&p);
                    count += 1;
                }
            }
        }
        count
    }
}

/// 422（`fromMs`、2 段目が読めない文言）であること。
fn assert_archive_422(err: BantoError) {
    match err {
        BantoError::Validation { field_errors } => {
            assert_eq!(field_errors.len(), 1);
            assert_eq!(field_errors[0].field, "fromMs");
            assert_eq!(field_errors[0].message, ARCHIVE_UNREADABLE_MESSAGE);
        }
        other => panic!("Validation を期待したが {other:?}"),
    }
}

/// 締めて 2 段目へ書き出した日の日報は、SQLite がある間と同じ値で、SQLite を消した後も
/// 同じ値（2 段目から読めている裏づけ）。パスと握ったフォルダの両方。
///
/// 反証: 日報が 2 段目を読まない（置き場を渡さない）と、SQLite を消した後の値が全部 `null`
/// になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_day_reads_the_same_from_the_second_tier_after_sqlite_is_gone() {
    let mut cases = vec![("Path", None)];
    for mode in banto_historian::test_support::modes() {
        cases.push(("Managed", Some(mode)));
    }
    let rows: &[(i64, f64)] = &[(0, 10.0), (1_000, 20.0), (H, 30.0), (2 * H + 5_000, -4.5)];
    for (label, managed) in cases {
        let a = written(managed, &[rows]).await;
        a.close().await;
        let request = a.day_request();
        let before = ready(&a.svc, &request).await;
        assert_eq!(before.hours.len(), 3, "{label}");
        assert_eq!(
            before.hours[0].values,
            vec![st(10.0, 20.0, 15.0, 2)],
            "{label}"
        );
        assert_eq!(before.hours[2].values, vec![st(-4.5, -4.5, -4.5, 1)]);
        assert_eq!(before.day, vec![st(-4.5, 30.0, 13.875, 4)], "{label}");

        a.delete_sqlite();
        let after = ready(&a.svc, &request).await;
        assert_eq!(
            after, before,
            "{label}: SQLite が無くても 2 段目から同じ日報"
        );
        a.pool.close().await;
    }
}

/// 2 段目の成果物が壊れていて SQLite も無い日、生の値の Parquet が欠けて SQLite も無い日は、
/// 空でも `Unavailable` でもなく 422（`fromMs`）で区別する。記録の無い日は今までどおり
/// `Ready` で全部 `null`。
///
/// 反証: `Archive` を `Store` と同じ扱い（`Unavailable`）にする、または `BinnedStats::gaps` を
/// 見ないと落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_or_missing_second_tier_day_is_a_422() {
    let rows: &[(i64, f64)] = &[(0, 1.0), (1_000, 2.0)];

    // 壊れた成果物。
    let a = written(None, &[rows]).await;
    a.close().await;
    let corrupted = a.each_parquet(|p| {
        let mut bytes = std::fs::read(p).unwrap();
        let mid = bytes.len() / 2;
        for b in &mut bytes[mid..mid + 16] {
            *b ^= 0xFF;
        }
        std::fs::write(p, bytes).unwrap();
    });
    assert!(corrupted >= 1, "壊す成果物がある");
    a.delete_sqlite();
    assert_archive_422(
        a.svc
            .daily_report(&a.day_request())
            .await
            .expect_err("読めない元は誤りにする"),
    );
    // 記録の無い日（2 段目の印も掛からない）は Ready で全部 null。
    let empty = validate_daily_report_request(
        &[a.tag_id],
        BASE_MS + 10 * 86_400_000,
        BASE_MS + 10 * 86_400_000 + 3 * H,
    )
    .unwrap();
    let none = ready(&a.svc, &empty).await;
    assert_eq!(none.day, vec![None]);
    a.pool.close().await;

    // 欠けた成果物（印は残る）。
    let a = written(None, &[rows]).await;
    a.close().await;
    assert!(a.each_parquet(|p| std::fs::remove_file(p).unwrap()) >= 1);
    a.delete_sqlite();
    assert_archive_422(
        a.svc
            .daily_report(&a.day_request())
            .await
            .expect_err("欠けた元は誤りにする"),
    );
    a.pool.close().await;

    // ほかの読めない理由は今までどおり Unavailable。
    assert!(matches!(
        map_read_error(DailyReportReadError::Registry(sqlx::Error::RowNotFound)),
        Ok(Readout::Unavailable)
    ));
}

/// 移行試験（#1306 読み出し ④、オーナーの宿題）: 時計の変更などで同じ日の 2 つの tstore の
/// ファイルの時刻が重なる（旧 10・新 20 が同じ時刻）。置き場ありで読む日報は、締める前（SQLite）
/// も、締めて SQLite を消した後（Parquet）も**後勝ち**で同じ値（件数 1・平均 20）。置き場なしの
/// `read_binned_stats`（`sum_tstore_files`）は両方を足す（件数 2・平均 15）。この差は意図したもの
/// （モジュール doc「2 段目」）。重ならない時刻の旧い行（1 時の 1）は残る。
///
/// 反証: 日報を置き場なしで読むと、締める前の 0 時が件数 2・平均 15 になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_files_take_the_later_row_before_and_after_the_second_tier() {
    let old: &[(i64, f64)] = &[(0, 10.0), (H, 1.0)];
    let new: &[(i64, f64)] = &[(0, 20.0)];
    let a = written(None, &[old, new]).await;
    let request = a.day_request();

    // 置き場なしの経路（変えない）は両方の行を足す。
    let plain = TsQuery::with_place(a.place.clone())
        .read_binned_stats(
            &format!("grp:{}", a.group_id),
            &[format!("tag:{}", a.tag_id)],
            BASE_MS,
            BASE_MS + 3 * H - 1,
            DAILY_REPORT_BIN_MS,
        )
        .await
        .unwrap();
    let first = plain.bins[0].tags[0].expect("0 時に値がある");
    assert_eq!(
        (first.count, first.avg),
        (2, 15.0),
        "置き場なしは両方を足す: {plain:?}"
    );

    let expected_hour0 = vec![st(20.0, 20.0, 20.0, 1)];
    let expected_hour1 = vec![st(1.0, 1.0, 1.0, 1)];
    let expected_day = vec![st(1.0, 20.0, 10.5, 2)];

    let before = ready(&a.svc, &request).await;
    assert_eq!(before.hours[0].values, expected_hour0, "締める前も後勝ち");
    assert_eq!(before.hours[1].values, expected_hour1);
    assert_eq!(before.day, expected_day);

    a.close().await;
    let closed = ready(&a.svc, &request).await;
    assert_eq!(closed, before, "締めた後（SQLite あり）も同じ");

    a.delete_sqlite();
    let after = ready(&a.svc, &request).await;
    assert_eq!(after, before, "SQLite を消した後（Parquet）も後勝ちで同じ");
    a.pool.close().await;
}
