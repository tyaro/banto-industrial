//! `banto-hub disable-opcua`（#1017）を、ビルドした exe で確かめる。
//!
//! 子プロセスの env は一時の root と専用の profile に向け、実際のサービスの場所は見ない。
//! この試験のプロセスの env は書き換えない。Windows の排他は PC で 1 つの名前（profile の id）
//! なので、並んで走る試験ごとに id を分ける。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use banto_hub_core::profile_lock::{try_acquire_profile_lock, HubHostKind};
use banto_hub_core::profile_paths::resolve_profile_paths;

fn command(root: &Path, profile_id: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_banto-hub"));
    command.arg("disable-opcua");
    for key in ["BANTO_DB", "BANTO_HUB_DATA"] {
        command.env_remove(key);
    }
    command
        .env("BANTO_HUB_ROOT", root)
        .env("BANTO_HUB_PROFILE", profile_id);
    command
}

fn disable_opcua(root: &Path, profile_id: &str, extra: &[&str]) -> Output {
    command(root, profile_id)
        .args(extra)
        .output()
        .expect("run banto-hub")
}

/// `BANTO_DB` で DB を指して実行する。
fn disable_opcua_at(root: &Path, profile_id: &str, db: &Path) -> Output {
    command(root, profile_id)
        .env("BANTO_DB", db)
        .output()
        .expect("run banto-hub")
}

/// 書く前に断ったこと。
fn assert_refused(output: &Output, reason: &str) {
    let stderr = stderr(output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(reason), "{stderr}");
    assert!(
        stderr.contains("設定 DB の中身は変更していません"),
        "{stderr}"
    );
    assert!(!stderr.contains("移行は済んで"), "{stderr}");
}

fn assert_disabled(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("無効にしました"), "{stdout}");
}

/// フォルダの直下のファイルの名前と中身。
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("read_dir")
        .map(|entry| entry.expect("entry"))
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).expect("read"),
            )
        })
        .collect()
}

/// OPC UA が有効な、今の版の Hub の DB。
async fn create_enabled_db(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).expect("config dir");
    let pool = banto_hub_core::db::init_db(path).await.expect("init_db");
    enable(&pool).await;
    pool.close().await;
}

async fn enable(pool: &sqlx::SqlitePool) {
    sqlx::query("INSERT INTO settings (key, value) VALUES ('opcua.enabled', 'true')")
        .execute(pool)
        .await
        .expect("enable");
}

/// WAL 形式で、変更を `-wal` に残したまま（checkpoint しない）の接続。
async fn open_wal(path: &Path) -> sqlx::SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .pragma("wal_autocheckpoint", "0"),
        )
        .await
        .expect("open in WAL mode")
}

/// Hub の migration を `before` 番の手前まで当てる。
async fn migrate_before(pool: &sqlx::SqlitePool, before: i64) {
    let set = tempfile::tempdir().expect("tempdir");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/migrations-sqlite");
    for entry in std::fs::read_dir(source).expect("migrations") {
        let entry = entry.expect("entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let number = name
            .split_once('_')
            .and_then(|(n, _)| n.parse::<i64>().ok());
        if name.ends_with(".sql") && number.is_some_and(|number| number < before) {
            std::fs::copy(entry.path(), set.path().join(&name)).expect("copy");
        }
    }
    let mut migrator = sqlx::migrate::Migrator::new(set.path())
        .await
        .expect("migrator");
    migrator.dangerous_set_table_name(banto_hub_core::db::MIGRATIONS_TABLE);
    migrator.run(pool).await.expect("migrate");
}

/// 開いたままの DB の本体と `-wal` だけを写す（動いている間に取った控えの形）。
fn copy_with_wal(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.parent().unwrap()).expect("dir");
    std::fs::copy(from, to).expect("copy the DB");
    let wal = |path: &Path| PathBuf::from(format!("{}-wal", path.display()));
    let copied = std::fs::copy(wal(from), wal(to)).expect("copy the WAL");
    assert!(copied > 0, "the WAL must hold changes");
}

/// 監査の行を足せなくして、無効にする書込みを失敗させる。
async fn refuse_audits(path: &Path) {
    let pool = open_db(path).await;
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE INSERT ON audit_log \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");
    pool.close().await;
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

async fn open_db(path: &Path) -> sqlx::SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(path))
        .await
        .expect("open the profile DB")
}

