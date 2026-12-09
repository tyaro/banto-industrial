//! `banto-alarm-server.exe` の入口（警報サーバー、docs/alarm-server/alarm-server-design.md
//! §3.1・§10 の P2）。中身は `banto_alarm_server_core` にある（統合の試験がプロセス内で同じ
//! 起動の手順を回せるようにするため。Hub の `host`・sink の `main.rs` と同じ分け方）。
//!
//! ## 使い方
//!
//! ```text
//! banto-alarm-server [run] [--data-dir <path>] [--config <path>]
//! banto-alarm-server create-admin --username <名前> [--display-name <表示名>]
//!                    [--data-dir <path>] [--config <path>]  < password.txt
//! banto-alarm-server restore --from <バックアップのファイル>
//!                    [--data-dir <path>] [--config <path>]
//! ```
//!
//! - 引数なし / `run`: コンソールで動かす（Ctrl-C で止まる）。画面は無い（設計 U4、
//!   2026-12-09 オーナー決定）。Windows サービスの登録（`install` 等）は P7 で足す。
//! - `create-admin`: 最初の管理者を作る（P4a、`banto_alarm_server_core::first_admin`。Hub・
//!   ChronoGazer と同じ形）。パスワードは標準入力の 1 行目（パイプ・ファイル）。ファイルは
//!   UTF-8（BOM の有無はどちらでもよい。先頭の BOM は取り除く）、末尾の改行 1 つは取り除き、
//!   ほかの空白はパスワードの一部。端末からの
//!   非表示の入力はまだ持たないので、標準入力が端末なら断る（見える入力で打たせない）。
//!   警報サーバーを止めてから実行する（データのフォルダの排他で確かめる）。
//! - `restore`: DB をバックアップのファイルから戻し、**履歴の id を新しくする**（P4c-2、
//!   `banto_alarm_server_core::restore`）。古い順の追いつきの取り手は `history_changed` を
//!   受けて新しい履歴として取り込み直す。警報サーバーを止めてから実行する（排他で確かめる）。
//!   サポートする復元はこれだけで、DB のファイルを手でコピーして戻すのはサポートしない。
//! - 設定の読み方は `banto_alarm_server_core::config` のモジュール doc。
//!
//! 終了コード: 0 = 正常に止まった、1 = 起動・実行の失敗、2 = 引数の誤り。
//!
//! `#[tokio::main]` を使わず素の `main` にしているのは Hub・sink と同じ理由（P7 の
//! サービスでは SCM の呼ぶ `service_main` の中で別にランタイムを作るため）。

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;

use banto_alarm_server_core::config::CliArgs;
use banto_alarm_server_core::first_admin::{self, NewAdmin};
use banto_alarm_server_core::restore;
use banto_alarm_server_core::{run, Config};

fn main() {
    let mut raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    if raw.first().and_then(|arg| arg.to_str()) == Some("create-admin") {
        raw.remove(0);
        std::process::exit(create_admin(raw));
    }
    if raw.first().and_then(|arg| arg.to_str()) == Some("restore") {
        raw.remove(0);
        std::process::exit(restore(raw));
    }
    let args = match parse_args(raw) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            std::process::exit(2);
        }
    };
    let config = match Config::load(&args) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("banto-alarm-server: {err}");
            std::process::exit(1);
        }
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

/// `create-admin` の引数（パスワードは引数に入れない。プロセスの一覧と履歴に残るため）。
#[derive(Debug, Default, PartialEq, Eq)]
struct CreateAdminArgs {
    username: String,
    display_name: Option<String>,
    cli: CliArgs,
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
            _ => return Err(format!("不明な引数です: '{}'", arg.to_string_lossy())),
        }
    }
    parsed.username = username.ok_or("--username が必要です")?;
    Ok(parsed)
}

