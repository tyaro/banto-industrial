//! `banto-alarm-server.exe` の入口（警報サーバー、docs/alarm-server/alarm-server-design.md
//! §3.1・§10 の P2・P7a）。中身は `banto_alarm_server_core` にある（統合の試験がプロセス内で同じ
//! 起動の手順を回せるようにするため。Hub の `host`・sink の `main.rs` と同じ分け方）。
//!
//! ## 使い方
//!
//! ```text
//! banto-alarm-server [run] [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server identity-probe --issuer https://host:port
//! banto-alarm-server join-identity --aud <アプリの識別子> --username <管理者> [--issuer https://host:port --iss ID --tls-sha256 HEX --key-sha256 HEX]
//!                    [--data-dir <path>] [--config <path>]
//! banto-alarm-server restore --from <バックアップのファイル>
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server prepare-tls [--dns <名前>]... [--ip <IPv4>]... [--replace | --if-missing]
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server tls-fingerprint
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server check [--after-stop <db-state>]
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server backup | set-aside-db
//!                    [--data-dir <path>] [--config <path>] [--allow-unprotected-place]
//! banto-alarm-server install | uninstall | prepare-place      （Windows・管理者）
//! banto-alarm-server run-service                              （SCM だけが呼ぶ）
//! ```
//!
//! - 引数なし / `run`: コンソールで動かす（Ctrl-C で止まる）。画面は無い（設計 U4）。設定に
//!   `tls_listen` があれば TLS でも待ち受ける（P7b-3。身元は `prepare-tls` の置き場の `tls\` か
//!   設定の `[tls]`。無い・期限切れ・まだ有効でないなら起動しない、30 日以内なら起動の行で警告）。
//! - **置き場**（P7a、`banto_alarm_server_core::place`）: 引数が無ければ既定の置き場
//!   `%ProgramData%\BantoAlarmServer\`（設定ファイルとデータ）を使い、SYSTEM と Administrators
//!   だけが開ける置き場でなければ起動しない（管理者の PowerShell で実行する）。`--data-dir`・
//!   `--config`（絶対パス）で指した場所にも同じ確かめをかける。開発・試験で普通のフォルダを使う
//!   ときだけ `--allow-unprotected-place` で確かめを外す（警告を 1 行出す。サービスは外せない）。
//!   保護された置き場の握りは DB を使い終えるまで持つ。
//! - `join-identity`: 停止中に同じ PC または指紋を照合した別の PC の Hub に参加する。保護の確認は外せない。
//!   標準入力の 1 行目はアプリの秘密、2 行目は運用管理者のパスワード。端末では表示しない。
//! - `restore`: DB をバックアップのファイルから戻し、**履歴の id を新しくする**（P4c-2、
//!   `banto_alarm_server_core::restore`）。古い順の追いつきの取り手は `history_changed` を
//!   受けて新しい履歴として取り込み直す。警報サーバーを止めてから実行する（排他で確かめる）。
//!   サポートする復元はこれだけで、DB のファイルを手でコピーして戻すのはサポートしない。
//! - `prepare-tls`（管理者、P7b-2）: 待ち受けの TLS の鍵（ECDSA P-256）と自己署名の証明書を、
//!   置き場の `tls\` に作る（`banto_alarm_server_core::place::tls`）。SAN はコンピューター名
//!   （`computer_name`）と `--dns`・`--ip` で足したものと、ループバックの `localhost`・`127.0.0.1`
//!   （P7b-3。同じ PC の SCADA もループバックの TLS でつなげるように）。既にあれば断り、`--replace` で置き換える
//!   （`--if-missing` は揃っていれば何も変えずに今の指紋・SAN・期限を出して成功する。インストーラ用。
//!   期限切れでも作り直さない）
//!   （古い指紋と新しい指紋を出す）。最後に読む側と同じ確かめを通してから、SHA-256 の指紋
//!   （コロン区切りと区切りなし）・SAN・期限を出す。SCADA はこの指紋で固定する。
//! - `tls-fingerprint`（管理者、P7b-2）: 待ち受けに使う鍵と証明書（設定の `[tls]` があれば
//!   そちら）を確かめて読み、指紋・SAN・期限を出すだけ。期限切れ・まだ有効でないなら終了コード 1。
//! - `check`（管理者、P7c-1 のオーナーのレビュー）: 更新の前に、**サービスを止めずに**この版で
//!   起動できるかを確かめる。設定と置き場の保護（`place::load`。属性と記述子だけを読む開き方
//!   なので動いているサービスと両立する）、`tls_listen` があれば身元の期限、DB に migration を
//!   新しく当てるか（`banto_alarm_server_core::update::migration_plan`。読み取り専用の接続で
//!   DB を書き換えない）を確かめ、理由を行で出す。`db-migration=<none|apply|unknown|new-db|refused>`
//!   の行はインストーラが読む（`none`・`new-db` 以外は止めた後に `backup` で控えを取る）。
//!   終了コード: 0 = この版で起動できる、1 = 起動できない（TLS の期限・この版より新しい DB）、
//!   2 = 引数の誤り・置き場と設定。何も変えない。比べるための `db-state=<状態>` の行も出す
//!   （`update::MigrationPlan::state`）。`--after-stop <db-state>`（更新の途中で失敗した後、
//!   止めた直後に控えた `db-state` を渡す）なら、戻し方 `rollback=<exe-only|restore|set-aside>`
//!   と `rollback-determined=<yes|no>` の行も出す（`update::rollback_for`。設定・置き場で判定
//!   まで行けないときも安全側の戻し方を出す）。
//! - `backup`（管理者、同じ）: 止まっている警報サーバーの DB の控えを `backups\alarm-server.db\`
//!   に作る（`update::run_backup`。migration は当てない。動いていれば排他で断る）。控えのパスを
//!   `backup-file=<パス>` の行で出す（DB が無ければ `backup-file=none`）。戻すのは旧い exe の
//!   `restore --from <パス>`。
//! - `set-aside-db`（管理者、P7c-1 の再レビュー）: 止まっている警報サーバーの DB
//!   （`alarm-server.db` と `-wal`・`-shm`・`-journal`）を消さずに `backups\set-aside-<時刻>\`
//!   へ移す（`update::run_set_aside`。中身は開かない。動いていれば排他で断る）。移した先を
//!   `set-aside-dir=<パス>` の行で出す（移す物が無ければ `set-aside-dir=none`）。更新の試みで
//!   初めて作られた DB を、旧い exe に作り直させるときに使う（`check --after-stop` の
//!   `rollback=set-aside`）。
//! - `install` / `uninstall` / `run-service` / `prepare-place`（Windows だけ）: `service` を参照。
//! - 設定の読み方は `banto_alarm_server_core::config` のモジュール doc。
//!
//! 終了コード: 0 = 正常に止まった、1 = 起動・実行の失敗、2 = 引数の誤り。
//!
//! `#[tokio::main]` を使わず素の `main` にしているのは Hub・sink と同じ理由（サービスでは SCM の
//! 呼ぶ `service_main` の中で別にランタイムを作るため）。

