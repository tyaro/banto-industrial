//! 握ったフォルダの置き場（[`DataPlace::Managed`]）の書き手の確かめ（#623 PR4）。Plain と
//! （Windows では）Guarded の両方で回す。
//!
//! `TempDir` の後片付けは SQLite のハンドルが残ると失敗しうるが、`tempfile` は失敗を無視する
//! （読み手の pool は close せずに drop するので、閉じ終えは後になる。`test_support` の doc）。
//! そのため `writer.rs` と同じく 2 本の worker の multi-thread のランタイムで走らせる。

use std::path::Path;
use std::sync::Arc;

use banto_safe_root::root::ManagedDir;
use banto_safe_root::{Mode, SafeRoot};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::*;
use crate::clock::ManualClock;
use crate::config::{GroupConfig, StoreConfig, TagColumn};
use crate::reader::TsReader;
use crate::writer::{TsWriter, WriterOptions};

const OFFSET_MS: i64 = 9 * 3_600_000;
// 2026-07-12T00:00:00Z == 2026-07-12T09:00 local.
const DAY1_START_MS: i64 = 20_646 * 86_400_000;
const DAY_MS: i64 = 86_400_000;

fn config() -> StoreConfig {
    StoreConfig {
        groups: vec![GroupConfig {
            key: "g1".to_string(),
            name: "Group 1".to_string(),
            period_ms: 1_000,
            tags: vec![TagColumn {
                key: "t1".to_string(),
                name: "Tag t1".to_string(),
                data_type: "f32".to_string(),
                unit: None,
                decimals: 1,
            }],
        }],
    }
}

fn modes() -> Vec<Mode> {
    let mut modes = vec![Mode::Plain];
    if cfg!(windows) {
        modes.push(Mode::Guarded);
    }
    modes
}

fn root_of(dir: &Path, mode: Mode) -> SafeRoot {
    let owners = match mode {
        #[cfg(windows)]
        Mode::Guarded => vec![banto_safe_root::acl::current_user_sid().expect("今の利用者の SID")],
        _ => Vec::new(),
    };
    banto_safe_root::open_root(&banto_safe_root::RootSpec {
        expected: dir.to_path_buf(),
        known: banto_safe_root::guard::KnownFolders::default(),
        owners,
        create_access: None,
        create: false,
        mode,
    })
    .expect("open the root")
}

/// `root/data` を作って、その `data` を握る（ChronoGazer のサービスの data.dir と同じく、
/// ルートの下の子を握る）。
struct Held {
    // 握った子は、ルートより先に閉じる（宣言の順に drop）。
    data: Arc<ManagedDir>,
    _root: SafeRoot,
    data_path: std::path::PathBuf,
    outside: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

fn held(mode: Mode) -> Held {
    held_with(mode, None)
}

/// `create_access` が `Some` なら、`data` をその形（保護された DACL）で作る。`None` は先に
/// 普通に作ってから開く（親から継承）。
fn held_with(mode: Mode, create_access: Option<&banto_safe_root::DirAccess>) -> Held {
    let temp = tempfile::tempdir().unwrap();
    let root_path = temp.path().join("root");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&root_path).unwrap();
    if create_access.is_none() {
        std::fs::create_dir(root_path.join("data")).unwrap();
    }
    std::fs::create_dir(&outside).unwrap();
    let root = root_of(&root_path, mode);
    let mut set = root
        .open_managed(
            &[banto_safe_root::ManagedSpec {
                key: "data",
                parent: None,
                name: "data",
                create: create_access.is_some(),
            }],
            create_access,
        )
        .unwrap();
    let data = Arc::new(set.take("data").unwrap());
    Held {
        data_path: data.final_path().to_path_buf(),
        data,
        _root: root,
        outside,
        _temp: temp,
    }
}

impl Held {
    fn place(&self) -> DataPlace {
        DataPlace::Managed {
            dir: self.data.clone(),
            expected: None,
        }
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.data_path)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

async fn open(place: DataPlace, clock: Arc<ManualClock>) -> TsWriter {
    TsWriter::open_in(place, config(), clock, WriterOptions::default())
        .await
        .expect("open the writer")
}

fn clock_at(now_ms: i64) -> Arc<ManualClock> {
    Arc::new(ManualClock::new(now_ms, OFFSET_MS))
}

fn day1_name() -> String {
    crate::schema::data_file_name(LocalDate::from_epoch_ms(DAY1_START_MS, OFFSET_MS), 1)
}

fn day2_name() -> String {
    crate::schema::data_file_name(
        LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS),
        1,
    )
}

