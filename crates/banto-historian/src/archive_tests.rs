//! [`super`]（2 段目への書き出し）の試験。偽の時計で過去の日付の tstore のファイルを書き、
//! 巡回の結果を印と Parquet から確かめる。

use super::*;
use crate::events::{
    EventCategory, EventFilter, EventOrder, EventRecord, KIND_ARCHIVE_FAILED,
    KIND_ARCHIVE_REWRITTEN,
};
use banto_tarchive::CheckedManifest;
use banto_tstore::{GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
use std::cell::RefCell;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

thread_local! {
    /// `export` の公開の直前に呼ぶ試験用の口（試験ごとのスレッドだけに効く）。
    static BEFORE_PUBLISH: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

thread_local! {
    /// `run_with` が巡回を終え、次の期限を設定した回数（試験ごとのスレッドだけに数える）。
    static PASSES_DONE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn after_pass_hook() {
    PASSES_DONE.with(|n| n.set(n.get() + 1));
}

fn passes_done() -> usize {
    PASSES_DONE.with(|n| n.get())
}

pub(super) fn before_publish_hook() {
    BEFORE_PUBLISH.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook();
        }
    });
}

pub(super) const OFFSET_MS: i64 = 9 * 3_600_000;
pub(super) const HOUR_MS: i64 = 3_600_000;
pub(super) const DAY_MS: i64 = 86_400_000;
/// 2026-07-12T00:00:00Z（= 日本時間 07-12 09:00）。
pub(super) const DAY1_MS: i64 = 20_646 * DAY_MS;
/// 日本時間 07-13 00:00（D1 の翌日の 0 時）。
pub(super) const NEXT_MIDNIGHT_MS: i64 = DAY1_MS + 15 * HOUR_MS;

fn tag(key: &str, name: &str, data_type: &str) -> TagColumn {
    TagColumn {
        key: key.to_string(),
        name: name.to_string(),
        data_type: data_type.to_string(),
        unit: None,
        decimals: 1,
    }
}

/// g1（値のあるグループ）と g2（行の無いグループ）。
pub(super) fn config() -> StoreConfig {
    StoreConfig {
        groups: vec![
            GroupConfig {
                key: "g1".to_string(),
                name: "グループ1".to_string(),
                period_ms: 1000,
                tags: vec![tag("t1", "temp", "f32"), tag("t2", "run", "bit")],
            },
            GroupConfig {
                key: "g2".to_string(),
                name: "グループ2".to_string(),
                period_ms: 1000,
                tags: vec![tag("t3", "flow", "f32")],
            },
        ],
    }
}

/// 時計 `at_ms` の日付のファイルへ、g1 に `rows` 行（ptime = `at_ms` + i 秒、値 i と i%2）を書いて閉じる。
pub(super) async fn write_day(dir: &Path, at_ms: i64, rows: i64) {
    let clock = Arc::new(ManualClock::new(at_ms, OFFSET_MS));
    let writer = TsWriter::open(dir, config(), clock).await.expect("open");
    for i in 0..rows {
        writer
            .append(
                "g1",
                at_ms + i * 1000,
                &[Some(i as f64), Some((i % 2) as f64)],
            )
            .await
            .expect("append");
    }
    writer.close().await.expect("close");
}

pub(super) fn stop_rx() -> (watch::Sender<bool>, watch::Receiver<bool>) {
    watch::channel(false)
}

/// パスの置き場（デスクトップ版）。
pub(super) fn place(data: &Path) -> DataPlace {
    DataPlace::Path(data.to_path_buf())
}

/// 同じ巡回を、パスの置き場と握ったフォルダの置き場（Plain、Windows は Guarded も）で回すための
/// 置き場の一覧。`parent` の下の `root\data` を置き場にし、tstore のファイルは試験がパスで書く。
/// 返す `SafeRoot` は握りを保つために持ち続ける。
pub(super) fn places(
    parent: &Path,
) -> Vec<(
    String,
    PathBuf,
    DataPlace,
    Option<banto_safe_root::SafeRoot>,
)> {
    let path_data = parent.join("path").join("data");
    std::fs::create_dir_all(&path_data).unwrap();
    let mut out = vec![(
        "Path".to_string(),
        path_data.clone(),
        place(&path_data),
        None,
    )];
    for mode in crate::test_support::modes() {
        let (root, data) = crate::test_support::held_data(&parent.join(format!("{mode:?}")), mode);
        out.push((
            format!("Managed {mode:?}"),
            data.final_path().to_path_buf(),
            DataPlace::Managed {
                dir: data,
                expected: None,
            },
            Some(root),
        ));
    }
    out
}

pub(super) fn month_dir(data: &Path) -> PathBuf {
    data.join(ARCHIVE_DIR).join("2026").join("07")
}

pub(super) fn manifest_names(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(month_dir(data)) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| naming::is_manifest_file_name(name))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

/// 元のファイルを開いて、今の版で有効な印を返す。
pub(super) async fn valid_for(data: &Path, name: &str) -> Option<Manifest> {
    let reader = TsReader::open(&data.join(name)).await.expect("reader");
    let source = SourceRef::new(
        name,
        reader.file_id().map(str::to_string),
        reader.created_at_ms(),
    )
    .unwrap();
    let file = TstoreFile {
        source: source.clone(),
        data_version: reader.data_version().await.unwrap(),
        content_hash: None,
    };
    reader.close().await;
    let (checked, unreadable) =
        load_manifests(&banto_tarchive::PathDir::new(data), &source).unwrap();
    valid_manifest(&source, Some(&file), &checked, &unreadable)
        .map(|checked: &CheckedManifest| checked.manifest().clone())
}

