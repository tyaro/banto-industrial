//! Windows サービス化（P7a、設計 §6「P7a で決めたこと」）。
//!
//! Hub・Hub のサイドカーと同じ共有 crate `banto-service-control` の手順を使う: サブコマンドは
//! `install` / `uninstall` / `run-service`。本体は [`AlarmProgram`]（`ServiceProgram`）として
//! `run_service` に渡し、登録・解除は `install_service` / `uninstall_service` の結果をこのファイルが
//! 文言にする（形は `banto-hub-sink` の `service.rs` と同じ）。
//!
//! ## サービス名・起動種別
//!
//! サービス名 `BantoAlarmServer`・表示名「Banto 警報サーバー」。起動種別は Hub・サイドカーと同じ
//! **手動開始**（`OnDemand`）、LocalSystem。Hub が先に上がっている必要はある（購読する）が、上がって
//! いなくても警報サーバーは Engine 単位の未接続で待つだけなので、SCM の依存関係には入れない
//! （依存関係は停止の順も縛り、Hub の再起動で警報サーバーまで止まる方が困る。サイドカーと同じ）。
//! 既に登録済みなら起動種別・実行ファイル・ACL は変えず、OS のシャットダウンの待ち時間
//! （PRESHUTDOWN）だけ揃える（共有 crate の振る舞い）。
//!
//! ## `install` は置き場も整える
//!
//! `install` は登録の**前に**既定の置き場 `<ProgramData>\BantoAlarmServer\` を作る・整える
//! （`banto_alarm_server_core::place::win::prepare_place`。断ったら登録しない）。管理者がメモ帳で
//! 設定ファイルを編集した後は `prepare-place` で整え直す（所有者がその管理者になり、起動の確かめで
//! 断られるため）。
//!
//! ## サービス ACL（`grant-service-acl`）は作らない
//!
//! サイドカーの `grant-service-acl` は、Hub のデスクトップシェルの「サービス」一覧から
//! `BantoHub Operators`（管理者でない利用者）にサイドカーを起動・停止させるためのもの。警報
//! サーバーには画面もシェルも無く（U4）、操作者のグループの話も無いので作らない。起動・停止は
//! 管理者の `Start-Service`・`Stop-Service` だけ。
//!
//! ## ログ
//!
//! サービスにはコンソールが無いので、core と依存 crate の `eprintln!`（標準出力・標準エラー出力）を
//! 置き場の `logs\banto-alarm-server-service.log` へ向け直す（`SetStdHandle`。Rust の標準出力・
//! 標準エラー出力は書くたびに `GetStdHandle` を呼ぶ。ChronoGazer の `stdio_log` と同じ前提）。置き場と
//! 中の機微な子（既存のログを含む）が保護されているのを確かめ、さらに `logs\` とログは**追記する
//! 同じハンドルで**本当のパス・所有者・DACL・リンク・ハードリンクを確かめてから書く（LocalSystem が、
//! 一般の利用者の作ったリンク・ハードリンクの先や、一般の利用者が読み書きできるログへ追記しない
//! ため。`open_service_log_in`）。確かめられなければログに何も書かず、起動もせずに SCM の終了
//! コード 2 だけが残る（管理者の PowerShell で `banto-alarm-server run` を実行すると、同じ確かめの
//! 理由がコンソールに出る）。行ごとの時刻は
//! 付けない（起動の行にだけ付ける。ChronoGazer のようなパイプで時刻を付ける形は後で共有の
//! crate にするとき）。ログのファイルのハンドルはプロセスの終わりまで閉じない（閉じた番号に
//! 遅れた書き手が書かないように。ChronoGazer の #598 監査 F4 と同じ）。
//!
//! ## 止め方
//!
//! SCM の STOP と OS の PRESHUTDOWN のどちらでも、コンソールの Ctrl-C と同じ
//! `RunningServer::shutdown` の順（HTTP を閉じて切り離した書き込みを待つ → Hub の購読 → 判定の
//! task → DB → 排他）で止める。PRESHUTDOWN の 30 秒を超えたら OS が打ち切る（書き込みは
//! トランザクションなので、途中で切れても DB は前の状態のまま）。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use banto_alarm_server_core::config::CliArgs;
use banto_alarm_server_core::place::{self, win::WindowsPlaceOps, Protection};
use banto_service_control::{
    dispatch_failure_lines, install_service, preshutdown_console_line, print_console_lines,
    run_service, uninstall_service, ConsoleLine, InstallError, InstallKind, InstallOutcome,
    ServiceContext, ServiceExit, ServiceProgram, ServiceSpec, ServiceStartKind, StopAttempt,
    StopSignal, UninstallError, UninstallOutcome, PRESHUTDOWN_TIMEOUT,
};

