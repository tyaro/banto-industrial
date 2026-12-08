//! 保持の削除の条件（#1306 段 3 の ②）の試験。書き出しは本物の締める巡回（`close_pass`）で
//! 作り、削除は `prune_archived_with` に書き手の無い `DataPlace::prune_files_checked`（または
//! 書き手の `prune_files_checked`）を渡して回す。

use super::*;
use crate::archive::close_pass;
use crate::archive::tests::{
    config, manifest_names, month_dir, place, places, raw_path, read_raw_column, stop_rx,
    valid_for, write_day, D1_FILE, DAY1_MS, DAY_MS, HOUR_MS, NEXT_MIDNIGHT_MS, OFFSET_MS,
};
use banto_tstore::{ManualClock, TsWriter};
use std::path::Path;

/// 締める巡回の時刻（D1 の翌日の 1 時）= 世代 1 の `written_at_ms`。
const T0: i64 = NEXT_MIDNIGHT_MS + HOUR_MS;

fn today_at(now_ms: i64) -> LocalDate {
    LocalDate::from_epoch_ms(now_ms, OFFSET_MS)
}

/// `now_ms` の時刻に締める巡回を 1 回回す。
async fn close_at(place: &DataPlace, now_ms: i64) {
    let (_tx, stop) = stop_rx();
    let report = close_pass(place, &ManualClock::new(now_ms, OFFSET_MS), &[], &stop).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
}

/// 書き手の無い削除を `now_ms` で回す（保持期間 0 日）。`before_lock` はロックの下の判定の前に呼ぶ。
async fn prune_at_with(
    place: &DataPlace,
    now_ms: i64,
    before_lock: impl std::future::Future<Output = ()>,
) -> ArchivedPrune {
    let today = today_at(now_ms);
    prune_archived_with(
        place,
        archive_root(place),
        &[],
        0,
        today,
        now_ms,
        |checker| async move {
            before_lock.await;
            place
                .prune_files_checked(0, today, &[], move |info| checker.check(info))
                .await
        },
    )
    .await
    .expect("prune")
}

async fn prune_at(place: &DataPlace, now_ms: i64) -> ArchivedPrune {
    prune_at_with(place, now_ms, async {}).await
}

fn held(name: &str, hold: Hold) -> Vec<(String, Hold)> {
    vec![(name.to_string(), hold)]
}

/// `data` に `name` で始まる項目（本体・`-wal`・`-shm`）が残っていないか。
fn gone(data: &Path, name: &str) -> bool {
    !std::fs::read_dir(data).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(name)
    })
}

/// 書き手を通さずに（旧版の書き手のふり）D1 の値を 1 つ書き換える。
async fn rewrite_behind_the_writer(data: &Path, value: f64) {
    use sqlx::Connection;
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(data.join(D1_FILE));
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    let done = sqlx::query("UPDATE samples_1 SET c1 = ? WHERE ptime = ?")
        .bind(value)
        .bind(DAY1_MS + 1000)
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 1);
    conn.close().await.unwrap();
}

/// D1 を版の数を持たない古いファイル（#1416 より前の形）にする。
async fn make_legacy(data: &Path) {
    use sqlx::Connection;
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(data.join(D1_FILE));
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("DELETE FROM tstore_meta WHERE key IN ('file_id', 'data_version')")
        .execute(&mut conn)
        .await
        .unwrap();
    for table in ["samples_1", "samples_2"] {
        for suffix in ["ins", "upd", "del"] {
            // AssertSqlSafe: 固定の識別子だけ。
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP TRIGGER {table}_dv_{suffix}"
            )))
            .execute(&mut conn)
            .await
            .unwrap();
        }
    }
    conn.close().await.unwrap();
}

