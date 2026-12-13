//! 実行ファイル `banto-alarm-server` を子プロセスで動かす試験（起動して止まる本体の試験は
//! `banto-alarm-server-core` の `tests/startup.rs`。ここは起動の前に断る経路と
//! `join-identity`・`restore` のサブコマンド）。
//!
//! 一時のフォルダは保護された置き場ではないので、保護の確かめを試す試験の外は
//! `--allow-unprotected-place` を付ける（開発・試験の緩め方。P7a）。サービスの登録は試験でしない。

use std::process::{Command, Stdio};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_banto-alarm-server"))
}

const UNPROTECTED: &str = "--allow-unprotected-place";

/// `prepare-tls` はプロセスをまたぐ名前付き mutex（`Global\BantoAlarmServer.prepare-tls`）を
/// 取るので、それを起動する試験は直列にする（同時に走ると片方が「別の prepare-tls が実行中」で
/// 断られる）。`cargo test` の同じプロセスの中はこの Mutex で、nextest（試験ごとに別プロセス）は
/// `.config/nextest.toml` の test-group `alarm-prepare-tls` で直列にする。
static PREPARE_TLS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn hold_prepare_tls() -> std::sync::MutexGuard<'static, ()> {
    PREPARE_TLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
        .arg(UNPROTECTED)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ループバック"), "{stderr}");
    assert!(stderr.contains("警告"), "{stderr}");
    assert!(!data_dir.exists());
}

#[test]
fn an_unknown_argument_exits_with_2() {
    let output = exe().arg("bogus").output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    // サービスのサブコマンドは引数を取らない（登録まで進まない）。
    #[cfg(windows)]
    for command in ["install", "uninstall", "prepare-place", "run-service"] {
        let output = exe().args([command, "extra"]).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{command}");
    }
}

#[test]
fn an_unprotected_data_dir_is_refused_without_creating_anything() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let output = exe().arg("--data-dir").arg(&data_dir).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    if cfg!(windows) {
        assert!(stderr.contains("保護されていません"), "{stderr}");
        assert!(stderr.contains("prepare-place"), "{stderr}");
    }
    assert!(!data_dir.join("alarm-server.db").exists());
    // 相対パスは開く前に断る。
    let output = exe().args(["--data-dir", "data"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn allowing_an_unprotected_place_still_needs_a_data_dir() {
    let output = exe().arg(UNPROTECTED).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--data-dir"), "{stderr}");
}

#[test]
fn identity_probe_never_accepts_secrets_or_opens_a_profile() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["identity-probe"][..],
        &[
            "identity-probe",
            "--issuer",
            "https://hub:8723",
            "--issuer",
            "https://hub:8723",
        ],
        &[
            "identity-probe",
            "--issuer",
            "https://hub:8723",
            "--secret",
            "sensitive",
        ],
        &[
            "identity-probe",
            "--issuer",
            "https://hub:8723",
            "--data-dir",
            ".",
        ],
        &[
            "identity-probe",
            "--issuer",
            "https://hub:8723",
            "--config",
            "file",
        ],
        &[
            "join-identity",
            "--aud",
            "alarm:0123456789abcdef",
            "--username",
            "boss",
            "--issuer",
            "https://hub:8723",
        ],
    ] {
        let output = exe()
            .current_dir(dir.path())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("sensitive"));
    }
    let output = exe()
        .current_dir(dir.path())
        .args(["identity-probe", "--issuer", "http://hub:8723"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("https://"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn join_identity_refuses_an_unprotected_data_dir_before_reading_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let output = exe()
        .args([
            "join-identity",
            "--aud",
            "alarm:0123456789abcdef",
            "--username",
            "owner",
            "--data-dir",
        ])
        .arg(&data_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(!data_dir.join("alarm-server.db").exists());
}

#[test]
fn no_local_admin_or_unprotected_join_and_no_secret_on_the_command_line() {
    for args in [
        &["create-admin", "--username", "owner"][..],
        &[
            "join-identity",
            "--aud",
            "alarm:0123456789abcdef",
            "--username",
            "owner",
            UNPROTECTED,
        ],
        &[
            "join-identity",
            "--aud",
            "alarm:0123456789abcdef",
            "--username",
            "owner",
            "--secret",
            "sensitive",
        ],
        &["join-identity", "--username", "owner"],
    ] {
        let output = exe().args(args).stdin(Stdio::null()).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("sensitive"));
    }
}

// 発行元への接続もサービスの起動もせず、参加用の新規 DB を作る。
fn fresh_database(data_dir: &std::path::Path) {
    std::fs::create_dir_all(data_dir).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let pool = banto_alarm_server_core::store::open(data_dir)
            .await
            .unwrap();
        banto_alarm_server_core::store::history_id(&pool)
            .await
            .unwrap();
        pool.close().await;
    });
}