/// SCM 上のサービス名。
pub const SERVICE_NAME: &str = "BantoAlarmServer";
const SERVICE_DISPLAY_NAME: &str = "Banto 警報サーバー";
const SERVICE_DESCRIPTION: &str = "Hub のタグから運転の警報を判定し、確認（ACK）の状態と履歴を持ちます。設定とデータは %ProgramData%\\BantoAlarmServer にあります。docs/alarm-server/alarm-server-design.md 参照。";

/// ログ行と案内の先頭に付ける製品名。
const LABEL: &str = "banto-alarm-server";

/// `main.rs` のサブコマンド用リテラル（Hub・サイドカーと同じ綴り）。
pub const INSTALL_ARG: &str = "install";
pub const UNINSTALL_ARG: &str = "uninstall";
pub const RUN_SERVICE_ARG: &str = "run-service";
pub const PREPARE_PLACE_ARG: &str = "prepare-place";

/// SCM へ報告するサービス固有の終了コード: tokio のランタイムの構築・起動・実行に失敗した。
const EXIT_CODE_RUN_FAILED: u32 = 1;
/// SCM へ報告するサービス固有の終了コード: 置き場が保護されていない・設定が壊れている・
/// `tls_listen` の TLS の身元が無い・使えない・期限切れかまだ有効でない（直すまで起動しない）。
const EXIT_CODE_CONFIG: u32 = 2;

/// 止めるのにかかる見込み（banto の切り離した書き込みの待ち・[`WRITES_EXTRA_WAIT`]・購読と DB を
/// 閉じる余裕）。heartbeat はこれを刻みで割った回数まで checkpoint を進める。
///
/// [`WRITES_EXTRA_WAIT`]: banto_alarm_server_core::server::WRITES_EXTRA_WAIT
const EXPECTED_STOP: Duration = Duration::from_secs(60);

/// `BantoAlarmServer` の登録内容（新規登録の起動種別は手動、LocalSystem、起動引数は
/// `run-service`）。
fn alarm_service_spec(executable: PathBuf) -> ServiceSpec {
    ServiceSpec {
        name: SERVICE_NAME,
        display_name: SERVICE_DISPLAY_NAME,
        description: Some(SERVICE_DESCRIPTION),
        executable,
        launch_arguments: vec![OsString::from(RUN_SERVICE_ARG)],
        start_kind: ServiceStartKind::OnDemand,
        preshutdown_timeout: PRESHUTDOWN_TIMEOUT,
    }
}

/// 失敗の 1 行と、管理者権限の案内。
fn fail_lines(message: String) -> Vec<ConsoleLine> {
    vec![
        ConsoleLine::Stderr(message),
        ConsoleLine::Stderr(format!(
            "{LABEL}: 管理者権限の PowerShell から実行してください"
        )),
    ]
}

