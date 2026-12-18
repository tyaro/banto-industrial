//! [`super`]（締める巡回からの補正の集計）の試験。tstore のファイルは試験がパスで書き、同じ日付の
//! 連番違い（構成の変更）や同じ名前の作り直しで時刻の重なる元を作る。

use super::super::tests::{
    config, month_dir, place, places, stop_rx, valid_for, DAY1_MS, DAY_MS, HOUR_MS,
    NEXT_MIDNIGHT_MS, OFFSET_MS,
};
use super::super::{archive_root, close_pass, close_pass_with_budget, PassReport};
use super::*;
use banto_tarchive::{read_agg_pieces, ArtifactKind, PathDir};
use banto_tstore::{GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
use std::path::Path;

const FILE_1: &str = "20260712-001.sqlite3";
const FILE_2: &str = "20260712-002.sqlite3";
const FILE_3: &str = "20260712-003.sqlite3";

/// 構成の変種 `n`（g2 にタグを足して構成のハッシュを変え、同じ日付の次の連番のファイルにする。
/// g1 は同じ鍵・周期・タグのまま）。`n == 0` は元の構成。
pub(in crate::archive) fn variant(n: usize) -> StoreConfig {
    let mut config = config();
    for i in 0..n {
        config.groups[1].tags.push(TagColumn {
            key: format!("x{i}"),
            name: format!("extra{i}"),
            data_type: "f32".to_string(),
            unit: None,
            decimals: 1,
        });
    }
    config
}

/// g1 の周期を `period_ms` に変えた構成（g2 にもタグを足してハッシュを変える）。
fn with_period(period_ms: u32) -> StoreConfig {
    let mut config = variant(1);
    let g1: &mut GroupConfig = &mut config.groups[0];
    g1.period_ms = period_ms;
    config
}

/// 時計 `clock_ms` の書き手（構成 `config`）で、g1 に `ptimes`（`DAY1_MS` からの秒）の行を値
/// `base + 秒` で書いて閉じる。
pub(in crate::archive) async fn write_rows(
    dir: &Path,
    config: StoreConfig,
    clock_ms: i64,
    seconds: &[i64],
    base: f64,
) {
    write_rows_at(dir, config, DAY1_MS, clock_ms, seconds, base).await;
}

/// [`write_rows`] の `ptime` の起点を `day_ms` にしたもの。
async fn write_rows_at(
    dir: &Path,
    config: StoreConfig,
    day_ms: i64,
    clock_ms: i64,
    seconds: &[i64],
    base: f64,
) {
    let clock = Arc::new(ManualClock::new(clock_ms, OFFSET_MS));
    let writer = TsWriter::open(dir, config, clock).await.expect("open");
    for &s in seconds {
        writer
            .append(
                "g1",
                day_ms + s * 1000,
                &[Some(base + s as f64), Some((s % 2) as f64)],
            )
            .await
            .expect("append");
    }
    writer.close().await.expect("close");
}

pub(in crate::archive) fn closing_clock() -> ManualClock {
    ManualClock::new(NEXT_MIDNIGHT_MS + HOUR_MS, OFFSET_MS)
}

/// 年月のフォルダの補正の印の名前（昇順）。
pub(in crate::archive) fn correction_names(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(month_dir(data)) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| naming::is_correction_file_name(n))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

fn read_marker(data: &Path, name: &str) -> CorrectionManifest {
    read_correction(&PathDir::new(month_dir(data)), name).expect("補正の印")
}

fn file_names(m: &CorrectionManifest) -> Vec<&str> {
    m.sources.iter().map(|s| s.source.file_name()).collect()
}

fn assert_no_failure(report: &PassReport) {
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(!report.stopped, "{report:?}");
}

/// A（0〜9 秒）と B（5〜14 秒、構成の変更で連番 2）。同じ g1 で 5〜9 秒が重なる。
pub(in crate::archive) async fn write_overlapping_pair(data: &Path) {
    write_rows(data, variant(0), DAY1_MS, &(0..10).collect::<Vec<_>>(), 0.0).await;
    write_rows(
        data,
        variant(1),
        DAY1_MS + HOUR_MS,
        &(5..15).collect::<Vec<_>>(),
        100.0,
    )
    .await;
}

/// 補正の印が組の元の今の版を記録し、1 分・1 時間の成果物がそろっていること。
async fn assert_marker_matches(data: &Path, marker: &CorrectionManifest, sources: &[&str]) {
    assert_eq!(file_names(marker), sources);
    assert_eq!(marker.group_key, "g1");
    for recorded in &marker.sources {
        let manifest = valid_for(data, recorded.source.file_name())
            .await
            .expect("元ごとの有効な印");
        assert_eq!(recorded.source_version, manifest.source_version);
        assert!(recorded.source.same_source(&manifest.source));
    }
    let kinds: Vec<ArtifactKind> = marker.files.iter().map(|f| f.kind).collect();
    assert_eq!(kinds, vec![ArtifactKind::Agg1m, ArtifactKind::Agg1h]);
    for file in &marker.files {
        let size = std::fs::metadata(month_dir(data).join(&file.path))
            .expect("補正の集計のファイル")
            .len();
        assert_eq!(size, file.size);
    }
    let temps: Vec<_> = std::fs::read_dir(month_dir(data))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(naming::TEMP_SUFFIX))
        .collect();
    assert!(temps.is_empty(), "{temps:?}");
}

