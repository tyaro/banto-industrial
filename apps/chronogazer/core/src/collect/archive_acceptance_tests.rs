//! #1306 ⑤a の受入（オーナーの宿題、2026-12-06・#1459 のレビュー。設計書
//! `docs/historian/historian-archive-design.md` の §8・§12 の 4）。
//!
//! 1. 締めた日のトレンド（`history`）・期間 CSV（`export`）・日報（`daily_report`）が、tstore の
//!    SQLite を**保持の削除の口で実際に消した後**も、消す前と同じ結果を返す。削除の口は
//!    `ARCHIVE_PRUNE_ENABLED` を経ない [`prune_archived`]（本番の [`prune_for_production`] が
//!    有効のときに呼ぶものと同じ）。日報はローカルの 1 日（+09:00 の 0:00〜翌 0:00、翌 0:00 は
//!    含めない）、2 つのグループ、同じ日に 2 つの元（日の途中で構成が変わった）。
//! 2. 2 つの元のうち片方の成果物だけが欠けた・壊れたら、ほかの時間帯やグループが正常でも、
//!    その日の日報は 422。隣の日は読める。
//! 3. §8 の退避からの書き出し直し: 保持の削除は SQLite を消さずに退避（[`EVACUATED_DIR`]、
//!    #1306 ⑤b）へ移す。削除の後に成果物が欠けた・壊れた日を、退避から SQLite を置き場へ戻し
//!    （壊れた世代は印と成果物を退避し）、締める巡回で書き出し直すと読み出しが戻る。
//! 4. H2 の出来事の印と Parquet が同じ日付にあっても、値の補正・読み出し・削除が通る。
//!
//! [`prune_for_production`]: banto_historian::archive::prune::prune_for_production

use std::path::{Path, PathBuf};
use std::sync::Arc;

use banto_core::BantoError;
use banto_tstore::{DataPlace, LocalDate, ManualClock, StoreConfig, TsWriter};
use sqlx::SqlitePool;

use super::history::tests::{connection, group, group_config, tag, BASE_MS, OFFSET_MS};
use super::{
    validate_daily_report_request, validate_export_request, validate_history_request,
    CollectDailyReport, CollectExport, CollectHistory, CollectorService, DailyReportStat, Readout,
};
use crate::db::init_db_memory;
use crate::test_support::TempDir;
use banto_historian::archive::prune::{
    prune_archived, ArchivedPrune, DELETE_AFTER_MS, EVACUATED_DIR,
};

const H: i64 = 3_600_000;
/// 日 D のローカルの 0:00（BASE_MS は D の 12:00 +09:00）。
const L0: i64 = BASE_MS - 12 * H;
/// D+2 の 1 時: D と D+1 を締める巡回の時刻（= 世代 1 の `written_at_ms`）。
const CLOSE_AT_MS: i64 = L0 + 49 * H;
/// 削除の巡回の時刻（書き出しから 24 時間たった後）。
const PRUNE_AT_MS: i64 = CLOSE_AT_MS + DELETE_AFTER_MS;

fn date_of(ms: i64) -> String {
    LocalDate::from_epoch_ms(ms, OFFSET_MS).to_yyyymmdd()
}

/// D の 2 つ目の元（日の途中で構成が変わった後）の名前の頭。
fn second_stem() -> String {
    format!("{}-002", date_of(L0))
}

/// 2 日・2 グループの置き場。
///
/// - D の 1 つ目の元（0 時から）: `a1` を 0:00 ちょうど=1・1:00=2・5:00=3、`b1` を 2:00=10。
/// - D の 2 つ目の元（12 時に `a1` の単位を変えて開き直す）: `a1` を 13:00=4・23:59:59=5、
///   `b1` を 14:00=20。
/// - D+1 の元（翌 0 時から）: `a1` を 0:00 ちょうど=100・1:00=101、`b1` を 2:00=30。
struct TwoDays {
    pool: SqlitePool,
    svc: CollectorService,
    place: DataPlace,
    data: PathBuf,
    a1: i64,
    b1: i64,
    _keep: (TempDir, Option<banto_safe_root::SafeRoot>),
}

/// 1 つの元: 開く時刻（L0 から）・`a1` の単位・`a1` と `b1` の行（L0 からのミリ秒, 値）。
type OneFile = (
    i64,
    Option<&'static str>,
    &'static [(i64, f64)],
    &'static [(i64, f64)],
);