/// `install` の結果を利用者に出す行にする。
fn install_lines(
    exe_path: &Path,
    result: &Result<InstallOutcome, InstallError>,
) -> Vec<ConsoleLine> {
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(InstallError::Connect(err)) => {
            return fail_lines(format!(
                "{LABEL}: Service Control Manager への接続に失敗しました: {err}"
            ));
        }
        Err(InstallError::DeletePending) => {
            return fail_lines(format!(
                "{LABEL}: Windows サービス '{SERVICE_NAME}' の削除が保留中です。他のサービス管理ツールを閉じ、必要なら Windows を再起動してから再実行してください"
            ));
        }
        Err(InstallError::CheckDeletion(err)) => {
            return fail_lines(format!(
                "{LABEL}: Windows サービス '{SERVICE_NAME}' の削除保留状態を確認できませんでした: {err}（登録が残っている可能性があります）"
            ));
        }
        Err(InstallError::Create(err)) => {
            return fail_lines(format!("{LABEL}: サービスの登録に失敗しました: {err}"));
        }
    };
    let mut lines = Vec::new();
    match outcome.kind {
        InstallKind::AlreadyRegistered => {
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}: Windows サービス '{SERVICE_NAME}' は既に登録されています（起動種別・実行ファイル・ACL は変更していません）"
            )));
            lines.push(preshutdown_console_line(LABEL, &outcome.preshutdown));
        }
        InstallKind::Created => {
            if let Some(err) = &outcome.description_error {
                lines.push(ConsoleLine::Stderr(format!(
                    "{LABEL}: サービスの説明文の設定に失敗しました（登録自体は完了）: {err}"
                )));
            }
            lines.push(preshutdown_console_line(LABEL, &outcome.preshutdown));
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}: Windows サービス '{SERVICE_NAME}' を登録しました"
            )));
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}:   表示名: {SERVICE_DISPLAY_NAME}"
            )));
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}:   実行ファイル: {}",
                exe_path.display()
            )));
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}:   起動種別: 手動（Demand）"
            )));
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}: 設定ファイル（{}）を %ProgramData%\\{}\\ に置き（管理者のメモ帳で作って編集した後に {} を実行）、\
                 `{LABEL} join-identity --aud <アプリの識別子> --username <管理者>` で共通認証に参加してから `Start-Service {SERVICE_NAME}` してください",
                banto_alarm_server_core::config::CONFIG_FILE_NAME,
                place::PRODUCT_DIR,
                place::PREPARE_COMMAND
            )));
        }
    }
    lines
}

/// `uninstall` の結果を利用者に出す行にする（停止の要求の成功・状態の読み取りの失敗は何も
/// 出さない）。置き場（設定・DB・ログ）は消さない。
fn uninstall_lines(result: &Result<UninstallOutcome, UninstallError>) -> Vec<ConsoleLine> {
    let stop_line = |stop: &StopAttempt| match stop {
        StopAttempt::StopFailed(err) => Some(ConsoleLine::Stderr(format!(
            "{LABEL}: サービスの停止に失敗しました: {err}"
        ))),
        StopAttempt::NotRunning | StopAttempt::StopRequested | StopAttempt::QueryFailed(_) => None,
    };
    match result {
        Ok(outcome) => {
            let mut lines: Vec<ConsoleLine> = stop_line(&outcome.stop).into_iter().collect();
            lines.push(ConsoleLine::Stdout(format!(
                "{LABEL}: Windows サービス '{SERVICE_NAME}' の登録を解除しました（%ProgramData%\\{}\\ の設定・データは残しています）",
                place::PRODUCT_DIR
            )));
            lines
        }
        Err(UninstallError::Connect(err)) => fail_lines(format!(
            "{LABEL}: Service Control Manager への接続に失敗しました: {err}"
        )),
        Err(UninstallError::NotInstalled) => fail_lines(format!(
            "{LABEL}: サービス '{SERVICE_NAME}' は登録されていません"
        )),
        Err(UninstallError::Open(err)) => fail_lines(format!(
            "{LABEL}: サービス '{SERVICE_NAME}' を開けませんでした: {err}"
        )),
        Err(UninstallError::Delete { stop, error }) => {
            let mut lines: Vec<ConsoleLine> = stop_line(stop).into_iter().collect();
            lines.extend(fail_lines(format!(
                "{LABEL}: サービスの登録解除に失敗しました: {error}"
            )));
            lines
        }
    }
}

/// 置き場を作る・整える（`prepare-place` と `install` の前半）。成功なら `true`。
fn prepare_place() -> bool {
    match place::win::prepare_place() {
        Ok(lines) => {
            print_console_lines(
                &lines
                    .into_iter()
                    .map(|line| ConsoleLine::Stdout(format!("{LABEL}: {line}")))
                    .collect::<Vec<_>>(),
            );
            true
        }
        Err(lines) => {
            let mut out: Vec<ConsoleLine> = lines
                .into_iter()
                .map(|line| ConsoleLine::Stderr(format!("{LABEL}: {line}")))
                .collect();
            out.push(ConsoleLine::Stderr(format!(
                "{LABEL}: 管理者権限の PowerShell から実行してください"
            )));
            print_console_lines(&out);
            false
        }
    }
}