/// 書き出しが無ければ残し、書き出してから 24 時間未満（初回の書き出しと同じ巡回を含む）も
/// 残し、24 時間たてば付随ごと消す。時計が戻って印が未来なら残す。パスと握ったフォルダの両方。
#[tokio::test]
async fn an_aged_out_file_is_deleted_only_24_hours_after_a_valid_export() {
    let parent = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(parent.path()) {
        write_day(&data, DAY1_MS, 3).await;
        let report = prune_at(&place, T0).await;
        assert_eq!(report.held, held(D1_FILE, Hold::NotExported), "{label}");
        assert!(data.join(D1_FILE).exists(), "{label}");

        close_at(&place, T0).await;
        // 書き出しと同じ巡回の時刻・24 時間の直前は残す。
        for now in [T0, T0 + DELETE_AFTER_MS - 1] {
            let report = prune_at(&place, now).await;
            assert_eq!(report.held, held(D1_FILE, Hold::TooRecent), "{label}");
        }
        // 時計が巻き戻って印が未来に見えるときも残す。
        let report = prune_at(&place, T0 - HOUR_MS).await;
        assert_eq!(report.held, held(D1_FILE, Hold::WrittenInFuture), "{label}");
        assert!(data.join(D1_FILE).exists(), "{label}");

        for suffix in ["-wal", "-shm"] {
            let path = data.join(format!("{D1_FILE}{suffix}"));
            if !path.exists() {
                std::fs::write(&path, b"").unwrap();
            }
        }
        let report = prune_at(&place, T0 + DELETE_AFTER_MS).await;
        assert!(report.held.is_empty(), "{label}: {:?}", report.held);
        assert_eq!(report.deleted, vec![data.join(D1_FILE)], "{label}");
        assert!(gone(&data, D1_FILE), "{label}");
        // 2 段目は残る。
        assert_eq!(manifest_names(&data).len(), 1, "{label}");
    }
}

/// 設計書の受入の例（PR #1416 のレビュー）: 書き出した後に書き手を通さず同じ時刻の値を書き換える
/// → 作り直すまで SQLite を消さない → 見直しで作り直した世代 2 に新しい値が載り、その印から
/// 24 時間たってから消す。
#[tokio::test]
async fn a_rewrite_after_export_keeps_the_file_until_the_new_generation_is_24_hours_old() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    write_day(data.path(), DAY1_MS, 3).await;
    close_at(&place, T0).await;
    rewrite_behind_the_writer(data.path(), 99.0).await;

    let report = prune_at(&place, T0 + 2 * DAY_MS).await;
    assert_eq!(report.held, held(D1_FILE, Hold::NotValid));
    assert!(data.path().join(D1_FILE).exists());

    let t1 = T0 + 2 * DAY_MS;
    close_at(&place, t1).await;
    let second = valid_for(data.path(), D1_FILE).await.expect("世代 2");
    assert_eq!(second.generation, 2);
    assert_eq!(
        read_raw_column(&raw_path(data.path(), &second, "g1"), "temp"),
        vec![Some(0.0), Some(99.0), Some(2.0)]
    );
    let report = prune_at(&place, t1 + HOUR_MS).await;
    assert_eq!(report.held, held(D1_FILE, Hold::TooRecent));
    let report = prune_at(&place, t1 + DELETE_AFTER_MS).await;
    assert_eq!(report.deleted, vec![data.path().join(D1_FILE)]);
}

/// 成果物が 1 つ欠けた・大きさが違う・同じ大きさで中身が違う、のどれでも残す。
#[tokio::test]
async fn a_missing_resized_or_corrupted_artifact_keeps_the_file() {
    for damage in ["missing", "resized", "corrupted"] {
        let data = tempfile::tempdir().unwrap();
        let place = place(data.path());
        write_day(data.path(), DAY1_MS, 3).await;
        close_at(&place, T0).await;
        let manifest = valid_for(data.path(), D1_FILE).await.expect("世代 1");
        let raw = raw_path(data.path(), &manifest, "g1");
        let expected = match damage {
            "missing" => {
                std::fs::remove_file(&raw).unwrap();
                Hold::NotValid
            }
            "resized" => {
                let mut bytes = std::fs::read(&raw).unwrap();
                bytes.push(0);
                std::fs::write(&raw, bytes).unwrap();
                Hold::NotValid
            }
            _ => {
                let mut bytes = std::fs::read(&raw).unwrap();
                let middle = bytes.len() / 2;
                bytes[middle] ^= 0xff;
                std::fs::write(&raw, bytes).unwrap();
                Hold::HashMismatch
            }
        };
        let report = prune_at(&place, T0 + 2 * DAY_MS).await;
        assert_eq!(report.held, held(D1_FILE, expected), "{damage}");
        assert!(data.path().join(D1_FILE).exists(), "{damage}");
        assert!(month_dir(data.path()).exists());
    }
}