#[tokio::test]
async fn overlapping_files_get_a_correction_once_and_a_second_pass_keeps_generation_1() {
    let data = tempfile::tempdir().unwrap();
    write_overlapping_pair(data.path()).await;
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();

    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_no_failure(&report);
    assert_eq!(report.exported.len(), 2, "{report:?}");
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    let names = correction_names(data.path());
    assert_eq!(names, report.corrections);
    let marker = read_marker(data.path(), &names[0]);
    assert_eq!(marker.generation, 1);
    assert_eq!(marker.written_at_ms, NEXT_MIDNIGHT_MS + HOUR_MS);
    assert_marker_matches(data.path(), &marker, &[FILE_1, FILE_2]).await;
    // 名前の元は後から書かれた B。
    assert!(names[0].starts_with("20260712-002."), "{names:?}");
    // 公開した 1 分・1 時間の集計を読み戻す。重なる 5〜9 秒は後から書かれた B の値（105〜109）が
    // 勝つので、A の 0〜4（合計 10）と B の 105〜114（合計 1095）の 15 点、合計 1105。
    let first_hour = DAY1_MS.div_euclid(HOUR_MS) * HOUR_MS;
    for file in &marker.files {
        let archive = PathDir::file(&month_dir(data.path()).join(&file.path)).expect("ファイル");
        let read = read_agg_pieces(&archive, "t1", first_hour, first_hour + HOUR_MS * 2)
            .expect("補正の集計を読める");
        assert_eq!(
            read.pieces.iter().map(|p| p.count).sum::<u64>(),
            15,
            "{:?}",
            file.kind
        );
        assert_eq!(
            read.pieces.iter().map(|p| p.sum).sum::<f64>(),
            1105.0,
            "{:?}",
            file.kind
        );
    }

    clock.advance_ms(DAY_MS);
    let report = close_pass(&place(data.path()), &clock, &[], &stop).await;
    assert_no_failure(&report);
    assert!(report.corrections.is_empty(), "{report:?}");
    assert_eq!(report.corrections_up_to_date, 1, "{report:?}");
    assert_eq!(correction_names(data.path()), names);
}

#[tokio::test]
async fn a_changed_source_gets_a_new_generation_and_a_new_correction() {
    let data = tempfile::tempdir().unwrap();
    write_overlapping_pair(data.path()).await;
    let clock = Arc::new(closing_clock());
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let store = crate::events::EventStore::open(&place, clock.clone(), "test")
        .await
        .unwrap();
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
            CORRECTION_VALUE_BUDGET,
        )
    };
    pass().await;
    assert!(super::super::tests::recorded(&store).await.is_empty());
    let first = correction_names(data.path());
    assert_eq!(first.len(), 1);

    // B に書き足す（同じ構成なので同じ連番 2 のファイルへ。版が進む）。
    write_rows(data.path(), variant(1), DAY1_MS + 2 * HOUR_MS, &[20], 100.0).await;
    clock.advance_ms(HOUR_MS);
    let report = pass().await;
    let events = super::super::tests::recorded(&store).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, crate::events::KIND_ARCHIVE_REWRITTEN);
    assert_eq!(events[0].payload.as_ref().unwrap()["source"], FILE_2);
    store.close().await.unwrap();
    assert_no_failure(&report);
    assert_eq!(report.exported, vec![(FILE_2.to_string(), 2)]);
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    let names = correction_names(data.path());
    assert_eq!(names.len(), 2);
    let second = read_marker(data.path(), &report.corrections[0]);
    assert_eq!(second.generation, 2);
    assert_marker_matches(data.path(), &second, &[FILE_1, FILE_2]).await;
    // 前の補正の印は書き換えない。
    let old = read_marker(data.path(), &first[0]);
    assert_eq!(old.generation, 1);
    assert_ne!(
        old.sources[1].source_version,
        second.sources[1].source_version
    );
}