/// `prepare-place`（管理者）。終了コードを返す。
pub fn prepare_place_command() -> i32 {
    if prepare_place() {
        0
    } else {
        1
    }
}

/// `install`（管理者）: 置き場を整えてから Windows サービスとして登録する。終了コードを返す。
pub fn install() -> i32 {
    let exe_path = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            print_console_lines(&fail_lines(format!(
                "{LABEL}: 自身の実行ファイルパスの取得に失敗しました: {err}"
            )));
            return 1;
        }
    };
    if !prepare_place() {
        eprintln!("{LABEL}: 置き場を整えられないので、サービスは登録していません");
        return 1;
    }
    let result = install_service(&alarm_service_spec(exe_path.clone()));
    print_console_lines(&install_lines(&exe_path, &result));
    i32::from(result.is_err())
}

/// `uninstall`（管理者）: 実行中なら止めてから登録を解除する。終了コードを返す。
pub fn uninstall() -> i32 {
    let result = uninstall_service(SERVICE_NAME);
    print_console_lines(&uninstall_lines(&result));
    i32::from(result.is_err())
}

/// SCM がサービス開始時に呼ぶ内部の入口（`run-service`）。SCM の外で実行されたら案内を出して 1。
pub fn run_service_dispatcher() -> i32 {
    match run_service(AlarmProgram::default()) {
        Ok(()) => 0,
        Err(err) => {
            for line in dispatch_failure_lines(LABEL, &err) {
                eprintln!("{line}");
            }
            1
        }
    }
}

/// 既定の置き場を確かめてから、`logs\` のサービスのログを追記で開く（モジュール doc「ログ」）。
fn open_service_log() -> Result<std::fs::File, String> {
    let place_dir = place::default_place(&place::win::program_data()?);
    open_service_log_in(&place_dir)
}

/// [`open_service_log`] の本体（試験は一時の置き場）。LocalSystem が追記する前に:
///
/// 1. 置き場と中の設定ファイル・機微な子（既存の `logs\` とログを含む）を、読む側と同じ規則で
///    確かめる（`place::check_place`）。
/// 2. 置き場を辿らずに握り、そのハンドルを基準に `logs\` を作る（継承の ACL）・開き、
///    **開いた同じハンドルで**本当のパスと保護を確かめる。
/// 3. `logs\` のハンドルを基準にログを追記で開き（`ManagedDir::open_append`: リンク・フォルダ・
///    ハードリンクを断る）、**開いた同じハンドルで**本当のパスと保護（所有者・他者の許可・
///    null DACL）を確かめる。
///
/// どれか 1 つでも通らなければ、何も書かずに理由を返す（呼ぶ側は終了コード 2 で止める）。
fn open_service_log_in(place_dir: &Path) -> Result<std::fs::File, String> {
    use banto_alarm_server_core::place::{handle_problems, Expect};
    use banto_safe_root::acl::{final_path_of_file, pin_dir, security_of_file};
    use banto_safe_root::root::ManagedDir;

    let problems_text = |path: &Path, problems: &[place::Problem]| {
        format!(
            "{} が保護されていません: {}",
            path.display(),
            problems
                .iter()
                .map(place::Problem::text)
                .collect::<Vec<_>>()
                .join("・")
        )
    };
    place::check_place(&WindowsPlaceOps, place_dir).map_err(|err| err.lines().join(" "))?;
    let dir = pin_dir(place_dir)
        .map_err(|err| err.to_string())?
        .ok_or("置き場がありません")?;
    let security = dir.security().map_err(|err| err.to_string())?;
    let problems = handle_problems(place_dir, dir.final_path(), &security, Expect::Dir);
    if !problems.is_empty() {
        return Err(problems_text(place_dir, &problems));
    }
    // 置き場のハンドルを基準に作る・開く（継承の ACL。パスを解決し直さない）。
    let logs = match dir
        .create_child_dir(place::LOGS_DIR, None)
        .map_err(|err| err.to_string())?
    {
        Some(logs) => logs,
        None => dir
            .open_child_dir(place::LOGS_DIR)
            .map_err(|err| err.to_string())?
            .ok_or("logs を開けません")?,
    };
    let logs_path = place_dir.join(place::LOGS_DIR);
    let security = logs.security().map_err(|err| err.to_string())?;
    let problems = handle_problems(
        &dir.final_path().join(place::LOGS_DIR),
        logs.final_path(),
        &security,
        Expect::Dir,
    );
    if !problems.is_empty() {
        return Err(problems_text(&logs_path, &problems));
    }
    let logs_real = logs.final_path().to_path_buf();
    let logs = ManagedDir::from_pinned(logs);
    let path = logs_path.join(place::SERVICE_LOG_FILE_NAME);
    let file = logs
        .open_append(place::SERVICE_LOG_FILE_NAME, true)
        .map_err(|err| format!("{} を開けません: {err}", path.display()))?;
    let security = security_of_file(&file).map_err(|err| err.to_string())?;
    let real = final_path_of_file(&file).map_err(|err| err.to_string())?;
    let problems = handle_problems(
        &logs_real.join(place::SERVICE_LOG_FILE_NAME),
        &real,
        &security,
        Expect::File,
    );
    if !problems.is_empty() {
        // 確かめたハンドルを閉じるだけで、何も書かない。
        return Err(problems_text(&path, &problems));
    }
    Ok(file)
}

