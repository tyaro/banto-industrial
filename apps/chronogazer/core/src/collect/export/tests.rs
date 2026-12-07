//! 期間指定出力の読み出し（#1207 R3 PR2）のテスト。データファイルは履歴の
//! テストと同じ道具（`TsWriter` + `ManualClock`）で作る。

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

// --- 検証 ---------------------------------------------------------------------

#[test]
fn validation_table() {
    let ok = |tags: &[i64], f: i64, t: i64, mode: &str, iv: Option<i64>| {
        let stat = (mode == "interval").then_some("avg");
        validate_export_request(tags, f, t, mode, iv, stat)
    };
    let with_stat = |mode: &str, iv: Option<i64>, stat: Option<&str>| {
        validate_export_request(&[1], 0, 1, mode, iv, stat)
    };
    // 通る形。stat は interval でだけ要り、それぞれ選ばれる。
    for (name, expected) in [
        ("avg", ExportStat::Avg),
        ("min", ExportStat::Min),
        ("max", ExportStat::Max),
    ] {
        let req = with_stat("interval", Some(1000), Some(name)).unwrap();
        assert_eq!(req.stat, Some(expected));
    }
    assert_eq!(with_stat("raw", None, None).unwrap().stat, None);
    let req = ok(&[3, 1, 3], 0, 10, "raw", None).unwrap();
    assert_eq!(req.tag_ids(), &[3, 1], "重複は除き、順は保つ");
    assert!(ok(&[1], 5, 5, "raw", None).is_ok(), "from == to は通る");
    assert!(ok(&[1], 0, HISTORY_MAX_WINDOW_MS, "raw", None).is_ok());
    assert!(ok(&[1], 0, 10_000, "interval", Some(1000)).is_ok());
    // ちょうど 10 万区間は通る。
    assert!(ok(&[1], 0, 99_999 * 1000, "interval", Some(1000)).is_ok());

    let cases: Vec<(Result<ExportRequest, BantoError>, Vec<&str>)> = vec![
        (ok(&[], 0, 1, "raw", None), vec!["tagIds"]),
        (
            ok(&[1, 2, 3, 4, 5, 6, 7, 8, 9], 0, 1, "raw", None),
            vec!["tagIds"],
        ),
        (ok(&[1], 2, 1, "raw", None), vec!["toMs"]),
        (
            ok(&[1], 0, HISTORY_MAX_WINDOW_MS + 1, "raw", None),
            vec!["toMs"],
        ),
        (ok(&[1], 0, 1, "csv", None), vec!["mode"]),
        (ok(&[1], 0, 1, "", None), vec!["mode"]),
        (ok(&[1], 0, 1, "raw", Some(1000)), vec!["intervalMs"]),
        (ok(&[1], 0, 1, "interval", None), vec!["intervalMs"]),
        (ok(&[1], 0, 1, "interval", Some(999)), vec!["intervalMs"]),
        (ok(&[1], 0, 1, "interval", Some(0)), vec!["intervalMs"]),
        (ok(&[1], 0, 1, "interval", Some(-5)), vec!["intervalMs"]),
        (with_stat("interval", Some(1000), None), vec!["stat"]),
        (
            with_stat("interval", Some(1000), Some("median")),
            vec!["stat"],
        ),
        (with_stat("interval", Some(1000), Some("AVG")), vec!["stat"]),
        (with_stat("interval", Some(1000), Some("")), vec!["stat"]),
        (with_stat("raw", None, Some("avg")), vec!["stat"]),
        // intervalMs と stat の誤りは両方並ぶ。
        (
            with_stat("interval", Some(5), Some("x")),
            vec!["intervalMs", "stat"],
        ),
        // 区間の数 = 100001 > 10 万。
        (
            ok(&[1], 0, 100_000 * 1000, "interval", Some(1000)),
            vec!["intervalMs"],
        ),
        // 複数の誤りは全部並ぶ。
        (ok(&[], 2, 1, "x", Some(1)), vec!["tagIds", "toMs", "mode"]),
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
    let readout = Readout::Ready {
        data: CollectExport {
            from_ms: 1,
            to_ms: 2,
            mode: ExportMode::Interval,
            interval_ms: Some(1000),
            stat: Some(ExportStat::Max),
            tags: vec![
                ExportTag {
                    tag_id: 7,
                    simulation: true,
                    unit: None,
                },
                ExportTag {
                    tag_id: 8,
                    simulation: false,
                    unit: Some("kPa".to_string()),
                },
            ],
            unknown_tag_ids: vec![9],
            rows: vec![ExportRow {
                t_ms: 1,
                values: vec![Some(3.0), None],
            }],
        },
    };
    assert_eq!(
        serde_json::to_value(&readout).unwrap(),
        serde_json::json!({
            "state": "ready",
            "data": {
                "fromMs": 1, "toMs": 2, "mode": "interval", "intervalMs": 1000, "stat": "max",
                "tags": [
                    { "tagId": 7, "simulation": true, "unit": null },
                    { "tagId": 8, "simulation": false, "unit": "kPa" }
                ],
                "unknownTagIds": [9],
                "rows": [{ "tMs": 1, "values": [3.0, null] }]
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

/// グループ A（1s 周期、`a1` = k、k = 5 だけ +∞）は 0..10 秒の全部、
/// グループ B（2s 周期、`b1` = 100 + k）は偶数秒だけ、グループ S（シミュ）は無記録。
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
    for k in 0..10_i64 {
        let t = BASE_MS + k * 1000;
        let v = if k == 5 { f64::INFINITY } else { k as f64 };
        writer
            .append(&format!("grp:{grp_a}"), t, &[Some(v)])
            .await
            .unwrap();
        if k % 2 == 0 {
            writer
                .append(&format!("grp:{grp_b}"), t, &[Some(100.0 + k as f64)])
                .await
                .unwrap();
        }
    }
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

fn v(x: f64) -> Option<f64> {
    Some(x)
}

async fn ready(svc: &CollectorService, request: &ExportRequest) -> CollectExport {
    match svc.export(request).await.expect("検証エラーではない") {
        Readout::Ready { data } => data,
        other => panic!("ready を期待したが {other:?}"),
    }
}

/// 生の値: 2 つのグループを時刻でマージして 1 枚の横持ちにする。B は偶数秒だけ
/// なので奇数秒は `null`。+∞ は `null`。居ないタグは `unknownTagIds`、
/// シミュレーションのタグは列に居て `simulation: true`・全部 `null`。
///
/// 反証: グループごとに行を作って連結する（時刻でマージしない）と行数が 15 に
/// なって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_rows_are_merged_across_groups_by_time() {
    let f = fixture().await;
    let unknown = 999_999;
    let request = validate_export_request(
        &[f.b1, unknown, f.a1, f.s1],
        BASE_MS,
        BASE_MS + 9_999,
        "raw",
        None,
        None,
    )
    .unwrap();
    let data = ready(&f.svc, &request).await;

    assert_eq!(data.mode, ExportMode::Raw);
    assert_eq!(data.interval_ms, None);
    assert_eq!(data.stat, None);
    assert_eq!(data.unknown_tag_ids, vec![unknown]);
    let cols: Vec<(i64, bool)> = data.tags.iter().map(|t| (t.tag_id, t.simulation)).collect();
    assert_eq!(cols, vec![(f.b1, false), (f.a1, false), (f.s1, true)]);

    assert_eq!(data.rows.len(), 10, "A の 10 時刻に B の 5 時刻が重なる");
    for (k, row) in data.rows.iter().enumerate() {
        let k = k as i64;
        assert_eq!(row.t_ms, BASE_MS + k * 1000, "昇順・重複なし");
        let b = if k % 2 == 0 {
            v(100.0 + k as f64)
        } else {
            None
        };
        let a = if k == 5 { None } else { v(k as f64) };
        assert_eq!(row.values, vec![b, a, None], "k = {k}");
    }
    f.pool.close().await;
}

/// 間隔: 2 秒幅、`stat` ごとに選ばれる数値が違う。全区間の行が出て、サンプルの無い区間（範囲の後ろ）は全部 `null`。
/// +∞ を含む区間の `a1` は `null`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interval_rows_include_gaps_and_aggregate() {
    let f = fixture().await;
    // 0..14 秒を 2 秒ごと = 8 区間（10〜14 秒は無記録）。
    let request = validate_export_request(
        &[f.a1, f.b1],
        BASE_MS,
        BASE_MS + 14_000,
        "interval",
        Some(2000),
        Some("avg"),
    )
    .unwrap();
    let data = ready(&f.svc, &request).await;
    assert_eq!(data.stat, Some(ExportStat::Avg));
    assert_eq!(data.mode, ExportMode::Interval);
    assert_eq!(data.interval_ms, Some(2000));
    assert_eq!(data.rows.len(), 8);
    for (i, row) in data.rows.iter().enumerate() {
        assert_eq!(row.t_ms, BASE_MS + i as i64 * 2000);
    }
    // 区間 0: a1 = {0,1} -> avg 0.5、b1 = {100}。
    assert_eq!(data.rows[0].values, vec![v(0.5), v(100.0)]);
    // 区間 2: a1 = {4, +∞} -> avg は非有限なので null、b1 = {104}。
    assert_eq!(data.rows[2].values, vec![None, v(104.0)]);
    // 区間 5 以降: 無記録の隙間。行はあり、全部 null。
    for row in &data.rows[5..] {
        assert_eq!(row.values, vec![None, None]);
    }
    // 同じ区間 0 を min・max で読むと、選んだ統計量だけが出る。
    // 区間 2 の a1 = {4, +∞} は、選んだ統計量が有限（min = 4）のときだけ値が出る。
    for (stat, expected, gap_bin) in [("min", 0.0, v(4.0)), ("max", 1.0, None)] {
        let request = validate_export_request(
            &[f.a1, f.b1],
            BASE_MS,
            BASE_MS + 14_000,
            "interval",
            Some(2000),
            Some(stat),
        )
        .unwrap();
        let data = ready(&f.svc, &request).await;
        assert_eq!(data.rows[0].values, vec![v(expected), v(100.0)], "{stat}");
        assert_eq!(data.rows[2].values, vec![gap_bin, v(104.0)], "{stat}");
    }
    f.pool.close().await;
}

/// 行数の上限: 生の値は**グループをまたいだ合計**が上限を超えたら打ち切る
/// （小さい上限を渡して確かめる）。`export` はこれを `toMs` の検証エラーにする。
///
/// 反証: 合計ではなくグループごとに上限を掛けると、A 10 行 + B 5 行（上限 12）が
/// 通って落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_row_budget_is_shared_across_groups() {
    let f = fixture().await;
    let query = TsQuery::with_place(f.svc.inner.ctx.data_place());
    let request =
        validate_export_request(&[f.a1, f.b1], BASE_MS, BASE_MS + 9_999, "raw", None, None)
            .unwrap();
    for limit in [4, 12] {
        let err = read_export(&f.pool, &query, &request, limit, usize::MAX)
            .await
            .expect_err("上限を超えるのに通っている");
        assert!(
            matches!(err, ExportReadError::TooManyRows),
            "{limit}: {err}"
        );
    }
    // 合計ちょうど（10 + 5）なら通る。
    let ok = read_export(&f.pool, &query, &request, 15, usize::MAX)
        .await
        .unwrap();
    assert_eq!(ok.rows.len(), 10);
    assert!(TOO_MANY_ROWS_MESSAGE.contains("10 万行"));
    // `export` が使う写し: 行数超過だけが利用者向けの検証エラー（`toMs`）、
    // それ以外の失敗は `Unavailable`。
    assert_eq!(
        field_names(map_read_error(ExportReadError::TooManyRows).expect_err("検証エラー")),
        vec!["toMs"]
    );
    assert!(matches!(
        map_read_error(ExportReadError::Registry(sqlx::Error::RowNotFound)),
        Ok(Readout::Unavailable)
    ));
    f.pool.close().await;
}

/// 値の数（行 × 列）の上限: 行数の上限の内でも値の数で止まり、文言が値の数のものになる。
/// 値の予算で `read_range` の行の予算を絞る（全行を読んでから断らない）ので、
/// A 10 行 + B 5 行 × 2 列 = 30 値がちょうどで通り、29 で断られる。行数の上限は今どおり行数の誤り。
///
/// 反証: 行数だけで数える（値の予算を掛けない）と 29 でも通って落ちる。列数を掛けずに行数で
/// 数えると 15 を境に断られて 30 が通らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_value_budget_is_rows_times_columns_and_has_its_own_message() {
    let f = fixture().await;
    let query = TsQuery::with_place(f.svc.inner.ctx.data_place());
    let request =
        validate_export_request(&[f.a1, f.b1], BASE_MS, BASE_MS + 9_999, "raw", None, None)
            .unwrap();
    // 先頭のグループで止まる（A の行の予算が 19 / 2 = 9 に絞られる）。
    for max_values in [19, 29] {
        let err = read_export(&f.pool, &query, &request, 1_000, max_values)
            .await
            .expect_err("値の数の上限を超えるのに通っている");
        assert!(
            matches!(err, ExportReadError::TooManyValues),
            "{max_values}: {err}"
        );
    }
    // 上限ちょうど（10 × 2 + 5 × 2）なら通る。
    let ok = read_export(&f.pool, &query, &request, 1_000, 30)
        .await
        .unwrap();
    assert_eq!(ok.rows.len(), 10);
    // 行数の上限で止まるときは今どおり行数の誤り（値の数が広くても）。
    let err = read_export(&f.pool, &query, &request, 12, usize::MAX)
        .await
        .expect_err("行数の上限を超えるのに通っている");
    assert!(matches!(err, ExportReadError::TooManyRows), "{err}");
    // 値の数が先に尽きる設定では値の数の誤り。
    let err = read_export(&f.pool, &query, &request, 12, 21)
        .await
        .expect_err("上限を超えるのに通っている");
    assert!(matches!(err, ExportReadError::TooManyValues), "{err}");
    // 両方の内なら通る。
    read_export(&f.pool, &query, &request, 15, 30)
        .await
        .unwrap();
    // 写し: 利用者向けの検証エラー（`toMs`）で、文言は値の数のもの。
    match map_read_error(ExportReadError::TooManyValues).expect_err("検証エラー") {
        BantoError::Validation { field_errors } => {
            assert_eq!(field_errors.len(), 1);
            assert_eq!(field_errors[0].field, "toMs");
            assert_eq!(field_errors[0].message, TOO_MANY_VALUES_MESSAGE);
            assert_ne!(TOO_MANY_VALUES_MESSAGE, TOO_MANY_ROWS_MESSAGE);
        }
        other => panic!("検証エラーを期待したが {other:?}"),
    }
    f.pool.close().await;
}

/// `interval` は区間の数 × 列の数を検証で見る（読む前に 422、`toMs`）。
#[test]
fn interval_value_count_is_checked_before_reading() {
    // 0..=9000 ms を 1000 ms 刻み = 10 区間 × 2 列 = 20 値。
    let check = |max_values: usize| {
        validate_export_request_with(
            &[1, 2],
            0,
            9_000,
            "interval",
            Some(1000),
            Some("avg"),
            max_values,
        )
    };
    check(20).expect("ちょうどなら通る");
    let err = check(19).expect_err("上限を超える");
    assert_eq!(field_names(err), vec!["toMs"]);
    // 列を重複して数えない（同じタグは 1 列）。
    validate_export_request_with(&[1, 1], 0, 9_000, "interval", Some(1000), Some("avg"), 10)
        .expect("1 列 × 10 区間");
}

/// データファイルが無い・タグが全部居ない: `ready`（interval は全区間の行）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_data_is_ready_and_unknown_only_has_no_rows() {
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
    let request = validate_export_request(
        &[t],
        BASE_MS,
        BASE_MS + 2_999,
        "interval",
        Some(1000),
        Some("avg"),
    )
    .unwrap();
    let data = ready(&svc, &request).await;
    assert_eq!(data.rows.len(), 3);
    assert!(data.rows.iter().all(|r| r.values == vec![None]));

    let raw = validate_export_request(&[t], BASE_MS, BASE_MS + 2_999, "raw", None, None).unwrap();
    assert!(ready(&svc, &raw).await.rows.is_empty());

    let unknown =
        validate_export_request(&[424_242], BASE_MS, BASE_MS + 2_999, "raw", None, None).unwrap();
    let data = ready(&svc, &unknown).await;
    assert!(data.tags.is_empty() && data.rows.is_empty());
    assert_eq!(data.unknown_tag_ids, vec![424_242]);
    pool.close().await;
}

// --- 2 段目（#1306 読み出し ②）-------------------------------------------------

/// 締める巡回の時刻（BASE_MS の日の翌日 1 時）。
const CLOSE_AT_MS: i64 = BASE_MS + 13 * 3_600_000;

const DAY_MS: i64 = 86_400_000;

/// 2 段目へ書き出した日の置き場。`svc` は置き場の種類に合わせて作る。
struct Archived {
    pool: SqlitePool,
    svc: CollectorService,
    data: std::path::PathBuf,
    tag_id: i64,
    _keep: (TempDir, Option<banto_safe_root::SafeRoot>),
}

/// BASE_MS の日に 1 グループ（1s 周期）へ 5 行を書き、翌日に締めて 2 段目へ書き出す。
/// `managed` が `Some` ならサービスの置き場（握ったフォルダ）。
async fn archived(managed: Option<banto_safe_root::Mode>) -> Archived {
    archived_days(managed, 1).await
}

/// `archived` を `days` 日分（BASE_MS の日から 1 日ずつ。各日 5 行）にしたもの。
async fn archived_days(managed: Option<banto_safe_root::Mode>, days: i64) -> Archived {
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
            let (root, held) = crate::archive::managed_dir::tests::held_data(dir.path(), mode);
            let data = held.final_path().to_path_buf();
            let place = banto_tstore::DataPlace::Managed {
                dir: held,
                expected: None,
            };
            (data, place, Some(root))
        }
    };
    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    let writer = TsWriter::open(
        &data,
        StoreConfig {
            groups: vec![group_config(grp, 1000, &[tag_id])],
        },
        clock.clone(),
    )
    .await
    .expect("writer を開ける");
    for day in 0..days {
        if day > 0 {
            clock.advance_ms(DAY_MS);
        }
        for k in 0..5_i64 {
            writer
                .append(
                    &format!("grp:{grp}"),
                    BASE_MS + day * DAY_MS + k * 1000,
                    &[Some(k as f64)],
                )
                .await
                .unwrap();
        }
    }
    writer.close().await.unwrap();

    let (_tx, stop) = tokio::sync::watch::channel(false);
    let report = crate::archive::close_pass(
        &place,
        &ManualClock::new(CLOSE_AT_MS + (days - 1) * DAY_MS, OFFSET_MS),
        &[],
        &stop,
    )
    .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(
        report.exported.len() as i64,
        days,
        "締めた日が 2 段目へ出る"
    );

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
        data,
        tag_id,
        _keep: (dir, root),
    }
}