/// 生の値の Parquet の `column` 列を読む。
pub(super) fn read_raw_column(path: &Path, column: &str) -> Vec<Option<f64>> {
    use arrow_array::{Array, Float64Array};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap())
        .unwrap()
        .build()
        .unwrap();
    let mut out = Vec::new();
    for batch in reader {
        let batch = batch.unwrap();
        let values = batch
            .column_by_name(column)
            .unwrap()
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .clone();
        for i in 0..values.len() {
            out.push(values.is_valid(i).then(|| values.value(i)));
        }
    }
    out
}

pub(super) fn raw_path(data: &Path, manifest: &Manifest, group_key: &str) -> PathBuf {
    let entry = manifest
        .files
        .iter()
        .find(|f| f.group_key == group_key && f.kind == ArtifactKind::Raw)
        .expect("生の値の成果物");
    month_dir(data).join(&entry.path)
}

pub(super) const D1_FILE: &str = "20260712-001.sqlite3";

#[tokio::test]
async fn a_closed_day_is_exported_with_a_valid_manifest_and_readable_values() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 5).await;

    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 1)]);
    assert!(report.failed.is_empty(), "{report:?}");

    let manifest = valid_for(data.path(), D1_FILE).await.expect("有効な印");
    assert_eq!(manifest.generation, 1);
    // 行の無い g2 は載らない。g1 は生の値・1 分・1 時間の 3 つ。
    assert_eq!(manifest.groups.len(), 1);
    assert_eq!(manifest.groups[0].key, "g1");
    assert_eq!(manifest.files.len(), 3);
    assert_eq!(manifest.written_at_ms, NEXT_MIDNIGHT_MS + HOUR_MS);
    let raw = raw_path(data.path(), &manifest, "g1");
    assert_eq!(
        read_raw_column(&raw, "temp"),
        vec![Some(0.0), Some(1.0), Some(2.0), Some(3.0), Some(4.0)]
    );
    assert_eq!(
        read_raw_column(&raw, "run"),
        vec![Some(0.0), Some(1.0), Some(0.0), Some(1.0), Some(0.0)]
    );
    // 一時のファイルは残らない。
    let leftovers: Vec<_> = std::fs::read_dir(month_dir(data.path()))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(naming::TEMP_SUFFIX))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn a_second_pass_does_not_write_a_new_generation() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    close_pass(&place(data.path()), &clock, &[], &stop).await;

    clock.advance_ms(DAY_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.exported.is_empty(), "{report:?}");
    assert_eq!(report.up_to_date, 1);
    assert_eq!(manifest_names(data.path()).len(), 1);
}

/// 設計書 §12 の 3 の受入の例: 書き出した後に、書き手を通さず（旧版の書き手のふり）同じ時刻の
/// 値を書き換える → トリガで版が進み、次の巡回で世代 2 が作られて新しい値が載る。
#[tokio::test]
async fn a_rewrite_behind_the_writer_produces_generation_2_with_the_new_value() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    close_pass(&place(data.path()), &clock, &[], &stop).await;
    let first = valid_for(data.path(), D1_FILE).await.expect("世代 1");

    {
        use sqlx::Connection;
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(data.path().join(D1_FILE));
        let mut conn = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let done = sqlx::query("UPDATE samples_1 SET c1 = 99 WHERE ptime = ?")
            .bind(DAY1_MS + 1000)
            .execute(&mut conn)
            .await
            .unwrap();
        assert_eq!(done.rows_affected(), 1);
        conn.close().await.unwrap();
    }
    // 版が進んだので世代 1 はもう有効でない。
    assert!(valid_for(data.path(), D1_FILE).await.is_none());

    clock.advance_ms(HOUR_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 2)]);
    let second = valid_for(data.path(), D1_FILE).await.expect("世代 2");
    assert_eq!(second.generation, 2);
    assert_ne!(second.source_version, first.source_version);
    assert_eq!(
        read_raw_column(&raw_path(data.path(), &second, "g1"), "temp"),
        vec![Some(0.0), Some(99.0), Some(2.0)]
    );
    // 世代 1 の成果物は書き換えない。
    assert_eq!(
        read_raw_column(&raw_path(data.path(), &first, "g1"), "temp"),
        vec![Some(0.0), Some(1.0), Some(2.0)]
    );
    assert_eq!(manifest_names(data.path()).len(), 2);
}

#[tokio::test]
async fn today_and_yesterday_before_1am_are_not_closed() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    write_day(data.path(), NEXT_MIDNIGHT_MS + 10 * 60_000, 2).await;
    let (_tx, stop) = stop_rx();

    // 07-13 00:59: 昨日（07-12）はまだ 1 時前、今日（07-13）は締めない。
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS - 60_000, OFFSET_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report, PassReport::default());
    assert!(manifest_names(data.path()).is_empty());

    // 07-13 01:00: 昨日だけ締める。
    clock.set_now_ms(NEXT_MIDNIGHT_MS + HOUR_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 1)]);
}