mod computer_name;
mod password_input;
#[cfg(windows)]
mod service;

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;

use banto_alarm_server_core::config::CliArgs;
use banto_alarm_server_core::join;
use banto_alarm_server_core::place::{self, PlaceGuard, Protection, ALLOW_UNPROTECTED_ARG};
use banto_alarm_server_core::restore;
use banto_alarm_server_core::tls_identity::{
    dedup_sans, identity_lines, loopback_sans, CheckedIdentity, SanEntry, Validity,
};
use banto_alarm_server_core::update::{self, MigrationPlan};
use banto_alarm_server_core::{run, Config};

fn main() {
    let mut raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    let first = raw.first().and_then(|arg| arg.to_str()).map(str::to_owned);
    match first.as_deref() {
        Some("identity-probe") => std::process::exit(identity_probe(&raw[1..])),
        Some("join-identity") => {
            raw.remove(0);
            std::process::exit(join_identity(raw));
        }
        Some("restore") => {
            raw.remove(0);
            std::process::exit(restore(raw));
        }
        Some("prepare-tls") => {
            raw.remove(0);
            std::process::exit(prepare_tls(raw));
        }
        Some("tls-fingerprint") => {
            raw.remove(0);
            std::process::exit(tls_fingerprint(raw));
        }
        Some("check") => {
            raw.remove(0);
            std::process::exit(check(raw));
        }
        Some("backup") => {
            raw.remove(0);
            std::process::exit(backup(raw));
        }
        Some("set-aside-db") => {
            raw.remove(0);
            std::process::exit(set_aside_db(raw));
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
    // TLS の待ち受け（`tls_listen`）の身元。期限切れ・まだ有効でなければ起動しない（P7b-3）。
    let tls = match listen_identity(&args, &config, protection) {
        Ok(tls) => tls,
        Err(()) => std::process::exit(1),
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            std::process::exit(1);
        }
    };
    let result = runtime.block_on(run(config, tls, async {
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

/// `tls_listen` があれば TLS の身元を確かめて読む（`place::tls::listen_identity`。失敗なら
/// 理由と直し方の行を出して `Err`）。30 日以内に切れるなら起動の行で警告する（core）。
fn listen_identity(
    cli: &CliArgs,
    config: &Config,
    protection: Protection,
) -> Result<Option<CheckedIdentity>, ()> {
    use banto_alarm_server_core::place::tls;
    match tls::listen_identity(cli, config, protection, tls::now_unix()) {
        Ok(loaded) => Ok(loaded.map(|loaded| loaded.identity)),
        Err(err) => {
            for line in err.lines() {
                eprintln!("banto-alarm-server: {line}");
            }
            Err(())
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

/// 公開情報を表示するだけ。設定・置き場・標準入力を開かない。
fn identity_probe(args: &[OsString]) -> i32 {
    let issuer = match args {
        [name, value] if name == "--issuer" => value
            .to_str()
            .filter(|s| !s.trim().is_empty() && !s.starts_with("--")),
        _ => None,
    };
    let Some(issuer) = issuer else {
        eprintln!("使い方: banto-alarm-server identity-probe --issuer https://host:port");
        return 2;
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            return 1;
        }
    };
    match runtime.block_on(join::remote::probe(issuer)) {
        Ok(summary) => {
            println!("{summary}");
            eprintln!("照会のみです。参加前に Hub 管理者から別途入手した発行元 ID と両方の指紋を照合してください");
            0
        }
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            1
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RemoteArgs {
    issuer: String,
    iss: String,
    tls: String,
    key: String,
}

/// `join-identity` の引数（パスワードは引数に入れない。プロセスの一覧と履歴に残るため）。
#[derive(Debug, Default, PartialEq, Eq)]
struct JoinArgs {
    username: String,
    aud: String,
    remote: Option<RemoteArgs>,
    cli: CliArgs,
}

fn parse_join_identity_args(args: impl IntoIterator<Item = OsString>) -> Result<JoinArgs, String> {
    let mut parsed = JoinArgs::default();
    let mut username = None;
    let mut aud = None;
    let (mut issuer, mut iss, mut tls, mut key) = (None, None, None, None);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some(
                name @ ("--username" | "--aud" | "--issuer" | "--iss" | "--tls-sha256"
                | "--key-sha256"),
            ) => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| format!("{name} の後に値を書きます"))?;
                let slot = match name {
                    "--username" => &mut username,
                    "--aud" => &mut aud,
                    "--issuer" => &mut issuer,
                    "--iss" => &mut iss,
                    "--tls-sha256" => &mut tls,
                    "--key-sha256" => &mut key,
                    _ => unreachable!(),
                };
                if slot.replace(value).is_some() {
                    return Err(format!("{name} が 2 度あります"));
                }
            }
            Some("--data-dir") => {
                let value = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))
                    .ok_or("--data-dir の後にフォルダを書きます")?;
                set_once(&mut parsed.cli.data_dir, value, "--data-dir")?;
            }
            Some("--config") => {
                let value = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))
                    .ok_or("--config の後にファイルを書きます")?;
                set_once(&mut parsed.cli.config, value, "--config")?;
            }
            _ => {
                return Err(
                    "join-identity の引数が正しくありません。秘密は標準入力から渡してください"
                        .into(),
                )
            }
        }
    }
    parsed.remote = match (issuer, iss, tls, key) {
        (None, None, None, None) => None,
        (Some(issuer), Some(iss), Some(tls), Some(key)) => Some(RemoteArgs {
            issuer,
            iss,
            tls,
            key,
        }),
        _ => {
            return Err("別の PC の Hub への参加には --issuer・--iss・--tls-sha256・--key-sha256 がすべて必要です".into());
        }
    };
    parsed.username = username.ok_or("--username が必要です")?;
    parsed.aud = aud.ok_or("--aud が必要です")?;
    Ok(parsed)
}

fn read_join_credentials() -> Result<(String, String), String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        password_input::read_pair_hidden(
            "アプリの秘密（非表示）: ",
            "管理者のパスワード（非表示）: ",
        )
    } else {
        password_input::read_pair(&mut stdin.lock())
    }
}