/// 標準入力の 1 行目。入力は UTF-8（BOM の有無はどちらでもよい）。先頭の BOM（U+FEFF）は
/// ファイルの印として 1 つだけ取り除き（Windows のメモ帳などが付ける。残すと画面で同じ見た目の
/// パスワードを打ってもログインできない）、末尾の改行 `\n`・`\r\n` の 1 つだけを落とす。
/// それ以外の空白（BOM の後の先頭・末尾を含む）はパスワードの一部として残す。UTF-8 でない
/// バイト列は断る。
fn read_password_line(input: &mut impl std::io::BufRead) -> Result<String, String> {
    let mut line = String::new();
    let read = input.read_line(&mut line).map_err(|err| {
        if err.kind() == std::io::ErrorKind::InvalidData {
            "パスワードが UTF-8 ではありません。UTF-8 で保存し直してください（BOM の有無はどちらでも構いません）"
                .to_string()
        } else {
            format!("パスワードを読めませんでした: {err}")
        }
    })?;
    if read == 0 {
        return Err("標準入力にパスワードがありません".to_string());
    }
    if let Some(rest) = line.strip_prefix('\u{feff}') {
        line = rest.to_string();
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(line)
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
    let config = match Config::load(&parsed.cli) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("banto-alarm-server: {err}");
            return 1;
        }
    };
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprintln!(
            "banto-alarm-server: パスワードは標準入力から渡します（例: < password.txt）。\
             端末からの入力は表示されてしまうので受けません。DB には触れていません"
        );
        return 1;
    }
    let password = match read_password_line(&mut stdin.lock()) {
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
    let created = runtime.block_on(first_admin::run_create_admin(
        &config.data_dir,
        NewAdmin {
            username: &parsed.username,
            password: &password,
            display_name: &display_name,
        },
    ));
    match created {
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
    }
}

/// `restore` の引数。
#[derive(Debug, Default, PartialEq, Eq)]
struct RestoreArgs {
    from: PathBuf,
    cli: CliArgs,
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
    let config = match Config::load(&parsed.cli) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("banto-alarm-server: {err}");
            return 1;
        }
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            return 1;
        }
    };
    match runtime.block_on(restore::run_restore(&config.data_dir, &parsed.from)) {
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
    eprintln!("使い方: banto-alarm-server [run] [--data-dir <path>] [--config <path>]");
    eprintln!(
        "        banto-alarm-server create-admin --username <名前> [--display-name <表示名>] [--data-dir <path>] [--config <path>] < password.txt"
    );
    eprintln!(
        "        banto-alarm-server restore --from <バックアップのファイル> [--data-dir <path>] [--config <path>]"
    );
    eprintln!("  （引数なし）/ run    コンソールで起動（Ctrl-C で停止）");
    eprintln!(
        "  < password.txt      パスワードのファイル（UTF-8、BOM は有無どちらでも可。末尾の改行 1 つは除き、ほかの空白は一部）"
    );
    eprintln!("  --data-dir <path>   データのフォルダ（設定ファイルの data_dir より優先）");
    eprintln!(
        "  --config <path>     設定ファイル（省略時はデータのフォルダの {}）",
        banto_alarm_server_core::config::CONFIG_FILE_NAME
    );
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<CliArgs, String> {
    let mut parsed = CliArgs::default();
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
            _ => return Err(format!("不明な引数です: '{}'", arg.to_string_lossy())),
        }
    }
    Ok(parsed)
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
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn the_arguments_are_read() {
        assert_eq!(parse(&[]).unwrap(), CliArgs::default());
        let args = parse(&["run", "--data-dir", "d", "--config", "c.toml"]).unwrap();
        assert_eq!(args.data_dir, Some(PathBuf::from("d")));
        assert_eq!(args.config, Some(PathBuf::from("c.toml")));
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
    fn the_password_is_the_first_line_without_its_newline() {
        let mut input = std::io::Cursor::new(" pass word \r\nnext\n");
        assert_eq!(read_password_line(&mut input).unwrap(), " pass word ");
        assert!(read_password_line(&mut std::io::Cursor::new("")).is_err());
    }

    #[test]
    fn a_leading_utf8_bom_is_removed() {
        let mut input = std::io::Cursor::new("\u{feff}secret\r\nnext\n");
        assert_eq!(read_password_line(&mut input).unwrap(), "secret");
        let mut input = std::io::Cursor::new("\u{feff}secret");
        assert_eq!(read_password_line(&mut input).unwrap(), "secret");
    }

    #[test]
    fn spaces_after_the_bom_are_kept() {
        let mut input = std::io::Cursor::new("\u{feff} pass word \r\n");
        assert_eq!(read_password_line(&mut input).unwrap(), " pass word ");
        // 先頭以外の U+FEFF はパスワードの一部。
        let mut input = std::io::Cursor::new("a\u{feff}b\n");
        assert_eq!(read_password_line(&mut input).unwrap(), "a\u{feff}b");
    }

    #[test]
    fn input_that_is_not_utf8_is_refused_with_guidance() {
        let mut input = std::io::Cursor::new(vec![0xff, 0xfe, b'a', b'\n']);
        let err = read_password_line(&mut input).unwrap_err();
        assert!(err.contains("UTF-8"), "{err}");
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