/// 版の数を持たない古いファイル（`noid`）は、印が有効でも消さない（書き換えを検知できない）。
#[tokio::test]
async fn a_legacy_file_without_a_version_is_always_kept() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    write_day(data.path(), DAY1_MS, 3).await;
    make_legacy(data.path()).await;
    close_at(&place, T0).await;
    assert!(
        manifest_names(data.path())[0].contains("noid"),
        "{:?}",
        manifest_names(data.path())
    );
    let report = prune_at(&place, T0 + 2 * DAY_MS).await;
    assert_eq!(report.held, held(D1_FILE, Hold::NoVersion));
    assert!(report.deleted.is_empty());
    assert!(data.path().join(D1_FILE).exists());
}

/// 外の確かめの後・ロックの下の判定の前に元が書き換わったら、ロックの下の版の読み直しで断る。
#[tokio::test]
async fn a_write_between_the_precheck_and_the_lock_keeps_the_file() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    write_day(data.path(), DAY1_MS, 3).await;
    close_at(&place, T0).await;
    let report = prune_at_with(
        &place,
        T0 + 2 * DAY_MS,
        rewrite_behind_the_writer(data.path(), 42.0),
    )
    .await;
    assert_eq!(report.held, held(D1_FILE, Hold::ChangedSinceCheck));
    assert!(report.deleted.is_empty());
    assert!(data.path().join(D1_FILE).exists());
}

/// 外の確かめ（成果物の SHA-256 の読み直し）の後・ロックの下の判定の前に、成果物を**同じ大きさで**
/// 差し替える（別のファイルを改名で置く）・その場で書き換える・同じ中身の写しに置き換える、の
/// どれでも、ロックの下の跡（`FileStamp`）の見直しで断って元を残す。印の中身は変えないので、
/// 大きさと世代と `written_at_ms` だけの見直しは通ってしまう形。パスと握ったフォルダの両方。
///
/// 反証: ロックの下で成果物の跡を比べないと、`replaced`・`rewritten` で元が消えて落ちる。
#[tokio::test]
async fn a_same_size_swap_of_an_artifact_after_the_precheck_keeps_the_file() {
    for damage in ["replaced", "rewritten", "copied"] {
        let parent = tempfile::tempdir().unwrap();
        for (label, data, place, _root) in places(parent.path()) {
            write_day(&data, DAY1_MS, 3).await;
            close_at(&place, T0).await;
            let manifest = valid_for(&data, D1_FILE).await.expect("世代 1");
            let raw = raw_path(&data, &manifest, "g1");
            let original = std::fs::read(&raw).unwrap();
            let swap = async {
                match damage {
                    "replaced" => {
                        let mut bytes = original.clone();
                        let middle = bytes.len() / 2;
                        bytes[middle] ^= 0xff;
                        let temp = raw.with_extension("swap");
                        std::fs::write(&temp, bytes).unwrap();
                        std::fs::remove_file(&raw).unwrap();
                        std::fs::rename(&temp, &raw).unwrap();
                    }
                    "rewritten" => {
                        use std::io::{Seek, SeekFrom, Write};
                        // 時刻の刻みより後に書く。
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        let middle = original.len() / 2;
                        let mut file = std::fs::OpenOptions::new().write(true).open(&raw).unwrap();
                        file.seek(SeekFrom::Start(middle as u64)).unwrap();
                        file.write_all(&[original[middle] ^ 0xff]).unwrap();
                        file.sync_all().unwrap();
                    }
                    _ => {
                        // 中身は同じでも別のファイル（控えからの戻しの形）。安全側に断る。
                        let temp = raw.with_extension("swap");
                        std::fs::write(&temp, &original).unwrap();
                        std::fs::remove_file(&raw).unwrap();
                        std::fs::rename(&temp, &raw).unwrap();
                    }
                }
                assert_eq!(
                    std::fs::metadata(&raw).unwrap().len(),
                    original.len() as u64
                );
            };
            let report = prune_at_with(&place, T0 + 2 * DAY_MS, swap).await;
            assert_eq!(
                report.held,
                held(D1_FILE, Hold::ChangedSinceCheck),
                "{damage} {label}"
            );
            assert!(report.deleted.is_empty(), "{damage} {label}");
            assert!(data.join(D1_FILE).exists(), "{damage} {label}");
        }
    }
}