impl Archived {
    fn raw_request(&self) -> ExportRequest {
        validate_export_request(&[self.tag_id], BASE_MS, BASE_MS + 9_999, "raw", None, None)
            .unwrap()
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

    /// 2 段目の生の値の Parquet のファイル名（`archive/` 以下の全部）。
    fn parquet_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut stack = vec![self.data.join(crate::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    names.push(p.file_name().unwrap().to_string_lossy().into_owned());
                }
            }
        }
        names
    }

    /// 2 段目の生の値の Parquet のうち、名前に `needle` を含むものを消す（印は残る）。
    fn delete_parquet_containing(&self, needle: &str) -> usize {
        let mut count = 0;
        let mut stack = vec![self.data.join(crate::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "parquet")
                    && p.file_name().unwrap().to_string_lossy().contains(needle)
                {
                    std::fs::remove_file(p).unwrap();
                    count += 1;
                }
            }
        }
        count
    }

    /// 2 段目の生の値の成果物を、同じ大きさのまま壊す。
    fn corrupt_artifacts(&self) -> usize {
        let mut count = 0;
        let mut stack = vec![self.data.join(crate::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    let mut bytes = std::fs::read(&p).unwrap();
                    let mid = bytes.len() / 2;
                    for b in &mut bytes[mid..mid + 16] {
                        *b ^= 0xFF;
                    }
                    std::fs::write(&p, bytes).unwrap();
                    count += 1;
                }
            }
        }
        count
    }
}