#[test]
fn restore_replaces_the_db_and_renews_the_history_id_each_time() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    fresh_database(&data_dir);
    // 止まっている警報サーバーの DB の写しをバックアップにする。
    let backup = dir.path().join("backup.db");
    std::fs::copy(data_dir.join("alarm-server.db"), &backup).unwrap();

    let restore = || {
        exe()
            .args(["restore", UNPROTECTED, "--from"])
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
        .args(["restore", UNPROTECTED, "--from"])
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

/// 一時の置き場（保護を外す開発・試験の形）に `prepare-tls` で作り、`tls-fingerprint` が同じ
/// 指紋を出す。`--replace` が無ければ上書きせず、`--replace` で新しい指紋になる。
#[test]
fn prepare_tls_then_tls_fingerprint_show_the_same_fingerprint() {
    let _serial = hold_prepare_tls();
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().to_path_buf();
    let fingerprint_of = |stdout: &str| -> String {
        stdout
            .lines()
            .find_map(|line| line.split("SHA-256 の指紋（DER）: ").nth(1))
            .unwrap_or_else(|| panic!("{stdout}"))
            .trim()
            .to_string()
    };
    let prepare = |extra: &[&str]| {
        exe()
            .args(["prepare-tls", "--dns", "alarm.test", "--ip", "192.168.11.5"])
            .args(extra)
            .arg("--data-dir")
            .arg(&place)
            .arg(UNPROTECTED)
            .output()
            .unwrap()
    };
    let output = prepare(&[]);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let made = fingerprint_of(&stdout);
    assert_eq!(made.len(), 32 * 3 - 1, "{made}");
    assert!(stdout.contains("DNS:alarm.test"), "{stdout}");
    assert!(stdout.contains("IP:192.168.11.5"), "{stdout}");
    assert!(stdout.contains(&made.replace(':', "")), "{stdout}");
    let key = std::fs::read_to_string(place.join("tls").join("alarm-server.key")).unwrap();
    assert!(!stdout.contains(key.trim()), "鍵の中身を出さない");

    let shown = exe()
        .args(["tls-fingerprint", "--data-dir"])
        .arg(&place)
        .arg(UNPROTECTED)
        .output()
        .unwrap();
    assert_eq!(shown.status.code(), Some(0));
    assert_eq!(
        fingerprint_of(&String::from_utf8_lossy(&shown.stdout)),
        made
    );

    // --replace が無ければ上書きしない。
    let again = prepare(&[]);
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains("--replace"));
    let shown = exe()
        .args(["tls-fingerprint", "--data-dir"])
        .arg(&place)
        .arg(UNPROTECTED)
        .output()
        .unwrap();
    assert_eq!(
        fingerprint_of(&String::from_utf8_lossy(&shown.stdout)),
        made
    );

    // --replace で置き換え、古い指紋と新しい指紋を出す。
    let replaced = prepare(&["--replace"]);
    let stdout = String::from_utf8_lossy(&replaced.stdout).to_string();
    assert_eq!(replaced.status.code(), Some(0), "{stdout}");
    assert!(stdout.contains(&format!("古い指紋: {made}")), "{stdout}");
    let new = fingerprint_of(&stdout);
    assert_ne!(new, made);
    assert!(stdout.contains("SCADA の固定"), "{stdout}");
}

