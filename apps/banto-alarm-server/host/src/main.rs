//! `banto-alarm-server.exe` の入口（警報サーバー、docs/alarm-server/alarm-server-design.md
//! §3.1・§10 の P2・P7a）。中身は `banto_alarm_server_core` にある（統合の試験がプロセス内で同じ
//! 起動の手順を回せるようにするため。Hub の `host`・sink の `main.rs` と同じ分け方）。
//!
//! ## 使い方
//!
//! ```text
//! banto-alarm-server [run] [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server create-admin --username <名前> [--display-name <表示名>]
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server restore --from <バックアップのファイル>
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server install | uninstall | prepare-place      （Windows・管理者）
//! banto-alarm-server run-service                              （SCM だけが呼ぶ）
//! ```
//!
//! - 引数なし / `run`: コンソールで動かす（Ctrl-C で止まる）。画面は無い（設計 U4）。
//! - **置き場**（P7a、`banto_alarm_server_core::place`）: 引数が無ければ既定の置き場
//!   `%ProgramData%\BantoAlarmServer\`（設定ファイルとデータ）を使い、SYSTEM と Administrators
//!   だけが開ける置き場でなければ起動しない（管理者の PowerShell で実行する）。`--data-dir`・
//!   `--config`（絶対パス）で指した場所にも同じ確かめをかける。開発・試験で普通のフォルダを使う
//!   ときだけ `--allow-unprotected-place` で確かめを外す（警告を 1 行出す。サービスは外せない）。
//!   `create-admin`・`restore` も同じ（同じ DB を開くため）。確かめたフォルダは DB を使い終える
//!   まで握り、開く直前に同じ場所かを確かめ直す（`place::PlaceGuard`。名前の差し替えを防ぐ）。
//! - `create-admin`: 最初の管理者を作る（P4a、`banto_alarm_server_core::first_admin`。Hub・
//!   ChronoGazer と同じ形）。標準入力が端末なら**入力を表示せず 2 回**尋ねる（P7a。一致して空で
//!   なければ使う）。パイプ・ファイルからは 1 行目（UTF-8、先頭の BOM と末尾の改行 1 つは
//!   取り除き、ほかの空白はパスワードの一部）。`password_input` を参照。警報サーバーを止めてから
//!   実行する（データのフォルダの排他で確かめる）。
//! - `restore`: DB をバックアップのファイルから戻し、**履歴の id を新しくする**（P4c-2、
//!   `banto_alarm_server_core::restore`）。古い順の追いつきの取り手は `history_changed` を
//!   受けて新しい履歴として取り込み直す。警報サーバーを止めてから実行する（排他で確かめる）。
//!   サポートする復元はこれだけで、DB のファイルを手でコピーして戻すのはサポートしない。
//! - `install` / `uninstall` / `run-service` / `prepare-place`（Windows だけ）: `service` を参照。
//! - 設定の読み方は `banto_alarm_server_core::config` のモジュール doc。
//!
//! 終了コード: 0 = 正常に止まった、1 = 起動・実行の失敗、2 = 引数の誤り。
//!
//! `#[tokio::main]` を使わず素の `main` にしているのは Hub・sink と同じ理由（サービスでは SCM の
//! 呼ぶ `service_main` の中で別にランタイムを作るため）。

mod password_input;
#[cfg(windows)]
mod service;

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;

use banto_alarm_server_core::config::CliArgs;
use banto_alarm_server_core::first_admin::{self, NewAdmin};
use banto_alarm_server_core::place::{self, PlaceGuard, Protection, ALLOW_UNPROTECTED_ARG};
use banto_alarm_server_core::restore;
use banto_alarm_server_core::{run, Config};