fn rows_of(data: &CollectExport) -> Vec<(i64, Vec<Option<f64>>)> {
    data.rows
        .iter()
        .map(|r| (r.t_ms, r.values.clone()))
        .collect()
}

/// 締めて 2 段目へ書き出した日の `raw` と `interval`（1 秒・1 時間、平均・最小・最大）は、
/// SQLite がある間と同じ行で、SQLite を消した後も同じ行（2 段目から読めている裏づけ）。
/// パスと握ったフォルダの両方。
///
/// 反証: `interval` が 2 段目を読まない（置き場を渡さない）と、SQLite を消した後の行が
/// 全部 `null` になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_and_interval_read_a_closed_day_from_the_second_tier_after_sqlite_is_gone() {
    let mut cases = vec![("Path", None)];
    for mode in crate::archive::managed_dir::tests::modes() {
        cases.push(("Managed", Some(mode)));
    }
    for (label, managed) in cases {
        let a = archived(managed).await;
        let request = a.raw_request();
        let before = ready(&a.svc, &request).await;
        let expected: Vec<_> = (0..5_i64)
            .map(|k| (BASE_MS + k * 1000, vec![Some(k as f64)]))
            .collect();
        assert_eq!(rows_of(&before), expected, "{label}");

        let intervals: Vec<ExportRequest> = [
            (1_000, BASE_MS + 9_999, "avg"),
            (1_000, BASE_MS + 9_999, "max"),
            (3_600_000, BASE_MS + 3_600_000 - 1, "avg"),
            (3_600_000, BASE_MS + 3_600_000 - 1, "min"),
        ]
        .into_iter()
        .map(|(interval_ms, to_ms, stat)| {
            validate_export_request(
                &[a.tag_id],
                BASE_MS,
                to_ms,
                "interval",
                Some(interval_ms),
                Some(stat),
            )
            .unwrap()
        })
        .collect();
        let mut binned_before = Vec::new();
        for interval in &intervals {
            binned_before.push(rows_of(&ready(&a.svc, interval).await));
        }
        assert_eq!(binned_before[0].len(), 10, "{label}");
        assert_eq!(binned_before[0][0].1, vec![Some(0.0)], "{label}");
        assert_eq!(binned_before[0][9].1, vec![None], "{label}: 値の無い区間");
        assert_eq!(binned_before[1][4].1, vec![Some(4.0)], "{label}");
        assert_eq!(
            binned_before[2],
            vec![(BASE_MS, vec![Some(2.0)])],
            "{label}: 1 時間の平均"
        );
        assert_eq!(
            binned_before[3],
            vec![(BASE_MS, vec![Some(0.0)])],
            "{label}"
        );

        a.delete_sqlite();
        let after = ready(&a.svc, &request).await;
        assert_eq!(
            rows_of(&after),
            expected,
            "{label}: SQLite が無くても 2 段目から同じ行"
        );
        for (interval, before) in intervals.iter().zip(&binned_before) {
            assert_eq!(
                &rows_of(&ready(&a.svc, interval).await),
                before,
                "{label}: interval も SQLite が無くても 2 段目から同じ行"
            );
        }
        a.pool.close().await;
    }
}