/// banto-tsquery の `plan::open_readonly` と同じ開き方（読み取り専用・作らない）。
async fn tsquery_style_count(path: &Path) -> i64 {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .read_only(true);
    let pool = SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .expect("open read-only like banto-tsquery");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM samples_1")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    count
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_writer_round_trips_and_readers_can_read_the_open_file() {
    for mode in modes() {
        let held = held(mode);
        let place = held.place();
        let writer = open(place.clone(), clock_at(DAY1_START_MS)).await;
        for i in 0..3 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64)])
                .await
                .unwrap();
        }
        writer.flush().await.unwrap();

        let files = place.list_data_files().unwrap();
        assert_eq!(files.len(), 1, "{mode:?}");
        assert_eq!(
            files,
            crate::files::list_data_files(&held.data_path).unwrap(),
            "{mode:?}: the held listing matches the path-based one"
        );
        // 握っている当日のファイルを、書き手が開いたまま読める（TsReader・tsquery の開き方）。
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let rows = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 10_000)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3, "{mode:?}");
        assert_eq!(rows[2].values, vec![Some(2.0)]);
        drop(reader);
        assert_eq!(tsquery_style_count(&files[0].path).await, 3, "{mode:?}");

        writer.close().await.unwrap();
        // 閉じた後も読める（Guarded は PERSIST_WAL で `-wal`・`-shm` が残る）。
        let reader = TsReader::open(&files[0].path).await.unwrap();
        assert_eq!(
            reader
                .read_range("g1", DAY1_START_MS, DAY1_START_MS + 10_000)
                .await
                .unwrap()
                .len(),
            3,
            "{mode:?}"
        );
        drop(reader);

        // 同じ設定で開き直すと同じファイルに足す（Path 版と同じ）。
        let writer = open(place.clone(), clock_at(DAY1_START_MS + 5_000)).await;
        writer
            .append("g1", DAY1_START_MS + 5_000, &[Some(5.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();
        assert_eq!(place.list_data_files().unwrap().len(), 1, "{mode:?}");
        assert_eq!(tsquery_style_count(&files[0].path).await, 4, "{mode:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_config_change_rotates_to_the_next_sequence_in_a_held_dir() {
    for mode in modes() {
        let held = held(mode);
        // banto-collect の `apply_config` と同じく、前の書き手を開いたまま（同じ日付ファイルを
        // 握ったまま）次の書き手を開く。
        let first = open(held.place(), clock_at(DAY1_START_MS)).await;
        let mut other = config();
        other.groups[0].tags[0].decimals = 3;
        let writer = TsWriter::open_in(
            held.place(),
            other,
            clock_at(DAY1_START_MS),
            WriterOptions::default(),
        )
        .await
        .unwrap();
        let seqs: Vec<u32> = held
            .place()
            .list_data_files()
            .unwrap()
            .iter()
            .map(|f| f.seq)
            .collect();
        assert_eq!(seqs, vec![1, 2], "{mode:?}");
        writer.close().await.unwrap();
        first.close().await.unwrap();
    }
}

/// 日付の切り替えで前の日付の握りが離れ、今の日付は握ったまま。`close` で今の日付も離れる。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rotation_and_close_release_the_previous_pins() {
    let held = held(Mode::Guarded);
    let clock = clock_at(DAY1_START_MS);
    let writer = open(held.place(), clock.clone()).await;
    writer
        .append("g1", DAY1_START_MS, &[Some(1.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();

    let dir = &held.data_path;
    let day1 = day1_name();
    assert!(
        std::fs::rename(dir.join(&day1), dir.join("moved-day1")).is_err(),
        "the open day's file is held"
    );
    assert!(std::fs::rename(dir.join(format!("{day1}-wal")), dir.join("moved-wal")).is_err());

    clock.advance_ms(DAY_MS);
    writer
        .append("g1", DAY1_START_MS + DAY_MS, &[Some(2.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();

    // 前の日付: 握りも SQLite の接続も離れている。
    for suffix in ["", "-wal", "-shm"] {
        let from = dir.join(format!("{day1}{suffix}"));
        let to = dir.join(format!("moved-day1{suffix}"));
        std::fs::rename(&from, &to).unwrap_or_else(|e| panic!("{from:?}: {e}"));
        std::fs::rename(&to, &from).unwrap();
    }
    // 今の日付は握ったまま。
    let day2 = day2_name();
    for suffix in ["", "-wal", "-shm"] {
        assert!(
            std::fs::rename(
                dir.join(format!("{day2}{suffix}")),
                dir.join(format!("moved-day2{suffix}"))
            )
            .is_err(),
            "{day2}{suffix} is held"
        );
    }

    writer.close().await.unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let from = dir.join(format!("{day2}{suffix}"));
        let to = dir.join(format!("moved-day2{suffix}"));
        std::fs::rename(&from, &to).unwrap_or_else(|e| panic!("{from:?}: {e}"));
        std::fs::rename(&to, &from).unwrap();
    }
    // PERSIST_WAL: 閉じた後も `-wal`（0 バイト）と `-shm` が残る。
    assert_eq!(
        std::fs::metadata(dir.join(format!("{day2}-wal")))
            .unwrap()
            .len(),
        0
    );
}

/// 保持期間の削除は本体と `-wal`・`-shm`・`-journal` を消し、今の日付は付随ごと残す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_removes_the_body_and_its_sidecars_but_keeps_the_open_day() {
    for mode in modes() {
        let held = held(mode);
        let clock = clock_at(DAY1_START_MS);
        let writer = open(held.place(), clock.clone()).await;
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0)])
            .await
            .unwrap();
        clock.advance_ms(DAY_MS);
        writer
            .append("g1", DAY1_START_MS + DAY_MS, &[Some(2.0)])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let day1 = day1_name();
        let day2 = day2_name();
        // Plain は SQLite が閉じるときに付随を消すので、残っている形を作っておく。
        for suffix in ["-wal", "-shm", "-journal"] {
            let path = held.data_path.join(format!("{day1}{suffix}"));
            if !path.exists() {
                std::fs::write(&path, b"").unwrap();
            }
        }
        let today = LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS);

        let plan = writer.plan_prune(0, today).await.unwrap();
        assert_eq!(plan.deleted.len(), 1, "{mode:?}");
        let report = writer.prune_files(0, today).await.unwrap();
        assert_eq!(report, plan, "{mode:?}");
        assert_eq!(report.deleted, vec![held.data_path.join(&day1)], "{mode:?}");

        let names = held.names();
        assert!(
            !names.iter().any(|n| n.starts_with(&day1)),
            "{mode:?}: {names:?}"
        );
        assert!(names.contains(&day2), "{mode:?}: {names:?}");
        if mode == Mode::Guarded {
            // 今の日付の付随は握ったまま残る。
            for suffix in ["-wal", "-shm"] {
                assert!(names.contains(&format!("{day2}{suffix}")), "{names:?}");
            }
        }

        // 保持期間 0 でも、書き手が今開いている日付（=今日）は消さない。止めた後に、書き手の
        // 無い削除（`DataPlace::prune_files`）でも今日は消さない。
        writer.close().await.unwrap();
        let report = held.place().prune_files(0, today, &[]).unwrap();
        assert!(report.deleted.is_empty(), "{mode:?}");
        assert!(held.names().contains(&day2));
    }
}

/// 判定つきの削除（#1306 段 3 の ②）: 書き手のロックの下で、保持期間を過ぎて書き手が開いて
/// いない候補だけを判定に渡し、真のものだけを付随ごと消す。偽のもの・今の日付は残る。
/// パス（Path）でも付随を消す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checked_prune_asks_for_each_aged_out_file_and_deletes_only_the_approved_ones() {
    let temp = tempfile::tempdir().unwrap();
    let path_data = temp.path().join("path-data");
    std::fs::create_dir_all(&path_data).unwrap();
    let mut cases: Vec<(String, DataPlace, std::path::PathBuf, Option<Held>)> = vec![(
        "Path".to_string(),
        DataPlace::Path(path_data.clone()),
        path_data,
        None,
    )];
    for mode in modes() {
        let held = held(mode);
        cases.push((
            format!("{mode:?}"),
            held.place(),
            held.data_path.clone(),
            Some(held),
        ));
    }
    for (label, place, data_path, _held) in cases {
        let clock = clock_at(DAY1_START_MS);
        let writer = open(place.clone(), clock.clone()).await;
        for day in 0..3 {
            writer
                .append("g1", DAY1_START_MS + day * DAY_MS, &[Some(1.0)])
                .await
                .unwrap();
            clock.advance_ms(DAY_MS);
        }
        writer.flush().await.unwrap();
        let day = |n: i64| {
            crate::schema::data_file_name(
                LocalDate::from_epoch_ms(DAY1_START_MS + n * DAY_MS, OFFSET_MS),
                1,
            )
        };
        let (day1, day2, day3) = (day(0), day(1), day(2));
        for name in [&day1, &day2] {
            for suffix in ["-wal", "-shm"] {
                let path = data_path.join(format!("{name}{suffix}"));
                if !path.exists() {
                    std::fs::write(&path, b"").unwrap();
                }
            }
        }
        let today = LocalDate::from_epoch_ms(DAY1_START_MS + 2 * DAY_MS, OFFSET_MS);
        let asked = std::sync::Mutex::new(Vec::new());
        let report = writer
            .prune_files_checked(0, today, |info| {
                let name = info
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                asked.lock().unwrap().push(name.clone());
                let approve = name == day1;
                async move { approve }
            })
            .await
            .unwrap();
        // 今日（書き手が開いている日付）は判定に渡さない。
        assert_eq!(
            *asked.lock().unwrap(),
            vec![day1.clone(), day2.clone()],
            "{label}"
        );
        assert_eq!(report.deleted, vec![data_path.join(&day1)], "{label}");
        let names: Vec<String> = std::fs::read_dir(&data_path)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            !names.iter().any(|n| n.starts_with(&day1)),
            "{label}: {names:?}"
        );
        assert!(names.contains(&day2), "{label}: {names:?}");
        assert!(names.contains(&day3), "{label}: {names:?}");
        writer.close().await.unwrap();
    }
}