/// `join-identity`。待ち受けずに終わる。終了コードを返す。
fn join_identity(args: Vec<OsString>) -> i32 {
    let parsed = match parse_join_identity_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    // 確かめた握りはパスワードを尋ねる前から書き終えるまで持つ（尋ねている間にフォルダの名前を
    // 差し替えられないように。#1493 の Codex P1）。
    let Some((config, place_guard)) = load_config(&parsed.cli, Protection::Required) else {
        return 1;
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            return 1;
        }
    };
    let remote = match parsed.remote {
        Some(args) => match runtime.block_on(join::remote::confirm(
            &args.issuer,
            &args.iss,
            &args.tls,
            &args.key,
        )) {
            Ok(trust) => Some(trust),
            Err(message) => {
                eprintln!("banto-alarm-server: {message}");
                return 1;
            }
        },
        None => None,
    };
    let (secret, password) = match read_join_credentials() {
        Ok(credentials) => credentials,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}。DB には触れていません");
            return 1;
        }
    };
    if !confirm_place(&place_guard) {
        return 1;
    }
    let code = match runtime.block_on(join::join_identity(
        &config.data_dir,
        parsed.aud,
        secret,
        &parsed.username,
        password,
        remote,
    )) {
        Ok(()) => {
            println!("banto-alarm-server: 管理者のログインを確認し、共通認証に参加しました");
            0
        }
        Err(err) => {
            eprintln!("banto-alarm-server: 参加できませんでした: {err}");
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

/// `prepare-tls`・`tls-fingerprint` の引数。
#[derive(Debug, Default, PartialEq, Eq)]
struct TlsArgs {
    cli: CliArgs,
    allow_unprotected: bool,
    dns: Vec<String>,
    ip: Vec<String>,
    replace: bool,
    if_missing: bool,
}

/// `prepare-tls`（`prepare` が真）・`tls-fingerprint` の引数を読む。
fn parse_tls_args(
    args: impl IntoIterator<Item = OsString>,
    prepare: bool,
) -> Result<TlsArgs, String> {
    let mut parsed = TlsArgs::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some(name @ ("--dns" | "--ip")) if prepare => {
                let value = args
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| format!("{name} の後に値を書きます"))?;
                if name == "--dns" {
                    parsed.dns.push(value);
                } else {
                    parsed.ip.push(value);
                }
            }
            Some("--replace") if prepare => {
                if std::mem::replace(&mut parsed.replace, true) {
                    return Err("--replace が 2 度あります".to_string());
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
            Some("--if-missing") if prepare => {
                if std::mem::replace(&mut parsed.if_missing, true) {
                    return Err("--if-missing が 2 度あります".to_string());
                }
            }
            Some(ALLOW_UNPROTECTED_ARG) => set_flag(&mut parsed.allow_unprotected)?,
            _ => return Err(format!("不明な引数です: '{}'", arg.to_string_lossy())),
        }
    }
    Ok(parsed)
}

/// 証明書の SAN: コンピューター名（使えない形なら警告して飛ばす）と `--dns`・`--ip`（使えない
/// 形なら引数の誤り）、最後にループバックの `localhost`・`127.0.0.1`（P7b-3。重複は除く）。
fn tls_sans(
    args: &TlsArgs,
    computer_names: Vec<String>,
) -> Result<(Vec<SanEntry>, Vec<String>), String> {
    let mut sans = Vec::new();
    let mut warnings = Vec::new();
    for name in computer_names {
        match SanEntry::dns(&name) {
            Ok(san) => sans.push(san),
            Err(reason) => warnings.push(format!(
                "コンピューター名を SAN に入れられません（{reason}）。--dns で指定します"
            )),
        }
    }
    for name in &args.dns {
        sans.push(SanEntry::dns(name)?);
    }
    for ip in &args.ip {
        sans.push(SanEntry::ip(ip)?);
    }
    sans.extend(loopback_sans());
    Ok((dedup_sans(sans), warnings))
}

/// `prepare-tls`。終了コードを返す。
fn prepare_tls(args: Vec<OsString>) -> i32 {
    use banto_alarm_server_core::place::tls;
    let parsed = match parse_tls_args(args, true) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    if parsed.if_missing && parsed.replace {
        eprintln!("banto-alarm-server: --if-missing と --replace は同時に使えません");
        return 2;
    }
    let (sans, warnings) = match tls_sans(&parsed, computer_name::computer_names()) {
        Ok(found) => found,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            return 2;
        }
    };
    for warning in warnings {
        eprintln!("banto-alarm-server: 警告: {warning}");
    }
    // ループバックだけでは LAN の SCADA が名前を確かめられないので、今までどおり断る。
    let loopback = loopback_sans();
    let loopback_only = sans.iter().all(|san| loopback.contains(san));
    // `--if-missing` は揃っていれば SAN を見ない（作る場合にだけ prepare_in が断る）。
    if loopback_only && !parsed.if_missing {
        eprintln!(
            "banto-alarm-server: 証明書の SAN がループバックのほかにありません。--dns <名前> か --ip <IPv4> で指定します。何も作っていません"
        );
        return 1;
    }
    let protection = protection_of(parsed.allow_unprotected);
    // 別の prepare-tls と直列にする。書いた後の読み直しと指紋の表示が終わるまで握る
    // （保護の有無にかかわらず）。
    let _prepare_lock = match tls::hold_prepare_lock() {
        Ok(lock) => lock,
        Err(lines) => {
            for line in lines {
                eprintln!("banto-alarm-server: {line}");
            }
            return 1;
        }
    };
    // 置き場（と中の機微な子・設定）を読む側と同じく確かめ、書き終えるまで握る。
    let Some((config, place_guard)) = load_config(&parsed.cli, protection) else {
        return 1;
    };
    if let Some(files) = &config.tls {
        println!(
            "banto-alarm-server: 注意: 設定の [tls] が管理者の PEM（{}）を指しているので、待ち受けはそちらを使います。\
             ここで作る置き場の鍵と証明書は、[tls] を消すまで使われません",
            files.cert.display()
        );
    }
    let place = match place::place_dir(&parsed.cli, program_data) {
        Ok(place) => place,
        Err(err) => {
            for line in err.lines() {
                eprintln!("banto-alarm-server: {line}");
            }
            return 1;
        }
    };
    let request = tls::PrepareRequest {
        replace: parsed.replace,
        if_missing: parsed.if_missing,
        loopback_only,
        sans,
        now_unix: tls::now_unix(),
    };
    let prepared = match protection {
        Protection::Skipped => tls::PlainTlsDir::create_in(&place)
            .map_err(|err| vec![err])
            .and_then(|dir| tls::prepare_in(&dir, &request)),
        Protection::Required => prepare_tls_protected(&place, &request),
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(lines) => {
            for line in lines {
                eprintln!("banto-alarm-server: {line}");
            }
            return 1;
        }
    };
    // 読む側と同じ確かめ（置き場の鍵と証明書。設定の [tls] は見ない）を通してから報告する。
    let mut place_config = config.clone();
    place_config.tls = None;
    let kept = prepared.kept;
    let checked = tls::load_identity(&parsed.cli, &place_config, protection, tls::now_unix())
        .map_err(|err| err.lines())
        .and_then(|loaded| {
            // 既にあった物は期限切れでも出すだけ（作り直さない）。作った物は期限内を確かめる。
            if kept {
                return Ok(loaded);
            }
            tls::require_valid(&loaded)
                .map(|()| loaded)
                .map_err(|reason| vec![reason])
        });
    drop(place_guard);
    match checked {
        Ok(loaded) => {
            for line in tls::prepared_lines(&prepared, &loaded) {
                println!("banto-alarm-server: {line}");
            }
            0
        }
        Err(lines) => {
            eprintln!("banto-alarm-server: 鍵と証明書を書きましたが、読む側の確かめに通りません:");
            for line in lines {
                eprintln!("banto-alarm-server: {line}");
            }
            1
        }
    }
}