fn main() {
    let mut raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    let first = raw.first().and_then(|arg| arg.to_str()).map(str::to_owned);
    match first.as_deref() {
        Some("create-admin") => {
            raw.remove(0);
            std::process::exit(create_admin(raw));
        }
        Some("restore") => {
            raw.remove(0);
            std::process::exit(restore(raw));
        }
        #[cfg(windows)]
        Some(
            command @ (service::INSTALL_ARG
            | service::UNINSTALL_ARG
            | service::RUN_SERVICE_ARG
            | service::PREPARE_PLACE_ARG),
        ) => {
            if raw.len() > 1 {
                eprintln!("banto-alarm-server: {command} は引数を取りません");
                print_usage();
                std::process::exit(2);
            }
            std::process::exit(match command {
                service::INSTALL_ARG => service::install(),
                service::UNINSTALL_ARG => service::uninstall(),
                service::RUN_SERVICE_ARG => service::run_service_dispatcher(),
                _ => service::prepare_place_command(),
            });
        }
        _ => {}
    }
    let (args, protection) = match parse_args(raw) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            std::process::exit(2);
        }
    };
    // 確かめた置き場は止まるまで握る（`place` のモジュール doc「使い終えるまで握る」）。
    let (config, _place_guard) = match load_config(&args, protection) {
        Some(loaded) => loaded,
        None => std::process::exit(1),
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            std::process::exit(1);
        }
    };
    let result = runtime.block_on(run(config, async {
        // Ctrl-C を待てないのは異常なので、そのときはすぐ止める側に倒す（sink と同じ）。
        if tokio::signal::ctrl_c().await.is_err() {
            eprintln!("banto-alarm-server: Ctrl-C の待受に失敗しました");
        }
    }));
    if let Err(err) = result {
        eprintln!("banto-alarm-server: {err}");
        std::process::exit(1);
    }
}

/// 置き場の保護に従って設定を読み、データのフォルダを開く直前の確かめ直しまでする（失敗なら
/// 理由の行を出して `None`）。保護を外したときは警告を 1 行出す。返す握りは DB を使い終えるまで
/// 持つ（`place::PlaceGuard`）。
fn load_config(cli: &CliArgs, protection: Protection) -> Option<(Config, PlaceGuard)> {
    if protection == Protection::Skipped {
        eprintln!(
            "banto-alarm-server: 警告: {ALLOW_UNPROTECTED_ARG} により置き場の保護を確かめていません\
             （開発・試験だけ。運用では使いません）"
        );
    }
    match place::load(cli, protection) {
        Ok((config, guard)) => confirm_place(&guard).then_some((config, guard)),
        Err(err) => {
            for line in err.lines() {
                eprintln!("banto-alarm-server: {line}");
            }
            None
        }
    }
}

/// データのフォルダ（排他のファイルと DB）を開く直前に、握ったフォルダが確かめたときの場所の
/// ままかを確かめ直す（失敗なら理由の行を出して `false`）。
fn confirm_place(guard: &PlaceGuard) -> bool {
    match guard.confirm_data_dir() {
        Ok(()) => true,
        Err(err) => {
            for line in err.lines() {
                eprintln!("banto-alarm-server: {line}");
            }
            false
        }
    }
}

/// `create-admin` の引数（パスワードは引数に入れない。プロセスの一覧と履歴に残るため）。
#[derive(Debug, Default, PartialEq, Eq)]
struct CreateAdminArgs {
    username: String,
    display_name: Option<String>,
    cli: CliArgs,
    allow_unprotected: bool,
}

fn parse_create_admin_args(
    args: impl IntoIterator<Item = OsString>,
) -> Result<CreateAdminArgs, String> {
    let mut parsed = CreateAdminArgs::default();
    let mut username = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some(name @ ("--username" | "--display-name")) => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| format!("{name} の後に値を書きます"))?;
                let slot = if name == "--username" {
                    &mut username
                } else {
                    &mut parsed.display_name
                };
                if slot.replace(value).is_some() {
                    return Err(format!("{name} が 2 度あります"));
                }
            }
            Some("--data-dir") => {
                let value = args.next().ok_or("--data-dir の後にフォルダを書きます")?;
                set_once(&mut parsed.cli.data_dir, value, "--data-dir")?;
            }
            Some("--config") => {
                let value = args.next().ok_or("--config の後にファイルを書きます")?;
                set_once(&mut parsed.cli.config, value, "--config")?;
            }
            Some(ALLOW_UNPROTECTED_ARG) => set_flag(&mut parsed.allow_unprotected)?,
            _ => return Err(format!("不明な引数です: '{}'", arg.to_string_lossy())),
        }
    }
    parsed.username = username.ok_or("--username が必要です")?;
    Ok(parsed)
}