async fn two_days(managed: Option<banto_safe_root::Mode>) -> TwoDays {
    two_days_with_overlap(managed, false).await
}

async fn two_days_with_overlap(managed: Option<banto_safe_root::Mode>, overlap: bool) -> TwoDays {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp_a = group(&pool, "A", conn, 1000).await;
    let grp_b = group(&pool, "B", conn, 2000).await;
    let a1 = tag(&pool, "a1", grp_a).await;
    let b1 = tag(&pool, "b1", grp_b).await;
    let (data, place, root) = match managed {
        None => {
            let data = dir.path().join("data");
            std::fs::create_dir_all(&data).unwrap();
            (data.clone(), DataPlace::Path(data), None)
        }
        Some(mode) => {
            let (root, held) = banto_historian::test_support::held_data(dir.path(), mode);
            let data = held.final_path().to_path_buf();
            let place = DataPlace::Managed {
                dir: held,
                expected: None,
            };
            (data, place, Some(root))
        }
    };
    let clock = Arc::new(ManualClock::new(L0, OFFSET_MS));
    let files: [OneFile; 3] = [
        (
            0,
            None,
            &[(0, 1.0), (H, 2.0), (5 * H, 3.0)],
            &[(2 * H, 10.0)],
        ),
        (
            12 * H,
            Some("u1"),
            &[(13 * H, 4.0), (24 * H - 1000, 5.0)],
            // 補正を試すときだけ、構成を変えていない B の 2 時を新しい元で上書きする。
            if overlap {
                &[(2 * H, 11.0), (14 * H, 20.0)]
            } else {
                &[(14 * H, 20.0)]
            },
        ),
        (
            24 * H,
            Some("u1"),
            &[(24 * H, 100.0), (25 * H, 101.0)],
            &[(26 * H, 30.0)],
        ),
    ];
    for (opened_at, unit, a_rows, b_rows) in files {
        clock.set_now_ms(L0 + opened_at);
        let mut a = group_config(grp_a, 1000, &[a1]);
        a.tags[0].unit = unit.map(str::to_string);
        let writer = TsWriter::open(
            &data,
            StoreConfig {
                groups: vec![a, group_config(grp_b, 2000, &[b1])],
            },
            clock.clone(),
        )
        .await
        .expect("writer を開ける");
        for &(offset, value) in a_rows {
            writer
                .append(&format!("grp:{grp_a}"), L0 + offset, &[Some(value)])
                .await
                .unwrap();
        }
        for &(offset, value) in b_rows {
            writer
                .append(&format!("grp:{grp_b}"), L0 + offset, &[Some(value)])
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
    }

    let drivers = crate::test_support::drivers();
    let svc = match &place {
        DataPlace::Path(_) => CollectorService::new(pool.clone(), data.clone(), drivers),
        DataPlace::Managed { dir, .. } => CollectorService::new_for_service(
            pool.clone(),
            data.clone(),
            drivers,
            dir.clone(),
            None,
        ),
    };
    let days = TwoDays {
        pool,
        svc,
        place,
        data,
        a1,
        b1,
        _keep: (dir, root),
    };
    assert_eq!(
        days.sqlite_files(),
        vec![
            format!("{}-001.sqlite3", date_of(L0)),
            format!("{}.sqlite3", second_stem()),
            format!("{}-001.sqlite3", date_of(L0 + 24 * H)),
        ],
        "D に 2 つ、D+1 に 1 つの元"
    );
    days
}

/// 読み出しの結果の一式（トレンド・期間 CSV・日報）。
#[derive(Debug, PartialEq)]
struct Readings {
    history: Vec<CollectHistory>,
    export: Vec<CollectExport>,
    daily: Vec<CollectDailyReport>,
}

impl TwoDays {
    fn sqlite_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.data)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".sqlite3"))
            .collect();
        names.sort();
        names
    }

    /// `at_ms` に締める巡回を 1 回回し、書き出した元の数を返す。
    async fn close_at(&self, at_ms: i64) -> usize {
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let report = banto_historian::archive::close_pass(
            &self.place,
            &ManualClock::new(at_ms, OFFSET_MS),
            &[],
            &stop,
        )
        .await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        report.exported.len()
    }

    /// 本物の削除の口（保持期間 0 日、書き手は居ない）で `now_ms` に消す。
    async fn prune_at(&self, now_ms: i64) -> ArchivedPrune {
        prune_archived(
            &self.svc,
            0,
            LocalDate::from_epoch_ms(now_ms, OFFSET_MS),
            now_ms,
        )
        .await
        .expect("prune")
    }

    fn day_request(&self, day: i64) -> super::DailyReportRequest {
        let from = L0 + day * 24 * H;
        validate_daily_report_request(&[self.a1, self.b1], from, from + 24 * H).unwrap()
    }

    async fn daily(&self, day: i64) -> Result<Readout<CollectDailyReport>, BantoError> {
        self.svc.daily_report(&self.day_request(day)).await
    }

    async fn readings(&self) -> Readings {
        let ids = [self.a1, self.b1];
        let mut history = Vec::new();
        for (from, to, bins) in [
            // 2 日をまたぐ間引き。
            (L0, L0 + 48 * H - 1, 500),
            // 2 つ目の元の始まり付近の素通し。
            (L0 + 13 * H - 2_000, L0 + 13 * H + 3_000, 10),
            // 日の境をまたぐ素通し。
            (L0 + 24 * H - 5_000, L0 + 24 * H + 5_000, 100),
        ] {
            let request = validate_history_request(&ids, from, to, bins).unwrap();
            match self.svc.history(&request).await {
                Readout::Ready { data } => history.push(data),
                other => panic!("トレンドが読めるはず: {other:?}"),
            }
        }
        let mut export = Vec::new();
        for (from, to, mode, interval, stat) in [
            (L0, L0 + 48 * H - 1, "raw", None, None),
            (L0, L0 + 48 * H - 1, "interval", Some(H), Some("avg")),
            (
                L0 + 12 * H,
                L0 + 14 * H - 1,
                "interval",
                Some(60_000),
                Some("max"),
            ),
        ] {
            let request = validate_export_request(&ids, from, to, mode, interval, stat).unwrap();
            match self
                .svc
                .export(&request)
                .await
                .expect("期間 CSV は誤りにしない")
            {
                Readout::Ready { data } => export.push(data),
                other => panic!("期間 CSV が読めるはず: {other:?}"),
            }
        }
        let mut daily = Vec::new();
        for day in [0, 1] {
            match self.daily(day).await.expect("日報は誤りにしない") {
                Readout::Ready { data } => daily.push(data),
                other => panic!("日報が読めるはず: {other:?}"),
            }
        }
        Readings {
            history,
            export,
            daily,
        }
    }

    /// 2 段目の Parquet のうち、名前が `prefix` で始まり `suffix` で終わるもの。
    fn parquets(&self, prefix: &str, suffix: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![self.data.join(banto_historian::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                if p.is_dir() {
                    stack.push(p);
                } else if name.starts_with(prefix) && name.ends_with(suffix) {
                    found.push(p);
                }
            }
        }
        found.sort();
        found
    }

    /// 2 段目の、名前が `prefix` で始まる項目（印・成果物）を `to` へ移す（§8 の退避）。
    fn move_aside(&self, prefix: &str, to: &Path) -> usize {
        std::fs::create_dir_all(to).unwrap();
        let mut moved = 0;
        let mut stack = vec![self.data.join(banto_historian::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                if p.is_dir() {
                    stack.push(p);
                } else if name.starts_with(prefix) {
                    std::fs::rename(&p, to.join(&name)).unwrap();
                    moved += 1;
                }
            }
        }
        moved
    }

    /// 退避（[`EVACUATED_DIR`]）にある日付ファイル `name` のいちばん新しい退避
    /// （`<name>.evacuated-<epoch ms>`）を、名前の末尾を外して置き場へ移して戻す（README の復旧の
    /// 手順の 2。退避した本体はそれだけで整合した SQLite）。
    fn restore_from_evacuation(&self, name: &str) {
        let evacuated = self.data.join(EVACUATED_DIR);
        let newest = std::fs::read_dir(&evacuated)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter_map(|entry| {
                let (base, at_ms) = banto_tstore::parse_evacuated_name(&entry)?;
                (base == name).then_some((at_ms, entry.clone()))
            })
            .max()
            .expect("退避がある")
            .1;
        std::fs::rename(evacuated.join(newest), self.data.join(name)).unwrap();
    }

    /// 退避（[`EVACUATED_DIR`]）にある本体の、元の日付ファイルの名前（名前の順）。退避には退避した
    /// 本体のほかに何も無いことも確かめる（`-wal` などを並べない）。
    fn evacuated_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.data.join(EVACUATED_DIR))
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap().file_name().to_string_lossy().into_owned();
                banto_tstore::parse_evacuated_name(&entry)
                    .unwrap_or_else(|| panic!("退避の名前として読めない: {entry}"))
                    .0
                    .to_string()
            })
            .collect();
        names.sort();
        names
    }
}