async fn enabled_and_audits(path: &Path) -> (String, i64) {
    let pool = open_db(path).await;
    let enabled = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'opcua.enabled'")
        .fetch_one(&pool)
        .await
        .expect("opcua.enabled");
    let audits =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE resource = 'opcua_settings'")
            .fetch_one(&pool)
            .await
            .expect("audit_log");
    pool.close().await;
    (enabled, audits)
}

#[tokio::test]
async fn disable_opcua_rewrites_only_an_existing_db_of_a_stopped_hub() {
    const PROFILE_ID: &str = "disable-opcua-test";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let paths = resolve_profile_paths(&root, PROFILE_ID).expect("profile paths");

    // DB が無ければ、作らずに失敗する。
    let output = disable_opcua(&root, PROFILE_ID, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("ありません"),
        "{}",
        stderr(&output)
    );
    assert!(!paths.db_path.exists(), "the command must not create a DB");

    create_enabled_db(&paths.db_path).await;

    // Hub が排他を持つ間は、何も変えない。
    let lock = try_acquire_profile_lock(&paths, HubHostKind::Service).expect("lock");
    let output = disable_opcua(&root, PROFILE_ID, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("止めてから"),
        "{}",
        stderr(&output)
    );
    drop(lock);
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("true".to_owned(), 0)
    );

    let output = disable_opcua(&root, PROFILE_ID, &["--force"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("true".to_owned(), 0)
    );

    let output = disable_opcua(&root, PROFILE_ID, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("無効にしました"), "{stdout}");
    assert!(stdout.contains(PROFILE_ID), "{stdout}");
    assert!(!stderr(&output).contains("警告"), "{}", stderr(&output));
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("false".to_owned(), 1)
    );

    let output = disable_opcua(&root, PROFILE_ID, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("もともと無効"), "{stdout}");
}

/// 排他は選んでいる profile のものなので、別の profile の DB には、その Hub が動いていても
/// 書けてしまう。
#[tokio::test]
async fn a_db_of_another_profile_is_refused() {
    const PROFILE_ID: &str = "disable-opcua-other";
    const RUNNING: &str = "disable-opcua-running";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let running = resolve_profile_paths(&root, RUNNING).expect("profile paths");
    create_enabled_db(&running.db_path).await;
    let _lock = try_acquire_profile_lock(&running, HubHostKind::Service).expect("lock");
    let config = running.db_path.parent().unwrap();
    let before = files(config);

    let other_root = dir.path().join("other-root");
    let respelled = config.join("..").join("config").join("banto-hub.sqlite3");
    for (root, profile_id, db) in [
        (&root, PROFILE_ID, &running.db_path),
        (&root, PROFILE_ID, &respelled),
        // root の誤り。profile の名前は同じ。
        (&other_root, RUNNING, &running.db_path),
    ] {
        assert_refused(&disable_opcua_at(root, profile_id, db), "別の profile");
        assert_eq!(files(config), before);
    }
    assert!(!root.join("profiles").join(PROFILE_ID).exists());
    assert!(!other_root.exists());
}

/// 警告は書く前に出すので、書くのに失敗したときも出る。書く前に断ったときは出さない。
#[tokio::test]
async fn a_db_outside_the_layout_is_warned_about_even_when_the_write_fails() {
    const PROFILE_ID: &str = "disable-opcua-outside-failure";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let db = dir.path().join("elsewhere").join("hub.sqlite3");
    create_enabled_db(&db).await;
    refuse_audits(&db).await;

    let output = disable_opcua_at(&root, PROFILE_ID, &db);
    let printed = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{printed}");
    let warned = printed.find("警告").expect("warning");
    let failed = printed.find("無効にできませんでした").expect("failure");
    assert!(warned < failed, "{printed}");
    assert_eq!(enabled_and_audits(&db).await, ("true".to_owned(), 0));

    std::fs::write(&db, b"not a database").expect("overwrite");
    let output = disable_opcua_at(&root, PROFILE_ID, &db);
    assert_refused(&output, "読めません");
    assert!(!stderr(&output).contains("警告"), "{}", stderr(&output));
}

#[tokio::test]
async fn a_db_outside_the_layout_is_accepted_with_a_warning() {
    const PROFILE_ID: &str = "disable-opcua-outside";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let db = dir.path().join("elsewhere").join("hub.sqlite3");
    create_enabled_db(&db).await;

    let output = disable_opcua_at(&root, PROFILE_ID, &db);
    assert_disabled(&output);
    assert!(stderr(&output).contains("警告"), "{}", stderr(&output));
    assert_eq!(enabled_and_audits(&db).await, ("false".to_owned(), 1));

    // 選んでいる profile の DB なら、綴りが違っても警告しない。
    let paths = resolve_profile_paths(&root, PROFILE_ID).expect("profile paths");
    create_enabled_db(&paths.db_path).await;
    let respelled = paths
        .db_path
        .parent()
        .unwrap()
        .join("..")
        .join("config")
        .join("banto-hub.sqlite3");
    let output = disable_opcua_at(&root, PROFILE_ID, &respelled);
    assert_disabled(&output);
    assert!(!stderr(&output).contains("警告"), "{}", stderr(&output));
}