#[tokio::test]
async fn a_date_the_writer_holds_is_not_closed() {
    let data = tempfile::tempdir().unwrap();
    // 書き手が 07-12 のファイルを開いたまま（時計が進んでも、まだ切り替えていない）。
    let writer_clock = Arc::new(ManualClock::new(DAY1_MS, OFFSET_MS));
    let writer = TsWriter::open(data.path(), config(), writer_clock)
        .await
        .unwrap();
    writer
        .append("g1", DAY1_MS, &[Some(1.0), Some(0.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();
    let pinned = writer.pinned_dates().await;
    assert_eq!(pinned, vec![LocalDate::new(2026, 7, 12)]);

    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + 2 * HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &clock, &pinned, &stop).await;
    assert_eq!(
        report,
        PassReport {
            deferred: vec![LocalDate::new(2026, 7, 12)],
            ..PassReport::default()
        }
    );
    assert!(manifest_names(data.path()).is_empty());
    writer.close().await.unwrap();
}

/// 書き手の外（`banto-collect` の保存待ちの列）だけが持っている日付も締めない・消さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_date_held_only_outside_the_writer_is_neither_closed_nor_pruned() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let d1 = LocalDate::new(2026, 7, 12);
    let held = Arc::new(Mutex::new(vec![d1]));
    let now = NEXT_MIDNIGHT_MS + 2 * HOUR_MS;
    let writer = TsWriter::open(
        data.path(),
        config(),
        Arc::new(ManualClock::new(now, OFFSET_MS)),
    )
    .await
    .unwrap()
    .with_held_dates({
        let held = held.clone();
        Arc::new(move || held.lock().unwrap().clone())
    });
    let place = place(data.path());
    let clock = ManualClock::new(now, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place, &clock, &writer.pinned_dates().await, &stop).await;
    assert_eq!(report.deferred, vec![d1]);
    assert!(manifest_names(data.path()).is_empty());

    held.lock().unwrap().clear();
    let report = close_pass(&place, &clock, &writer.pinned_dates().await, &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 1)]);
    // 締めた後に時計が戻り、また列がその日付を持っても、消さない。
    held.lock().unwrap().push(d1);
    let today = LocalDate::from_epoch_ms(now, OFFSET_MS);
    let report = writer
        .prune_files_checked(0, today, |_| async { true })
        .await
        .unwrap();
    assert!(report.deleted.is_empty());
    assert!(data.path().join(D1_FILE).exists());
    writer.close().await.unwrap();
}

/// 日締めの後に時計を戻し、保存待ちの行で過去日のファイルを開き直す場面。旧い記録と新しい行の
/// 両方が tstore から読め、次の巡回で世代 2 が作られて Parquet にも両方が載る。同じ刻みは後の
/// 値が勝つ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_row_for_a_closed_day_reaches_the_file_and_the_next_generation() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let now = NEXT_MIDNIGHT_MS + 2 * HOUR_MS;
    let clock = Arc::new(ManualClock::new(now, OFFSET_MS));
    let writer = TsWriter::open(data.path(), config(), clock.clone())
        .await
        .unwrap();
    let place = place(data.path());
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place, &*clock, &writer.pinned_dates().await, &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 1)]);
    let first = valid_for(data.path(), D1_FILE).await.expect("世代 1");

    // 時計が前の日へ戻った間に列へ入った 2 行（1 つは旧い記録と同じ刻み）を、時計が今日へ
    // 進んだ後に保存する。続けて今日の行。
    let d1 = LocalDate::new(2026, 7, 12);
    let today = LocalDate::from_epoch_ms(now, OFFSET_MS);
    for (ptime_ms, value, file_date) in [
        (DAY1_MS + 2_000, 20.0, d1),
        (DAY1_MS + 3_000, 30.0, d1),
        (now, 40.0, today),
    ] {
        writer
            .append_queued(
                banto_tstore::QueuedRow {
                    group_key: "g1",
                    ptime_ms,
                    values: &[Some(value), Some(0.0)],
                    file_date,
                    queued_at: std::time::Instant::now(),
                },
                || {},
            )
            .await
            .expect("append_queued");
    }
    writer.flush().await.unwrap();
    assert_eq!(writer.pinned_dates().await, vec![today]);

    let expected = vec![Some(0.0), Some(1.0), Some(20.0), Some(30.0)];
    let reader = TsReader::open(&data.path().join(D1_FILE)).await.unwrap();
    let stored: Vec<Option<f64>> = reader
        .read_range("g1", i64::MIN, i64::MAX)
        .await
        .unwrap()
        .iter()
        .map(|sample| sample.values[0])
        .collect();
    reader.close().await;
    assert_eq!(stored, expected);

    clock.advance_ms(HOUR_MS);
    let report = close_pass(&place, &*clock, &writer.pinned_dates().await, &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 2)]);
    let second = valid_for(data.path(), D1_FILE).await.expect("世代 2");
    assert_eq!(
        read_raw_column(&raw_path(data.path(), &second, "g1"), "temp"),
        expected
    );
    assert_ne!(first.source_version, second.source_version);
    writer.close().await.unwrap();
}

#[tokio::test]
async fn a_file_without_rows_gets_a_manifest_with_an_empty_list() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 0).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 1)]);
    let manifest = valid_for(data.path(), D1_FILE).await.expect("有効な印");
    assert!(manifest.groups.is_empty());
    assert!(manifest.files.is_empty());
}

#[tokio::test]
async fn an_unreadable_manifest_still_counts_for_the_next_generation() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    let reader = TsReader::open(&data.path().join(D1_FILE)).await.unwrap();
    let source = SourceRef::new(
        D1_FILE,
        reader.file_id().map(str::to_string),
        reader.created_at_ms(),
    )
    .unwrap();
    reader.close().await;
    std::fs::create_dir_all(month_dir(data.path())).unwrap();
    std::fs::write(
        month_dir(data.path()).join(naming::manifest_file_name(&source, 1)),
        b"{broken",
    )
    .unwrap();

    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 2)]);
}

#[tokio::test]
async fn a_pass_stops_before_exporting_when_asked() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (tx, stop) = stop_rx();
    tx.send_replace(true);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert!(report.stopped);
    assert!(manifest_names(data.path()).is_empty());
}

#[test]
fn needs_pass_follows_the_cutoff_and_the_retry_time() {
    let d = LocalDate::new(2026, 7, 12);
    let e = LocalDate::new(2026, 7, 13);
    let hour = Duration::from_secs(3_600);
    assert!(needs_pass(None, d, None, 0, hour));
    assert!(!needs_pass(Some(d), d, None, 0, hour));
    assert!(needs_pass(Some(d), e, None, 0, hour));
    // 失敗のやり直し: 時刻を過ぎたら。
    assert!(!needs_pass(Some(d), d, Some(10_000), 9_999, hour));
    assert!(needs_pass(Some(d), d, Some(10_000), 10_000, hour));
    // 時計がやり直しの時刻より 1 時間以上前へ戻ったら、待たずにやり直す。
    assert!(needs_pass(
        Some(d),
        d,
        Some(10 * HOUR_MS),
        8 * HOUR_MS,
        hour
    ));
}