fn st(min: f64, max: f64, count: i64) -> (f64, f64, i64) {
    (min, max, count)
}

fn stat_of(stat: &Option<DailyReportStat>) -> Option<(f64, f64, i64)> {
    stat.as_ref().map(|s| (s.min, s.max, s.count))
}

/// 試験のデータが意図どおりに読めている（同じ結果の比べが空振りしない）裏づけ。
fn assert_shape(readings: &Readings, label: &str) {
    let [d, d1] = &readings.daily[..] else {
        panic!("2 日分")
    };
    assert_eq!(d.hours.len(), 24, "{label}: ローカルの 1 日は 24 区間");
    // D: 0:00 ちょうどは入り、翌 0:00 ちょうど（100）は入らない。
    assert_eq!(
        d.day.iter().map(stat_of).collect::<Vec<_>>(),
        vec![Some(st(1.0, 5.0, 5)), Some(st(10.0, 20.0, 2))],
        "{label}"
    );
    assert_eq!(
        stat_of(&d.hours[0].values[0]),
        Some(st(1.0, 1.0, 1)),
        "{label}"
    );
    assert_eq!(
        stat_of(&d.hours[13].values[0]),
        Some(st(4.0, 4.0, 1)),
        "{label}"
    );
    assert_eq!(
        stat_of(&d.hours[23].values[0]),
        Some(st(5.0, 5.0, 1)),
        "{label}"
    );
    assert_eq!(
        d1.day.iter().map(stat_of).collect::<Vec<_>>(),
        vec![Some(st(100.0, 101.0, 2)), Some(st(30.0, 30.0, 1))],
        "{label}"
    );
    for history in &readings.history {
        for series in &history.series {
            assert!(!series.unreadable, "{label}: {series:?}");
            assert!(series.gaps.is_empty(), "{label}: {series:?}");
        }
    }
    // 期間 CSV の raw は全部の値（a1 が 7・b1 が 3、同じ時刻は無い）。
    assert_eq!(readings.export[0].rows.len(), 10, "{label}");
}