/// 置き場の候補（Path と、握ったフォルダの各モード）。
fn evacuation_cases(temp: &Path) -> Vec<(String, DataPlace, std::path::PathBuf, Option<Held>)> {
    let path_data = temp.join("path-data");
    std::fs::create_dir_all(&path_data).unwrap();
    let mut cases: Vec<(String, DataPlace, std::path::PathBuf, Option<Held>)> = vec![(
        "Path".to_string(),
        DataPlace::Path(path_data.clone()),
        path_data,
        None,
    )];
    for mode in modes() {
        let held = held(mode);
        cases.push((
            format!("{mode:?}"),
            held.place(),
            held.data_path.clone(),
            Some(held),
        ));
    }
    cases
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// `file` **だけ**を新しいフォルダへ日付ファイルの名前で写して、banto-tsquery と同じ読み取り専用で
/// 行を数える（付随なしで読めなければ `None`）。退避した本体を、名前の末尾を外して戻したときに
/// 読めるかの確かめ。
async fn count_alone(file: &Path) -> Option<i64> {
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join(day1_name());
    std::fs::copy(file, &copy).unwrap();
    let options = SqliteConnectOptions::new()
        .filename(&copy)
        .create_if_missing(false)
        .read_only(true);
    let pool = SqlitePoolOptions::new().connect_with(options).await.ok()?;
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM samples_1")
        .fetch_one(&pool)
        .await
        .ok();
    pool.close().await;
    count
}

const UNCHECKPOINTED_ROWS: i64 = 5;

/// 1 日目のファイルに [`UNCHECKPOINTED_ROWS`] 行を書き、**書き手を開いたまま**本体と `-wal` を
/// `data_path` へ写す（電源断などで、コミットした行が `-wal` にだけ残った元）。写した `-wal` に
/// 中身があり、本体だけでは全部の行を読めないことを確かめる。
async fn plant_uncheckpointed_day1(data_path: &Path) {
    let source = tempfile::tempdir().unwrap();
    let writer = open(
        DataPlace::Path(source.path().to_path_buf()),
        clock_at(DAY1_START_MS),
    )
    .await;
    for i in 0..UNCHECKPOINTED_ROWS {
        writer
            .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64)])
            .await
            .unwrap();
    }
    writer.flush().await.unwrap();
    let day1 = day1_name();
    for file in [day1.clone(), format!("{day1}-wal")] {
        std::fs::copy(source.path().join(&file), data_path.join(&file)).unwrap();
    }
    writer.close().await.unwrap();
    let wal = data_path.join(format!("{day1}-wal"));
    assert!(
        std::fs::metadata(&wal).unwrap().len() > 0,
        "-wal に中身がある"
    );
    assert_ne!(
        count_alone(&data_path.join(&day1)).await,
        Some(UNCHECKPOINTED_ROWS),
        "本体だけでは全部の行を読めない"
    );
}