#[test]
fn closing_cutoff_is_the_local_date_one_hour_ago() {
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS - 1, OFFSET_MS);
    assert_eq!(closing_cutoff(&clock), LocalDate::new(2026, 7, 12));
    clock.set_now_ms(NEXT_MIDNIGHT_MS + HOUR_MS);
    assert_eq!(closing_cutoff(&clock), LocalDate::new(2026, 7, 13));
}

fn no_pinned() -> PinnedDates {
    Arc::new(|| Box::pin(async { Vec::new() }))
}

#[tokio::test]
async fn the_task_closes_at_startup_and_stops_on_the_signal() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
    let (tx, stop) = stop_rx();
    let task = tokio::spawn(run_with(
        place(data.path()),
        no_pinned(),
        clock,
        Duration::from_millis(10),
        RETRY_AFTER,
        DEFERRED_RETRY,
        stop,
    ));
    // 起動時の巡回で印ができるまで待つ（上限つき）。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while manifest_names(data.path()).is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "起動時の巡回が終わらない"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("止める合図で止まる")
        .unwrap();
    assert_eq!(manifest_names(data.path()).len(), 1);
}

#[tokio::test]
async fn the_task_stops_when_the_sender_is_dropped() {
    let data = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
    let (tx, stop) = stop_rx();
    let task = tokio::spawn(run_with(
        place(data.path()),
        no_pinned(),
        clock,
        Duration::from_secs(3_600),
        RETRY_AFTER,
        DEFERRED_RETRY,
        stop,
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("持ち主がいなくなったら止まる")
        .unwrap();
}

#[test]
fn closable_dates_skip_pinned_and_the_cutoff_day() {
    let cutoff = LocalDate::new(2026, 7, 13);
    let d = LocalDate::new(2026, 7, 12);
    assert!(is_closable(d, cutoff, &[]));
    assert!(!is_closable(d, cutoff, &[d]));
    assert!(!is_closable(cutoff, cutoff, &[]));
}

#[tokio::test]
async fn a_stop_after_the_last_chunk_does_not_publish_and_the_next_pass_writes_generation_1() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (tx, stop) = stop_rx();
    BEFORE_PUBLISH.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            tx.send_replace(true);
        }));
    });
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    BEFORE_PUBLISH.with(|hook| *hook.borrow_mut() = None);
    assert!(report.stopped);
    assert!(report.exported.is_empty());
    assert!(manifest_names(data.path()).is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(month_dir(data.path()))
        .map(|dir| dir.map(|e| e.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "一時のファイルが残った: {leftovers:?}"
    );

    let (_tx2, stop2) = stop_rx();
    let report = close_pass(&place(data.path()), &clock, &[], &stop2).await;
    assert_eq!(report.exported, vec![(D1_FILE.to_string(), 1)]);
}

#[tokio::test]
async fn a_deferred_date_is_picked_up_within_the_same_day_without_a_duplicate() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    let d1 = LocalDate::new(2026, 7, 12);
    let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
    let held = Arc::new(Mutex::new(vec![d1]));
    let calls = Arc::new(AtomicUsize::new(0));
    let pinned: PinnedDates = {
        let (held, calls) = (held.clone(), calls.clone());
        Arc::new(move || {
            let (held, calls) = (held.clone(), calls.clone());
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                held.lock().unwrap().clone()
            })
        })
    };
    let (tx, stop) = stop_rx();
    let task = tokio::spawn(run_with(
        place(data.path()),
        pinned,
        clock.clone(),
        Duration::from_millis(10),
        RETRY_AFTER,
        DEFERRED_RETRY,
        stop,
    ));
    let wait = |what: &'static str, cond: Box<dyn Fn() -> bool>| async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !cond() {
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    // 巡回が終わり、再巡回の期限が設定された後に進める（pinned の呼び出しは巡回の途中）。
    wait("01:00 の巡回が終わらない", Box::new(|| passes_done() >= 1)).await;
    assert!(calls.load(Ordering::SeqCst) >= 1);
    assert!(manifest_names(data.path()).is_empty());
    // 書き手が解放し、5 分後（同じ日）になる。
    held.lock().unwrap().clear();
    clock.set_now_ms(NEXT_MIDNIGHT_MS + HOUR_MS + 5 * 60_000);
    {
        let path = data.path().to_path_buf();
        wait(
            "見送った日付を拾わない",
            Box::new(move || manifest_names(&path).len() == 1),
        )
        .await;
    }
    // さらに巡回しても重複（世代 2）は作らない。
    clock.set_now_ms(NEXT_MIDNIGHT_MS + 3 * HOUR_MS);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(manifest_names(data.path()).len(), 1);
    tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("止まる")
        .unwrap();
}