fn assert_archive_422(result: Result<Readout<CollectDailyReport>, BantoError>, label: &str) {
    match result {
        Err(BantoError::Validation { field_errors }) => {
            assert_eq!(field_errors.len(), 1, "{label}");
            assert_eq!(field_errors[0].field, "fromMs", "{label}");
            assert!(
                field_errors[0].message.contains("2 段目"),
                "{label}: {}",
                field_errors[0].message
            );
        }
        other => panic!("{label}: 422 を期待したが {other:?}"),
    }
}

/// 受入 1: 締めた 2 日（D は 2 つの元）・2 グループのトレンド・期間 CSV・日報は、SQLite がある
/// 間と、保持の削除の口で SQLite を消した後で同じ。パスと握ったフォルダの両方。
///
/// 反証: どれかの読み出しが 2 段目を読まない（置き場を渡さない）と、消した後の値が `null`・0 行に
/// なって落ちる。日報の幅を `toMs` を含む形で読むと D の日の合計に翌 0:00 の 100 が入って落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trend_csv_and_daily_report_read_the_same_after_the_prune_deletes_sqlite() {
    let mut cases = vec![("Path".to_string(), None)];
    for mode in banto_historian::test_support::modes() {
        cases.push((format!("Managed {mode:?}"), Some(mode)));
    }
    for (label, managed) in cases {
        let days = two_days(managed).await;
        let before = days.readings().await;
        assert_shape(&before, &label);

        assert_eq!(days.close_at(CLOSE_AT_MS).await, 3, "{label}");
        assert_eq!(
            days.readings().await,
            before,
            "{label}: 締めた後（SQLite あり）"
        );

        let report = days.prune_at(PRUNE_AT_MS).await;
        assert!(report.held.is_empty(), "{label}: {:?}", report.held);
        assert_eq!(report.deleted.len(), 3, "{label}: {:?}", report.deleted);
        assert!(days.sqlite_files().is_empty(), "{label}");

        let after = days.readings().await;
        assert_eq!(after, before, "{label}: 削除の後も 2 段目から同じ結果");
        days.pool.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn event_markers_coexist_with_correction_reads_and_pruning() {
    use banto_historian::archive::{close_event_pass, close_pass};
    use banto_historian::events::{EventBody, EventCategory, EventStore, NewEvent, LOCAL_PRODUCER};

    let mut cases = vec![None];
    cases.extend(banto_historian::test_support::modes().into_iter().map(Some));
    for managed in cases {
        let days = two_days_with_overlap(managed, true).await;
        let before = days.readings().await;
        assert_eq!(stat_of(&before.daily[0].day[1]), Some(st(11.0, 20.0, 2)));
        let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
        let store = EventStore::open(&days.place, clock.clone(), "test")
            .await
            .unwrap();
        let event = NewEvent {
            producer: LOCAL_PRODUCER.into(),
            producer_event_id: "overlap".into(),
            body: EventBody::new(EventCategory::Note, "memo", BASE_MS),
        };
        store.append(&[event]).await.unwrap().remove(0).unwrap();
        clock.set_now_ms(CLOSE_AT_MS);
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let events = close_event_pass(&store, &days.place, clock.as_ref(), &stop).await;
        assert!(events.failed.is_empty(), "{managed:?}: {events:?}");
        let prefix = format!("{}.events.g", date_of(L0));
        let markers = days.parquets(&prefix, ".events.json");
        let files = days.parquets(&prefix, ".parquet");
        assert_eq!(markers.len(), 1);
        assert_eq!(files.len(), 1);

        let values = close_pass(&days.place, clock.as_ref(), &[], &stop).await;
        assert!(values.failed.is_empty(), "{managed:?}: {values:?}");
        assert_eq!(values.corrections.len(), 1, "{managed:?}: {values:?}");
        assert_eq!(days.readings().await, before, "{managed:?}: 補正後");
        let report = days.prune_at(PRUNE_AT_MS).await;
        assert!(report.held.is_empty(), "{managed:?}: {:?}", report.held);
        assert_eq!(report.deleted.len(), 3);
        assert!(days.sqlite_files().is_empty());
        assert_eq!(
            days.readings().await,
            before,
            "{managed:?}: 値の SQLite を削除後"
        );
        assert_eq!(days.parquets(&prefix, ".events.json"), markers);
        assert_eq!(days.parquets(&prefix, ".parquet"), files);
        store.close().await.unwrap();
        days.pool.close().await;
    }
}

/// 成果物 `path` を消す（`missing`）か、同じ大きさのまま壊す（`corrupted`: 先頭の `PAR1` の
/// 直後の 16 バイト〔値の頁。長く置いた成果物の中身の傷みの形〕、`footer`: 末尾の 8 バイト
/// 〔フッターの長さと `PAR1`。メタデータが読めない〕）。
fn damage_artifact(path: &Path, damage: &str) {
    if damage == "missing" {
        std::fs::remove_file(path).unwrap();
    } else if damage == "footer" {
        let mut bytes = std::fs::read(path).unwrap();
        let len = bytes.len();
        assert_eq!(&bytes[len - 4..], b"PAR1");
        bytes[len - 8..].fill(0);
        std::fs::write(path, bytes).unwrap();
    } else {
        let mut bytes = std::fs::read(path).unwrap();
        assert_eq!(&bytes[..4], b"PAR1");
        for b in &mut bytes[4..20] {
            *b ^= 0xff;
        }
        std::fs::write(path, bytes).unwrap();
    }
}

/// 受入 2: SQLite を消した後、D の 2 つの元のうち 2 つ目のグループ A の成果物だけが欠けた・
/// 壊れたら、ほかの時間帯（1 つ目の元）やグループ B が正常でも、D の日報は全体が 422。D+1 は
/// 前と同じに読める。
///
/// 反証: 欠けた元を空として読み飛ばすと、D の日報が一部の値で `Ready` になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_missing_or_corrupted_source_makes_the_whole_day_report_a_422() {
    for damage in ["missing", "corrupted", "footer"] {
        let days = two_days(None).await;
        assert_eq!(days.close_at(CLOSE_AT_MS).await, 3);
        let before = days.readings().await;
        assert_eq!(days.prune_at(PRUNE_AT_MS).await.deleted.len(), 3);

        let targets = days.parquets(&format!("{}.", second_stem()), ".s1.parquet");
        assert_eq!(targets.len(), 3, "生の値・1 分・1 時間: {targets:?}");
        for path in &targets {
            damage_artifact(path, damage);
        }
        assert_archive_422(days.daily(0).await, damage);
        match days
            .daily(1)
            .await
            .unwrap_or_else(|err| panic!("{damage}: 隣の日は読める: {err:?}"))
        {
            Readout::Ready { data } => assert_eq!(data, before.daily[1], "{damage}"),
            other => panic!("{damage}: {other:?}"),
        }
        days.pool.close().await;
    }
}