/// 新しい管理者のパスワードを読む（モジュール doc の `create-admin`）。
fn read_new_password() -> Result<String, String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return password_input::read_password_line(&mut stdin.lock());
    }
    let (first, second) = password_input::read_password_twice_hidden(
        "パスワード（入力は表示されません）: ",
        "パスワード（確認のためもう一度）: ",
    )?;
    password_input::confirm_new_password(first, &second)
}

/// `create-admin`。待ち受けずに終わる。終了コードを返す。
fn create_admin(args: Vec<OsString>) -> i32 {
    let parsed = match parse_create_admin_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    // 確かめた握りはパスワードを尋ねる前から書き終えるまで持つ（尋ねている間にフォルダの名前を
    // 差し替えられないように。#1493 の Codex P1）。
    let Some((config, place_guard)) =
        load_config(&parsed.cli, protection_of(parsed.allow_unprotected))
    else {
        return 1;
    };
    let password = match read_new_password() {
        Ok(password) => password,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}。DB には触れていません");
            return 1;
        }
    };
    let display_name = parsed
        .display_name
        .clone()
        .unwrap_or_else(|| parsed.username.clone());
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            return 1;
        }
    };
    if !confirm_place(&place_guard) {
        return 1;
    }
    let created = runtime.block_on(first_admin::run_create_admin(
        &config.data_dir,
        NewAdmin {
            username: &parsed.username,
            password: &password,
            display_name: &display_name,
        },
    ));
    let code = match created {
        Ok(user) => {
            println!(
                "banto-alarm-server: 管理者のアカウント {} を作り、ログイン必須にしました（データのフォルダ: {}）。\
                 警報の権限（alarm.read など）はユーザー管理で付けます",
                user.username,
                config.data_dir.display()
            );
            0
        }
        Err(err) => {
            eprintln!(
                "banto-alarm-server: 管理者のアカウントを作れませんでした: {}\n\
                 banto-alarm-server: アカウント・ログイン必須・監査ログは変更していません\
                 （新しい DB の場合、migration は適用済みです）",
                first_admin::failure_reason(&err)
            );
            1
        }
    };
    drop(place_guard);
    code
}

/// `restore` の引数。
#[derive(Debug, Default, PartialEq, Eq)]
struct RestoreArgs {
    from: PathBuf,
    cli: CliArgs,
    allow_unprotected: bool,
}

fn parse_restore_args(args: impl IntoIterator<Item = OsString>) -> Result<RestoreArgs, String> {
    let mut parsed = RestoreArgs::default();
    let mut from = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--from") => {
                let value = args.next().ok_or("--from の後にファイルを書きます")?;
                set_once(&mut from, value, "--from")?;
            }
            Some("--data-dir") => {
                let value = args.next().ok_or("--data-dir の後にフォルダを書きます")?;
                set_once(&mut parsed.cli.data_dir, value, "--data-dir")?;
            }
            Some("--config") => {
                let value = args.next().ok_or("--config の後にファイルを書きます")?;
                set_once(&mut parsed.cli.config, value, "--config")?;
            }
            Some(ALLOW_UNPROTECTED_ARG) => set_flag(&mut parsed.allow_unprotected)?,
            _ => return Err(format!("不明な引数です: '{}'", arg.to_string_lossy())),
        }
    }
    parsed.from = from.ok_or("--from が必要です")?;
    Ok(parsed)
}

