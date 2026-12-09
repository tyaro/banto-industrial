//! 実行ファイル `banto-alarm-server` を子プロセスで動かす試験（起動して止まる本体の試験は
//! `banto-alarm-server-core` の `tests/startup.rs`。ここは起動の前に断る経路と
//! `create-admin` のサブコマンド）。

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
