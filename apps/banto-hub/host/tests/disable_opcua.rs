//! `banto-hub disable-opcua`（#1017）を、ビルドした exe で確かめる。
//!
//! 子プロセスの env は一時の root と専用の profile に向け、実際のサービスの場所は見ない。
//! この試験のプロセスの env は書き換えない。

use std::path::Path;
use std::process::{Command, Output};

use banto_hub_core::profile_lock::{try_acquire_profile_lock, HubHostKind};
use banto_hub_core::profile_paths::resolve_profile_paths;

const PROFILE_ID: &str = "disable-opcua-test";

fn disable_opcua(root: &Path, extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_banto-hub"));
    command.arg("disable-opcua").args(extra);
    for key in ["BANTO_DB", "BANTO_HUB_DATA"] {
        command.env_remove(key);
    }
    command
        .env("BANTO_HUB_ROOT", root)
        .env("BANTO_HUB_PROFILE", PROFILE_ID)
        .output()
        .expect("run banto-hub")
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
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("root");
    let paths = resolve_profile_paths(&root, PROFILE_ID).expect("profile paths");

    // DB が無ければ、作らずに失敗する。
    let output = disable_opcua(&root, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("ありません"),
        "{}",
        stderr(&output)
    );
    assert!(!paths.db_path.exists(), "the command must not create a DB");

    std::fs::create_dir_all(paths.db_path.parent().unwrap()).expect("config dir");
    let pool = banto_hub_core::db::init_db(&paths.db_path)
        .await
        .expect("init_db");
    sqlx::query("INSERT INTO settings (key, value) VALUES ('opcua.enabled', 'true')")
        .execute(&pool)
        .await
        .expect("enable");
    pool.close().await;

    // Hub が排他を持つ間は、何も変えない。
    let lock = try_acquire_profile_lock(&paths, HubHostKind::Service).expect("lock");
    let output = disable_opcua(&root, &[]);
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

    let output = disable_opcua(&root, &["--force"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("true".to_owned(), 0)
    );

    let output = disable_opcua(&root, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("無効にしました"), "{stdout}");
    assert_eq!(
        enabled_and_audits(&paths.db_path).await,
        ("false".to_owned(), 1)
    );

    let output = disable_opcua(&root, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("もともと無効"), "{stdout}");
}