async fn wait_for_pass(what: &str, n: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while passes_done() < n {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn scheduler_retries_events_after_rollback_during_event_publication() {
    check_event_retry_after_rollback(false).await;
}

#[tokio::test]
async fn scheduler_retries_events_after_rollback_during_value_publication() {
    check_event_retry_after_rollback(true).await;
}

async fn check_event_retry_after_rollback(during_values: bool) {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    let clock = Arc::new(ManualClock::new(DAY1_MS, OFFSET_MS));
    let store = Arc::new(
        EventStore::open(&place, clock.clone(), "test")
            .await
            .unwrap(),
    );
    store.mark_alive(None).await.unwrap();
    let closing_time = NEXT_MIDNIGHT_MS + HOUR_MS;
    clock.set_now_ms(closing_time);
    let at_publish = clock.clone();
    let rewind = move || at_publish.set_now_ms(closing_time - 1);
    if during_values {
        write_day(data.path(), DAY1_MS, 2).await;
        BEFORE_PUBLISH.set(Some(Box::new(rewind)));
    } else {
        event_export::tests::on_next_publish(rewind);
    }
    let (tx, stop) = stop_rx();
    let task = tokio::spawn(run_scheduled(
        place,
        no_pinned(),
        Some(store.clone()),
        clock.clone(),
        Schedule {
            // 次の時計確認は下の watch の通知で起こす。
            interval: Duration::from_secs(3600),
            retry_after: RETRY_AFTER,
            deferred_retry: DEFERRED_RETRY,
        },
        stop,
        None,
    ));
    wait_for_pass("起動時の巡回が終わらない", 1).await;
    BEFORE_PUBLISH.set(None);
    let marker = month_dir(data.path()).join("20260712.events.g0001.events.json");
    assert_eq!(clock.now_ms(), closing_time - 1);
    assert!(!marker.exists());
    // 次の確認より前に開始時と同じ境に戻る。翌日や失敗の再試行を待たずに締め直す。
    clock.set_now_ms(closing_time);
    tx.send_replace(false);
    wait_for_pass("時計の巻き戻しで見送った出来事を締め直さない", 2).await;
    assert!(marker.is_file());
    tx.send_replace(true);
    task.await.unwrap();
    store.close().await.unwrap();
}

pub(super) async fn recorded(store: &EventStore) -> Vec<EventRecord> {
    store
        .list_events(
            &EventFilter::default(),
            EventOrder::OldestFirst,
            0,
            100,
            None,
        )
        .await
        .unwrap()
        .events
        .into_iter()
        .filter(|e| e.category == EventCategory::Store)
        .collect()
}

#[tokio::test]
async fn deferred_rewrite_records_the_new_generation_at_detection_time() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
    let store = Arc::new(
        EventStore::open(&place, clock.clone(), "test")
            .await
            .unwrap(),
    );
    let (tx, stop) = stop_rx();
    write_day(data.path(), DAY1_MS, 2).await;
    let first = close_pass(&place, &*clock, &[], &stop).await;
    assert_eq!(first.exported, [(D1_FILE.into(), 1)]);
    write_day(data.path(), DAY1_MS, 3).await;
    let held = Arc::new(Mutex::new(vec![LocalDate::new(2026, 7, 12)]));
    let pinned: PinnedDates = {
        let held = held.clone();
        Arc::new(move || {
            let held = held.clone();
            Box::pin(async move { held.lock().unwrap().clone() })
        })
    };
    let (passes, mut rx) = watch::channel(());
    let task = tokio::spawn(run_scheduled(
        place,
        pinned,
        Some(store.clone()),
        clock.clone(),
        Schedule {
            interval: Duration::from_millis(10),
            retry_after: RETRY_AFTER,
            deferred_retry: DEFERRED_RETRY,
        },
        stop,
        Some(passes),
    ));
    wait_for_pass("初回の巡回", 1).await;
    assert!(rx.has_changed().unwrap());
    rx.borrow_and_update();
    assert!(recorded(&store).await.is_empty());
    held.lock().unwrap().clear();
    clock.advance_ms(5 * 60_000);
    wait_for_pass("部分巡回", 2).await;
    assert!(rx.has_changed().unwrap());
    rx.borrow_and_update();
    let detected = clock.now_ms();
    clock.advance_ms(DAY_MS);
    wait_for_pass("翌日の巡回", 3).await;
    assert!(rx.has_changed().unwrap());
    tx.send_replace(true);
    task.await.unwrap();
    let events = recorded(&store).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, KIND_ARCHIVE_REWRITTEN);
    assert_eq!(events[0].time_ms, detected);
    let target = events[0].payload.as_ref().unwrap();
    assert_eq!(target["source"], D1_FILE);
    assert_eq!(target["day"], "20260712");
    assert_eq!(target["generation"], 2);
    assert!(target["file_id"].is_string());
    store.close().await.unwrap();
}

#[tokio::test]
async fn value_failure_is_recorded_once_per_day_without_paths_and_survives_a_closed_log() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
    let store = EventStore::open(&place, clock.clone(), "test")
        .await
        .unwrap();
    let (_tx, stop) = stop_rx();
    let source = data.path().join(D1_FILE);
    std::fs::write(&source, b"not a sqlite database").unwrap();
    std::fs::write(data.path().join(ARCHIVE_DIR), b"blocked").unwrap();
    let pass = || {
        close_pass_with_budget(
            &place,
            archive_root(&place),
            StoreLog {
                clock: &*clock,
                store: Some(&store),
            },
            &[],
            &stop,
            None,
            correct::CORRECTION_VALUE_BUDGET,
        )
    };
    let detected = clock.now_ms();
    // 初回は元を開けず、1 時間後は元を開けても書き出し先を開けない。
    // 判明した元の id や世代によらず、同じ日の同じ名前の値の失敗は 1 件だけ。
    let first = pass().await;
    assert_eq!(first.failed.len(), 1);
    std::fs::rename(&source, data.path().join("broken")).unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    clock.advance_ms(HOUR_MS);
    let retry = pass().await;
    assert_eq!(retry.failed.len(), 1);
    assert_ne!(first.failed[0].1, retry.failed[0].1);
    assert_eq!(recorded(&store).await.len(), 1);
    clock.advance_ms(DAY_MS);
    assert_eq!(pass().await.failed.len(), 1);
    let events = recorded(&store).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].time_ms, detected);
    assert_eq!(events[1].time_ms, clock.now_ms());
    for event in events {
        assert_eq!(event.kind, KIND_ARCHIVE_FAILED);
        let payload = event.payload.unwrap();
        assert_eq!(payload["stage"], "values");
        assert_eq!(
            payload["target"],
            serde_json::json!({"day": "20260712", "source": D1_FILE})
        );
        let folder = data.path().file_name().unwrap().to_str().unwrap();
        assert!(!payload.to_string().contains(folder));
        assert!(!event.text.unwrap().contains(folder));
    }
    store.close().await.unwrap();
    let report = pass().await;
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, D1_FILE);
    assert!(!report.stopped);
}