#[tokio::test]
async fn files_that_do_not_overlap_get_no_correction() {
    let data = tempfile::tempdir().unwrap();
    write_rows(data.path(), variant(0), DAY1_MS, &[0, 1, 2, 3, 4], 0.0).await;
    write_rows(
        data.path(),
        variant(1),
        DAY1_MS + HOUR_MS,
        &[3600, 3601, 3602],
        100.0,
    )
    .await;
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &closing_clock(), &[], &stop).await;
    assert_no_failure(&report);
    assert_eq!(report.exported.len(), 2);
    assert!(report.corrections.is_empty(), "{report:?}");
    assert!(report.corrections_skipped.is_empty(), "{report:?}");
    assert_eq!(report.corrections_up_to_date, 0);
    assert!(correction_names(data.path()).is_empty());
}

#[tokio::test]
async fn a_group_with_mixed_periods_is_skipped_without_failing_the_pass() {
    let data = tempfile::tempdir().unwrap();
    write_rows(
        data.path(),
        variant(0),
        DAY1_MS,
        &(0..10).collect::<Vec<_>>(),
        0.0,
    )
    .await;
    write_rows(
        data.path(),
        with_period(2000),
        DAY1_MS + HOUR_MS,
        &[6, 8, 10, 12],
        100.0,
    )
    .await;
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &closing_clock(), &[], &stop).await;
    assert_no_failure(&report);
    assert_eq!(report.exported.len(), 2);
    assert!(report.corrections.is_empty(), "{report:?}");
    assert_eq!(report.corrections_skipped.len(), 1, "{report:?}");
    let (label, reason) = &report.corrections_skipped[0];
    assert!(label.contains(FILE_1) && label.contains(FILE_2), "{label}");
    assert!(reason.contains("周期"), "{reason}");
    assert!(correction_names(data.path()).is_empty());
}

#[tokio::test]
async fn only_the_overlapping_sources_are_recorded_when_a_third_is_apart() {
    let data = tempfile::tempdir().unwrap();
    write_overlapping_pair(data.path()).await;
    // C（30〜34 秒、連番 3）は同じ g1・同じ 1 時間の桶だが、A・B のどちらとも重ならない。
    write_rows(
        data.path(),
        variant(2),
        DAY1_MS + 2 * HOUR_MS,
        &[30, 31, 32, 33, 34],
        200.0,
    )
    .await;
    let (_tx, stop) = stop_rx();
    let report = close_pass(&place(data.path()), &closing_clock(), &[], &stop).await;
    assert_no_failure(&report);
    assert_eq!(report.exported.len(), 3);
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    let marker = read_marker(data.path(), &report.corrections[0]);
    assert_marker_matches(data.path(), &marker, &[FILE_1, FILE_2]).await;
    assert!(marker
        .records(&valid_for(data.path(), FILE_3).await.unwrap().source)
        .is_none());
}

/// 締めた日の tstore（`FILE_1`、g1 に `gone_seconds`、値 `秒`）を締めてから消し、同じ名前の
/// ファイルを作り直して `fresh_seconds`（値 `100 + 秒`）を書く（時計の大きな巻き戻り）。消えた元の
/// 有効な印を返す。作り直したファイルはまだ締めていない。
async fn close_then_recreate(
    data: &Path,
    place: &DataPlace,
    clock: &ManualClock,
    stop: &watch::Receiver<bool>,
    gone_seconds: &[i64],
    fresh_seconds: &[i64],
) -> Manifest {
    write_rows(data, variant(0), DAY1_MS, gone_seconds, 0.0).await;
    let report = close_pass(place, clock, &[], stop).await;
    assert_eq!(report.exported, vec![(FILE_1.to_string(), 1)], "{report:?}");
    let gone = valid_for(data, FILE_1).await.expect("消える前の印");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(data.join(format!("{FILE_1}{suffix}")));
    }
    write_rows(data, variant(0), DAY1_MS + HOUR_MS, fresh_seconds, 100.0).await;
    assert!(
        valid_for(data, FILE_1).await.is_none(),
        "作り直したファイルはまだ締めていない"
    );
    clock.advance_ms(HOUR_MS);
    gone
}