/// 2 段目の成果物が壊れていて SQLite も無いときは、空でも `Unavailable` でもなく
/// 422（`toMs`）で区別する。
///
/// 反証: `Archive` を `Store` と同じ扱い（`Unavailable`）にすると落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_second_tier_is_a_422_not_empty_or_unavailable() {
    let a = archived(None).await;
    assert!(a.corrupt_artifacts() >= 1, "壊す成果物がある");
    a.delete_sqlite();
    let err = a
        .svc
        .export(&a.raw_request())
        .await
        .expect_err("読めない元は誤りにする");
    match err {
        BantoError::Validation { field_errors } => {
            assert_eq!(field_errors.len(), 1);
            assert_eq!(field_errors[0].field, "toMs");
            assert_eq!(field_errors[0].message, ARCHIVE_UNREADABLE_MESSAGE);
        }
        other => panic!("Validation を期待したが {other:?}"),
    }
    assert!(matches!(
        map_read_error(ExportReadError::Registry(sqlx::Error::RowNotFound)),
        Ok(Readout::Unavailable)
    ));
    a.pool.close().await;
}

/// 印が残っているのに生の値の Parquet が欠け、SQLite も無い日は、重ならない古い行があっても
/// 無くても、`raw`（完全な出力を約束する）では 422。要求の範囲に欠損日が掛からなければ読める。
/// 元から記録の無い期間は `Ready` で 0 行（欠測ではない）。
///
/// 反証: `RawRange::gaps` を見ずに読み飛ばすと、正常日＋欠損日が 1 日目だけの CSV で成功して落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_refuses_a_missing_second_tier_day_even_when_nothing_overlaps() {
    let a = archived_days(None, 2).await;
    a.delete_sqlite();
    let day1 = BASE_MS;
    let day2 = BASE_MS + DAY_MS;
    let ask = |from: i64, to: i64| {
        validate_export_request(&[a.tag_id], from, to, "raw", None, None).unwrap()
    };
    let is_422 = |err: BantoError| match err {
        BantoError::Validation { field_errors } => {
            assert_eq!(field_errors.len(), 1);
            assert_eq!(field_errors[0].field, "toMs");
            assert_eq!(field_errors[0].message, ARCHIVE_UNREADABLE_MESSAGE);
        }
        other => panic!("Validation を期待したが {other:?}"),
    };

    // 2 日目の生の値の Parquet だけが欠ける（名前に日付が入る）。
    let date2 = {
        let names: Vec<String> = a.parquet_names();
        assert!(names.len() >= 2, "{names:?}");
        let mut sorted = names;
        sorted.sort();
        sorted.pop().unwrap()
    };
    assert_eq!(a.delete_parquet_containing(&date2), 1, "{date2}");

    // 正常な 1 日目だけは読める。
    let ok = ready(&a.svc, &ask(day1, day1 + 9_999)).await;
    assert_eq!(ok.rows.len(), 5);
    // 正常日＋欠損日 → 422。
    is_422(
        a.svc
            .export(&ask(day1, day2 + 9_999))
            .await
            .expect_err("欠損日を含む範囲は断る"),
    );
    // 欠損日だけ → 422。
    is_422(
        a.svc
            .export(&ask(day2, day2 + 9_999))
            .await
            .expect_err("欠損日だけでも断る"),
    );
    // 元から記録の無い期間 → Ready で 0 行。
    let none = ready(
        &a.svc,
        &ask(BASE_MS + 10 * DAY_MS, BASE_MS + 10 * DAY_MS + 9_999),
    )
    .await;
    assert!(none.rows.is_empty());
    a.pool.close().await;
}