/// `[from, to]` のトレンド（間引き・素通し）・期間 CSV（`raw`・1 時間の平均・1 分の最大）。
/// 期間 CSV が読めなければ `Err`（422 のはず）を、そのまま返す。
async fn trend_and_csv(
    days: &TwoDays,
    from: i64,
    to: i64,
) -> (Vec<CollectHistory>, Vec<Result<CollectExport, BantoError>>) {
    let ids = [days.a1, days.b1];
    let mut history = Vec::new();
    for bins in [500, 2_000] {
        let request = validate_history_request(&ids, from, to, bins).unwrap();
        match days.svc.history(&request).await {
            Readout::Ready { data } => history.push(data),
            other => panic!("トレンドは系列の印で返す: {other:?}"),
        }
    }
    let mut export = Vec::new();
    for (mode, interval, stat) in [
        ("raw", None, None),
        ("interval", Some(H), Some("avg")),
        ("interval", Some(60_000), Some("max")),
    ] {
        let request = validate_export_request(&ids, from, to, mode, interval, stat).unwrap();
        export.push(days.svc.export(&request).await.map(|r| match r {
            Readout::Ready { data } => data,
            other => panic!("期間 CSV: {other:?}"),
        }));
    }
    (history, export)
}

/// 受入 4（#1306 ⑤b の前、オーナーのレビュー #1460）: 日の境で D の 2 つ目の元（23:59:59 まで）の
/// グループ A の成果物の**フッター**を壊すと、D に掛かる読み（日報・期間 CSV・トレンドの A の
/// 系列）は今どおり 422・読めない印になり、両方の日にまたがる読みも同じ。D+1 だけの読み（翌 0:00
/// ちょうどから）は、締める前（SQLite だけ）と同じ結果。
///
/// 反証: 周期の見込みに範囲に掛からない元も数える（`peek_raw_group` で日付の窓に入る元を
/// 全部のぞく）と、D+1 の読みも D のフッターを読めずに 422・読めない印になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_footer_at_the_day_boundary_fails_only_the_reads_that_meet_its_day() {
    let days = two_days(None).await;
    let (d1_from, d1_to) = (L0 + 24 * H, L0 + 48 * H - 1);
    let before = trend_and_csv(&days, d1_from, d1_to).await;
    let before_daily = days.daily(1).await.expect("日報");
    assert_eq!(days.close_at(CLOSE_AT_MS).await, 3);
    assert_eq!(days.prune_at(PRUNE_AT_MS).await.deleted.len(), 3);

    let targets = days.parquets(&format!("{}.", second_stem()), ".s1.parquet");
    assert_eq!(targets.len(), 3, "生の値・1 分・1 時間: {targets:?}");
    for path in &targets {
        damage_artifact(path, "footer");
    }

    // D+1 だけ: 前と同じ（値もある）。
    let after = trend_and_csv(&days, d1_from, d1_to).await;
    assert_eq!(after.0, before.0, "D+1 のトレンド");
    for (got, want) in after.1.iter().zip(&before.1) {
        assert_eq!(
            got.as_ref().expect("D+1 の期間 CSV は読める"),
            want.as_ref().unwrap()
        );
    }
    assert_eq!(after.1[0].as_ref().unwrap().rows.len(), 3, "D+1 の raw");
    for history in &after.0 {
        assert!(history
            .series
            .iter()
            .all(|s| !s.unreadable && !s.points.is_empty()));
    }
    match (days.daily(1).await.expect("D+1 の日報"), before_daily) {
        (Readout::Ready { data: got }, Readout::Ready { data: want }) => assert_eq!(got, want),
        other => panic!("{other:?}"),
    }

    // D に掛かる読み・両方の日にまたがる読み: A は読めない、B は読める、期間 CSV は 422。
    assert_archive_422(days.daily(0).await, "D の日報");
    for (from, to, label) in [
        (L0, L0 + 24 * H - 1, "D"),
        (L0 + 24 * H - 1_000, L0 + 24 * H + 5_000, "D の最後の行から"),
        (L0 + 12 * H, L0 + 36 * H, "両方の日"),
    ] {
        let (history, export) = trend_and_csv(&days, from, to).await;
        for h in &history {
            let unreadable: Vec<bool> = h.series.iter().map(|s| s.unreadable).collect();
            assert_eq!(unreadable, vec![true, false], "{label}: A だけ読めない");
        }
        for result in export {
            match result {
                Err(BantoError::Validation { field_errors }) => {
                    assert_eq!(field_errors[0].field, "toMs", "{label}")
                }
                other => panic!("{label}: 422 を期待したが {other:?}"),
            }
        }
    }
    days.pool.close().await;
}