/// 補正の印が消えた元（版は印の版）と作り直した元の両方を記録し、1 分・1 時間の集計の読み戻しが
/// 「後から書かれた方が勝つ」値（`write_overlapping_pair` と同じ 15 点・合計 1105）になること。
async fn assert_gone_and_fresh_corrected(
    data: &Path,
    marker: &CorrectionManifest,
    gone: &Manifest,
) {
    assert_eq!(file_names(marker), [FILE_1, FILE_1]);
    assert_eq!(marker.group_key, "g1");
    let recorded_gone = marker
        .records(&gone.source)
        .expect("消えた元を記録している");
    assert_eq!(recorded_gone.source_version, gone.source_version);
    let fresh = valid_for(data, FILE_1).await.expect("作り直した元の印");
    assert!(!fresh.source.same_source(&gone.source));
    let recorded_fresh = marker
        .records(&fresh.source)
        .expect("新しい元を記録している");
    assert_eq!(recorded_fresh.source_version, fresh.source_version);
    let kinds: Vec<ArtifactKind> = marker.files.iter().map(|f| f.kind).collect();
    assert_eq!(kinds, vec![ArtifactKind::Agg1m, ArtifactKind::Agg1h]);
    let first_hour = DAY1_MS.div_euclid(HOUR_MS) * HOUR_MS;
    for file in &marker.files {
        let archive = PathDir::file(&month_dir(data).join(&file.path)).expect("ファイル");
        let read = read_agg_pieces(&archive, "t1", first_hour, first_hour + HOUR_MS * 2)
            .expect("補正の集計を読める");
        let count: u64 = read.pieces.iter().map(|p| p.count).sum();
        let sum: f64 = read.pieces.iter().map(|p| p.sum).sum();
        assert_eq!((count, sum), (15, 1105.0), "{:?}", file.kind);
    }
}

/// 締めた日の tstore が消えた後に、同じ名前のファイルが作り直されて同じ時間帯を持つ（時計の
/// 大きな巻き戻り）。消えた元の行は 2 段目の生の値の Parquet から読み、補正の集計を作る。
/// もう 1 巡回では作り直さない。
#[tokio::test]
async fn a_group_with_a_gone_source_is_corrected_from_the_archived_raw_values() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = close_then_recreate(
        data.path(),
        &place,
        &clock,
        &stop,
        &(0..10).collect::<Vec<_>>(),
        &(5..15).collect::<Vec<_>>(),
    )
    .await;

    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_no_failure(&report);
    assert_eq!(report.exported, vec![(FILE_1.to_string(), 1)]);
    assert!(report.corrections_skipped.is_empty(), "{report:?}");
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    let names = correction_names(data.path());
    assert_eq!(names, report.corrections);
    let marker = read_marker(data.path(), &names[0]);
    assert_eq!(marker.generation, 1);
    assert_gone_and_fresh_corrected(data.path(), &marker, &gone).await;

    clock.advance_ms(DAY_MS);
    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_no_failure(&report);
    assert!(report.corrections.is_empty(), "{report:?}");
    assert_eq!(report.corrections_up_to_date, 1, "{report:?}");
    assert_eq!(correction_names(data.path()), names);
}

/// 消えた元の生の値の Parquet が印と合わない（大きさは同じで中身が 1 バイト違う）ときは補正を
/// 作らず、巡回の失敗（壊れたか差し替わったと分かる文言）にする。
#[tokio::test]
async fn a_corrupted_archived_raw_file_fails_the_pass_without_a_correction() {
    let data = tempfile::tempdir().unwrap();
    let clock = Arc::new(closing_clock());
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = close_then_recreate(
        data.path(),
        &place,
        &clock,
        &stop,
        &(0..10).collect::<Vec<_>>(),
        &(5..15).collect::<Vec<_>>(),
    )
    .await;
    let entry = gone
        .files
        .iter()
        .find(|f| f.kind == ArtifactKind::Raw && f.group_key == "g1")
        .expect("g1 の生の値");
    let path = month_dir(data.path()).join(&entry.path);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), entry.size);

    let store = crate::events::EventStore::open(&place, clock.clone(), "test")
        .await
        .unwrap();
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
            CORRECTION_VALUE_BUDGET,
        )
    };
    let report = pass().await;
    assert!(report.corrections.is_empty(), "{report:?}");
    assert!(report.corrections_skipped.is_empty(), "{report:?}");
    assert_eq!(report.failed.len(), 1, "{report:?}");
    let (label, reason) = &report.failed[0];
    assert!(label.contains(FILE_1), "{label}");
    assert!(reason.contains("壊れたか差し替わった"), "{reason}");
    assert!(correction_names(data.path()).is_empty());
    clock.advance_ms(HOUR_MS);
    assert_eq!(pass().await.failed.len(), 1);
    let events = super::super::tests::recorded(&store).await;
    // 同じ名前の別 id は値の締めと補正で二重に残さず、補正の失敗は別に残す。
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].kind, crate::events::KIND_ARCHIVE_REWRITTEN);
    let target = events[0].payload.as_ref().unwrap();
    assert_eq!(target["source"], FILE_1);
    assert_eq!(target["generation"], 1);
    assert_ne!(target["file_id"].as_str(), gone.source.file_id());
    assert_eq!(events[1].kind, crate::events::KIND_ARCHIVE_FAILED);
    assert_eq!(events[1].payload.as_ref().unwrap()["stage"], "correction");
    store.close().await.unwrap();
}