#[tokio::test]
async fn a_file_that_is_not_a_hub_db_is_refused_untouched() {
    const PROFILE_ID: &str = "disable-opcua-not-hub";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let paths = resolve_profile_paths(&root, PROFILE_ID).expect("profile paths");
    let config = paths.db_path.parent().unwrap();

    std::fs::create_dir_all(&paths.db_path).expect("a folder in place of the DB");
    assert_refused(
        &disable_opcua(&root, PROFILE_ID, &[]),
        "ファイルではありません",
    );
    assert_eq!(std::fs::read_dir(&paths.db_path).unwrap().count(), 0);
    std::fs::remove_dir(&paths.db_path).expect("remove");

    // 別用途の SQLite。WAL 形式は、読むだけでも `-wal`・`-shm` ができうる。
    let foreign = dir.path().join("foreign.sqlite3");
    let pool = open_wal(&foreign).await;
    sqlx::query("CREATE TABLE notes (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .expect("create");
    let with_wal = dir.path().join("with-wal").join("foreign.sqlite3");
    copy_with_wal(&foreign, &with_wal);
    pool.close().await;
    let wal_mode = std::fs::read(&foreign).expect("read");
    assert_eq!(wal_mode[18], 2, "the header must say WAL");
    let mut rollback_mode = wal_mode.clone();
    rollback_mode[18..20].fill(1);

    for (content, reason) in [
        (Vec::new(), "Hub の設定 DB ではありません"),
        (wal_mode, "Hub の設定 DB ではありません"),
        (rollback_mode, "Hub の設定 DB ではありません"),
        (
            b"not a database\n".repeat(100),
            "Hub の設定 DB として読めません",
        ),
    ] {
        std::fs::write(&paths.db_path, content).expect("write");
        let before = files(config);
        assert_refused(&disable_opcua(&root, PROFILE_ID, &[]), reason);
        assert_eq!(files(config), before);
    }

    // 未反映の変更が残っていても、反映しない。
    let folder = with_wal.parent().unwrap();
    let before = files(folder);
    assert_refused(
        &disable_opcua_at(&root, PROFILE_ID, &with_wal),
        "Hub の設定 DB ではありません",
    );
    let after = files(folder);
    for (name, content) in before {
        assert_eq!(after.get(&name), Some(&content), "{name}");
    }
}

#[tokio::test]
async fn an_older_hub_db_and_changes_left_in_the_wal_are_accepted() {
    const PROFILE_ID: &str = "disable-opcua-older";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let paths = resolve_profile_paths(&root, PROFILE_ID).expect("profile paths");

    // Hub の表も設定も `-wal` にしか無い。
    let live = dir.path().join("live.sqlite3");
    let pool = open_wal(&live).await;
    migrate_before(&pool, 107).await;
    enable(&pool).await;
    copy_with_wal(&live, &paths.db_path);
    pool.close().await;
    assert_disabled(&disable_opcua(&root, PROFILE_ID, &[]));
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("false".to_owned(), 1)
    );

    // `-wal` の無い旧版の DB（閉じるときに反映済み）。
    std::fs::copy(&live, &paths.db_path).expect("copy");
    assert_disabled(&disable_opcua(&root, PROFILE_ID, &[]));
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("false".to_owned(), 1)
    );
}

/// DB を書ける形で開いた後の失敗では、移行が済んでいることがあると伝える。
#[tokio::test]
async fn a_failure_after_opening_says_the_migration_may_be_done() {
    const PROFILE_ID: &str = "disable-opcua-failure";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let paths = resolve_profile_paths(&root, PROFILE_ID).expect("profile paths");
    create_enabled_db(&paths.db_path).await;
    refuse_audits(&paths.db_path).await;

    let output = disable_opcua(&root, PROFILE_ID, &[]);
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("移行は済んで"), "{stderr}");
    assert!(
        !stderr.contains("設定 DB の中身は変更していません"),
        "{stderr}"
    );
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("true".to_owned(), 0)
    );
}