/// 外の確かめの**途中**（成果物のハッシュを読み終えた直後）にパスの先が差し替わると、ハッシュを
/// 計算したファイルと今のパスのファイルが別なので、確かめられないとして残す（オーナーのレビュー
/// #1460: 跡・ハッシュ・跡を別々に開いて取ると同じファイルの保証が無い）。
///
/// 反証: 跡を取ったハンドルと別にパスを開き直した跡を比べないと、差し替わった新しいファイルの跡が
/// そのまま控えになり、元が消えて落ちる。
#[tokio::test]
async fn a_swap_of_an_artifact_during_the_hash_read_keeps_the_file() {
    let parent = tempfile::tempdir().unwrap();
    let mut saw_swap = false;
    for (label, data, place, _root) in places(parent.path()) {
        write_day(&data, DAY1_MS, 3).await;
        close_at(&place, T0).await;
        let manifest = valid_for(&data, D1_FILE).await.expect("世代 1");
        let raw = raw_path(&data, &manifest, "g1");
        let original = std::fs::read(&raw).unwrap();
        let target =
            crate::archive::file_stamp::stamp_of(&std::fs::File::open(&raw).unwrap()).unwrap();
        let swapped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_raw = raw.clone();
        let hook_swapped = Arc::clone(&swapped);
        // 同時に走る別の試験の確かめには手を出さない（開いたファイルの跡が対象のときだけ）。
        test_hook::set(Some(Arc::new(move |file: &std::fs::File| {
            if crate::archive::file_stamp::stamp_of(file).ok() != Some(target) {
                return;
            }
            let temp = hook_raw.with_extension("swap");
            std::fs::write(&temp, &original).unwrap();
            // 握ったフォルダ（Managed）は読んでいる間の差し替えを OS が断る。それはそれで安全。
            if std::fs::remove_file(&hook_raw).is_err() {
                let _ = std::fs::remove_file(&temp);
                return;
            }
            std::fs::rename(&temp, &hook_raw).unwrap();
            hook_swapped.store(true, std::sync::atomic::Ordering::SeqCst);
        })));
        let report = prune_at(&place, T0 + 2 * DAY_MS).await;
        test_hook::set(None);
        if swapped.load(std::sync::atomic::Ordering::SeqCst) {
            saw_swap = true;
            assert_eq!(report.held, held(D1_FILE, Hold::Unchecked), "{label}");
            assert!(report.deleted.is_empty(), "{label}");
            assert!(data.join(D1_FILE).exists(), "{label}");
        }
    }
    assert!(saw_swap, "パスの置き場では読んでいる間に差し替えられる");
}