/// 消えた元 `gone` の g1 の生の値の Parquet のパス。
fn gone_raw_path(data: &Path, gone: &Manifest) -> std::path::PathBuf {
    let entry = gone
        .files
        .iter()
        .find(|f| f.kind == ArtifactKind::Raw && f.group_key == "g1")
        .expect("g1 の生の値");
    month_dir(data).join(&entry.path)
}

/// 補正を作らず見送りにもせず、2 段目の成果物が欠けた旨の失敗が 1 件だけあること。
fn assert_failed_as_broken(data: &Path, report: &PassReport) {
    assert!(report.corrections.is_empty(), "{report:?}");
    assert!(report.corrections_skipped.is_empty(), "{report:?}");
    assert_eq!(report.failed.len(), 1, "{report:?}");
    let (label, reason) = &report.failed[0];
    assert!(label.contains(FILE_1), "{label}");
    assert!(reason.contains("欠けたか大きさが違う"), "{reason}");
    assert!(correction_names(data).is_empty());
}

/// 消えた元の生の値の Parquet が無くなっても、その元を組から落とさず、補正を作らずに巡回の
/// 失敗にする（落とすと作り直した元だけになり、失敗に気づかず終わる）。
#[tokio::test]
async fn a_missing_archived_raw_file_fails_the_pass_without_a_correction() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = close_then_recreate(
        data.path(),
        &place,
        &clock,
        &stop,
        &(0..10).collect::<Vec<_>>(),
        &(5..15).collect::<Vec<_>>(),
    )
    .await;
    std::fs::remove_file(gone_raw_path(data.path(), &gone)).unwrap();

    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_failed_as_broken(data.path(), &report);
}

/// 消えた元の生の値の Parquet の大きさが印と違う（1 バイト足した）ときも同じく失敗にする。
#[tokio::test]
async fn a_resized_archived_raw_file_fails_the_pass_without_a_correction() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = close_then_recreate(
        data.path(),
        &place,
        &clock,
        &stop,
        &(0..10).collect::<Vec<_>>(),
        &(5..15).collect::<Vec<_>>(),
    )
    .await;
    let path = gone_raw_path(data.path(), &gone);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.push(0);
    std::fs::write(&path, &bytes).unwrap();

    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_failed_as_broken(data.path(), &report);
}

/// 消えた元 A（Parquet が欠けた）・作り直した B・C で A−B・B−C が重なる。A を落とすと B・C だけの
/// 組になって A を含めない補正を公開してしまうので、組に A を残して失敗にする。
#[tokio::test]
async fn a_broken_gone_source_is_kept_in_the_group_and_no_partial_correction_is_published() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = close_then_recreate(
        data.path(),
        &place,
        &clock,
        &stop,
        &(0..10).collect::<Vec<_>>(),
        &(5..15).collect::<Vec<_>>(),
    )
    .await;
    // C（12〜19 秒、連番 2）は B とだけ重なる。
    write_rows(
        data.path(),
        variant(1),
        DAY1_MS + 2 * HOUR_MS,
        &(12..20).collect::<Vec<_>>(),
        200.0,
    )
    .await;
    std::fs::remove_file(gone_raw_path(data.path(), &gone)).unwrap();

    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_eq!(report.exported.len(), 2, "{report:?}");
    assert_failed_as_broken(data.path(), &report);
    let (label, _) = &report.failed[0];
    assert!(label.contains(FILE_2), "{label}");
}

/// 見積もりの範囲は、名前の日付の UTC の 0 時 − 38 時間 〜 + 62 時間（半開区間）。名前の日付を
/// 読めなければ全部の時刻。
#[test]
fn the_estimated_span_is_the_findable_window_widened_by_the_max_utc_offset() {
    assert_eq!(
        estimated_span("20260712-001"),
        (DAY1_MS - 38 * HOUR_MS, DAY1_MS + 62 * HOUR_MS)
    );
    assert_eq!(estimated_span("not-a-date"), (i64::MIN, i64::MAX));
    let unknown = UnknownSource {
        name: String::new(),
        reason: String::new(),
        start_ms: 10,
        end_ms: 20,
    };
    assert!(
        unknown.overlaps((0, 10)),
        "閉区間の最大が始めに届けば交わる"
    );
    assert!(unknown.overlaps((19, 30)));
    assert!(!unknown.overlaps((20, 30)), "終わりは含まない");
    assert!(!unknown.overlaps((0, 9)));
}