#[tokio::test]
async fn failed_events_retry_with_the_full_pass_and_not_deferred_values() {
    use crate::events::{EventBody, EventCategory, NewEvent, LOCAL_PRODUCER};

    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 2).await;
    let day = LocalDate::new(2026, 7, 12);
    let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
    let place = place(data.path());
    let store = Arc::new(
        EventStore::open(&place, clock.clone(), "test")
            .await
            .unwrap(),
    );
    let event = NewEvent {
        producer: LOCAL_PRODUCER.into(),
        producer_event_id: "test".into(),
        body: EventBody::new(EventCategory::Note, "memo", DAY1_MS),
    };
    assert!(store.append(&[event]).await.unwrap()[0].is_ok());
    // 値は見送り、出来事だけが失敗する。値の書き出しの失敗で再巡回しないようにする。
    let archive = data.path().join(ARCHIVE_DIR);
    std::fs::write(&archive, b"blocked").unwrap();
    let (tx, stop) = stop_rx();
    let (passes, mut rx) = watch::channel(());
    let task = tokio::spawn(run_scheduled(
        place,
        Arc::new(move || Box::pin(async move { vec![day] })),
        Some(store.clone()),
        clock.clone(),
        Schedule {
            interval: Duration::from_millis(10),
            retry_after: RETRY_AFTER,
            deferred_retry: DEFERRED_RETRY,
        },
        stop,
        Some(passes),
    ));
    wait_for_pass("起動時の巡回が終わらない", 1).await;
    assert!(rx.has_changed().unwrap());
    rx.borrow_and_update();
    std::fs::rename(&archive, data.path().join("blocker")).unwrap();
    clock.advance_ms(5 * 60_000);
    wait_for_pass("見送った値の再巡回が走らない", 2).await;
    assert!(!rx.has_changed().unwrap());
    let month = archive.join("2026").join("07");
    let marker = month.join("20260712.events.g0001.events.json");
    assert!(!marker.exists());
    clock.advance_ms(55 * 60_000);
    wait_for_pass("出来事の失敗で全体を再巡回しない", 3).await;
    assert!(rx.has_changed().unwrap());
    assert!(marker.is_file());
    assert!(month.join("20260712.events.g0001.parquet").is_file());
    let failures = recorded(&store).await;
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].kind, KIND_ARCHIVE_FAILED);
    let payload = failures[0].payload.as_ref().unwrap();
    assert_eq!(payload["stage"], "events");
    assert_eq!(payload["target"]["day"], "20260712");
    tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("止まる")
        .unwrap();
    store.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_partial_pass_does_not_push_back_the_full_retry() {
    let data = tempfile::tempdir().unwrap();
    // A（07-12）は失敗させ、B（07-13）は書き手が保持して見送る。
    write_day(data.path(), DAY1_MS, 2).await;
    write_day(data.path(), DAY1_MS + DAY_MS, 2).await;
    // 2 段目の置き場の位置にファイルを置き、書き出しを失敗させる。
    std::fs::write(data.path().join(ARCHIVE_DIR), b"not a directory").unwrap();
    let t0 = NEXT_MIDNIGHT_MS + DAY_MS + HOUR_MS; // 07-14 01:00（日本時間）
    let d2 = LocalDate::new(2026, 7, 13);
    let clock = Arc::new(ManualClock::new(t0, OFFSET_MS));
    let held = Arc::new(Mutex::new(vec![d2]));
    let pinned: PinnedDates = {
        let held = held.clone();
        Arc::new(move || {
            let held = held.clone();
            Box::pin(async move { held.lock().unwrap().clone() })
        })
    };
    let (tx, stop) = stop_rx();
    let task = tokio::spawn(run_with(
        place(data.path()),
        pinned,
        clock.clone(),
        Duration::from_millis(10),
        RETRY_AFTER,
        DEFERRED_RETRY,
        stop,
    ));
    // 01:00 の全体の巡回（A が失敗、全体の再巡回は 02:00）。
    wait_for_pass("01:00 の巡回が終わらない", 1).await;
    // B を解放して 01:05 に部分巡回（B も失敗するが、再巡回は 02:05 へずらさない）。
    held.lock().unwrap().clear();
    clock.set_now_ms(t0 + 5 * 60_000);
    wait_for_pass("見送った日付の巡回が走らない", 2).await;
    // 02:00 ちょうどに全体の再巡回が走る（02:05 まで待たない）。
    clock.set_now_ms(t0 + HOUR_MS);
    wait_for_pass("02:00 の全体の再巡回が走らない", 3).await;
    tx.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("止まる")
        .unwrap();
}

/// 故障注入: 印の最終名への改名の後、`fail_syncs` 回だけ `sync` を失敗させる。
#[derive(Debug, Default)]
struct Faults {
    manifest_renamed: std::sync::atomic::AtomicBool,
    fail_syncs: std::sync::atomic::AtomicUsize,
    syncs: std::sync::Mutex<Vec<PathBuf>>,
}

#[derive(Debug)]
struct FaultDir {
    inner: Arc<dyn ArchiveDir>,
    faults: Arc<Faults>,
}

impl FaultDir {
    fn wrap(inner: Arc<dyn ArchiveDir>, faults: &Arc<Faults>) -> Arc<dyn ArchiveDir> {
        Arc::new(Self {
            inner,
            faults: Arc::clone(faults),
        })
    }
}