#[cfg(windows)]
fn prepare_tls_protected(
    place: &std::path::Path,
    request: &banto_alarm_server_core::place::tls::PrepareRequest,
) -> Result<banto_alarm_server_core::place::tls::Prepared, Vec<String>> {
    banto_alarm_server_core::place::tls::win::prepare_tls_protected(place, request)
}

#[cfg(not(windows))]
fn prepare_tls_protected(
    _place: &std::path::Path,
    _request: &banto_alarm_server_core::place::tls::PrepareRequest,
) -> Result<banto_alarm_server_core::place::tls::Prepared, Vec<String>> {
    Err(place::PlaceError::UnsupportedPlatform.lines())
}

/// 既定の置き場の ProgramData（Windows だけ）。
fn program_data() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        place::win::program_data()
    }
    #[cfg(not(windows))]
    {
        Err("ProgramData は Windows だけです".to_string())
    }
}

/// `tls-fingerprint`。終了コードを返す。
fn tls_fingerprint(args: Vec<OsString>) -> i32 {
    use banto_alarm_server_core::place::tls;
    let parsed = match parse_tls_args(args, false) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    let protection = protection_of(parsed.allow_unprotected);
    let Some((config, place_guard)) = load_config(&parsed.cli, protection) else {
        return 1;
    };
    let loaded = tls::load_identity(&parsed.cli, &config, protection, tls::now_unix());
    drop(place_guard);
    match loaded {
        Ok(loaded) => {
            println!("banto-alarm-server: 証明書: {}", loaded.cert_path.display());
            for line in identity_lines(&loaded.identity) {
                println!("banto-alarm-server: {line}");
            }
            match loaded.identity.validity {
                Validity::Valid | Validity::ExpiresSoon { .. } => 0,
                Validity::Expired | Validity::NotYetValid => 1,
            }
        }
        Err(err) => {
            for line in err.lines() {
                eprintln!("banto-alarm-server: {line}");
            }
            1
        }
    }
}