/// 外の確かめの後に印の中身だけが変わる（同じ世代・同じ `written_at_ms` で、一覧のハッシュを
/// 書き換えた印に置き換える）と、ロックの下の印の中身の見直しで断る。
///
/// 反証: ロックの下で世代と `written_at_ms` だけを比べると、元が消えて落ちる。
#[tokio::test]
async fn a_manifest_rewritten_with_the_same_generation_after_the_precheck_keeps_the_file() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    write_day(data.path(), DAY1_MS, 3).await;
    close_at(&place, T0).await;
    let names = manifest_names(data.path());
    assert_eq!(names.len(), 1, "{names:?}");
    let marker = month_dir(data.path()).join(&names[0]);
    let rewrite = async {
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
        let files = json["files"].as_array_mut().expect("files");
        let hash = files[0]["hash"].as_str().unwrap().to_string();
        let flipped: String = hash
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i == 0 {
                    if c == '0' {
                        '1'
                    } else {
                        '0'
                    }
                } else {
                    c
                }
            })
            .collect();
        files[0]["hash"] = serde_json::Value::String(flipped);
        std::fs::write(&marker, serde_json::to_vec(&json).unwrap()).unwrap();
    };
    let report = prune_at_with(&place, T0 + 2 * DAY_MS, rewrite).await;
    assert_eq!(report.held, held(D1_FILE, Hold::ChangedSinceCheck));
    assert!(data.path().join(D1_FILE).exists());
}