/// `interval` も、印が残っているのに生の値の Parquet が欠け SQLite も無い日を含むと 422
/// （`raw` と同じ。1 秒と 1 時間の両方: 1 時間の集計が残っていても生の値の欠けた元は欠測）。
/// 欠損日に掛からない範囲は読める。元から記録の無い期間は今の約束どおり全部 `null` の行。
///
/// 反証: `BinnedStats::gaps` を見ずに読み飛ばすと、欠損日の行が `null` のまま成功して落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interval_refuses_a_missing_second_tier_day() {
    let a = archived_days(None, 2).await;
    a.delete_sqlite();
    let day1 = BASE_MS;
    let day2 = BASE_MS + DAY_MS;
    let ask = |from: i64, to: i64, interval_ms: i64| {
        validate_export_request(
            &[a.tag_id],
            from,
            to,
            "interval",
            Some(interval_ms),
            Some("avg"),
        )
        .unwrap()
    };
    let is_422 = |err: BantoError| match err {
        BantoError::Validation { field_errors } => {
            assert_eq!(field_errors.len(), 1);
            assert_eq!(field_errors[0].field, "toMs");
            assert_eq!(field_errors[0].message, ARCHIVE_UNREADABLE_MESSAGE);
        }
        other => panic!("Validation を期待したが {other:?}"),
    };

    let date2 = {
        let mut names = a.parquet_names();
        assert!(names.len() >= 2, "{names:?}");
        names.sort();
        names.pop().unwrap()
    };
    assert_eq!(a.delete_parquet_containing(&date2), 1, "{date2}");

    // 正常な 1 日目だけは読める。
    let ok = ready(&a.svc, &ask(day1, day1 + 9_999, 1_000)).await;
    assert_eq!(ok.rows.len(), 10);
    assert_eq!(ok.rows[4].values, vec![Some(4.0)]);
    // 正常日＋欠損日、欠損日だけ → 422（1 秒・1 時間）。
    for interval_ms in [1_000, 3_600_000] {
        is_422(
            a.svc
                .export(&ask(day1, day2 + 3_600_000 - 1, interval_ms))
                .await
                .expect_err("欠損日を含む範囲は断る"),
        );
        is_422(
            a.svc
                .export(&ask(day2, day2 + 3_600_000 - 1, interval_ms))
                .await
                .expect_err("欠損日だけでも断る"),
        );
    }
    // 元から記録の無い期間 → Ready で全部 null の行（区間の数だけ）。
    let none = ready(
        &a.svc,
        &ask(BASE_MS + 10 * DAY_MS, BASE_MS + 10 * DAY_MS + 9_999, 1_000),
    )
    .await;
    assert_eq!(none.rows.len(), 10);
    assert!(none.rows.iter().all(|r| r.values == vec![None]));
    a.pool.close().await;
}