/// `check`・`backup` の引数（置き場の引数だけ。`run` は取らない）。
fn parse_place_args(args: Vec<OsString>) -> Result<(CliArgs, Protection), String> {
    if args.first().and_then(|arg| arg.to_str()) == Some("run") {
        return Err("不明な引数です: 'run'".to_string());
    }
    parse_args(args)
}

/// `check` の `--after-stop <db-state>` を取り出す（残りは置き場の引数）。
fn split_after_stop(args: Vec<OsString>) -> Result<(Option<MigrationPlan>, Vec<OsString>), String> {
    let mut after_stop = None;
    let mut rest = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg.to_str() != Some("--after-stop") {
            rest.push(arg);
            continue;
        }
        if after_stop.is_some() {
            return Err("--after-stop が 2 回あります".to_string());
        }
        let value = iter
            .next()
            .ok_or_else(|| "--after-stop に値がありません".to_string())?;
        let value = value
            .to_str()
            .ok_or_else(|| "--after-stop の値を読めません".to_string())?;
        let plan = MigrationPlan::parse_state(value).ok_or_else(|| {
            format!(
                "--after-stop の値 '{value}' は db-state の形ではありません（new-db・none・apply:<版,...>・refused・unknown）"
            )
        })?;
        after_stop = Some(plan);
    }
    Ok((after_stop, rest))
}