/// 消えた元 A（`FILE_1`、0〜9 秒）を締めて消し、同じ名前で作り直した B（20〜29 秒）と C（25〜34 秒、
/// 連番 2）を書く（B−C が重なり、A の見積もりの範囲に入る）。同じ日に 6 日前の D（0〜9 秒）・E
/// （5〜14 秒、連番 2）も書く（D−E が重なり、A の見積もりの範囲の外）。A の有効な印を返す。
async fn gone_with_near_and_far_pairs(
    data: &Path,
    place: &DataPlace,
    clock: &ManualClock,
    stop: &watch::Receiver<bool>,
) -> Manifest {
    let gone = close_then_recreate(
        data,
        place,
        clock,
        stop,
        &(0..10).collect::<Vec<_>>(),
        &(20..30).collect::<Vec<_>>(),
    )
    .await;
    write_rows(
        data,
        variant(1),
        DAY1_MS + 2 * HOUR_MS,
        &(25..35).collect::<Vec<_>>(),
        200.0,
    )
    .await;
    let far = DAY1_MS - 6 * DAY_MS;
    write_rows_at(
        data,
        variant(0),
        far,
        far,
        &(0..10).collect::<Vec<_>>(),
        0.0,
    )
    .await;
    write_rows_at(
        data,
        variant(1),
        far,
        far + HOUR_MS,
        &(5..15).collect::<Vec<_>>(),
        100.0,
    )
    .await;
    gone
}

/// 見積もりの範囲に入る B−C の組は見送り、その理由に読めない印の名前が入る。失敗には読めない印の
/// 名前が 1 件だけ載る。範囲の外の D−E の組は補正を作る。
fn assert_near_skipped_and_far_corrected(data: &Path, report: &PassReport, marker_name: &str) {
    assert!(!report.stopped, "{report:?}");
    assert_eq!(report.failed.len(), 1, "{report:?}");
    let (name, reason) = &report.failed[0];
    assert_eq!(name, marker_name);
    assert!(reason.contains("見積もりの範囲"), "{reason}");
    assert_eq!(report.corrections_skipped.len(), 1, "{report:?}");
    let (label, reason) = &report.corrections_skipped[0];
    assert!(label.contains(FILE_1) && label.contains(FILE_2), "{label}");
    assert!(
        reason.contains("最新の印を読めない") && reason.contains(marker_name),
        "{reason}"
    );
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    let marker = read_marker(data, &report.corrections[0]);
    assert_eq!(
        file_names(&marker),
        ["20260706-001.sqlite3", "20260706-002.sqlite3"]
    );
    assert_eq!(correction_names(data), report.corrections);
}

/// 消えた元 A の印の JSON が壊れて読める印が無いと範囲が分からないので、名前の日付から見積もった
/// 範囲に入る組（B−C）は補正を公開しない（A を含めない補正になりうるため）。範囲の外の組（D−E）は
/// 作る。
#[tokio::test]
async fn an_unreadable_gone_marker_skips_groups_in_its_estimated_span_and_others_are_corrected() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = gone_with_near_and_far_pairs(data.path(), &place, &clock, &stop).await;
    let marker_name = gone.file_name();
    std::fs::write(month_dir(data.path()).join(&marker_name), b"{ broken").unwrap();

    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_near_skipped_and_far_corrected(data.path(), &report, &marker_name);
}

/// 古い世代の印は読めても、最新の世代の印を読めない元は、古い範囲を使わず（読めない最新の世代で
/// 範囲が伸びたりグループが増えたりしうる）見積もりの範囲に入る組を見送る。
#[tokio::test]
async fn a_gone_source_whose_newest_marker_is_unreadable_skips_groups_in_its_estimated_span() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    let gone = gone_with_near_and_far_pairs(data.path(), &place, &clock, &stop).await;
    let old_name = gone.file_name();
    assert!(old_name.contains(".g0001."), "{old_name}");
    let newest_name = old_name.replace(".g0001.", ".g0002.");
    std::fs::write(month_dir(data.path()).join(&newest_name), b"{ broken").unwrap();

    let report = close_pass(&place, &clock, &[], &stop).await;
    assert_near_skipped_and_far_corrected(data.path(), &report, &newest_name);
    let (_, reason) = &report.failed[0];
    assert!(reason.contains(&old_name), "{reason}");
}