/// 標準出力・標準エラー出力を `file` へ向け直す。ハンドルは閉じない（モジュール doc「ログ」）。
fn redirect_stdio(file: std::fs::File) -> Result<(), String> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    let handle = file.into_raw_handle();
    // SAFETY: `handle` は今開いた、プロセスの終わりまで閉じないファイルのハンドル。
    let ok = unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, handle) != 0 && SetStdHandle(STD_ERROR_HANDLE, handle) != 0
    };
    if ok {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

/// 起動の行に付ける今の時刻（ローカル。取れなければ UTC）。
fn now_text() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.offset()
    )
}

/// 警報サーバーのサービス本体（共有ランナーに渡す）。
#[derive(Default)]
struct AlarmProgram {
    /// ログを開けなかった（置き場・ログの保護を確かめられなかった）。`run` は起動せず終了
    /// コード 2 で止める（書き先が無いので理由はログに出ない。管理者の PowerShell で
    /// `banto-alarm-server run` を実行すると、同じ確かめの理由がコンソールに出る）。
    log_refused: bool,
}

impl ServiceProgram for AlarmProgram {
    fn service_name(&self) -> &str {
        SERVICE_NAME
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn open_log(&mut self) {
        // 開けなければ追記せず、`run` が終了コード 2 で止める（SCM の終了コードで分かる）。
        match open_service_log() {
            Ok(file) => {
                if redirect_stdio(file).is_ok() {
                    eprintln!(
                        "{LABEL}: ===== {} 版 {} を Windows サービスとして起動します =====",
                        now_text(),
                        banto_alarm_server_core::VERSION
                    );
                }
            }
            Err(_) => self.log_refused = true,
        }
    }

    fn log_error(&self, line: &str) {
        eprintln!("{line}");
    }

    fn run(&self, ctx: &ServiceContext) -> ServiceExit {
        if self.log_refused {
            return ServiceExit::Specific(EXIT_CODE_CONFIG);
        }
        // サービスは常に既定の置き場を、保護を確かめて読む（引数は `run-service` に固定）。
        // 確かめた置き場は止まるまで握る（`place` のモジュール doc「使い終えるまで握る」）。
        let (config, _place_guard) = match place::load(&CliArgs::default(), Protection::Required)
            .and_then(|(config, guard)| guard.confirm_data_dir().map(|()| (config, guard)))
        {
            Ok(loaded) => loaded,
            Err(err) => {
                for line in err.lines() {
                    eprintln!("{LABEL}: {line}");
                }
                return ServiceExit::Specific(EXIT_CODE_CONFIG);
            }
        };
        // TLS の待ち受け（`tls_listen`、P7b-3）の身元。無い・保護されていない・期限切れ・まだ
        // 有効でないなら、置き場・設定と同じく直すまで起動しない（終了コード 2）。
        let tls = match place::tls::listen_identity(
            &CliArgs::default(),
            &config,
            Protection::Required,
            place::tls::now_unix(),
        ) {
            Ok(loaded) => loaded.map(|loaded| loaded.identity),
            Err(err) => {
                for line in err.lines() {
                    eprintln!("{LABEL}: {line}");
                }
                return ServiceExit::Specific(EXIT_CODE_CONFIG);
            }
        };
        ctx.set_expected_stop(EXPECTED_STOP);
        let runtime = match tokio::runtime::Runtime::new() {
            Ok(runtime) => runtime,
            Err(err) => {
                eprintln!("{LABEL}: tokio のランタイムを作れません: {err}");
                return ServiceExit::Specific(EXIT_CODE_RUN_FAILED);
            }
        };
        // ランタイムは先に預け、Stopped の報告の後で落とす（サイドカーと同じ）。
        let runtime = ctx.hold_until_stopped(runtime);
        let result = runtime.block_on(async {
            let server = banto_alarm_server_core::start_with_tls(config, tls).await?;
            // 起動中に STOP / PRESHUTDOWN が来ていたら Running を報告せず、そのまま止める。
            if ctx.report_running() {
                eprintln!("{LABEL}: Windows サービスとして起動しました");
                for line in server.started_lines() {
                    eprintln!("{LABEL}: {line}");
                }
            }
            let notice = ctx.stopped().await;
            eprintln!("{LABEL}: 停止します（{:?}）", notice.signal);
            let result = server.shutdown().await;
            let elapsed = notice.received_at.elapsed();
            // 計測行を書けなくても停止の結果は変えない。
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "{}",
                shutdown_timing_line(notice.signal, elapsed, result.is_ok())
            );
            result.map_err(banto_alarm_server_core::RunError::Serve)
        });
        match result {
            Ok(()) => {
                eprintln!("{LABEL}: Windows サービスを停止しました");
                ServiceExit::Success
            }
            Err(err) => {
                eprintln!("{LABEL}: {err}");
                ServiceExit::Specific(EXIT_CODE_RUN_FAILED)
            }
        }
    }
}

