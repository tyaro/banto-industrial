//! 実行ファイル `banto-alarm-server` を子プロセスで動かす試験（起動して止まる本体の試験は
//! `banto-alarm-server-core` の `tests/startup.rs`。ここは起動の前に断る経路と
//! `create-admin`・`restore` のサブコマンド）。

use std::io::Write;
use std::process::{Command, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_banto-alarm-server"))
}

#[test]
fn a_non_loopback_listen_in_the_config_is_refused_by_the_exe() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let config = dir.path().join("banto-alarm-server.toml");
    std::fs::write(&config, "listen = \"0.0.0.0:0\"\n").unwrap();
    let output = exe()
        .arg("--config")
        .arg(&config)
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ループバック"), "{stderr}");
    assert!(!data_dir.exists());
}

#[test]
fn an_unknown_argument_exits_with_2() {
    let output = exe().arg("install").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_missing_data_dir_exits_with_1() {
    let output = exe().output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--data-dir"), "{stderr}");
}

#[test]
fn create_admin_reads_the_password_from_stdin_and_creates_the_admin() {
    let dir = tempfile::tempdir().unwrap();
    let create = |username: &str| {
        let mut child = exe()
            .args(["create-admin", "--username", username, "--data-dir"])
            .arg(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"owner-password-1\r\n")
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let output = create("owner");
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("owner"));
    // 同じ名前は断る（1、何も変えない）。
    let again = create("owner");
    assert_eq!(again.status.code(), Some(1));
}

#[test]
fn create_admin_without_a_username_exits_with_2() {
    let output = exe()
        .args(["create-admin", "--data-dir", "d"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn restore_replaces_the_db_and_renews_the_history_id_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let mut child = exe()
        .args(["create-admin", "--username", "owner", "--data-dir"])
        .arg(&data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"owner-password-1\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    // 止まっている警報サーバーの DB の写しをバックアップにする。
    let backup = dir.path().join("backup.db");
    std::fs::copy(data_dir.join("alarm-server.db"), &backup).unwrap();

    let restore = || {
        exe()
            .args(["restore", "--from"])
            .arg(&backup)
            .arg("--data-dir")
            .arg(&data_dir)
            .output()
            .unwrap()
    };
    let first = restore();
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first = String::from_utf8_lossy(&first.stdout).into_owned();
    assert!(first.contains("履歴の id"), "{first}");
    // 同じバックアップを戻し直しても、履歴の id は毎回新しい。
    let second = restore();
    assert_eq!(second.status.code(), Some(0));
    let second = String::from_utf8_lossy(&second.stdout).into_owned();
    assert_ne!(first.lines().next(), second.lines().next());

    // 無いファイルは 1（何も変えない）。
    let missing = exe()
        .args(["restore", "--from"])
        .arg(dir.path().join("none.db"))
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn restore_without_from_exits_with_2() {
    let output = exe().args(["restore", "--data-dir", "d"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}