const EVACUATED_AT_MS: i64 = DAY1_START_MS + 2 * DAY_MS + 123;

fn evacuate_action() -> PruneAction {
    PruneAction::Evacuate {
        dir: "evacuated".to_string(),
        at_ms: EVACUATED_AT_MS,
    }
}

/// 退避（#1306 ⑤b）: 真になった候補は消さずに、時刻を入れた名前の本体 1 つだけで退避のフォルダへ
/// 移り（`-wal`・`-shm` は置き場からも消える）、偽のもの・今日は残る。退避に同じ名前があれば移さずに
/// `kept` に入り、元・退避のどちらも変わらない。Path・Plain・Guarded のどれでも同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evacuating_prune_moves_approved_files_and_never_replaces() {
    let temp = tempfile::tempdir().unwrap();
    let action = evacuate_action();
    for (label, place, data_path, _held) in evacuation_cases(temp.path()) {
        let clock = clock_at(DAY1_START_MS);
        let writer = open(place.clone(), clock.clone()).await;
        for day in 0..3 {
            writer
                .append("g1", DAY1_START_MS + day * DAY_MS, &[Some(1.0)])
                .await
                .unwrap();
            clock.advance_ms(DAY_MS);
        }
        writer.flush().await.unwrap();
        let day = |n: i64| {
            crate::schema::data_file_name(
                LocalDate::from_epoch_ms(DAY1_START_MS + n * DAY_MS, OFFSET_MS),
                1,
            )
        };
        let (day1, day2, day3) = (day(0), day(1), day(2));
        for name in [&day1, &day2] {
            for suffix in ["-wal", "-shm"] {
                let path = data_path.join(format!("{name}{suffix}"));
                if !path.exists() {
                    std::fs::write(&path, b"").unwrap();
                }
            }
        }
        let today = LocalDate::from_epoch_ms(DAY1_START_MS + 2 * DAY_MS, OFFSET_MS);
        let report = writer
            .prune_files_checked_as(0, today, &action, |info| {
                let approve = info.path.file_name().unwrap().to_string_lossy() == day1;
                async move { approve }
            })
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![data_path.join(&day1)], "{label}");
        let evacuated = data_path.join("evacuated");
        let here = names_in(&data_path);
        assert!(
            !here.iter().any(|n| n.starts_with(&day1)),
            "{label}: {here:?}"
        );
        assert!(here.contains(&day2) && here.contains(&day3), "{label}");
        let moved = evacuated_name(&day1, EVACUATED_AT_MS);
        assert_eq!(names_in(&evacuated), vec![moved.clone()], "{label}");
        assert_eq!(
            parse_evacuated_name(&moved),
            Some((day1.as_str(), EVACUATED_AT_MS)),
            "{label}"
        );
        assert_eq!(
            count_alone(&evacuated.join(&moved)).await,
            Some(1),
            "{label}"
        );

        // 退避に同じ名前があれば移さない（元・退避のどちらも変わらない）。残りの候補は続ける。
        let taken = evacuated.join(evacuated_name(&day2, EVACUATED_AT_MS));
        std::fs::write(&taken, b"older").unwrap();
        let report = writer
            .prune_files_checked_as(0, today, &action, |_| async { true })
            .await
            .unwrap();
        assert!(report.deleted.is_empty(), "{label}: {report:?}");
        assert!(report.kept.contains(&data_path.join(&day2)), "{label}");
        assert!(names_in(&data_path).contains(&day2), "{label}");
        assert_eq!(std::fs::read(&taken).unwrap(), b"older", "{label}");
        writer.close().await.unwrap();
    }
}