impl ArchiveDir for FaultDir {
    fn create_new(&self, name: &str) -> std::io::Result<Option<std::fs::File>> {
        self.inner.create_new(name)
    }
    fn open_read(&self, name: &str) -> std::io::Result<Option<std::fs::File>> {
        self.inner.open_read(name)
    }
    fn exists(&self, name: &str) -> std::io::Result<bool> {
        self.inner.exists(name)
    }
    fn remove(&self, name: &str) -> std::io::Result<bool> {
        self.inner.remove(name)
    }
    fn rename_no_replace(&self, from: &str, to: &str) -> std::io::Result<bool> {
        let done = self.inner.rename_no_replace(from, to)?;
        if done && naming::is_manifest_file_name(to) {
            self.faults
                .manifest_renamed
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(done)
    }
    fn list_names(&self) -> std::io::Result<Vec<String>> {
        self.inner.list_names()
    }
    fn open_dir(&self, name: &str) -> std::io::Result<Option<Arc<dyn ArchiveDir>>> {
        Ok(self
            .inner
            .open_dir(name)?
            .map(|dir| FaultDir::wrap(dir, &self.faults)))
    }
    fn ensure_dir(&self, name: &str) -> std::io::Result<Arc<dyn ArchiveDir>> {
        Ok(FaultDir::wrap(self.inner.ensure_dir(name)?, &self.faults))
    }
    fn sync(&self) -> std::io::Result<()> {
        use std::sync::atomic::Ordering::SeqCst;
        self.faults
            .syncs
            .lock()
            .unwrap()
            .push(self.inner.display_path());
        if self.faults.manifest_renamed.load(SeqCst) {
            let left = self.faults.fail_syncs.load(SeqCst);
            if left > 0 {
                self.faults.fail_syncs.store(left - 1, SeqCst);
                return Err(std::io::Error::other("注入した sync の失敗"));
            }
        }
        self.inner.sync()
    }
    fn display_path(&self) -> PathBuf {
        self.inner.display_path()
    }
}

/// 故障注入の根（`data_dir`）を作る。
fn faulty_root(data: &Path, fail_syncs: usize) -> (Arc<dyn ArchiveDir>, Arc<Faults>) {
    let faults = Arc::new(Faults::default());
    faults
        .fail_syncs
        .store(fail_syncs, std::sync::atomic::Ordering::SeqCst);
    (FaultDir::wrap(PathDir::shared(data), &faults), faults)
}

fn month_syncs(faults: &Faults, data: &Path) -> usize {
    let month = month_dir(data);
    faults
        .syncs
        .lock()
        .unwrap()
        .iter()
        .filter(|p| **p == month)
        .count()
}

#[tokio::test]
async fn a_sync_failure_after_the_manifest_rename_is_retried_by_the_next_pass() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();

    // 1 回目: 印の改名の後の確定だけ失敗 → failed（印は読める）。
    let (root, _faults) = faulty_root(data.path(), 1);
    let report = close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.up_to_date, 0);
    assert!(valid_for(data.path(), D1_FILE).await.is_some());

    // 2 回目: 確定が成功して UpToDate。その間に月のフォルダの確定が呼ばれる。
    let (root, faults2) = faulty_root(data.path(), 0);
    faults2
        .manifest_renamed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let report = close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(report.up_to_date, 1);
    assert!(report.exported.is_empty());
    assert!(month_syncs(&faults2, data.path()) > 0);
}

#[tokio::test]
async fn a_sync_failure_on_the_resync_keeps_the_file_failed() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let (root, _faults) = faulty_root(data.path(), 1);
    let report = close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    assert_eq!(report.failed.len(), 1, "{report:?}");

    // 2 回目も確定が失敗 → UpToDate にならず failed。
    let (root, faults2) = faulty_root(data.path(), 1);
    faults2
        .manifest_renamed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let report = close_pass_in(&place(data.path()), root, &clock, &[], &stop, None).await;
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.up_to_date, 0);
}

// --- #1306 段 3 ①b-2: 握ったフォルダの置き場でも同じ結果 ------------------------------------

/// 書き出し・2 回目の巡回・元の書き換え（世代 2）を、パスの置き場と握ったフォルダの置き場で
/// 回し、同じ結果（世代・成果物の名前と種類・値）になる。`close_tree` が年月のフォルダに置く
/// 印のファイル（`MARKER_NAME`）があっても、印の一覧・世代の数えに混ざらない。
#[tokio::test]
async fn every_place_exports_rewrites_and_skips_the_same_way() {
    let temp = tempfile::tempdir().unwrap();
    let mut layouts = Vec::new();
    for (label, data, place, _root) in places(temp.path()) {
        write_day(&data, DAY1_MS, 3).await;
        let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
        let (_tx, stop) = stop_rx();
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert_eq!(
            report.exported,
            vec![(D1_FILE.to_string(), 1)],
            "{label}: {report:?}"
        );
        assert!(report.failed.is_empty(), "{label}: {report:?}");
        let first = valid_for(&data, D1_FILE).await.expect("世代 1");
        assert_eq!(
            read_raw_column(&raw_path(&data, &first, "g1"), "temp"),
            vec![Some(0.0), Some(1.0), Some(2.0)],
            "{label}"
        );

        // 付け替えの印のファイルが年月のフォルダにあっても、2 回目は何も書かない。
        std::fs::write(month_dir(&data).join(banto_safe_root::MARKER_NAME), b"").unwrap();
        clock.advance_ms(HOUR_MS);
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert!(report.exported.is_empty(), "{label}: {report:?}");
        assert!(report.failed.is_empty(), "{label}: {report:?}");
        assert_eq!(report.up_to_date, 1, "{label}");

        // 書き手を通さず書き換える → 世代 2。
        {
            use sqlx::Connection;
            let options = sqlx::sqlite::SqliteConnectOptions::new().filename(data.join(D1_FILE));
            let mut conn = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            sqlx::query("UPDATE samples_1 SET c1 = 99 WHERE ptime = ?")
                .bind(DAY1_MS + 1000)
                .execute(&mut conn)
                .await
                .unwrap();
            conn.close().await.unwrap();
        }
        clock.advance_ms(HOUR_MS);
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert_eq!(
            report.exported,
            vec![(D1_FILE.to_string(), 2)],
            "{label}: {report:?}"
        );
        let second = valid_for(&data, D1_FILE).await.expect("世代 2");
        assert_eq!(
            read_raw_column(&raw_path(&data, &second, "g1"), "temp"),
            vec![Some(0.0), Some(99.0), Some(2.0)],
            "{label}"
        );
        assert_eq!(manifest_names(&data).len(), 2, "{label}");
        // 一時のファイルは残らない。
        let leftovers: Vec<_> = std::fs::read_dir(month_dir(&data))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{label}: {leftovers:?}");

        let layout = |m: &Manifest| -> Vec<(String, ArtifactKind, String)> {
            let mut files: Vec<_> = m
                .files
                .iter()
                .map(|f| {
                    // 2 つ目の要素は元のファイルの ID から決まる（tstore のファイルごとに違う）。
                    let mut parts: Vec<&str> = f.path.split('.').collect();
                    parts.remove(1);
                    (parts.join("."), f.kind, f.group_key.clone())
                })
                .collect();
            files.sort_by(|a, b| a.0.cmp(&b.0));
            files
        };
        layouts.push((label, layout(&first), layout(&second)));
    }
    let (first_label, first, second) = &layouts[0];
    for (label, a, b) in &layouts[1..] {
        assert_eq!(a, first, "{label} と {first_label} で世代 1 が違う");
        assert_eq!(b, second, "{label} と {first_label} で世代 2 が違う");
    }
}