/// 受入 3（設計書 §8 の退避からの書き出し直し、#1306 ⑤b）: 保持の削除は SQLite を消さずに退避
/// （[`EVACUATED_DIR`]）へ移す。その後に D の 2 つ目の元の成果物が欠けた・壊れた。退避から
/// SQLite を置き場へ戻すと:
///
/// - 欠けた（印が無効）: 戻しただけで 1 段目から読めて元に戻り、次の締める巡回が新しい世代を
///   書き出す。
/// - 壊れた（同じ大きさ。印は有効に見える）: 戻しただけでは 2 段目が選ばれて 422 のまま、締める
///   巡回も書き出し直さない。その世代の印と成果物を退避すると 1 段目から読めて元に戻り、次の
///   締める巡回が書き出し直す。
///
/// どちらも、書き出し直した世代から 24 時間たった削除の巡回でもう一度退避へ移した後も同じ結果。
/// パスの置き場と握ったフォルダの両方。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evacuated_sqlite_restores_the_readings_and_is_exported_again() {
    let mut cases = vec![None];
    for mode in banto_historian::test_support::modes() {
        cases.push(Some(mode));
    }
    for (kind, managed) in ["missing", "corrupted"]
        .into_iter()
        .flat_map(|kind| cases.iter().map(move |managed| (kind, *managed)))
    {
        let damage_label = format!("{kind} {managed:?}");
        let damage = damage_label.as_str();
        let days = two_days(managed).await;
        assert_eq!(days.close_at(CLOSE_AT_MS).await, 3);
        let before = days.readings().await;
        let moved = days.sqlite_files();
        assert_eq!(days.prune_at(PRUNE_AT_MS).await.deleted.len(), 3);
        assert!(days.sqlite_files().is_empty(), "{damage}");
        assert_eq!(
            days.evacuated_files(),
            moved,
            "{damage}: 消さずに退避へ移す"
        );

        let stem = second_stem();
        for path in days.parquets(&format!("{stem}."), ".s1.parquet") {
            damage_artifact(&path, kind);
        }
        assert_archive_422(days.daily(0).await, damage);

        // 退避の SQLite を置き場へ戻す（2 つ目の元だけ）。
        let name = format!("{stem}.sqlite3");
        days.restore_from_evacuation(&name);
        let reclose_at = PRUNE_AT_MS + H;
        if kind == "corrupted" {
            // 印は有効に見えるので、戻しただけでは直らない（§8）。
            assert_archive_422(days.daily(0).await, "戻しただけ");
            assert_eq!(days.close_at(reclose_at).await, 0, "書き出し直さない");
            assert_archive_422(days.daily(0).await, "巡回の後も");
            let aside = days.data.parent().unwrap().join("aside");
            let moved = days.move_aside(&format!("{stem}."), &aside);
            assert_eq!(moved, 1 + 2 * 3, "印 1 つと 2 グループ × 3 種の成果物");
        }
        assert_eq!(
            days.readings().await,
            before,
            "{damage}: 戻した SQLite から読める"
        );
        assert_eq!(days.close_at(reclose_at).await, 1, "{damage}: 書き出し直す");
        assert_eq!(days.readings().await, before, "{damage}: 書き出し直した後");

        let report = days.prune_at(reclose_at + DELETE_AFTER_MS).await;
        assert_eq!(
            report.deleted,
            vec![days.data.join(&name)],
            "{damage}: {:?}",
            report.held
        );
        assert_eq!(
            days.evacuated_files(),
            moved,
            "{damage}: もう一度退避へ移す"
        );
        assert_eq!(
            days.readings().await,
            before,
            "{damage}: もう一度消した後も 2 段目から同じ"
        );
        days.pool.close().await;
    }
}