/// `check --after-stop` の戻し方の行を出す（モジュール doc）。
fn print_rollback(after_stop: Option<&MigrationPlan>, after_failure: Option<&MigrationPlan>) {
    let Some(after_stop) = after_stop else {
        return;
    };
    let rollback = update::rollback_for(after_stop, after_failure);
    println!("banto-alarm-server: rollback={}", rollback.action.key());
    println!(
        "banto-alarm-server: rollback-determined={}",
        if rollback.determined { "yes" } else { "no" }
    );
    if !rollback.determined {
        println!(
            "banto-alarm-server: DB に手が入ったかを判定できないので、安全側の戻し方にしています（運用者に知らせてください）"
        );
    }
}

/// `check`（モジュール doc）。何も変えない。終了コードを返す。
fn check(args: Vec<OsString>) -> i32 {
    use banto_alarm_server_core::place::tls;
    let parsed = split_after_stop(args).and_then(|(after_stop, rest)| {
        parse_place_args(rest).map(|(cli, protection)| (after_stop, cli, protection))
    });
    let (after_stop, cli, protection) = match parsed {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    let Some((config, place_guard)) = load_config(&cli, protection) else {
        print_rollback(after_stop.as_ref(), None);
        eprintln!("banto-alarm-server: check: NG（置き場か設定を直すまで、この版は起動しません。何も変えていません）");
        return 2;
    };
    println!(
        "banto-alarm-server: check: 設定と置き場: OK（データのフォルダ: {}）",
        config.data_dir.display()
    );
    let mut startable = true;
    if config.tls_listen.is_none() {
        println!("banto-alarm-server: check: TLS の待ち受け: なし（tls_listen が無い）");
    } else {
        match tls::listen_identity(&cli, &config, protection, tls::now_unix()) {
            Ok(Some(loaded)) => {
                println!(
                    "banto-alarm-server: check: TLS の待ち受け: OK（証明書: {}）",
                    loaded.cert_path.display()
                );
                for line in identity_lines(&loaded.identity) {
                    println!("banto-alarm-server: check: {line}");
                }
            }
            Ok(None) => {}
            Err(err) => {
                for line in err.lines() {
                    eprintln!("banto-alarm-server: check: {line}");
                }
                startable = false;
            }
        }
    }
    if !confirm_place(&place_guard) {
        print_rollback(after_stop.as_ref(), None);
        return 2;
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("banto-alarm-server: tokio のランタイムを作れません: {err}");
            print_rollback(after_stop.as_ref(), None);
            return 1;
        }
    };
    let plan = runtime.block_on(update::migration_plan(&config.data_dir));
    drop(place_guard);
    if matches!(plan, MigrationPlan::Refused(_)) {
        eprintln!("banto-alarm-server: check: {}", plan.line());
        startable = false;
    } else {
        println!("banto-alarm-server: check: {}", plan.line());
    }
    println!("banto-alarm-server: db-state={}", plan.state());
    print_rollback(after_stop.as_ref(), Some(&plan));
    if startable {
        println!("banto-alarm-server: check: OK（この版で起動できます。何も変えていません）");
        0
    } else {
        eprintln!(
            "banto-alarm-server: check: NG（この版ではこのまま起動できません。何も変えていません）"
        );
        1
    }
}

/// `backup`（モジュール doc）。終了コードを返す。
fn backup(args: Vec<OsString>) -> i32 {
    let (cli, protection) = match parse_place_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    // 確かめた握りは控えを書き終えるまで持つ（`place` のモジュール doc「使い終えるまで握る」）。
    let Some((config, place_guard)) = load_config(&cli, protection) else {
        return 1;
    };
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
    let made = runtime.block_on(update::run_backup(&config.data_dir));
    drop(place_guard);
    match made {
        Ok(Some(file)) => {
            println!("banto-alarm-server: backup-file={}", file.display());
            println!(
                "banto-alarm-server: DB の控えを作りました（migration は当てていません）。戻すときは止めてから `banto-alarm-server restore --from <このファイル>` を実行します"
            );
            0
        }
        Ok(None) => {
            println!("banto-alarm-server: backup-file=none");
            println!("banto-alarm-server: DB がまだ無いので、控えは作っていません");
            0
        }
        Err(err) => {
            eprintln!("banto-alarm-server: {err}");
            1
        }
    }
}

