//! `banto-alarm-server.exe` の入口（警報サーバー、docs/alarm-server/alarm-server-design.md
//! §3.1・§10 の P2）。中身は `banto_alarm_server_core` にある（統合の試験がプロセス内で同じ
//! 起動の手順を回せるようにするため。Hub の `host`・sink の `main.rs` と同じ分け方）。
//!
//! ## 使い方
//!
//! ```text
//! banto-alarm-server [run] [--data-dir <path>] [--config <path>]
//! ```
//!
//! - 引数なし / `run`: コンソールで動かす（Ctrl-C で止まる）。画面は無い（設計 U4、
//!   2026-12-09 オーナー決定）。Windows サービスの登録（`install` 等）は P7 で足す。
//! - 設定の読み方は `banto_alarm_server_core::config` のモジュール doc。
//!
//! 終了コード: 0 = 正常に止まった、1 = 起動・実行の失敗、2 = 引数の誤り。
//!
//! `#[tokio::main]` を使わず素の `main` にしているのは Hub・sink と同じ理由（P7 の
//! サービスでは SCM の呼ぶ `service_main` の中で別にランタイムを作るため）。

use std::ffi::OsString;
use std::path::PathBuf;

use banto_alarm_server_core::config::CliArgs;
use banto_alarm_server_core::{run, Config};

fn main() {
    let args = match parse_args(std::env::args_os().skip(1)) {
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

fn print_usage() {
    eprintln!("使い方: banto-alarm-server [run] [--data-dir <path>] [--config <path>]");
    eprintln!("  （引数なし）/ run    コンソールで起動（Ctrl-C で停止）");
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
    fn wrong_arguments_are_refused() {
        assert!(parse(&["install"]).is_err());
        assert!(parse(&["--data-dir"]).is_err());
        assert!(parse(&["--data-dir", "a", "--data-dir", "b"]).is_err());
        assert!(parse(&["--data-dir", "a", "run"]).is_err());
    }
}