/// 消えた元の行が予算を超える組は見送り、巡回は失敗にしない。
#[tokio::test]
async fn a_gone_source_over_the_value_budget_is_skipped_without_failing_the_pass() {
    let data = tempfile::tempdir().unwrap();
    let clock = closing_clock();
    let (_tx, stop) = stop_rx();
    let place = place(data.path());
    // 消えた元は 20 行 × 2 列 = 40 値（単独で予算 30 を超える）、作り直した元は 3 行 × 2 列。
    close_then_recreate(
        data.path(),
        &place,
        &clock,
        &stop,
        &(0..20).collect::<Vec<_>>(),
        &[5, 6, 7],
    )
    .await;
    let report = close_pass_with_budget(
        &place,
        archive_root(&place),
        StoreLog {
            clock: &clock,
            store: None,
        },
        &[],
        &stop,
        None,
        30,
    )
    .await;
    assert_no_failure(&report);
    assert!(report.corrections.is_empty(), "{report:?}");
    assert_eq!(report.corrections_skipped.len(), 1, "{report:?}");
    let (_, reason) = &report.corrections_skipped[0];
    assert!(reason.contains("予算"), "{reason}");
    assert!(correction_names(data.path()).is_empty());
}

/// 握ったフォルダの置き場（Plain、Windows は Guarded も）でも、消えた元を含む組の補正を作る。
#[tokio::test]
async fn every_place_corrects_a_group_with_a_gone_source() {
    let parent = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(parent.path()) {
        let clock = closing_clock();
        let (_tx, stop) = stop_rx();
        let gone = close_then_recreate(
            &data,
            &place,
            &clock,
            &stop,
            &(0..10).collect::<Vec<_>>(),
            &(5..15).collect::<Vec<_>>(),
        )
        .await;
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert!(report.failed.is_empty(), "{label}: {report:?}");
        assert_eq!(report.corrections.len(), 1, "{label}: {report:?}");
        let marker = read_marker(&data, &report.corrections[0]);
        assert_gone_and_fresh_corrected(&data, &marker, &gone).await;
    }
}

/// パスの置き場と握ったフォルダの置き場（Plain、Windows は Guarded も）で同じに作る。
#[tokio::test]
async fn every_place_writes_the_same_correction() {
    let parent = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(parent.path()) {
        write_overlapping_pair(&data).await;
        let clock = closing_clock();
        let (_tx, stop) = stop_rx();
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert!(report.failed.is_empty(), "{label}: {report:?}");
        assert_eq!(report.corrections.len(), 1, "{label}: {report:?}");
        let marker = read_marker(&data, &report.corrections[0]);
        assert_marker_matches(&data, &marker, &[FILE_1, FILE_2]).await;

        clock.advance_ms(DAY_MS);
        let report = close_pass(&place, &clock, &[], &stop).await;
        assert!(report.failed.is_empty(), "{label}: {report:?}");
        assert_eq!(report.corrections_up_to_date, 1, "{label}: {report:?}");
        assert_eq!(correction_names(&data).len(), 1, "{label}");
    }
}

/// g1 と g2 の両方に行を書く。g1 は `g1_seconds`（値 `base + 秒`）、g2 は `g2_seconds`。
async fn write_both(
    dir: &Path,
    config: StoreConfig,
    clock_ms: i64,
    g1_seconds: &[i64],
    g2_seconds: &[i64],
    base: f64,
) {
    let g2_columns = config.groups[1].tags.len();
    let clock = Arc::new(ManualClock::new(clock_ms, OFFSET_MS));
    let writer = TsWriter::open(dir, config, clock).await.expect("open");
    for &s in g1_seconds {
        writer
            .append(
                "g1",
                DAY1_MS + s * 1000,
                &[Some(base + s as f64), Some((s % 2) as f64)],
            )
            .await
            .expect("append");
    }
    for &s in g2_seconds {
        writer
            .append(
                "g2",
                DAY1_MS + s * 1000,
                &vec![Some(base + s as f64); g2_columns],
            )
            .await
            .expect("append");
    }
    writer.close().await.expect("close");
}