/// 退避（#1306 ⑤b のオーナーのレビュー）: コミットした行が `-wal` にだけ残った元（チェックポイント
/// 前に止まった）を移すと、退避した本体 1 つだけで全部の行が読める（移す前に本体へ書き戻す）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evacuated_body_alone_holds_rows_that_were_only_in_the_wal() {
    let temp = tempfile::tempdir().unwrap();
    let action = evacuate_action();
    let today = LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS);
    for (label, place, data_path, _held) in evacuation_cases(temp.path()) {
        plant_uncheckpointed_day1(&data_path).await;
        let report = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await
            .unwrap();
        let day1 = day1_name();
        assert_eq!(report.deleted, vec![data_path.join(&day1)], "{label}");
        assert!(
            !names_in(&data_path).iter().any(|n| n.starts_with(&day1)),
            "{label}"
        );
        let evacuated = data_path.join("evacuated");
        let moved = evacuated_name(&day1, EVACUATED_AT_MS);
        assert_eq!(names_in(&evacuated), vec![moved.clone()], "{label}");
        assert_eq!(
            count_alone(&evacuated.join(&moved)).await,
            Some(UNCHECKPOINTED_ROWS),
            "{label}"
        );
    }
}

/// 退避（#1306 ⑤b のオーナーのレビュー）: 本体へ書き戻した後・改名の前に止まっても、置き場の元は
/// 本体だけで全部の行が読め（`-wal` は無いか長さ 0）、退避には何も無い。止めを外した次の巡回で
/// 移り、退避した本体だけで全部の行が読める。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evacuation_stopped_after_the_checkpoint_leaves_a_whole_source_and_resumes() {
    let temp = tempfile::tempdir().unwrap();
    let action = evacuate_action();
    let today = LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS);
    for (label, place, data_path, _held) in evacuation_cases(temp.path()) {
        plant_uncheckpointed_day1(&data_path).await;
        let day1 = day1_name();
        test_hook::stop_after_checkpoint(&data_path, true);
        let err = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await
            .unwrap_err();
        test_hook::stop_after_checkpoint(&data_path, false);
        assert!(matches!(err, TstoreError::Storage(_)), "{label}: {err:?}");
        let evacuated = data_path.join("evacuated");
        assert!(names_in(&evacuated).is_empty(), "{label}");
        let wal = data_path.join(format!("{day1}-wal"));
        assert!(
            !wal.exists() || std::fs::metadata(&wal).unwrap().len() == 0,
            "{label}"
        );
        assert_eq!(
            count_alone(&data_path.join(&day1)).await,
            Some(UNCHECKPOINTED_ROWS),
            "{label}: 止まった元は本体だけで読める"
        );

        let report = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![data_path.join(&day1)], "{label}");
        let moved = evacuated_name(&day1, EVACUATED_AT_MS);
        assert_eq!(names_in(&evacuated), vec![moved.clone()], "{label}");
        assert_eq!(
            count_alone(&evacuated.join(&moved)).await,
            Some(UNCHECKPOINTED_ROWS),
            "{label}"
        );
    }
}

/// 退避（#1306 ⑤b のオーナーのレビュー）: 書き戻しが読み手のせいで busy なら `Err` にせず、その元だけを
/// 置き場に残して（`kept`）巡回を続ける。busy が解ければ次の巡回で移る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_checkpoint_keeps_the_file_and_does_not_fail_the_pass() {
    let temp = tempfile::tempdir().unwrap();
    let action = evacuate_action();
    let today = LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS);
    for (label, place, data_path, _held) in evacuation_cases(temp.path()) {
        plant_uncheckpointed_day1(&data_path).await;
        let day1 = day1_name();
        test_hook::busy_checkpoint(&data_path, true);
        let report = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await;
        test_hook::busy_checkpoint(&data_path, false);
        let report = report.unwrap_or_else(|err| panic!("{label}: {err:?}"));
        assert!(report.deleted.is_empty(), "{label}: {report:?}");
        assert_eq!(report.kept, vec![data_path.join(&day1)], "{label}");
        assert!(names_in(&data_path.join("evacuated")).is_empty(), "{label}");
        assert_eq!(
            count_alone(&data_path.join(&day1)).await,
            Some(UNCHECKPOINTED_ROWS),
            "{label}"
        );

        let report = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![data_path.join(&day1)], "{label}");
    }
}

/// 退避（#1306 ⑤b）: 本体を移せなければ（他者が削除なしの共有で開いている）`Err` で、本体は
/// 書き戻した形で置き場に残り（それだけで読める）、退避には何も無い。閉じた後の次の巡回で移る。
/// Path と Guarded。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evacuation_that_cannot_move_the_body_leaves_it_whole() {
    let temp = tempfile::tempdir().unwrap();
    let path_data = temp.path().join("path-data");
    std::fs::create_dir_all(&path_data).unwrap();
    let guarded = held(Mode::Guarded);
    let cases = [
        (DataPlace::Path(path_data.clone()), path_data),
        (guarded.place(), guarded.data_path.clone()),
    ];
    let action = evacuate_action();
    for (place, data_path) in cases {
        let day1 = day1_name();
        plant_uncheckpointed_day1(&data_path).await;
        let today = LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS);
        let blocker = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 2) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .open(data_path.join(&day1))
                .unwrap()
        };
        let err = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
        drop(blocker);
        assert!(data_path.join(&day1).exists());
        assert!(names_in(&data_path.join("evacuated")).is_empty());
        assert_eq!(
            count_alone(&data_path.join(&day1)).await,
            Some(UNCHECKPOINTED_ROWS)
        );
        let report = place
            .prune_files_checked_as(0, today, &[], &action, |_| async { true })
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![data_path.join(&day1)]);
        assert_eq!(
            names_in(&data_path.join("evacuated")),
            vec![evacuated_name(&day1, EVACUATED_AT_MS)]
        );
    }
}