/// `restore`。待ち受けずに終わる。終了コードを返す。
fn restore(args: Vec<OsString>) -> i32 {
    let parsed = match parse_restore_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    // 確かめた握りは戻し終えるまで持つ（`place` のモジュール doc「使い終えるまで握る」）。
    let Some((config, place_guard)) =
        load_config(&parsed.cli, protection_of(parsed.allow_unprotected))
    else {
        return 1;
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            return 1;
        }
    };
    let restored = runtime.block_on(restore::run_restore(&config.data_dir, &parsed.from));
    drop(place_guard);
    match restored {
        Ok(restored) => {
            println!(
                "banto-alarm-server: {} から DB を戻し、履歴の id を {} にしました（データのフォルダ: {}）",
                parsed.from.display(),
                restored.history_id,
                config.data_dir.display()
            );
            if let Some(pre) = &restored.pre_restore_backup_file_name {
                println!("banto-alarm-server: 戻す前の DB は backups の中の {pre} に残しています");
            }
            0
        }
        Err(err) => {
            eprintln!("banto-alarm-server: {err}");
            1
        }
    }
}

fn print_usage() {
    eprintln!(
        "使い方: banto-alarm-server [run] [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
    );
    eprintln!(
        "        banto-alarm-server create-admin --username <名前> [--display-name <表示名>] [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}] [< password.txt]"
    );
    eprintln!(
        "        banto-alarm-server restore --from <バックアップのファイル> [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
    );
    #[cfg(windows)]
    eprintln!("        banto-alarm-server install | uninstall | prepare-place");
    eprintln!("  （引数なし）/ run    コンソールで起動（Ctrl-C で停止）");
    eprintln!(
        "  （置き場）           既定は %ProgramData%\\{}\\（設定 {} とデータ）。SYSTEM と Administrators だけが開ける置き場でなければ起動しません（管理者で実行）",
        place::PRODUCT_DIR,
        banto_alarm_server_core::config::CONFIG_FILE_NAME
    );
    eprintln!("  --data-dir <path>   データのフォルダ（絶対パス。設定ファイルの data_dir より優先。同じ保護を確かめます）");
    eprintln!(
        "  --config <path>     設定ファイル（絶対パス。省略時はデータのフォルダの {}）",
        banto_alarm_server_core::config::CONFIG_FILE_NAME
    );
    eprintln!(
        "  {ALLOW_UNPROTECTED_ARG}  置き場の保護を確かめない（開発・試験だけ。--data-dir か --config が要ります）"
    );
    eprintln!(
        "  create-admin        端末なら入力を表示せず 2 回尋ねます。< password.txt はファイルから（UTF-8、BOM は有無どちらでも可。末尾の改行 1 つは除き、ほかの空白は一部）"
    );
    #[cfg(windows)]
    {
        eprintln!("  install             置き場を整えて Windows サービス BantoAlarmServer を登録（管理者）");
        eprintln!("  uninstall           サービスの登録を解除（管理者。置き場は残す）");
        eprintln!(
            "  prepare-place       置き場と設定ファイルを SYSTEM と Administrators だけが開ける形に整える（管理者。設定を編集した後に実行）"
        );
        eprintln!("  run-service         SCM 専用の内部の入口（直接実行しない）");
    }
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<(CliArgs, Protection), String> {
    let mut parsed = CliArgs::default();
    let mut allow_unprotected = false;
    let mut args = args.into_iter();
    let mut first = true;
    while let Some(arg) = args.next() {
        let is_first = std::mem::replace(&mut first, false);
        match arg.to_str() {
            Some("run") if is_first => {}
            Some("--data-dir") => {
                let value = args.next().ok_or("--data-dir の後にフォルダを書きます")?;
                set_once(&mut parsed.data_dir, value, "--data-dir")?;
            }
            Some("--config") => {
                let value = args.next().ok_or("--config の後にファイルを書きます")?;
                set_once(&mut parsed.config, value, "--config")?;
            }
            Some(ALLOW_UNPROTECTED_ARG) => set_flag(&mut allow_unprotected)?,
            _ => return Err(format!("不明な引数です: '{}'", arg.to_string_lossy())),
        }
    }
    Ok((parsed, protection_of(allow_unprotected)))
}

fn protection_of(allow_unprotected: bool) -> Protection {
    if allow_unprotected {
        Protection::Skipped
    } else {
        Protection::Required
    }
}

fn set_flag(slot: &mut bool) -> Result<(), String> {
    if std::mem::replace(slot, true) {
        return Err(format!("{ALLOW_UNPROTECTED_ARG} が 2 度あります"));
    }
    Ok(())
}

fn set_once(slot: &mut Option<PathBuf>, value: OsString, name: &str) -> Result<(), String> {
    if slot.replace(PathBuf::from(value)).is_some() {
        return Err(format!("{name} が 2 度あります"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<CliArgs, String> {
        parse_args(args.iter().map(OsString::from)).map(|(args, _)| args)
    }

    #[test]
    fn the_arguments_are_read() {
        assert_eq!(parse(&[]).unwrap(), CliArgs::default());
        let args = parse(&["run", "--data-dir", "d", "--config", "c.toml"]).unwrap();
        assert_eq!(args.data_dir, Some(PathBuf::from("d")));
        assert_eq!(args.config, Some(PathBuf::from("c.toml")));
    }

    #[test]
    fn the_protection_is_required_unless_explicitly_allowed() {
        let parse = |args: &[&str]| parse_args(args.iter().map(OsString::from));
        assert_eq!(parse(&[]).unwrap().1, Protection::Required);
        assert_eq!(parse(&["--data-dir", "d"]).unwrap().1, Protection::Required);
        assert_eq!(
            parse(&["run", "--allow-unprotected-place", "--data-dir", "d"])
                .unwrap()
                .1,
            Protection::Skipped
        );
        assert!(parse(&["--allow-unprotected-place", "--allow-unprotected-place"]).is_err());
        let create = |args: &[&str]| parse_create_admin_args(args.iter().map(OsString::from));
        assert!(!create(&["--username", "a"]).unwrap().allow_unprotected);
        assert!(
            create(&["--username", "a", "--allow-unprotected-place"])
                .unwrap()
                .allow_unprotected
        );
        let restore = |args: &[&str]| parse_restore_args(args.iter().map(OsString::from));
        assert!(
            restore(&["--from", "b", "--allow-unprotected-place"])
                .unwrap()
                .allow_unprotected
        );
    }

    #[test]
    fn the_create_admin_arguments_are_read() {
        let parse = |args: &[&str]| parse_create_admin_args(args.iter().map(OsString::from));
        let args = parse(&["--username", "owner", "--data-dir", "d"]).unwrap();
        assert_eq!(args.username, "owner");
        assert_eq!(args.display_name, None);
        assert_eq!(args.cli.data_dir, Some(PathBuf::from("d")));
        assert!(parse(&[]).is_err());
        assert!(parse(&["--username"]).is_err());
        assert!(parse(&["--username", "a", "--username", "b"]).is_err());
        assert!(parse(&["--username", "a", "--password", "x"]).is_err());
    }

    #[test]
    fn the_restore_arguments_are_read() {
        let parse = |args: &[&str]| parse_restore_args(args.iter().map(OsString::from));
        let args = parse(&["--from", "b.db", "--data-dir", "d"]).unwrap();
        assert_eq!(args.from, PathBuf::from("b.db"));
        assert_eq!(args.cli.data_dir, Some(PathBuf::from("d")));
        assert!(parse(&[]).is_err());
        assert!(parse(&["--from"]).is_err());
        assert!(parse(&["--from", "a", "--from", "b"]).is_err());
        assert!(parse(&["--from", "a", "run"]).is_err());
    }

    #[test]
    fn wrong_arguments_are_refused() {
        assert!(parse(&["install"]).is_err());
        assert!(parse(&["--data-dir"]).is_err());
        assert!(parse(&["--data-dir", "a", "--data-dir", "b"]).is_err());
        assert!(parse(&["--data-dir", "a", "run"]).is_err());
    }
}