/// 1 組の読み込みが値の数の予算を超えたら、その組だけ補正を作らず（失敗にもしない）、
/// 別の小さい組は同じ巡回で作る。
#[tokio::test]
async fn a_group_over_the_value_budget_is_skipped_and_the_next_group_is_still_corrected() {
    let data = tempfile::tempdir().unwrap();
    // g1: A 10 行 + B 10 行（各 2 列）= 40 値。g2: A 3 行（1 列）+ B 3 行（2 列）= 9 値。
    write_both(
        data.path(),
        variant(0),
        DAY1_MS,
        &(0..10).collect::<Vec<_>>(),
        &[0, 1, 2],
        0.0,
    )
    .await;
    write_both(
        data.path(),
        variant(1),
        DAY1_MS + HOUR_MS,
        &(5..15).collect::<Vec<_>>(),
        &[2, 3, 4],
        100.0,
    )
    .await;
    let (_tx, stop) = stop_rx();
    let report = close_pass_with_budget(
        &place(data.path()),
        archive_root(&place(data.path())),
        StoreLog {
            clock: &closing_clock(),
            store: None,
        },
        &[],
        &stop,
        None,
        30,
    )
    .await;
    assert_no_failure(&report);
    assert_eq!(report.exported.len(), 2, "{report:?}");
    assert_eq!(report.corrections.len(), 1, "{report:?}");
    assert_eq!(report.corrections_skipped.len(), 1, "{report:?}");
    let (label, reason) = &report.corrections_skipped[0];
    assert!(label.contains("g1"), "{label}");
    assert!(
        reason.contains("予算") && reason.contains("生の値"),
        "{reason}"
    );
    let names = correction_names(data.path());
    assert_eq!(names, report.corrections);
    let marker = read_marker(data.path(), &names[0]);
    assert_eq!(marker.group_key, "g2");
}

fn raw_column(tag_key: &str) -> banto_tarchive::RawColumn {
    banto_tarchive::RawColumn {
        tstore_column: "c1".to_string(),
        tag_key: tag_key.to_string(),
        tag_name: tag_key.to_string(),
        data_type: "f32".to_string(),
        unit: None,
        decimals: 1,
    }
}

fn raw_group(tags: &[&str]) -> RawGroup {
    RawGroup {
        key: "g".to_string(),
        name: "g".to_string(),
        period_ms: 1000,
        table_index: 1,
        columns: tags.iter().map(|t| raw_column(t)).collect(),
    }
}

fn raw_rows(times: &[i64], columns: usize) -> Vec<RawRow> {
    times
        .iter()
        .map(|&ptime_ms| RawRow {
            ptime_ms,
            values: vec![Some(0.0); columns],
        })
        .collect()
}

/// 突き合わせの後の大きさは、異なる時刻の数 × `tag_key` の和集合の数。
#[test]
fn merged_cells_is_distinct_times_times_union_of_tag_keys() {
    let (a, b) = (raw_group(&["x"]), raw_group(&["x", "y"]));
    let (ra, rb) = (raw_rows(&[0, 1, 2], 1), raw_rows(&[2, 3, 4], 2));
    // 時刻 {0..4} = 5、列 {x, y} = 2。
    assert_eq!(merged_cells([(&a, ra.as_slice()), (&b, rb.as_slice())]), 10);
    assert_eq!(merged_cells([(&a, ra.as_slice())]), 3);
    assert_eq!(merged_cells(std::iter::empty()), 0);
}

/// 読み込みの予算（元ごとの行 × 列の合計 = 3×1 + 3×2 = 9）には収まるが、突き合わせの後の
/// 大きさ（異なる時刻 5 × 列 2 = 10）が予算 9 を超える組は、補正を作らず（失敗にもしない）
/// `corrections_skipped` に入る。
#[tokio::test]
async fn a_group_whose_merged_size_exceeds_the_budget_is_skipped() {
    let data = tempfile::tempdir().unwrap();
    // g2: A は列 t3 だけの 0〜2 秒、B は列 t3・x0 の 2〜4 秒（2 秒だけ重なる）。g1 は書かない。
    write_both(data.path(), variant(0), DAY1_MS, &[], &[0, 1, 2], 0.0).await;
    write_both(
        data.path(),
        variant(1),
        DAY1_MS + HOUR_MS,
        &[],
        &[2, 3, 4],
        100.0,
    )
    .await;
    let (_tx, stop) = stop_rx();
    let report = close_pass_with_budget(
        &place(data.path()),
        archive_root(&place(data.path())),
        StoreLog {
            clock: &closing_clock(),
            store: None,
        },
        &[],
        &stop,
        None,
        9,
    )
    .await;
    assert_no_failure(&report);
    assert!(report.corrections.is_empty(), "{report:?}");
    assert_eq!(report.corrections_skipped.len(), 1, "{report:?}");
    let (label, reason) = &report.corrections_skipped[0];
    assert!(label.contains("g2"), "{label}");
    assert!(
        reason.contains("突き合わせ") && reason.contains("予算 9") && reason.contains("10"),
        "{reason}"
    );
    assert!(correction_names(data.path()).is_empty());
}