/// 握ったフォルダの削除は日付ファイルの間で止まり、1 つ目は付随ごと消え、2 つ目は付随ごと
/// 残る。既定の削除は残りを全部消す。
#[tokio::test]
async fn a_stop_between_managed_files_keeps_the_next_set_whole() {
    let held = held(Mode::Plain);
    let names = ["20200101-001.sqlite3", "20200102-001.sqlite3"];
    for name in names {
        for suffix in ["", "-wal", "-shm"] {
            std::fs::write(held.data_path.join(format!("{name}{suffix}")), b"").unwrap();
        }
    }
    let today = LocalDate::new(2026, 7, 12);
    // 1 つ目の組の最初の付随が消えた時点で真になる（組の途中で見ていれば本体が残る）。
    let first_wal = held.data_path.join(format!("{}-wal", names[0]));
    let stop = move || !first_wal.exists();
    let report = held
        .place()
        .prune_files_until(0, today, &[], &stop)
        .unwrap();
    assert_eq!(report.deleted.len(), 1);
    assert_eq!(report.kept.len(), 1);
    assert_eq!(
        held.names(),
        ["", "-shm", "-wal"].map(|suffix| format!("{}{suffix}", names[1]))
    );
    let report = held.place().prune_files(0, today, &[]).unwrap();
    assert_eq!(report.deleted.len(), 1);
    assert!(held.names().is_empty(), "{:?}", held.names());
}

/// 付随が消せなければ本体を残して `Err`（次の削除でやり直せる）。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sidecar_that_cannot_be_removed_keeps_the_body() {
    let held = held(Mode::Guarded);
    let day1 = day1_name();
    let writer = open(held.place(), clock_at(DAY1_START_MS)).await;
    writer.close().await.unwrap();
    let today = LocalDate::from_epoch_ms(DAY1_START_MS + DAY_MS, OFFSET_MS);
    // `-shm` を他者が削除なしの共有で開いたまま。
    let blocker = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(held.data_path.join(format!("{day1}-shm")))
            .unwrap()
    };
    let err = held.place().prune_files(0, today, &[]).unwrap_err();
    assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
    let names = held.names();
    assert!(names.contains(&day1), "{names:?}");
    assert!(names.contains(&format!("{day1}-shm")), "{names:?}");
    drop(blocker);
    let report = held.place().prune_files(0, today, &[]).unwrap();
    assert_eq!(report.deleted.len(), 1);
    assert!(!held.names().iter().any(|n| n.starts_with(&day1)));
}

/// 日付ファイルを外のファイルへのハードリンクに置き換えてあれば、開かずに断る（外は変わらない）。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_date_file_replaced_by_a_link_is_not_opened() {
    let held = held(Mode::Guarded);
    let outside = held.outside.join("victim.sqlite3");
    std::fs::write(&outside, b"outside").unwrap();
    std::fs::hard_link(&outside, held.data_path.join(day1_name())).unwrap();

    let err = TsWriter::open_in(
        held.place(),
        config(),
        clock_at(DAY1_START_MS),
        WriterOptions::default(),
    )
    .await
    .expect_err("a hard link must be refused");
    assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    let names = held.names();
    assert!(
        !names
            .iter()
            .any(|n| n.ends_with("-wal") || n.ends_with("-shm")),
        "nothing is opened next to the link: {names:?}"
    );

    // シンボリックリンク（作れる権利があるときだけ）: 一覧で reparse point は選ばないので、
    // 同じ日付の 1 番として新しく作ろうとし、リンクの名前は握れずに断る。
    std::fs::remove_file(held.data_path.join(day1_name())).unwrap();
    if std::os::windows::fs::symlink_file(&outside, held.data_path.join(day1_name())).is_ok() {
        let err = TsWriter::open_in(
            held.place(),
            config(),
            clock_at(DAY1_START_MS),
            WriterOptions::default(),
        )
        .await
        .expect_err("a symlink must be refused");
        assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    }
}

/// `expected` を渡すと `pin_sqlite_checked` で握る: 期待の形のフォルダの中で、継承のままの
/// ファイルなら開ける（Plain は確かめない）。形が違うフォルダでは開かずに断る。
///
/// 本番の `expected` は運用モードの形（利用者は「読み取りと実行」）で、テストは昇格せずに
/// 今の利用者で走るので書けない。ここでは同じ確かめを、今の利用者に「変更」の形
/// （`with_install_user`。safe-root の `modify_root` と同じ）で通す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checked_place_opens_files_that_inherit_the_folder_acl() {
    for mode in modes() {
        let expected = match mode {
            #[cfg(windows)]
            Mode::Guarded => {
                let sid = banto_safe_root::acl::current_user_sid().unwrap();
                let access = banto_safe_root::DirAccess::with_install_user(sid);
                // 継承のままのフォルダ（違う形）なら断る（フォルダの記述子の確かめ）。
                let held = held(mode);
                let err = TsWriter::open_in(
                    DataPlace::Managed {
                        dir: held.data.clone(),
                        expected: Some(access.clone()),
                    },
                    config(),
                    clock_at(DAY1_START_MS),
                    WriterOptions::default(),
                )
                .await
                .expect_err("the folder is not in the expected shape yet");
                assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
                assert!(held.names().is_empty(), "{:?}", held.names());
                access
            }
            _ => banto_safe_root::DirAccess::service_only(),
        };
        // 期待の形で作ったフォルダ（Plain は確かめないので形は問わない）。
        let held = held_with(mode, (mode == Mode::Guarded).then_some(&expected));
        let place = DataPlace::Managed {
            dir: held.data.clone(),
            expected: Some(expected),
        };
        let writer = open(place, clock_at(DAY1_START_MS)).await;
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();
    }
}