/// 2 段目の置き場の位置にファイルがあれば、どの置き場でも失敗として数え（後でやり直す）、
/// 何も公開しない。
#[tokio::test]
async fn every_place_fails_when_a_file_blocks_the_archive_dir() {
    let temp = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(temp.path()) {
        write_day(&data, DAY1_MS, 2).await;
        std::fs::write(data.join(ARCHIVE_DIR), b"not a directory").unwrap();
        let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
        let (_tx, stop) = stop_rx();
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert_eq!(report.failed.len(), 1, "{label}: {report:?}");
        assert!(report.exported.is_empty(), "{label}");
        assert_eq!(
            std::fs::read(data.join(ARCHIVE_DIR)).unwrap(),
            b"not a directory",
            "{label}"
        );
    }
}

/// 常駐の処理（`run_with`）も握ったフォルダの置き場で起動時に書き出し、止める合図で止まる。
#[tokio::test]
async fn the_task_runs_on_a_managed_place() {
    let temp = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(temp.path()).into_iter().skip(1) {
        write_day(&data, DAY1_MS, 2).await;
        let clock = Arc::new(ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS));
        let (tx, stop) = stop_rx();
        let task = tokio::spawn(run_with(
            place,
            no_pinned(),
            clock,
            Duration::from_millis(10),
            RETRY_AFTER,
            DEFERRED_RETRY,
            stop,
        ));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while manifest_names(&data).is_empty() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{label}: 起動時の巡回が終わらない"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tx.send_replace(true);
        tokio::time::timeout(Duration::from_secs(30), task)
            .await
            .expect("止める合図で止まる")
            .unwrap();
        assert_eq!(manifest_names(&data).len(), 1, "{label}");
    }
}

/// 設定モード ⇔ 運用モードの付け替えが 2 段目の木（`archive\YYYY\MM\*.parquet`・印）を扱える
/// （Windows の Guarded）。1 周目（`scan_tree`、読むだけ・昇格は要らない）は問題なしで通る。
/// 締める・緩める（所有者を Administrators へ移すので昇格した管理者だけ。CI で確かめる）は
/// 止まらず・飛ばさず、締めた後に `close_tree` が年月のフォルダに置いた印のファイルがあっても
/// 巡回は有効な印を見つけ、書き換えれば新しい世代を書ける（`data` は握ったまま。サービスと同じ）。
#[cfg(windows)]
#[tokio::test]
async fn the_archive_tree_passes_scan_and_survives_close_and_relax() {
    use banto_safe_root::{AbortReason, Mode, ModeAccess, StopSignal};
    let temp = tempfile::tempdir().unwrap();
    let (root, data) = crate::test_support::held_data(temp.path(), Mode::Guarded);
    let data_path = data.final_path().to_path_buf();
    let place = DataPlace::Managed {
        dir: data.clone(),
        expected: None,
    };
    write_day(&data_path, DAY1_MS, 3).await;
    let clock = ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS);
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_eq!(
        report.exported,
        vec![(D1_FILE.to_string(), 1)],
        "{report:?}"
    );

    let pinned = root.pinned().expect("Guarded");
    let no_stop = || StopSignal::None;
    let scanned = pinned.scan_tree(&no_stop, &mut |_| {});
    assert!(scanned.is_ok(), "1 周目で問題になった: {scanned:?}");

    let me = banto_safe_root::acl::current_user_sid().unwrap();
    let mode = ModeAccess::for_users([me]).expect("相手");
    match pinned.close_tree(&mode, &no_stop, &mut |_| {}) {
        Ok(_) => {}
        Err(abort)
            if abort.written == 0
                && matches!(abort.reason, AbortReason::Io(_))
                && std::env::var_os("CI").is_none() =>
        {
            eprintln!("skip: 締めるのは昇格した管理者だけ（{abort:?}）- CI で確かめる");
            return;
        }
        Err(abort) => panic!("2 周目が止まった: {abort:?}"),
    }
    assert!(
        month_dir(&data_path)
            .join(banto_safe_root::MARKER_NAME)
            .is_file(),
        "年月のフォルダに印が無い"
    );
    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_eq!(report.up_to_date, 1, "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");

    let relaxed = pinned.relax_tree(&mode, &mut |_| {}).expect("緩める");
    assert!(relaxed.skipped.is_empty(), "{relaxed:?}");
    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_eq!(report.up_to_date, 1, "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
}