/// 期間の中でタグの単位が元によって違う（`MixedUnit`）は、`Unavailable` ではなく 422
/// （`toMs`、[`MIXED_UNIT_MESSAGE`]）。
#[test]
fn mixed_units_are_a_422_with_their_own_message() {
    let err = store_error(TsQueryError::MixedUnit {
        tag_key: "tag:1".to_string(),
        units: vec![Some("MPa".to_string()), Some("kPa".to_string())],
    });
    match map_read_error(err) {
        Err(BantoError::Validation { field_errors }) => {
            assert_eq!(field_errors.len(), 1);
            assert_eq!(field_errors[0].field, "toMs");
            assert_eq!(field_errors[0].message, MIXED_UNIT_MESSAGE);
        }
        other => panic!("Validation を期待したが {other:?}"),
    }
    assert!(matches!(
        store_error(TsQueryError::Archive {
            path: "x".into(),
            message: "y".to_string(),
        }),
        ExportReadError::Archive(_)
    ));
}

/// 単位を 1 日目 `MPa`（値 1）→ 2 日目 `kPa`（値 2000）と、**日の境（区間の境目）で**変えた
/// 1 つのタグ（#1306 読み出し ③b-3 のオーナーのレビュー）。両方の日に掛かる期間は `raw`・
/// `interval`（`avg`・`max`）とも 422（[`MIXED_UNIT_MESSAGE`]。区間は日ごとに分かれていても）。
/// 変える前だけの期間は `tags[].unit` が `MPa`、変えた後だけは `kPa`。値の無い期間は `null`。
/// tstore から読んでも、締めて 2 段目へ書き出し SQLite を消した後も同じ。
///
/// 反証: 単位を区間の中だけで確かめると、日ごとの区間（`intervalMs` 1 秒）の `interval` も
/// `raw` も 422 にならず落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_unit_changed_between_bins_is_a_422_and_each_side_has_its_stored_unit() {
    let dir = TempDir::new();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let tag_id = tag(&pool, "a1", grp).await;
    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    for (day, unit, value) in [(0_i64, "MPa", 1.0), (1, "kPa", 2000.0)] {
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
        for k in 0..5_i64 {
            writer
                .append(
                    &format!("grp:{grp}"),
                    BASE_MS + day * DAY_MS + k * 1000,
                    &[Some(value)],
                )
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
        clock.advance_ms(DAY_MS);
    }
    let svc = CollectorService::new(pool.clone(), data.clone(), crate::test_support::drivers());

    let request = |from_ms: i64, to_ms: i64, mode: &str, stat: Option<&str>| {
        let interval = (mode == "interval").then_some(1_000);
        validate_export_request(&[tag_id], from_ms, to_ms, mode, interval, stat).unwrap()
    };
    let both = BASE_MS + DAY_MS + 9_999;
    let cases = [
        ("raw", None),
        ("interval", Some("avg")),
        ("interval", Some("max")),
    ];

    for label in ["tstore", "2 段目（SQLite を消した後）"] {
        if label != "tstore" {
            let place = banto_tstore::DataPlace::Path(data.clone());
            let (_tx, stop) = tokio::sync::watch::channel(false);
            let report = crate::archive::close_pass(
                &place,
                &ManualClock::new(CLOSE_AT_MS + DAY_MS, OFFSET_MS),
                &[],
                &stop,
            )
            .await;
            assert!(report.failed.is_empty(), "{:?}", report.failed);
            assert_eq!(report.exported.len(), 2, "両方の日を書き出す");
            for entry in std::fs::read_dir(&data).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
        for (mode, stat) in cases {
            match svc.export(&request(BASE_MS, both, mode, stat)).await {
                Err(BantoError::Validation { field_errors }) => {
                    assert_eq!(field_errors.len(), 1, "{label} {mode} {stat:?}");
                    assert_eq!(field_errors[0].field, "toMs");
                    assert_eq!(field_errors[0].message, MIXED_UNIT_MESSAGE);
                }
                other => panic!("{label} {mode} {stat:?}: 422 を期待したが {other:?}"),
            }
            for (from_ms, unit, value) in [(BASE_MS, "MPa", 1.0), (BASE_MS + DAY_MS, "kPa", 2000.0)]
            {
                let data = ready(&svc, &request(from_ms, from_ms + 9_999, mode, stat)).await;
                assert_eq!(
                    data.tags[0].unit.as_deref(),
                    Some(unit),
                    "{label} {mode} {stat:?}"
                );
                assert_eq!(data.rows[0].values, vec![Some(value)], "{label} {mode}");
            }
            // 値の無い期間（2 日目の後半）は単位なし。
            let empty = ready(
                &svc,
                &request(
                    BASE_MS + DAY_MS + 3_600_000,
                    BASE_MS + DAY_MS + 3_609_999,
                    mode,
                    stat,
                ),
            )
            .await;
            assert_eq!(empty.tags[0].unit, None, "{label} {mode}");
        }
    }
    pool.close().await;
}