// --- 読み手（#623 PR7） ---------------------------------------------------

async fn count_rows(reader: &TsReader) -> usize {
    reader
        .read_range("g1", DAY1_START_MS, DAY1_START_MS + 10_000)
        .await
        .unwrap()
        .len()
}

/// 握った置き場の読み手（[`TsReader::open_in`]）: 書き手が握って開いている当日のファイルを
/// 重ねて握って読め、読んでいる間も書き手は書け、閉じた後も読める。無い名前は作らずに断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_reader_reads_the_writers_open_file_without_disturbing_it() {
    for mode in modes() {
        let held = held(mode);
        let place = held.place();
        let writer = open(place.clone(), clock_at(DAY1_START_MS)).await;
        for i in 0..3 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64)])
                .await
                .unwrap();
        }
        writer.flush().await.unwrap();

        // 書き手が握っている当日のファイルを、読み手も握って開ける。
        let reader = TsReader::open_in(&place, &day1_name()).await.unwrap();
        assert_eq!(count_rows(&reader).await, 3, "{mode:?}");
        // 読み手が開いている間も書き手は書ける。
        writer
            .append("g1", DAY1_START_MS + 3_000, &[Some(3.0)])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        assert_eq!(count_rows(&reader).await, 4, "{mode:?}");
        reader.close().await;

        // 閉じた後も書ける・読み手がもう一度開ける。
        writer
            .append("g1", DAY1_START_MS + 4_000, &[Some(4.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();
        let reader = TsReader::open_in(&place, &day1_name()).await.unwrap();
        assert_eq!(count_rows(&reader).await, 5, "{mode:?}");
        reader.close().await;
        // 書き手を開き直して足せる（読み手の握りは離れている）。
        let writer = open(place.clone(), clock_at(DAY1_START_MS + 5_000)).await;
        writer
            .append("g1", DAY1_START_MS + 5_000, &[Some(5.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();
        assert_eq!(
            tsquery_style_count(&held.data_path.join(day1_name())).await,
            6
        );

        // 無い名前は作らずに断る（付随も作らない）。
        let before = held.names();
        let err = TsReader::open_in(&place, &day2_name())
            .await
            .expect_err("a missing file is an error for a reader");
        assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
        assert_eq!(held.names(), before, "{mode:?}: nothing is created");
    }
}

/// Guarded: 読み手が握っている間は、その日付ファイルの名前を他者が変えられない。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_reader_pins_the_three_names_until_close() {
    let held = held(Mode::Guarded);
    let place = held.place();
    let writer = open(place.clone(), clock_at(DAY1_START_MS)).await;
    writer
        .append("g1", DAY1_START_MS, &[Some(1.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();

    let reader = TsReader::open_in(&place, &day1_name()).await.unwrap();
    for suffix in ["", "-wal", "-shm"] {
        let from = held.data_path.join(format!("{}{suffix}", day1_name()));
        let to = held.outside.join(format!("moved{suffix}"));
        assert!(
            std::fs::rename(&from, &to).is_err(),
            "{suffix}: a pinned name cannot be renamed"
        );
    }
    reader.close().await;
    let from = held.data_path.join(format!("{}-shm", day1_name()));
    std::fs::rename(&from, held.outside.join("moved-shm")).expect("released after close");
}

/// Guarded: `-shm`・`-wal`・本体が外のファイルへのハードリンクなら、読み手は開かずに断る
/// （外は変わらない）。Path の読み手は今までどおりパスで開く（ここでは確かめない）。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_reader_refuses_a_sidecar_hard_linked_outside() {
    for suffix in ["-shm", "-wal", ""] {
        let held = held(Mode::Guarded);
        let place = held.place();
        let writer = open(place.clone(), clock_at(DAY1_START_MS)).await;
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let name = format!("{}{suffix}", day1_name());
        let victim = held.outside.join("victim");
        std::fs::write(&victim, b"outside").unwrap();
        // 本体は外へ逃がしてから、外のファイルへのハードリンクを同じ名前で置く。
        std::fs::rename(held.data_path.join(&name), held.outside.join("original")).unwrap();
        std::fs::hard_link(&victim, held.data_path.join(&name)).unwrap();

        let err = TsReader::open_in(&place, &day1_name())
            .await
            .expect_err("a hard-linked name must be refused");
        assert!(matches!(err, TstoreError::Storage(_)), "{suffix}: {err:?}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"outside", "{suffix}");
    }
}

/// Guarded: 読み手が開いている日付は保持期間の削除で消せず `Err`（本体は残る）、閉じた後の
/// 削除で消える（モジュールの doc の「保持期間の削除との重なり」）。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_waits_for_a_held_reader_to_close() {
    let held = held(Mode::Guarded);
    let place = held.place();
    let writer = open(place.clone(), clock_at(DAY1_START_MS)).await;
    writer
        .append("g1", DAY1_START_MS, &[Some(1.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();
    let today = LocalDate::from_epoch_ms(DAY1_START_MS + 10 * DAY_MS, OFFSET_MS);

    let reader = TsReader::open_in(&place, &day1_name()).await.unwrap();
    let err = place
        .prune_files(1, today, &[])
        .expect_err("a file a reader holds cannot be removed");
    assert!(matches!(err, TstoreError::Storage(_)), "{err:?}");
    assert!(held.names().contains(&day1_name()), "{:?}", held.names());
    reader.close().await;

    let report = place.prune_files(1, today, &[]).unwrap();
    assert_eq!(report.deleted.len(), 1);
    assert!(held.names().is_empty(), "{:?}", held.names());
}

// --- #1304: 空のファイルの初期化と、使われているファイルを変えないこと -------------

fn wide_config(tags: usize) -> StoreConfig {
    StoreConfig {
        groups: vec![GroupConfig {
            key: "g1".to_string(),
            name: "Group 1".to_string(),
            period_ms: 1_000,
            tags: (0..tags)
                .map(|i| TagColumn {
                    key: format!("t{i}"),
                    name: format!("Tag t{i}"),
                    data_type: "f32".to_string(),
                    unit: None,
                    decimals: 1,
                })
                .collect(),
        }],
    }
}

/// `create_schema` が 3 つの表を作った後で失敗する設定（試験だけの差し込み）。
fn failing_config() -> StoreConfig {
    let mut config = wide_config(10);
    config.groups[0].key = crate::schema::TEST_FAIL_CREATE_KEY.to_string();
    config
}

/// 本体と `-wal` のバイト列、`-wal`・`-shm` の有無（`-shm` の中身は接続でも変わるので有無だけ）。
fn file_set_snapshot(dir: &Path, name: &str) -> (Vec<u8>, Option<Vec<u8>>, bool) {
    let body = std::fs::read(dir.join(name)).unwrap();
    let wal = std::fs::read(dir.join(format!("{name}-wal"))).ok();
    let shm = dir.join(format!("{name}-shm")).exists();
    (body, wal, shm)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_schema_does_not_touch_a_held_file_in_use() {
    for mode in modes() {
        let held = held(mode);
        let place = held.place();
        let writer = open(place.clone(), clock_at(DAY1_START_MS)).await;
        for i in 0..3 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64)])
                .await
                .unwrap();
        }
        writer.flush().await.unwrap();
        let before = file_set_snapshot(&held.data_path, &day1_name());

        // 書き手が開いたままのファイルを、別の口から握って作成を当てる（作成で失敗する
        // 設定でも、表があるので試みずに戻る）。
        let other = place.open_writable(&day1_name()).await.unwrap();
        let outcome = crate::schema::create_schema(
            &other.pool,
            &failing_config(),
            "other-hash",
            LocalDate::from_epoch_ms(DAY1_START_MS, OFFSET_MS),
            DAY1_START_MS,
        )
        .await
        .unwrap();
        assert_eq!(
            outcome,
            crate::schema::SchemaInit::AlreadyInitialized,
            "{mode:?}"
        );
        other.close().await;
        assert_eq!(
            file_set_snapshot(&held.data_path, &day1_name()),
            before,
            "{mode:?}: 本体・-wal・-shm は変わらない"
        );

        // 違う設定の書き手は次の連番へ進み、seq 1 には書かない。
        let next = TsWriter::open_in(
            place.clone(),
            wide_config(10),
            clock_at(DAY1_START_MS),
            WriterOptions::default(),
        )
        .await
        .unwrap();
        next.close().await.unwrap();
        assert_eq!(
            file_set_snapshot(&held.data_path, &day1_name()),
            before,
            "{mode:?}"
        );

        writer.close().await.unwrap();
        assert_eq!(
            tsquery_style_count(&held.data_path.join(day1_name())).await,
            3,
            "{mode:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_create_leaves_an_empty_held_file_the_next_open_initializes() {
    for mode in modes() {
        let held = held(mode);
        let err = TsWriter::open_in(
            held.place(),
            failing_config(),
            clock_at(DAY1_START_MS),
            WriterOptions::default(),
        )
        .await;
        assert!(err.is_err(), "{mode:?}: 作成の途中の失敗で open は失敗する");
        assert!(held.names().contains(&day1_name()), "{mode:?}");

        // 表の無いファイルは、次の open が同じ連番で作り直す。
        let writer = open(held.place(), clock_at(DAY1_START_MS)).await;
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();
        let seqs: Vec<u32> = held
            .place()
            .list_data_files()
            .unwrap()
            .iter()
            .map(|f| f.seq)
            .collect();
        assert_eq!(seqs, vec![1], "{mode:?}");
        assert_eq!(
            tsquery_style_count(&held.data_path.join(day1_name())).await,
            1,
            "{mode:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_file_with_other_tables_is_rejected_and_left_as_is() {
    for mode in modes() {
        let held = held(mode);
        // 置き場の握りで開いて作る（Guarded は PERSIST_WAL で `-wal`・`-shm` が残る、その形を
        // 前の状態にする）。
        let file = held.place().open_writable(&day1_name()).await.unwrap();
        sqlx::query("CREATE TABLE other (x INTEGER)")
            .execute(&file.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO other (x) VALUES (1), (2)")
            .execute(&file.pool)
            .await
            .unwrap();
        file.close().await;
        let before = file_set_snapshot(&held.data_path, &day1_name());

        let err = TsWriter::open_in(
            held.place(),
            config(),
            clock_at(DAY1_START_MS),
            WriterOptions::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, TstoreError::Uninitialized(_)), "{mode:?}");
        assert_eq!(
            file_set_snapshot(&held.data_path, &day1_name()),
            before,
            "{mode:?}: 他の表のあるファイルは変わらない"
        );
    }
}