/// `set-aside-db`（モジュール doc）。終了コードを返す。
fn set_aside_db(args: Vec<OsString>) -> i32 {
    let (cli, protection) = match parse_place_args(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("banto-alarm-server: {message}");
            print_usage();
            return 2;
        }
    };
    // 確かめた握りは移し終えるまで持つ（`backup` と同じ）。
    let Some((config, place_guard)) = load_config(&cli, protection) else {
        return 1;
    };
    if !confirm_place(&place_guard) {
        return 1;
    }
    let moved = update::run_set_aside(&config.data_dir);
    drop(place_guard);
    match moved {
        Ok(Some(dir)) => {
            println!("banto-alarm-server: set-aside-dir={}", dir.display());
            println!(
                "banto-alarm-server: DB を退避しました（消していません）。次の起動で新しい DB を作ります"
            );
            0
        }
        Ok(None) => {
            println!("banto-alarm-server: set-aside-dir=none");
            println!("banto-alarm-server: DB が無いので、何も移していません");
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
    eprintln!("        banto-alarm-server identity-probe --issuer https://host:port");
    eprintln!(
        "        banto-alarm-server join-identity --aud <アプリの識別子> --username <管理者> [--issuer https://host:port --iss ID --tls-sha256 HEX --key-sha256 HEX] [--data-dir <path>] [--config <path>]"
    );
    eprintln!(
        "        banto-alarm-server restore --from <バックアップのファイル> [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
    );
    eprintln!(
        "        banto-alarm-server prepare-tls [--dns <名前>]... [--ip <IPv4>]... [--replace | --if-missing] [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
    );
    eprintln!(
        "        banto-alarm-server tls-fingerprint [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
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
        "  join-identity       停止中だけ。標準入力にアプリの秘密、管理者のパスワードの順で 1 行ずつ入力します（端末では非表示）"
    );
    eprintln!(
        "  prepare-tls         待ち受けの TLS の鍵と自己署名の証明書を置き場の tls に作り、SHA-256 の指紋を出す（管理者。SAN はコンピューター名と --dns・--ip。既にあれば --replace で置き換え。--if-missing は揃っていれば何も変えず指紋を出す）"
    );
    eprintln!("  tls-fingerprint     待ち受けに使う証明書の指紋・SAN・期限を出す（管理者）");
    eprintln!(
        "        banto-alarm-server check [--after-stop <db-state>] [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
    );
    eprintln!(
        "        banto-alarm-server backup | set-aside-db [--data-dir <path>] [--config <path>] [{ALLOW_UNPROTECTED_ARG}]"
    );
    eprintln!(
        "  check               更新の前に、サービスを止めずにこの版で起動できるか（置き場・設定・TLS の期限・DB の migration）を確かめる（管理者。何も変えない。db-migration=・db-state= の行を出す。--after-stop <止めた直後の db-state> なら rollback= の行も）"
    );
    eprintln!(
        "  backup              止まっている警報サーバーの DB の控えを backups に作り、backup-file= の行で出す（管理者。migration は当てない）"
    );
    eprintln!(
        "  set-aside-db        止まっている警報サーバーの DB を消さずに backups\\set-aside-<時刻> へ移し、set-aside-dir= の行で出す（管理者。次の起動で新しい DB を作る）"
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
        let restore = |args: &[&str]| parse_restore_args(args.iter().map(OsString::from));
        assert!(
            restore(&["--from", "b", "--allow-unprotected-place"])
                .unwrap()
                .allow_unprotected
        );
    }

    #[test]
    fn remote_join_needs_all_four_values_exactly_once() {
        let base = ["--aud", "alarm:0123456789abcdef", "--username", "owner"];
        let fields = [
            "--issuer",
            "https://hub:8723",
            "--iss",
            "id",
            "--tls-sha256",
            "tls",
            "--key-sha256",
            "key",
        ];
        let parse =
            |extra: &[&str]| parse_join_identity_args(base.iter().chain(extra).map(OsString::from));
        assert!(parse(&[]).unwrap().remote.is_none());
        let remote = parse(&fields).unwrap().remote.unwrap();
        assert_eq!(remote.issuer, "https://hub:8723");
        assert_eq!(remote.iss, "id");
        assert_eq!(remote.tls, "tls");
        assert_eq!(remote.key, "key");
        for i in (0..fields.len()).step_by(2) {
            let mut incomplete = fields.to_vec();
            incomplete.drain(i..i + 2);
            assert!(parse(&incomplete).is_err());
            let mut duplicate = fields.to_vec();
            duplicate.extend_from_slice(&fields[i..i + 2]);
            assert!(parse(&duplicate).is_err());
            let mut missing = fields.to_vec();
            missing.remove(i + 1);
            assert!(parse(&missing).is_err());
        }
        assert!(parse(&["--data-dir", "--issuer"]).is_err());
    }

    #[test]
    fn the_join_identity_arguments_are_read() {
        let parse = |args: &[&str]| parse_join_identity_args(args.iter().map(OsString::from));
        let args = parse(&[
            "--aud",
            "alarm:0123456789abcdef",
            "--username",
            "owner",
            "--data-dir",
            "d",
        ])
        .unwrap();
        assert_eq!(args.username, "owner");
        assert_eq!(args.aud, "alarm:0123456789abcdef");
        assert_eq!(args.cli.data_dir, Some(PathBuf::from("d")));
        for args in [
            &["--username", "owner"][..],
            &["--aud", "app"],
            &["--aud", "app", "--username", "owner", "--username", "other"],
            &[
                "--aud",
                "app",
                "--username",
                "owner",
                "--allow-unprotected-place",
            ],
            &[
                "--aud",
                "app",
                "--username",
                "owner",
                "--password",
                "sensitive",
            ],
            &["--aud", "app", "--username", "owner", "sensitive"],
        ] {
            assert!(!parse(args).unwrap_err().contains("sensitive"));
        }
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
    fn the_tls_arguments_are_read() {
        let parse =
            |args: &[&str], prepare| parse_tls_args(args.iter().map(OsString::from), prepare);
        let args = parse(
            &[
                "--dns",
                "a.example",
                "--ip",
                "10.0.0.1",
                "--dns",
                "b",
                "--replace",
                "--data-dir",
                "d",
            ],
            true,
        )
        .unwrap();
        assert_eq!(args.dns, vec!["a.example", "b"]);
        assert_eq!(args.ip, vec!["10.0.0.1"]);
        assert!(args.replace);
        assert_eq!(args.cli.data_dir, Some(PathBuf::from("d")));
        assert!(parse(&["--replace", "--replace"], true).is_err());
        assert!(parse(&["--dns"], true).is_err());
        // tls-fingerprint は作り方の引数を取らない。
        assert!(parse(&["--replace"], false).is_err());
        assert!(parse(&["--dns", "a"], false).is_err());
        assert!(
            parse(&["--allow-unprotected-place", "--data-dir", "d"], false)
                .unwrap()
                .allow_unprotected
        );
    }

    #[test]
    fn the_sans_are_the_computer_name_and_the_arguments() {
        let args = TlsArgs {
            dns: vec!["Alarm.Example".into()],
            ip: vec!["10.0.0.1".into()],
            ..TlsArgs::default()
        };
        let (sans, warnings) =
            tls_sans(&args, vec!["PC-01".into(), "alarm.example".into()]).unwrap();
        assert!(warnings.is_empty());
        let names: Vec<String> = sans.iter().map(ToString::to_string).collect();
        assert_eq!(
            names,
            vec![
                "DNS:pc-01",
                "DNS:alarm.example",
                "IP:10.0.0.1",
                "DNS:localhost",
                "IP:127.0.0.1"
            ]
        );
        // ループバックを引数でも書いたら 1 つにまとめる。
        let twice = TlsArgs {
            dns: vec!["LOCALHOST".into()],
            ip: vec!["127.0.0.1".into()],
            ..TlsArgs::default()
        };
        let (sans, _) = tls_sans(&twice, Vec::new()).unwrap();
        let names: Vec<String> = sans.iter().map(ToString::to_string).collect();
        assert_eq!(names, vec!["DNS:localhost", "IP:127.0.0.1"]);
        // 使えないコンピューター名は警告して飛ばし（ループバックだけ残る）、使えない引数は誤り。
        let (sans, warnings) = tls_sans(&TlsArgs::default(), vec!["PC_01".into()]).unwrap();
        let names: Vec<String> = sans.iter().map(ToString::to_string).collect();
        assert_eq!(names, vec!["DNS:localhost", "IP:127.0.0.1"]);
        assert_eq!(warnings.len(), 1);
        let bad = TlsArgs {
            ip: vec!["0.0.0.0".into()],
            ..TlsArgs::default()
        };
        assert!(tls_sans(&bad, Vec::new()).is_err());
    }

    #[test]
    fn wrong_arguments_are_refused() {
        assert!(parse(&["install"]).is_err());
        assert!(parse(&["--data-dir"]).is_err());
        assert!(parse(&["--data-dir", "a", "--data-dir", "b"]).is_err());
        assert!(parse(&["--data-dir", "a", "run"]).is_err());
    }
}
