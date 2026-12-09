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
//! 標準エラー出力は書くたびに `GetStdHandle` を呼ぶ。ChronoGazer の `stdio_log` と同じ前提）。置き場が
//! 保護されているのを確かめてから開く（LocalSystem が、一般の利用者の作ったリンクの先へ追記しない
//! ため）。確かめられなければログは開かず、SCM の終了コード 2 だけが残る（管理者の PowerShell で
//! `banto-alarm-server run` を実行すると、同じ確かめの理由がコンソールに出る）。行ごとの時刻は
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
    UninstallError, UninstallOutcome, PRESHUTDOWN_TIMEOUT,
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
/// SCM へ報告するサービス固有の終了コード: 置き場が保護されていない・設定が壊れている
/// （直すまで起動しない）。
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
                 `{LABEL} create-admin --username <名前>` で最初の管理者を作ってから `Start-Service {SERVICE_NAME}` してください",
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
    match run_service(AlarmProgram) {
        Ok(()) => 0,
        Err(err) => {
            for line in dispatch_failure_lines(LABEL, &err) {
                eprintln!("{line}");
            }
            1
        }
    }
}

/// 置き場を確かめてから、`logs\` のサービスのログを追記で開く（モジュール doc「ログ」）。
fn open_service_log() -> Result<std::fs::File, String> {
    use banto_safe_root::acl::pin_dir;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    /// `FILE_FLAG_OPEN_REPARSE_POINT`（リンクを辿らずにそのものを開く）。
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    /// `FILE_ATTRIBUTE_REPARSE_POINT`。
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let place_dir = place::default_place(&place::win::program_data()?);
    place::check_place_dir(&WindowsPlaceOps, &place_dir).map_err(|err| err.lines().join(" "))?;
    let dir = pin_dir(&place_dir)
        .map_err(|err| err.to_string())?
        .ok_or("置き場がありません")?;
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
    if logs.info().is_reparse_point || !logs.info().is_dir {
        return Err("logs がフォルダではないかリンクです".to_string());
    }
    // logs を握っている間（名前の変更・削除はできない）に、その本当のパスの下を開く。
    let path = logs.final_path().join(place::SERVICE_LOG_FILE_NAME);
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .map_err(|err| format!("{} を開けません: {err}", path.display()))?;
    let meta = file.metadata().map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!("{} がファイルではないかリンクです", path.display()));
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
struct AlarmProgram;

impl ServiceProgram for AlarmProgram {
    fn service_name(&self) -> &str {
        SERVICE_NAME
    }

    fn label(&self) -> &str {
        LABEL
    }

    fn open_log(&mut self) {
        // 開けなければ書き先が無いだけ（SCM の終了コードで分かる）。
        if let Ok(file) = open_service_log() {
            if redirect_stdio(file).is_ok() {
                eprintln!(
                    "{LABEL}: ===== {} 版 {} を Windows サービスとして起動します =====",
                    now_text(),
                    banto_alarm_server_core::VERSION
                );
            }
        }
    }

    fn log_error(&self, line: &str) {
        eprintln!("{line}");
    }

    fn run(&self, ctx: &ServiceContext) -> ServiceExit {
        // サービスは常に既定の置き場を、保護を確かめて読む（引数は `run-service` に固定）。
        let config = match place::load(&CliArgs::default(), Protection::Required) {
            Ok(config) => config,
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
            let server = banto_alarm_server_core::start(config).await?;
            // 起動中に STOP / PRESHUTDOWN が来ていたら Running を報告せず、そのまま止める。
            if ctx.report_running() {
                eprintln!(
                    "{LABEL}: Windows サービスとして起動しました（http://{}）",
                    server.local_addr()
                );
            }
            let notice = ctx.stopped().await;
            eprintln!("{LABEL}: 停止します（{:?}）", notice.signal);
            server
                .shutdown()
                .await
                .map_err(banto_alarm_server_core::RunError::Serve)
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

#[cfg(test)]
mod tests {
    use super::*;
    use banto_service_control::PreshutdownReport;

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
                if text.contains("prepare-place") && text.contains("create-admin")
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
}