/// ハンドラの初回通知からサーバー本体の shutdown 完了まで。SCM への Stopped
/// 報告は含まない。30 秒との比較は参考値。報告用の余裕を使った場合も区別する。
/// 予算は丸め前の値で判定し、表示だけ ms に切り上げる。
fn shutdown_timing_line(signal: StopSignal, elapsed: Duration, success: bool) -> String {
    let elapsed_ms = elapsed.as_nanos().div_ceil(1_000_000);
    let result = if success { "ok" } else { "error" };
    let timing = match signal {
        StopSignal::ServiceStop => "not_applicable",
        StopSignal::OsPreshutdown if elapsed > PRESHUTDOWN_TIMEOUT => "exceeded",
        StopSignal::OsPreshutdown if !success => "failed",
        StopSignal::OsPreshutdown
            if elapsed > banto_service_control::stop_work_budget(PRESHUTDOWN_TIMEOUT) =>
        {
            "in_report_margin"
        }
        StopSignal::OsPreshutdown => "within_work_budget",
    };
    format!(
        "{LABEL}: server_shutdown signal={signal:?} elapsed_ms={elapsed_ms} result={result} server_timing={timing} scm_stopped=not_measured"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use banto_service_control::PreshutdownReport;

    #[test]
    fn shutdown_timing_distinguishes_work_budget_report_margin_and_timeout() {
        let limit = Duration::from_secs(30);
        let os = StopSignal::OsPreshutdown;
        assert!(shutdown_timing_line(os, Duration::from_secs(27), true)
            .contains("server_timing=within_work_budget"));
        assert_eq!(
            shutdown_timing_line(os, limit, true),
            "banto-alarm-server: server_shutdown signal=OsPreshutdown elapsed_ms=30000 result=ok server_timing=in_report_margin scm_stopped=not_measured"
        );
        assert!(
            shutdown_timing_line(os, limit + Duration::from_nanos(1), true)
                .contains("elapsed_ms=30001 result=ok server_timing=exceeded")
        );
        assert!(shutdown_timing_line(os, Duration::from_millis(1), false)
            .contains("elapsed_ms=1 result=error server_timing=failed"));
        assert!(
            shutdown_timing_line(StopSignal::ServiceStop, limit, true).contains(
                "signal=ServiceStop elapsed_ms=30000 result=ok server_timing=not_applicable"
            )
        );
    }

    fn out(text: &str) -> ConsoleLine {
        ConsoleLine::Stdout(text.to_string())
    }

    fn err(text: &str) -> ConsoleLine {
        ConsoleLine::Stderr(text.to_string())
    }

    const ADMIN: &str = "banto-alarm-server: 管理者権限の PowerShell から実行してください";

    fn exe() -> PathBuf {
        PathBuf::from(r"C:\Program Files\BantoAlarmServer\banto-alarm-server.exe")
    }

    #[test]
    fn the_registration_is_manual_start_with_run_service() {
        let spec = alarm_service_spec(exe());
        assert_eq!(spec.name, "BantoAlarmServer");
        assert_eq!(spec.display_name, "Banto 警報サーバー");
        assert_eq!(spec.description, Some(SERVICE_DESCRIPTION));
        assert_eq!(spec.executable, exe());
        assert_eq!(spec.launch_arguments, vec![OsString::from("run-service")]);
        assert_eq!(spec.start_kind, ServiceStartKind::OnDemand);
        assert_eq!(spec.preshutdown_timeout, PRESHUTDOWN_TIMEOUT);
    }

    #[test]
    fn install_lines_for_a_new_and_an_existing_registration() {
        let created = install_lines(
            &exe(),
            &Ok(InstallOutcome {
                kind: InstallKind::Created,
                description_error: None,
                preshutdown: PreshutdownReport::Applied("PRESHUTDOWN の行".to_string()),
            }),
        );
        assert_eq!(created[0], out("banto-alarm-server: PRESHUTDOWN の行"));
        assert_eq!(
            created[1],
            out("banto-alarm-server: Windows サービス 'BantoAlarmServer' を登録しました")
        );
        assert!(
            matches!(created.last(), Some(ConsoleLine::Stdout(text))
                if text.contains("prepare-place") && text.contains("join-identity")
                    && text.contains("Start-Service BantoAlarmServer")),
            "{created:?}"
        );
        let existing = install_lines(
            &exe(),
            &Ok(InstallOutcome {
                kind: InstallKind::AlreadyRegistered,
                description_error: None,
                preshutdown: PreshutdownReport::Applied("PRESHUTDOWN の行".to_string()),
            }),
        );
        assert_eq!(existing.len(), 2);
        assert!(
            matches!(&existing[0], ConsoleLine::Stdout(text) if text.contains("既に登録")),
            "{existing:?}"
        );
    }

    #[test]
    fn install_failures_are_errors_with_the_admin_guide() {
        for error in [
            InstallError::Connect("os error 5".to_string()),
            InstallError::Create("os error 1073".to_string()),
            InstallError::DeletePending,
            InstallError::CheckDeletion("read denied".to_string()),
        ] {
            let lines = install_lines(&exe(), &Err(error));
            assert!(lines
                .iter()
                .all(|line| matches!(line, ConsoleLine::Stderr(_))));
            assert_eq!(lines.last(), Some(&err(ADMIN)));
        }
    }

    #[test]
    fn uninstall_lines_keep_the_place() {
        let lines = uninstall_lines(&Ok(UninstallOutcome {
            stop: StopAttempt::StopRequested,
        }));
        assert!(
            matches!(&lines[..], [ConsoleLine::Stdout(text)] if text.contains("残しています")),
            "{lines:?}"
        );
        assert_eq!(
            uninstall_lines(&Err(UninstallError::NotInstalled)),
            vec![
                err("banto-alarm-server: サービス 'BantoAlarmServer' は登録されていません"),
                err(ADMIN),
            ]
        );
        let lines = uninstall_lines(&Err(UninstallError::Delete {
            stop: StopAttempt::StopFailed("os error 1061".to_string()),
            error: "os error 1072".to_string(),
        }));
        assert_eq!(lines.len(), 3);
    }

    /// 普通に作った（継承の ACL の）置き場では、ログを開かず何も作らない。管理者でなくても走る。
    #[test]
    fn the_log_is_not_opened_in_an_unprotected_place() {
        let base = tempfile::tempdir().unwrap();
        let place_dir = base.path().join(place::PRODUCT_DIR);
        std::fs::create_dir(&place_dir).unwrap();
        let place_dir = std::fs::canonicalize(&place_dir).unwrap();
        let place_dir = PathBuf::from(
            place_dir
                .to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_string(),
        );
        assert!(open_service_log_in(&place_dir).is_err());
        assert!(!place_dir.join(place::LOGS_DIR).exists());
    }

    /// 追記に開いたログ（共有は読み取りだけ）があっても、確かめの開き方（属性と記述子だけ・
    /// 共有は読み書き）は開ける（サービスがログを開いた後に `place::load` が `logs\` を確かめる）。
    /// 管理者でなくても走る。
    #[test]
    fn the_check_open_coexists_with_the_open_log() {
        use banto_alarm_server_core::place::PlaceOps;
        let base = tempfile::tempdir().unwrap();
        let pinned = banto_safe_root::acl::pin_dir(base.path()).unwrap().unwrap();
        let logs = banto_safe_root::root::ManagedDir::from_pinned(pinned);
        let held = logs
            .open_append(place::SERVICE_LOG_FILE_NAME, true)
            .unwrap();
        let dir = WindowsPlaceOps.pin_dir(base.path()).unwrap().unwrap();
        let child = WindowsPlaceOps
            .open_child(&dir, place::SERVICE_LOG_FILE_NAME)
            .unwrap()
            .unwrap();
        assert!(!WindowsPlaceOps.dir_security(&child).unwrap().is_dir);
        // 追記のハンドルから記述子を読める（`open_service_log_in` が使う）。
        let security = banto_safe_root::acl::security_of_file(&held).unwrap();
        assert_eq!(security.links, 1);
        drop(held);
    }

    /// 昇格した管理者か。`CI` があるのに管理者でなければ panic（core の `place` の試験と同じ）。
    fn is_elevated_admin(test: &str) -> bool {
        let admin = banto_service_elev::is_current_process_admin().unwrap_or(false);
        if !admin && std::env::var_os("CI").is_some() {
            panic!("{test}: CI なのに昇格した管理者ではない");
        }
        if !admin {
            eprintln!("skip {test}: 保護された置き場は管理者でしか作れない（CI で確かめる）");
        }
        admin
    }

    /// 整えた置き場ではログを作って開け、新しく作ったログは確かめを通る。既存のログ・`logs\` が
    /// 一般の利用者に開ける・ハードリンクなら追記せずに断り、`prepare-place` の後はまた開ける。
    /// 管理者でしか走らない（CI）。
    #[test]
    fn the_log_is_appended_only_when_it_and_its_folder_are_protected() {
        use std::io::Write;
        if !is_elevated_admin("the_log_is_appended_only_when_it_and_its_folder_are_protected") {
            return;
        }
        let base = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(base.path()).unwrap();
        let base = PathBuf::from(
            base.to_string_lossy()
                .trim_start_matches(r"\\?\")
                .to_string(),
        );
        place::win::prepare_place_in(&base).unwrap();
        let place_dir = base.join(place::PRODUCT_DIR);
        let logs = place_dir.join(place::LOGS_DIR);
        let log = logs.join(place::SERVICE_LOG_FILE_NAME);
        let mut file = open_service_log_in(&place_dir).unwrap();
        file.write_all(b"first\n").unwrap();
        drop(file);
        let grant_users = |path: &Path| {
            let status = std::process::Command::new("icacls")
                .arg(path)
                .arg("/grant")
                .arg("*S-1-5-32-545:(M)")
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "icacls {}", path.display());
        };
        for exposed in [&log, &logs] {
            grant_users(exposed);
            let before = std::fs::read(&log).unwrap();
            let refused = open_service_log_in(&place_dir).unwrap_err();
            assert!(refused.contains("保護されていません"), "{refused}");
            assert_eq!(std::fs::read(&log).unwrap(), before, "断ったのに書いた");
            place::win::prepare_place_in(&base).unwrap();
            drop(open_service_log_in(&place_dir).unwrap());
        }
        // ハードリンクのログ（置き場の外の名前と中身を共有する）は開かず、直しもしない。
        std::fs::remove_file(&log).unwrap();
        let outside = base.join("outside.txt");
        std::fs::write(&outside, b"outside\n").unwrap();
        std::fs::hard_link(&outside, &log).unwrap();
        assert!(open_service_log_in(&place_dir).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside\n");
        assert!(place::win::prepare_place_in(&base).is_err());
        std::fs::remove_file(&log).unwrap();
    }
}