/// 書き手が居るときも同じ条件（書き手のロックの下）。今日のファイル（書き手が開いている日付）は
/// 候補にならず、書き出していない古い日付も残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_a_running_writer_only_the_exported_aged_out_file_is_deleted() {
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    write_day(data.path(), DAY1_MS, 3).await;
    close_at(&place, T0).await;
    // 書き出していない前日（D0）。
    write_day(data.path(), DAY1_MS - DAY_MS, 2).await;
    let d0 = format!("{}-001.sqlite3", today_at(DAY1_MS - DAY_MS).to_yyyymmdd());
    let now = T0 + 2 * DAY_MS;
    let writer = TsWriter::open(
        data.path(),
        config(),
        Arc::new(ManualClock::new(now, OFFSET_MS)),
    )
    .await
    .unwrap();
    writer
        .append("g1", now, &[Some(1.0), Some(0.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();
    let today = today_at(now);
    let report = prune_archived_with(
        &place,
        archive_root(&place),
        &[],
        0,
        today,
        now,
        |checker| writer.prune_files_checked(0, today, move |info| checker.check(info)),
    )
    .await
    .unwrap();
    assert_eq!(report.deleted, vec![data.path().join(D1_FILE)]);
    assert_eq!(report.held, held(&d0, Hold::NotExported));
    let today_file = format!("{}-001.sqlite3", today.to_yyyymmdd());
    assert!(data.path().join(&today_file).exists());
    assert!(data.path().join(&d0).exists());
    writer.close().await.unwrap();
}

/// 本番の口（収集サービス経由、収集は止まっている）も同じ条件: 書き出していない日は消さない。
#[tokio::test]
async fn the_collector_path_without_a_writer_keeps_unexported_files() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    let pool = crate::db::migrate_memory().await.expect("migrate_memory");
    let collect = CollectorService::new(
        pool,
        data.path().to_path_buf(),
        crate::test_support::drivers(),
    );
    let now = T0 + 2 * DAY_MS;
    let report = prune_archived(&collect, 0, today_at(now), now)
        .await
        .unwrap();
    assert_eq!(report.held, held(D1_FILE, Hold::NotExported));
    assert!(data.path().join(D1_FILE).exists());

    close_at(&place(data.path()), T0).await;
    let report = prune_archived(&collect, 0, today_at(now), now)
        .await
        .unwrap();
    assert_eq!(report.deleted, vec![data.path().join(D1_FILE)]);
    // 消さずに、退避した時刻を名前に入れて退避へ移す（#1306 ⑤b）。
    let evacuated = data.path().join(EVACUATED_DIR);
    assert!(gone(data.path(), D1_FILE));
    assert_eq!(
        names_in(&evacuated),
        vec![banto_tstore::evacuated_name(D1_FILE, now)]
    );
}

/// 本番の口（`pruner_for`）は有効（#1306 ⑤b）: 有効な印から 24 時間たった元を、消さずに退避へ移す。
#[tokio::test]
async fn the_production_pruner_evacuates_instead_of_deleting() {
    let data = tempfile::tempdir().unwrap();
    write_day(data.path(), DAY1_MS, 3).await;
    close_at(&place(data.path()), T0).await;
    let pool = crate::db::migrate_memory().await.expect("migrate_memory");
    let collect = CollectorService::new(
        pool,
        data.path().to_path_buf(),
        crate::test_support::drivers(),
    );
    let now = T0 + 2 * DAY_MS;
    let clock = Arc::new(ManualClock::new(now, OFFSET_MS));
    let pruner = crate::retention::pruner_for(collect, clock);
    assert_eq!(pruner(0, today_at(now)).await, Ok(1));
    assert!(gone(data.path(), D1_FILE));
    assert_eq!(
        names_in(&data.path().join(EVACUATED_DIR)),
        vec![banto_tstore::evacuated_name(D1_FILE, now)]
    );
}

/// 書き手の無い退避を `now_ms` で回す（保持期間 0 日）。`sweep` なら本番の [`prune_archived`] と
/// 同じく、続けて退避の掃除を回す（偽なら移した直後に止まった形）。
async fn evacuate_at_with(place: &DataPlace, now_ms: i64, sweep: bool) -> ArchivedPrune {
    let today = today_at(now_ms);
    let root = archive_root(place);
    let action = evacuate_action(now_ms);
    let mut report =
        prune_archived_with(place, Arc::clone(&root), &[], 0, today, now_ms, |checker| {
            place.prune_files_checked_as(0, today, &[], &action, move |info| checker.check(info))
        })
        .await
        .expect("prune");
    if sweep {
        report.swept = sweep_evacuated(&*root, now_ms);
    }
    report
}

async fn evacuate_at(place: &DataPlace, now_ms: i64) -> ArchivedPrune {
    evacuate_at_with(place, now_ms, true).await
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// 退避（#1306 ⑤b）: 真になった元は消さずに、退避した時刻を入れた名前の本体 1 つだけで退避へ移り
/// （`-wal`・`-shm` は置き場からも消える）、その本体だけで読める。2 段目は残る。退避に同じ名前が
/// あれば元を残す。パスと握ったフォルダの両方。
#[tokio::test]
async fn an_approved_file_is_moved_to_the_evacuation_and_never_replaces_one_there() {
    let parent = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(parent.path()) {
        write_day(&data, DAY1_MS, 3).await;
        close_at(&place, T0).await;
        for suffix in ["-wal", "-shm"] {
            let path = data.join(format!("{D1_FILE}{suffix}"));
            if !path.exists() {
                std::fs::write(&path, b"").unwrap();
            }
        }
        let now = T0 + DELETE_AFTER_MS;
        let report = evacuate_at(&place, now).await;
        assert!(report.held.is_empty(), "{label}: {:?}", report.held);
        assert_eq!(report.deleted, vec![data.join(D1_FILE)], "{label}");
        assert!(gone(&data, D1_FILE), "{label}");
        let evacuated = data.join(EVACUATED_DIR);
        let moved = banto_tstore::evacuated_name(D1_FILE, now);
        assert_eq!(names_in(&evacuated), vec![moved.clone()], "{label}");
        assert_eq!(manifest_names(&data).len(), 1, "{label}");

        // 名前の末尾を外して戻せば（README の復旧の手順）、本体だけで元どおりに読める。
        std::fs::copy(evacuated.join(&moved), data.join(D1_FILE)).unwrap();
        let reader = banto_tstore::TsReader::open_in(&place, D1_FILE)
            .await
            .unwrap();
        assert!(reader.data_version().await.unwrap().is_some(), "{label}");
        reader.close().await;

        // 同じ名前が退避にあれば（同じ時刻の退避）、上書きせずに元を残す。
        std::fs::write(evacuated.join(&moved), b"evacuated").unwrap();
        let report = evacuate_at(&place, now).await;
        assert!(report.deleted.is_empty(), "{label}: {report:?}");
        assert!(data.join(D1_FILE).exists(), "{label}");
        assert_eq!(
            std::fs::read(evacuated.join(&moved)).unwrap(),
            b"evacuated",
            "{label}"
        );
    }
}

/// 再退避（#1306 ⑤b のオーナーのレビュー）: 古い退避（30 日超）を残したまま同じ元を戻して再び
/// 退避すると、新しい時刻の名前で退避する。移した直後に止まって（掃除の前）再起動しても、次の掃除は
/// 新しい退避を新しい時刻から数えて消さず、古い退避だけを消す。新しい退避は 30 日たって消える。
/// 時刻は改名 1 回で名前に入るので、印のファイルの作成に失敗した状態はもう無い。
#[tokio::test]
async fn a_re_evacuation_counts_30_days_from_its_own_move() {
    let parent = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(parent.path()) {
        write_day(&data, DAY1_MS, 3).await;
        close_at(&place, T0).await;
        let first = T0 + DELETE_AFTER_MS;
        assert_eq!(evacuate_at(&place, first).await.deleted.len(), 1, "{label}");
        let evacuated = data.join(EVACUATED_DIR);
        let old = banto_tstore::evacuated_name(D1_FILE, first);
        assert_eq!(names_in(&evacuated), vec![old.clone()], "{label}");

        // 復旧で退避から写して戻し（古い退避は残す）、40 日後に再び退避して掃除の前に止まる。
        std::fs::copy(evacuated.join(&old), data.join(D1_FILE)).unwrap();
        let second = first + 40 * DAY_MS;
        let report = evacuate_at_with(&place, second, false).await;
        assert_eq!(report.deleted, vec![data.join(D1_FILE)], "{label}");
        let new = banto_tstore::evacuated_name(D1_FILE, second);
        assert_eq!(
            names_in(&evacuated),
            vec![old.clone(), new.clone()],
            "{label}"
        );

        // 再起動の後の掃除: 古い退避だけ消え、新しい退避は残る。
        let root = archive_root(&place);
        assert_eq!(
            sweep_evacuated(&*root, second + HOUR_MS),
            vec![old],
            "{label}"
        );
        assert_eq!(names_in(&evacuated), vec![new.clone()], "{label}");
        let swept = sweep_evacuated(&*root, second + EVACUATED_KEEP_MS - 1);
        assert!(swept.is_empty(), "{label}: {swept:?}");
        assert_eq!(
            sweep_evacuated(&*root, second + EVACUATED_KEEP_MS),
            vec![new],
            "{label}"
        );
        assert!(names_in(&evacuated).is_empty(), "{label}");
    }
}

/// 退避（#1306 ⑤b のオーナーのレビュー）: 読み手が読みの取引を張っていて `-wal` の書き戻しが busy の
/// 元は、巡回を `Err` で止めずにその元だけを置き場に残す。ほかの元は退避へ移り、30 日を過ぎた退避は
/// 掃除で消える。読み手が閉じた次の巡回で、残した元も移る。パスの置き場（busy の待ちで数秒かかる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_checkpoint_keeps_only_that_file_and_the_sweep_still_runs() {
    use sqlx::Connection;
    let data = tempfile::tempdir().unwrap();
    let place = place(data.path());
    let day0_ms = DAY1_MS - DAY_MS;
    let day0 = "20260711-001.sqlite3";
    write_day(data.path(), day0_ms, 3).await;
    write_day(data.path(), DAY1_MS, 3).await;
    close_at(&place, T0).await;
    let evacuated = data.path().join(EVACUATED_DIR);
    std::fs::create_dir_all(&evacuated).unwrap();
    let now = T0 + DELETE_AFTER_MS;
    let expired = banto_tstore::evacuated_name("20260101-001.sqlite3", now - EVACUATED_KEEP_MS);
    std::fs::write(evacuated.join(&expired), b"x").unwrap();

    // D1 を読み手が開いて読みの取引を張ったままにし、別の接続が版に関わらない行を書く（-wal に
    // 読み手の見ない中身が残る）。TRUNCATE の書き戻しは読み手が閉じるまで終わらない（busy）。
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(data.path().join(D1_FILE))
        .busy_timeout(std::time::Duration::from_millis(200));
    let mut reader = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("BEGIN").execute(&mut reader).await.unwrap();
    sqlx::query("SELECT count(*) FROM samples_1")
        .fetch_one(&mut reader)
        .await
        .unwrap();
    let mut other = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("INSERT OR REPLACE INTO tstore_meta (key, value) VALUES ('busy-probe', '1')")
        .execute(&mut other)
        .await
        .unwrap();
    other.close().await.unwrap();

    let report = evacuate_at(&place, now).await;
    assert_eq!(report.deleted, vec![data.path().join(day0)]);
    assert!(data.path().join(D1_FILE).exists(), "busy の元は残る");
    assert_eq!(report.swept, vec![expired]);
    assert_eq!(
        names_in(&evacuated),
        vec![banto_tstore::evacuated_name(day0, now)]
    );

    // 読み手が閉じれば、次の巡回で移る。
    sqlx::query("ROLLBACK").execute(&mut reader).await.unwrap();
    reader.close().await.unwrap();
    let report = evacuate_at(&place, now + HOUR_MS).await;
    assert_eq!(report.deleted, vec![data.path().join(D1_FILE)]);
    assert!(gone(data.path(), D1_FILE));
}

/// 退避の掃除（#1306 ⑤b）: 名前の時刻から 30 日を過ぎた本体は付随ごと消え、過ぎていないもの・
/// 時刻が今より先（時計の巻き戻り）のもの・退避した名前として読めないファイルは残る。同じ元の
/// 退避が複数あれば、それぞれ自分の時刻で数える。パスと握ったフォルダの両方。
#[test]
fn the_evacuation_keeps_files_for_30_days_and_survives_a_clock_rollback() {
    let parent = tempfile::tempdir().unwrap();
    for (label, data, place, _root) in places(parent.path()) {
        let evacuated = data.join(EVACUATED_DIR);
        std::fs::create_dir_all(&evacuated).unwrap();
        let now = T0 + 100 * DAY_MS;
        let name = |base: &str, at: i64| banto_tstore::evacuated_name(base, at);
        let old = name("20260101-001.sqlite3", now - EVACUATED_KEEP_MS);
        let young = name("20260102-001.sqlite3", now - EVACUATED_KEEP_MS + 1);
        let future = name("20260103-001.sqlite3", now + HOUR_MS);
        let twice_old = name("20260105-001.sqlite3", now - 2 * EVACUATED_KEEP_MS);
        let twice_new = name("20260105-001.sqlite3", now - DAY_MS);
        let unreadable = [
            "20260104-001.sqlite3".to_string(),
            "20260104-001.sqlite3.evacuated-at-1".to_string(),
            "notes.txt".to_string(),
        ];
        for file in [&old, &young, &future, &twice_old, &twice_new]
            .into_iter()
            .chain(unreadable.iter())
        {
            std::fs::write(evacuated.join(file), b"x").unwrap();
        }
        std::fs::write(evacuated.join(format!("{old}-wal")), b"").unwrap();
        let root = archive_root(&place);
        let mut expected = vec![old.clone(), twice_old.clone()];
        expected.sort();
        assert_eq!(sweep_evacuated(&*root, now), expected, "{label}");
        let mut left = vec![young.clone(), future.clone(), twice_new.clone()];
        left.extend(unreadable.iter().cloned());
        left.sort();
        assert_eq!(names_in(&evacuated), left, "{label}");

        // それぞれの時刻から 30 日たてば消える（未来の時刻も、その時刻から 30 日）。読めない名前は残る。
        let later = now + HOUR_MS + EVACUATED_KEEP_MS;
        let mut expected = vec![young, future, twice_new];
        expected.sort();
        assert_eq!(sweep_evacuated(&*root, later), expected, "{label}");
        let mut left = unreadable.to_vec();
        left.sort();
        assert_eq!(names_in(&evacuated), left, "{label}");
    }
}