#[test]
fn tls_commands_refuse_an_unprotected_place_and_wrong_arguments() {
    let _serial = hold_prepare_tls();
    let dir = tempfile::tempdir().unwrap();
    for command in ["prepare-tls", "tls-fingerprint"] {
        let output = exe()
            .args([command, "--data-dir"])
            .arg(dir.path())
            .args(if command == "prepare-tls" {
                &["--dns", "a"][..]
            } else {
                &[][..]
            })
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{command}");
    }
    assert!(!dir.path().join("tls").exists());
    let output = exe().args(["prepare-tls", "--ip", "pc"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let output = exe()
        .args(["tls-fingerprint", "--replace"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    // 鍵が無ければ prepare-tls を案内する。
    let output = exe()
        .args(["tls-fingerprint", "--data-dir"])
        .arg(dir.path())
        .arg(UNPROTECTED)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("prepare-tls"));
}

/// インストーラ用の `prepare-tls --if-missing`: 無ければ作り、揃っていれば何も変えず同じ指紋で 0、
/// `--replace` と同時は 2、片方だけなら作らずに 1。
#[test]
fn tls_prepare_if_missing_creates_once_and_keeps_an_existing_identity() {
    let _serial = hold_prepare_tls();
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().to_path_buf();
    let run = |extra: &[&str]| {
        exe()
            .args(["prepare-tls", "--dns", "alarm.test"])
            .args(extra)
            .arg("--data-dir")
            .arg(&place)
            .arg(UNPROTECTED)
            .output()
            .unwrap()
    };
    let fingerprint_of = |stdout: &str| -> String {
        stdout
            .lines()
            .find_map(|line| line.split("SHA-256 の指紋（DER）: ").nth(1))
            .unwrap_or_else(|| panic!("{stdout}"))
            .trim()
            .to_string()
    };
    // 同時指定は 2。何も作らない。
    let both = run(&["--if-missing", "--replace"]);
    assert_eq!(both.status.code(), Some(2));
    assert!(!place.join("tls").exists());
    // 無ければ作る。
    let made = run(&["--if-missing"]);
    let stdout = String::from_utf8_lossy(&made.stdout).to_string();
    assert_eq!(made.status.code(), Some(0), "{stdout}");
    let first = fingerprint_of(&stdout);
    // あれば同じ指紋で 0（SAN を足さなくても通る）。
    let kept = exe()
        .args(["prepare-tls", "--if-missing", "--data-dir"])
        .arg(&place)
        .arg(UNPROTECTED)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&kept.stdout).to_string();
    assert_eq!(kept.status.code(), Some(0), "{stdout}");
    assert_eq!(fingerprint_of(&stdout), first);
    assert!(stdout.contains("何も変えていません"), "{stdout}");
    // 片方だけなら作らずに断る。
    std::fs::remove_file(place.join("tls").join("alarm-server.crt")).unwrap();
    let broken = run(&["--if-missing"]);
    assert_eq!(broken.status.code(), Some(1));
    assert!(!place.join("tls").join("alarm-server.crt").exists());
}

#[test]
fn check_reports_the_migration_plan_and_backup_makes_a_copy_that_restore_takes() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let run = |command: &str, extra: &[&std::ffi::OsStr]| {
        exe()
            .arg(command)
            .args(extra)
            .arg(UNPROTECTED)
            .arg("--data-dir")
            .arg(&data_dir)
            .output()
            .unwrap()
    };
    let text = |output: &std::process::Output| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    // DB がまだ無い: 起動できる・控えは要らない。
    let fresh = run("check", &[]);
    assert_eq!(fresh.status.code(), Some(0), "{}", text(&fresh));
    assert!(
        text(&fresh).contains("db-migration=new-db"),
        "{}",
        text(&fresh)
    );
    let none = run("backup", &[]);
    assert_eq!(none.status.code(), Some(0), "{}", text(&none));
    assert!(text(&none).contains("backup-file=none"));

    // この版で作った DB: 当てる migration は無い。
    fresh_database(&data_dir);
    let current = run("check", &[]);
    assert_eq!(current.status.code(), Some(0), "{}", text(&current));
    assert!(
        text(&current).contains("db-migration=none"),
        "{}",
        text(&current)
    );

    // 控えを作り、その控えを restore で戻せる。
    let made = run("backup", &[]);
    assert_eq!(made.status.code(), Some(0), "{}", text(&made));
    let stdout = String::from_utf8_lossy(&made.stdout).into_owned();
    let file = stdout
        .lines()
        .find_map(|line| line.split("backup-file=").nth(1))
        .map(|path| std::path::PathBuf::from(path.trim()))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(file.is_file(), "{file:?}");
    assert!(file.starts_with(data_dir.join("backups")), "{file:?}");
    let restored = run(
        "restore",
        &[std::ffi::OsStr::new("--from"), file.as_os_str()],
    );
    assert_eq!(restored.status.code(), Some(0), "{}", text(&restored));

    // tls_listen があるのに身元が無ければ、起動できない（1）。何も作らない。
    let config = dir.path().join("banto-alarm-server.toml");
    std::fs::write(&config, "tls_listen = \"127.0.0.1:0\"\n").unwrap();
    let no_identity = exe()
        .args(["check", UNPROTECTED, "--data-dir"])
        .arg(&data_dir)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert_eq!(no_identity.status.code(), Some(1), "{}", text(&no_identity));
    assert!(
        text(&no_identity).contains("check: NG"),
        "{}",
        text(&no_identity)
    );
    assert!(!data_dir.join("tls").exists());

    // 引数の誤り・保護されていない置き場は 2。
    assert_eq!(
        run("check", &[std::ffi::OsStr::new("run")]).status.code(),
        Some(2)
    );
    let unprotected = exe()
        .arg("check")
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .unwrap();
    assert_eq!(unprotected.status.code(), Some(2), "{}", text(&unprotected));
}

#[test]
fn check_after_stop_tells_how_to_roll_back_and_set_aside_db_moves_the_db() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let run = |args: &[&str]| {
        exe()
            .args(args)
            .arg(UNPROTECTED)
            .arg("--data-dir")
            .arg(&data_dir)
            .output()
            .unwrap()
    };
    let text = |output: &std::process::Output| {
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    let line = |output: &std::process::Output, key: &str| {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.split(&format!("{key}=")).nth(1).map(str::to_owned))
            .unwrap_or_else(|| panic!("{key} が無い: {}", text(output)))
            .trim()
            .to_owned()
    };

    // DB が無い: db-state=new-db。退避する物も無い。止めた直後と同じなら exe だけ。
    let fresh = run(&["check"]);
    assert_eq!(fresh.status.code(), Some(0), "{}", text(&fresh));
    assert_eq!(line(&fresh, "db-state"), "new-db");
    let nothing = run(&["set-aside-db"]);
    assert_eq!(nothing.status.code(), Some(0), "{}", text(&nothing));
    assert_eq!(line(&nothing, "set-aside-dir"), "none");
    assert!(!data_dir.join("backups").exists());
    let untouched = run(&["check", "--after-stop", "new-db"]);
    assert_eq!(line(&untouched, "rollback"), "exe-only");
    assert_eq!(line(&untouched, "rollback-determined"), "yes");

    // 新しい exe が起動して DB を作った状態。
    fresh_database(&data_dir);
    let created = run(&["check", "--after-stop", "new-db"]);
    assert_eq!(created.status.code(), Some(0), "{}", text(&created));
    assert_eq!(line(&created, "db-state"), "none");
    assert_eq!(line(&created, "rollback"), "set-aside");
    assert_eq!(line(&created, "rollback-determined"), "yes");
    // 元の DB に当てた（apply → none）なら控えから戻す。この版が当てない DB なら exe だけ。
    let applied = run(&["check", "--after-stop", "apply:1"]);
    assert_eq!(line(&applied, "rollback"), "restore");
    let same = run(&["check", "--after-stop", "none"]);
    assert_eq!(line(&same, "rollback"), "exe-only");

    // 動いている間（排他を持つ）は退避を断り、何も移さない。
    let held = banto_alarm_server_core::lock::acquire(
        &data_dir,
        banto_alarm_server_core::lock::HOST_KIND_CONSOLE,
    )
    .unwrap();
    let refused = run(&["set-aside-db"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused));
    assert!(data_dir.join("alarm-server.db").is_file());
    drop(held);

    // 止まっていれば backups\set-aside-<時刻>\ へ移し、次の check は新しい DB として扱う。
    let moved = run(&["set-aside-db"]);
    assert_eq!(moved.status.code(), Some(0), "{}", text(&moved));
    let target = std::path::PathBuf::from(line(&moved, "set-aside-dir"));
    assert!(target.starts_with(data_dir.join("backups")), "{target:?}");
    assert!(target.join("alarm-server.db").is_file(), "{target:?}");
    assert!(!data_dir.join("alarm-server.db").exists());
    assert_eq!(line(&run(&["check"]), "db-state"), "new-db");

    // --after-stop の誤りは 2。設定で判定まで行けないときも安全側の戻し方を出す。
    for bad in [
        &["check", "--after-stop"][..],
        &["check", "--after-stop", "apply:"],
    ] {
        assert_eq!(run(bad).status.code(), Some(2), "{bad:?}");
    }
    let config = dir.path().join("broken.toml");
    std::fs::write(&config, "this is not toml = [\n").unwrap();
    let broken = exe()
        .args(["check", "--after-stop", "new-db", UNPROTECTED, "--data-dir"])
        .arg(&data_dir)
        .arg("--config")
        .arg(&config)
        .output()
        .unwrap();
    assert_eq!(broken.status.code(), Some(2), "{}", text(&broken));
    assert_eq!(line(&broken, "rollback"), "set-aside");
    assert_eq!(line(&broken, "rollback-determined"), "no");
}
