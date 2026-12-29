//! T14-1（docs/archive/banto-hub-t14-design.md §3「D1 — HubRuntime ライブラリ化」・
//! §12「T14-1」）: banto-hub の起動〜シャットダウンの共通シーケンス
//! （旧 `bin/banto_hub/hub_run.rs` の `run(shutdown)`、
//! docs/hub/tag-server-design.md §8「常駐」）を、bin 側の composition root から
//! この lib クレート（`banto_hub_core`）の再利用可能ランタイムへ抽出した
//! もの。
//! I6: LAN TLS は明示指定時だけ別の証明書で起動する。DB を開く前に bind し、
//! 平文の loopback IP 限定と証明書の有効期限を確認してから通常のルーターを提供する。
//!
//! [`HubRuntime::start`] はコンソールモード（`bin/banto-hub.rs`が唯一の
//! 起動経路であることは変わらない - 設計 §3.1）と Windows サービスモード
//! （`bin/banto_hub/win_service.rs`）の**両方**から呼ばれる。両者の違いは
//! 「何をもって停止シグナルとするか」だけ - コンソールモードは Ctrl-C
//! （`tokio::signal::ctrl_c`）、サービスモードは SCM からの停止コントロール
//! （`win_service`の `ServiceControl::Stop`ハンドラが叩く
//! `tokio::sync::Notify`）。旧 `run(shutdown: impl Future<Output = ()>)`は
//! この違いを1つの関数に閉じ込めていたが、T14-1 でランタイムを再利用可能な
//! ライブラリ API にするため**制御を反転**した:
//! [`HubRuntime::start`]が構築してサーバー稼働状態の[`RunningHub`]を返し、
//! 各ホストは自分の停止トリガーを待ってから[`RunningHub::shutdown`]を呼ぶ
//! （「構築 → shutdown 待機 → teardown」というホスト側のループ自体は
//! 変わらない - DB初期化・各サービス構築・`CollectorManager::commit_catalog`・
//! MQTT/gRPC起動・axumサーバー起動・シャットダウン順序という本体のロジックは
//! 元どおりこの1ファイルにしかない）。
//!
//! 出力は `crate::hub_log::log_line`/`log_err_line`経由（`println!`/
//! `eprintln!`の薄いラッパー - `hub_log`のモジュール doc 参照。T14-1 で
//! bin 側からこの lib クレートへ移設した - このモジュールは lib にあるため
//! bin 側限定だった旧 `hub_log`を直接参照できなかった）。コンソールモードでは
//! 元の `println!`/`eprintln!`直書きと出力内容は一切変わらない。
//!
//! ## 環境変数の読み取り位置（T14-1 で変更）
//!
//! `BANTO_DB`/`BANTO_ALLOW_SETUP`/`PORT`/`BANTO_BIND`/`BANTO_HUB_DATA`の
//! 読み取りは、旧 `hub_run::run`ではこのシーケンス自身が行っていたが、
//! T14-1 でホスト側（`bin/banto-hub.rs`・`bin/banto_hub/win_service.rs`）へ
//! 移した - 将来のデスクトップホスト（env なしで設定できる）を見据えた
//! 設計判断（docs/archive/banto-hub-t14-design.md §3）。**このモジュール自身は
//! 環境変数を一切読まない** - ホストが読み取り結果を[`HubConfig`]に詰めて
//! 渡す。読み取りロジック自体（既定値・レイヤー順）は現行と1バイトも
//! 変えていない - 各ホストのモジュール doc 参照。
//!
//! port/bind/data_dir は settings の永続値との重ね合わせ（[`HubConfig`]の
//! `*_override`フィールドが `None` なら settings 側、`Some`なら env 側が
//! 勝つ）が必要なため、この重ね合わせ自体は（settings を読む都合上）
//! 引き続きこの中で行う（[`HubRuntime::start`]参照）。
//!
//! ## T17-1 での唯一の例外（docs/hub/banto-hub-t17-design.md §3「T17-1」・P2）
//!
//! 上記の「このモジュール自身は環境変数を一切読まない」原則に対し、
//! [`HubRuntime::start`]は profile 排他（[`crate::profile_lock`]）の
//! ためだけに`BANTO_HUB_ROOT`/`ProgramData`/`XDG_DATA_HOME`/`HOME`を読む -
//! [`HubConfig`]の`db_path`/`data_dir_override`は`BANTO_DB`/
//! `BANTO_HUB_DATA`で任意の場所へ上書きできてしまう（ホストが渡した値を
//! そのまま使う既存契約）ため、そこから逆算した場所に profile ロックを
//! 置くと「排他の対象にしている場所」と「実際にホストが読み書きする
//! DB/data」が食い違い得る。profile 排他は「同じ machine の同じ
//! `<profile-id>`を同時に2プロセスが運転しない」という安全機構
//! （desktop-plan §13 の最重要リスク）そのものなので、`db_path`/
//! `data_dir_override`の個別上書きとは独立に、常に
//! `crate::profile_paths::resolve_hub_root`が返す**同じ**正準ディレクトリを
//! 参照する必要がある - そのため、この1箇所だけ例外的に env を直接読む
//! （`crate::profile_paths::build_hub_config_from_env`が読む env と同じ
//! 変数・同じ優先順位関数を再利用するので、同一プロセス内で両者が食い違う
//! ことはない）。
//!
//! ## 起動シーケンス
//!
//! init_db → 各サービス構築 → `HubSessions` 構築（T2-2、設計 §6-5。
//! `CollectorManager` の外で生存するブローカーセッション directory）→
//! `BrokerSimRegistry` 構築（T9-2、docs/archive/ux-plan.md §1。同じく
//! `CollectorManager` の外で生存する broker シミュレータ registry）→
//! `CollectorManager::commit_catalog`（起動時1回、catalog だけ。収集の開始は
//! ホストが [`RunningHub::controller`] から行う - T14-3）→ tstore 剪定
//! （起動時1回 + 24h 周期、設計 §3.3・保持既定7日）→ 監査ログ剪定
//! （起動時1回 + tstore と同じ24h周期タスクに相乗り、
//! docs/hub/banto-hub-remaining-plan.md P3-a 追補・2026-08-12。banto-hub は
//! 24/7 常駐のヘッドレスサーバーで、chronogazer/relay-wright のような
//! 「人間が頻繁に再起動するデスクトップアプリ」ではないため、
//! chronogazer/relay-wright と同じ「起動時 + list実行時 opportunistic の
//! みで専用の周期タスクは持たない」だけでは、監査ログ画面を長期間開かず
//! 再起動もしない運用で剪定が実質発火しない。[`audit_prune_once`]の
//! doc comment参照）→ `MqttPublisher`構築 +
//! settings の永続値を`apply`（T3、設計 §5.3。`mqtt.enabled=false`なら
//! 何も起動しない）→ `GrpcServer`構築 + settings の永続値を`apply`（T4、
//! 設計 §5.4。`grpc.enabled=false`(既定)なら bind しない）→ axum サーバー
//! 起動 → [`RunningHub`]を返す（旧: `shutdown`待機まで一括してから戻って
//! いたが、T14-1 で「構築して返す」だけに切り出した - 後続のシャットダウン
//! 順序は[`RunningHub::shutdown`]側に移った、中身は不変）。
//!
//! ## シャットダウン順序（T2-2、設計 §6-5 / T3、設計 §5.3 / T4、設計 §5.4）
//!
//! [`RunningHub::shutdown`]の中身: （T14-1 で追加した常駐ループ2本の
//! `abort`（このモジュール doc の「T14-1 での唯一の挙動変化」節参照）→
//! **`db_source.shutdown()`（外部 DB 連携 S2、DB Source の接続タスクを
//! abort して join）** → `mqtt.shutdown()`（MQTT publish タスク停止）→
//! `grpc_server.shutdown()`（gRPC サーバータスク停止）→
//! `manager.shutdown()`（`Collector` 停止・tstore flush）→
//! `sessions.shutdown()`（broker タスク停止）→
//! `sim_registry.shutdown()`（T9-2、broker シミュレータ停止）の順を守る。
//!
//! **時計合わせのスケジューラ**（H2、`crate::clock_sync`）: 冒頭（収集の開始を
//! 断る印の直後）で止める合図だけを出して新しい回を出さなくし、
//! `sessions.shutdown()` の後に終わりを待つ（上限 [`CLOCK_SYNC_STOP_TIMEOUT`]）。
//! 走っている回（接続ごとに別のタスク。スケジューラはそれを全部待ってから終わる）は
//! broker が止まれば `TaskGone`（結果不明）で戻り、監査を書いて終わる。DB を触るので
//! abort しない（docs/implementation-checklist.md §5）。
//!
//! **書込み監査の剪定**（#1546、`crate::write_audit::retention`）: 時計合わせと同じく冒頭で
//! 止める合図だけを出し、拒否の監査の書き切りの前・pool を閉じる前に終わりを待つ（上限
//! [`WRITE_AUDIT_PRUNE_STOP_TIMEOUT`]）。DB を触るので abort しない。
//!
//! **切り離したタスク**（`crate::detached`、`manager.detached()`）: REST・MCP・取り込みの
//! handler が接続の切断に備えて `tokio::spawn` で切り離した保存・監査のタスク。冒頭
//! （`begin_shutdown` の直後）で受付を閉じ（以後の API キーの変更・OPC UA 設定の PUT・
//! 時計合わせの PUT（保存）と POST（手動実行）は 503 で何もしない。書込みの停止・再開と
//! 取り込みの監査は `spawn_always` で断らずに数える）、HTTP サーバーを止めた後（新しい
//! handler は来ない）・拒否の監査の書き切りと pool を閉じる前に、上限
//! [`DETACHED_STOP_TIMEOUT`] で待つ。待ちきれなくても abort しない（DB を触るので。
//! docs/implementation-checklist.md §5）。閉じる前に始まった OPC UA 設定の回の `apply` が
//! `opcua.shutdown()` の後に届いても、`stopping` の印で何も起動せずに戻る。時計合わせの
//! 手動実行の回が broker の停止の後に届いても、`TaskGone`（結果不明）で戻って監査を書く。
//! 取り込みの WS の接続ごとの監査の記録のタスク（`crate::ingest::audit::IngestAuditWriter`）も
//! 数える。upgrade 済みの WS は `server.stop()` では閉じない（axum の `on_upgrade` の別の
//! タスク）ので、冒頭の `close()` の直後に `manager.ingest_hub().shutdown()` で開いている WS を
//! close 1001 `server_shutdown` で閉じさせ、以後に開く WS も同じく閉じる（2026-11-07
//! オーナー決定）。閉じる手順と `ingest_disconnected`（`reason: server_shutdown`）の記録は
//! 残りの停止と並んで進み、この待ちが終わりを待つ。
//!
//! **DB 登録の監査の障害からの復帰**（#1710、`crate::db_resources::spawn_recovery`）: 下の剪定・
//! 流し込みと同じく、冒頭で止める合図だけを出し、並べて終わりを待つ（同じ上限）。
//!
//! **OPC UA のキーの点検と断った記録**（#1017、`OpcUaPublisher::spawn_key_watch`・
//! `spawn_denial_writer`）: 合図はどちらも `opcua.shutdown()` の後に出し、終わりは上と並べて待つ。
//! 断った記録は、残った照合の終わりを上限つきで待ってから最後に書くので、待つ上限はその分長い。
//! 書ききれなければ件数を 1 行ログに出す。
//!
//! **24 時間の剪定と監査の保留の流し込み**（`spawn_prune_task`・`crate::audit_spool::spawn_flusher`、
//! いずれも `crate::background_task::SignalledTask`）: 冒頭で止める合図だけを出し、書込み監査の
//! 剪定と並べて（`join!`）pool を閉じる前に終わりを待つ（上限 [`BACKGROUND_TASK_STOP_TIMEOUT`]）。
//! DB・ファイルを触るので abort しない。剪定は `manager.shutdown()` の**後**に待つ。走っている
//! 剪定は `writer_gate` と `collector` のロックを持つので、`manager.shutdown()` はその間待つ。合図が
//! 出ると剪定は次の日付ファイルの前で止まってロックを放すが、進行中の 1 ファイル分の I/O と、
//! 削除の前に対象の一覧を作る間（データフォルダの列挙と仕分けの全体。合図を見ない）は待つ。
//! **5 秒の上限はこの待ちを含まない**（収集の停止自体が同じディスクへの書き切りを待つので、上限で
//! 飛ばすとデータを失う）。流し込みは切り離したタスクの待ちの後に待つ。
//!
//! **profile の排他**: 設定 DB を閉じ終え、かつ上の背景のタスクと切り離したタスクがすべて
//! 終わったとき（[`HubShutdownReport`]）だけ離す。どれかが残れば、プロセスの終わりまで持つ。
//!
//! **DB Source の位置**（S2、docs/hub/banto-hub-external-db-design.md §4.2）:
//! eval/prune ループの abort と同じ「消費者を先に止める」区画に置く -
//! DB Source のタスクは `ServerTagStore`（`manager` が
//! `computed_engine` 越しに共有するもの）へ値を書く**書き手**なので、
//! `manager.shutdown()` より確実に前で止める必要がある（順序が逆だと、
//! 畳んだ後のタグ空間へ1周期分だけ値が書き戻されうる）。eval ループの
//! `abort()` と違って `shutdown()` は abort 後に join まで待つ - タスクが
//! `PgPool` を持っており、待たずに落とすとプール解放が
//! プロセス終了任せになるため。
//! `manager`→`sessions`の順が先に必要な理由（逆順だと broker セッションが
//! 消えた後もまだ実行中の収集タスクが `BrokerReadClient::read_batch` を
//! 呼び、`BrokerError::TaskGone` 由来の `PlcError` を毎回受け取ってから
//! 初めて停止することになる - 実害はない、既存の read_batch エラー処理が
//! そのまま吸収する、が無駄な1サイクル分のエラー往復を避けるため、この
//! 順序を守る）に加え、`mqtt`/gRPC はどちらも`manager`の
//! `tag_map`/`current_values`を読むだけの消費者（`crate::mqtt`/`crate::grpc`
//! のモジュール doc comment参照）なので、依存する側（`mqtt`/gRPC）を先に
//! 止める（両者間の順序自体はどちらが先でもよい - 独立した消費者）。
//! `sessions`→`sim_registry`の順が最後に必要な理由（T9-2）: broker が
//! ダイヤルしている先がシミュレータのことがある（`BrokerSimRegistry`が
//! アドレスを差し替えた broker 経由接続）ので、シミュレータを broker
//! セッションより先に止めると、まだ止まりきっていない broker タスクが
//! 存在しない相手へ接続しようとする無駄が起きうる - シミュレータは
//! それをダイヤルする broker セッションより長生きしなければならない。
//!
//! ## T14-1 での唯一の挙動変化（設計 §3・§9「D7」）
//!
//! 旧 `hub_run::run`は computed 250ms 評価ループ（`tokio::spawn`した `JoinHandle`を捨てていた）を
//! 「プロセス終了任せ」で止めていた。T14-1 はその `JoinHandle`を[`RunningHub`]に保持し、
//! [`RunningHub::shutdown`]の**冒頭**（"shutting down" ログの直後、`mqtt.shutdown()`より前）で
//! `abort()` する - ライブラリとして呼び出し側に確実な clean shutdown を保証するために必要な
//! 変更（設計 §3「D1」）。評価ループは `manager.tag_map()/current_values()`を読むだけで DB・
//! ファイルを触らず、副作用を持たない（設計 §9「D7」決定事項）ので abort で止める。位置は
//! 「消費者を先に止める」既存方針と揃える（`manager`の読み取り専用消費者）。tstore 剪定 24h
//! ループは削除を行う（DB・ファイルを触る）ので abort せず、合図で止める（上の節）。

//! #644 exception: the optional TLS listener reads BANTO_HUB_TLS_PORT,
//! BANTO_HUB_TLS_CERT and BANTO_HUB_TLS_KEY here so all Hub hosts retain
//! their current public config shape. Incomplete settings fail before DB init,
//! and a bind failure of that explicit listener fails the start.
//! When none of the three is set, [`HubConfig::default_tls`] (filled by the Windows
//! service from `<ProgramData>\BantoHub\tls\` via `crate::hub_tls_prepare::load`)
//! or the Windows Shell's user identity (loaded after the profile lock by
//! `crate::hub_tls_prepare::desktop`) serves TLS on 127.0.0.1:8723 instead; if
//! that port cannot be bound, the Hub starts without TLS and logs why
//! (2026-11-13 owner decision B).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use banto_collect::{CollectorOptions, Quality, RegistrySnapshot};
use banto_core::BantoError;
#[cfg(test)]
use banto_server::bind as bind_server;
use banto_server::{
    lan_urls_for_bind, request_is_loopback_local, static_router, with_security_headers_using,
    RunningServer, SecurityHeaders, ServerConfig, WriteLedger, TAURI_IPC_CONNECT_SRC,
};
use banto_tags::{
    CollectionGroupService, ConnectionSettingsInput, PlcConnectionService, TagService,
    CALC_CONNECTION_NAME, MEM_CONNECTION_NAME, VIRTUAL_PROTOCOL,
};
use banto_tstore::{LocalDate, SystemClock};
use sqlx::SqlitePool;
use thiserror::Error;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::api_keys::ApiKeysService;
use crate::assets::FrontendAssets;
use crate::audit::AuditLogService;
use crate::background_task::{next_tick_or_stop, SignalledTask};
use crate::broker_glue::{BrokerSimRegistry, HubSessions};
use crate::computed::{load_retained_values, ComputedEngine, ServerTagStore};
use crate::controller::CollectionController;
use crate::db::{init_db_pinned, init_db_with_registry, Db, InitDbError, LegacyDatabase};
use crate::diag_log::DiagLog;
use crate::events::event_channel;
use crate::grpc::{GrpcServer, GrpcService};
use crate::hub::CollectorManager;
use crate::hub_log::{log_err_line, log_line};
use crate::hub_tls_prepare::load::{bind_failure_lines, DefaultHubTls};
use crate::local_admin::LocalAdminService;
use crate::mqtt::MqttPublisher;
use crate::profile_lock::{
    try_acquire_profile_lock, try_acquire_profile_lock_in, HubHostKind, ProfileDirs,
    ProfileDirsError, ProfileLockError, ProfileLockGuard,
};
use crate::profile_paths::{resolve_hub_root_from_env, resolve_profile_paths, DB_FILE_NAME};
use crate::rest::{api_router_with_controller, opcua_settings_router, user_auth_state};
use crate::settings::{HubSettingsExt, SettingsService};
use crate::subscribe_core::EVAL_TICK_MS;
pub use crate::tls_listener::RunningTlsListener as RunningTlsServer;
pub use crate::tls_listener::TlsRevoker;
use crate::tls_listener::{self, TlsConfig};
use crate::users::UsersService;
use crate::write_audit::{RejectionWriter, WriteAuditService};
use crate::write_control::{load_startup_decision, WriteControl};

pub(crate) mod connections;
mod identity;
mod lan;
pub(crate) use lan::LanTlsStatus;

/// banto_server::bind と同じアドレスに bind し、待受の I/O にだけ切断通知を足す。
pub(crate) async fn serve_plain(
    config: ServerConfig,
    app: axum::Router,
    writes: &WriteLedger,
) -> Result<RunningServer, BantoError> {
    let addr = format!("{}:{}", config.bind, config.port);
    let tcp = tokio::net::TcpListener::bind(&addr).await.map_err(|err| BantoError::Other(format!(
        "サーバの起動に失敗しました（{addr}）: {err}。ポート番号を変更するか、他のプロセスがそのポートを使用していないか確認してください。"
    )))?;
    let connections = connections::Connections::default();
    let bound = banto_server::BoundServer::from_listener(connections.listener(tcp))?;
    Ok(bound
        .with_write_ledger(writes)
        .serve(connections.attach(app, writes)))
}

/// 旧 `BANTO_DB`未設定時の相対既定 DB パス（後方互換・ドキュメント用）。
/// T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・P1）以降、3ホストの
/// 既定パスの正は[`crate::profile_paths::resolve_profile_paths`] /
/// [`crate::profile_paths::build_hub_config_from_env`]が返す絶対パスであり、
/// この定数はホストの`HubConfig`組み立てでは使わない。
pub const DEFAULT_DB_PATH: &str = "./banto-hub.sqlite3";

/// tstore 保持期間剪定の周期（設計 §3.3: 24h）。ホストからは参照されない
/// ため非 `pub`（旧 `hub_run.rs`の同名定数のまま）。
const PRUNE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// [`HubRuntime::start`]への入力。ホスト（コンソール/Windows サービス/
/// 将来のデスクトップシェル）が環境変数を読み、その結果をここに詰めて渡す
/// - このモジュール doc の「環境変数の読み取り位置」節参照。
#[derive(Debug, Clone)]
pub struct HubConfig {
    /// 注入されるドライバ一式（R1-3b、docs/hub/driver/banto-driver-api-design.md §6.4）。
    /// ホスト（bin・shell・テスト）が `banto_drivers::builtin()` から組み立てる。
    pub drivers: crate::broker_glue::HubDrivers,
    /// DB ファイルパス。旧 `BANTO_DB` env（既定 [`DEFAULT_DB_PATH`]）。
    pub db_path: String,
    /// settings の `server.port`を上書きする値。旧 `PORT` env
    /// （パース成功時のみ `Some`、未設定/パース失敗は `None` - 現行の
    /// `.ok().and_then(|v| v.parse().ok())`と同じ意味）。
    pub port_override: Option<u16>,
    /// settings の `server.bind`を上書きする値。旧 `BANTO_BIND` env
    /// （設定されていれば（空文字列でも）`Some`）。
    pub bind_override: Option<String>,
    /// settings の `data.dir`を上書きする値。旧 `BANTO_HUB_DATA` env。
    pub data_dir_override: Option<PathBuf>,
    /// T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・P1）: この起動が
    /// 使う profile id（`crate::profile_paths::DEFAULT_PROFILE_ID`が既定）。
    /// `skip_profile_lock`が`false`の場合、`start`冒頭でこの id と
    /// （env から再解決した）root から profile ディレクトリを組み立てて
    /// 排他を取る（このモジュール doc「T17-1 での唯一の例外」節・
    /// [`HubRuntime::start`]参照 - `db_path`/`data_dir_override`は
    /// `BANTO_DB`/`BANTO_HUB_DATA`で任意の場所へ上書きできるため、そこから
    /// 逆算せず独立に持つ）。
    pub profile_id: String,
    /// T17-1（同§3・P2）: この起動を行っているホストの種別
    /// （`crate::profile_lock::ProfileOwnerInfo`の診断情報に書く）。
    pub host_kind: HubHostKind,
    /// テスト専用: `true`なら[`HubRuntime::start`]は profile 排他を一切
    /// 取らない。既存の unit/integration テストは同じプロセス内で複数の
    /// `HubRuntime`を起動することがあり（並行実行される他テストとの
    /// profile 衝突を避ける意図はそもそも無かった - 各テストが自前の一時
    /// DB/data_dir を使うだけで足りていた）、それらを`false`のままにすると
    /// 意味のない profile ロック競合が発生するため既定で`true`にして
    /// 呼び出す。
    pub skip_profile_lock: bool,
    /// #644 PR1b: 既定の TLS の識別情報（確かめて読んだメモリ上の PEM とポート。本番は
    /// Windows サービスが `crate::hub_tls_prepare::load::load_default_identity` で
    /// 組み立てる。Windows Shell は未設定なら profile 排他の取得後に利用者の既定の組を
    /// 用意する（PR2d）。ほかのホスト・テストは `None`）。`BANTO_HUB_TLS_*` が設定されていれば
    /// そちらを優先し、これは使わない。bind できなければ TLS 無しで起動してログに出す
    /// （オーナー決定 B）。
    pub default_tls: Option<DefaultHubTls>,
}

/// `BANTO_HUB_TLS_PORT`・`BANTO_HUB_TLS_CERT`・`BANTO_HUB_TLS_KEY` のどれかが設定されているか
/// （#644 PR1b。設定されていれば [`HubConfig::default_tls`] より優先されるので、サービスは
/// 既定の鍵と証明書を読まない）。
pub fn hub_tls_env_present() -> bool {
    TlsConfig::env_present()
}

/// Explicit TLS listener settings for callers that manage their own temporary
/// or provisioned PEM files. The listener always binds to 127.0.0.1.
#[derive(Debug, Clone)]
pub struct HubTlsConfig {
    /// TLS port. Zero requests an OS-assigned port for an isolated test.
    pub port: u16,
    pub certificate_pem: PathBuf,
    pub private_key_pem: PathBuf,
}

/// Serve an existing Hub router on a dedicated loopback TLS listener.
/// Callers can reuse the exact router used by the normal HTTP listener.
pub async fn start_tls_router(
    router: axum::Router,
    tls: HubTlsConfig,
) -> Result<RunningTlsServer, HubStartError> {
    let config = TlsConfig::explicit(tls.port, tls.certificate_pem, tls.private_key_pem)
        .map_err(|err| HubStartError::Tls(err.to_string()))?;
    tls_listener::start(&config, router)
        .await
        .map_err(|err| HubStartError::Tls(err.to_string()))
}

/// [`HubRuntime::start`]の失敗モード。旧 `hub_run::run`は同じ4箇所を
/// `expect()`でプロセスごと落としていた（設計 §2「現行コード地図」）。
/// T14-1 でライブラリとして呼び出し側が構造化エラーとして扱えるよう
/// `Result`化した（設計 §3「D1」）。**この4箇所以外**（`HubSessions::new`
/// 内の `BrokerSupervisor::spawn(...).expect(...)`、非致命フォールバック
/// 各所）は変更していない - `HubSessions::new`のドキュメント化済み不変条件
/// （broker_glue.rs参照）は T14-1 のスコープ外。
#[derive(Debug, Error)]
pub enum HubStartError {
    #[error("banto-hub: TLS listener setup failed: {0}")]
    Tls(String),
    /// `db::init_db`失敗（旧: `"init_db should succeed"`で `expect`）。
    #[error("banto-hub: DB 初期化に失敗しました: {0}")]
    InitDb(BantoError),
    /// DB スキーマの整理（2026-10-02 オーナー決定）: 旧形式（整理より前）の DB を開こうと
    /// した - 自動移行はせず起動を拒否する（`crate::db` のモジュール doc
    /// 「旧形式の DB の拒否」）。メッセージ自体に DB のパスと対処（削除
    /// または退避して起動し直す、手順は docs/hub/banto-hub-operations.md）を含む。
    #[error("banto-hub: {0}")]
    LegacyDatabase(LegacyDatabase),
    /// R2b-1d（docs/hub/banto-hub-connection-settings-design.md §6.3）: 戻せない移行
    /// （`banto-tags` の 0025）の写しでの予行が、新しい検証を通らない接続（`rows`）や
    /// 行に結び付かない問題（`problems`: 秘密値の行の数の食い違い・写しへの migrate の
    /// 失敗）を見つけた - 移行せずに起動を断る。DB は一切変わっていない。メッセージに
    /// 直し方（旧版の Hub でその接続を直すか消す）と行の一覧を含む
    /// （`crate::upgrade::PreflightRefusal` の `Display`）。コンソールの stderr・
    /// サービスのログは [`Self::LegacyDatabase`] と同じ起動失敗の経路に乗る。
    #[error("banto-hub: {}", crate::upgrade::PreflightRefusal { db_path: db_path.clone(), rows: rows.clone(), problems: problems.clone() })]
    ConnectionSettingsPreflight {
        db_path: PathBuf,
        rows: Vec<crate::upgrade::PreflightRow>,
        problems: Vec<String>,
    },
    /// R2b-1d（設計 §6.1 の 2-b・§6.4）: 移行の前後処理のそれ以外の失敗（残り物・予行の
    /// 写しを消せない・バックアップを作れない・予行そのものの失敗）。メッセージにパスと
    /// 対処を含む。DB は変わっていない。
    #[error("banto-hub: {0}")]
    Upgrade(crate::upgrade::UpgradeError),
    /// `SettingsService::server_config`失敗（旧: `"server_config should
    /// succeed"`で `expect`）。
    #[error("banto-hub: サーバー設定の読み取りに失敗しました: {0}")]
    ServerConfig(BantoError),
    /// `SettingsService::store_config`失敗（旧: `"store_config should
    /// succeed"`で `expect`）。
    #[error("banto-hub: ストア設定の読み取りに失敗しました: {0}")]
    StoreConfig(BantoError),
    /// `banto_server::start`失敗（旧: `"server should start"`で `expect`）。
    #[error("banto-hub: サーバーの起動に失敗しました: {source}")]
    ServerStart { port: u16, source: BantoError },
    /// T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・P2）:
    /// `crate::profile_lock::try_acquire_profile_lock`失敗（既に別プロセスが
    /// この profile を保持している、または profile ディレクトリ・lock
    /// ファイルの I/O エラー）。DB init より前に検出するため、この4つの中で
    /// 唯一 DB を一切開かずに返る失敗モード - 安全側で起動そのものを拒否
    /// する（設計 §1 P2「失敗時は安全側で起動拒否」）。
    #[error(transparent)]
    ProfileLock(#[from] ProfileLockError),
    /// ローカル管理モードとロックダウン（設計 §5.6・2026-08-30 オーナー決定）:
    /// `LocalAdminService::load`失敗（DB からロックダウン状態を読めない
    /// - `settings`テーブルへのアクセス自体が壊れているのと同種の異常）。
    #[error("banto-hub: ローカル管理モード/ロックダウン状態の読み取りに失敗しました: {0}")]
    LocalAdmin(BantoError),
    /// #623 PR2a のレビュー（P1）: 設定 DB を開いた後に起動が失敗し（中身は元の失敗）、続く
    /// pool の close も [`DB_CLOSE_TIMEOUT`] のうちに終わらなかった（返らない接続が残って
    /// いる）。停止の [`HubShutdownReport::db_closed`] が `false` のときと同じで、設定 DB の
    /// 本体・`-wal`・`-shm` の握りと、渡された握ったフォルダの組はプロセスの終わりまで離さない。
    /// サービスはこれを見て ACL を緩めずに終わる（[`Self::db_left_open`]）。
    ///
    /// 元の失敗を包む形にしたのは、`Display`（`transparent`）と、呼ぶ側の網羅しない match
    /// （サービスの `describe_start_failure` は排他の失敗だけを見る。排他は DB を開く前に
    /// 取るので包まれない）を変えずに済み、「閉じ終えたか」を起動の失敗のどの種類にも
    /// 足せるため。`start_with_profile_dirs` の `Err` に別の値を持たせる形は、呼ぶ側すべての
    /// 型が変わるので採らなかった。
    #[error(transparent)]
    DbLeftOpen(Box<HubStartError>),
}

impl HubStartError {
    /// Resolved plain listener port, including persisted settings and wrapped failures.
    pub fn failed_plain_port(&self) -> Option<u16> {
        match self {
            Self::ServerStart { port, .. } => Some(*port),
            Self::DbLeftOpen(inner) => inner.failed_plain_port(),
            _ => None,
        }
    }
    /// 起動に失敗し、設定 DB も閉じ終えられなかったか（[`Self::DbLeftOpen`]）。`true` なら、
    /// 握りが残っているので呼ぶ側は保護を外さない（サービスは ACL を緩めずに終わる）。
    pub fn db_left_open(&self) -> bool {
        matches!(self, Self::DbLeftOpen(_))
    }
}

/// 起動〜シャットダウンの共通シーケンス本体（このモジュール doc 参照）への
/// エントリポイント。中身を持たない型 - `HubRuntime::start`は関連関数
/// （`self`を取らない）。構築後の状態と収集制御は[`RunningHub`]側が保持し、
/// T14-2 では [`RunningHub::controller`] から直列化された controller を取得する。
pub struct HubRuntime;

impl HubRuntime {
    /// `config`から構築し、サーバー稼働状態の[`RunningHub`]を返す。旧
    /// `hub_run::run`の「構築」部分に相当（このモジュール doc の
    /// 「起動シーケンス」節参照）。返った後、呼び出し側（ホスト）は自分の
    /// 停止トリガーを待ってから[`RunningHub::shutdown`]を呼ぶこと。
    pub async fn start(config: HubConfig) -> Result<RunningHub, HubStartError> {
        Self::start_inner(config, None).await
    }

    /// [`Self::start`] の、開いて握った profile のフォルダの組（`dirs`）を受け取る版
    /// （#661 661-1。661-2 のサービスが `Mode::Guarded` で開いた組を渡す）。
    ///
    /// - 排他は `dirs` を渡して取る（`crate::profile_lock::try_acquire_profile_lock_in`。
    ///   `skip_profile_lock` なら取らない）。
    /// - 設定 DB が profile の `config\banto-hub.sqlite3` なら、`dirs.config` で本体・`-wal`・
    ///   `-shm` を握ってから（`ManagedDir::pin_sqlite`。#623 PR2a）そのパスを sqlx に渡し、
    ///   接続ごとに `SQLITE_FCNTL_PERSIST_WAL` を立てる。握りは停止で pool を閉じ終えるまで
    ///   持つ（[`RunningHub::shutdown_and_report`]）。
    /// - データのフォルダが profile の `data\` なら `dirs.data` の本当のパスを使い、書き込み
    ///   受付の状態ファイルは `dirs.data` のハンドル基準で書く（`WriteControl::restore_in`）。
    ///   tstore の書き手と、収集していないときの保持期間の削除も `dirs.data` の中で日付ファイルを
    ///   握ったまま扱う（`banto_tstore::DataPlace::Managed`、`expected` は
    ///   `dirs.checked_access`。#623 PR4b）。
    /// - それ以外（`BANTO_DB`・`BANTO_HUB_DATA`・設定 DB の `data.dir` が profile の外）は
    ///   渡されたパスのまま使う（[`crate::profile_paths::is_outside_profile`]。ログの
    ///   1 行は 661-2 で出す）。sqlx・tstore の読み手・banto の監査の保留はパスしか取らないので、
    ///   確かめた後もパスで渡す（ChronoGazer と同じ受け入れ）。
    pub async fn start_with_profile_dirs(
        config: HubConfig,
        dirs: ProfileDirs,
    ) -> Result<RunningHub, HubStartError> {
        Self::start_inner(config, Some(dirs)).await
    }

    async fn start_inner(
        config: HubConfig,
        given_dirs: Option<ProfileDirs>,
    ) -> Result<RunningHub, HubStartError> {
        let lan_config = lan::Config::from_env(config.host_kind).map_err(HubStartError::Tls)?;
        Self::start_configured(config, given_dirs, lan_config).await
    }

    async fn start_configured(
        config: HubConfig,
        given_dirs: Option<ProfileDirs>,
        lan_config: Option<lan::Config>,
    ) -> Result<RunningHub, HubStartError> {
        let HubConfig {
            drivers,
            db_path,
            port_override,
            bind_override,
            data_dir_override,
            profile_id,
            host_kind,
            skip_profile_lock,
            default_tls,
        } = config;

        // Optional dedicated loopback transport. Validate all three operator
        // settings before taking a profile lock or opening the settings DB.
        // They take precedence over the service's default identity (#644 PR1b).
        let tls_config =
            match TlsConfig::from_env().map_err(|err| HubStartError::Tls(err.to_string()))? {
                Some(config) => Some(TlsPlan::Explicit(config)),
                None => default_tls.map(TlsPlan::Default),
            };

        // T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・P2）: DB init を
        // 含む一切のリソース確保より前に profile 排他を取る - 失敗した場合
        // DB を一度も開かずに即座に安全側で起動を拒否する（設計 §1 P2）。
        // このモジュール doc「T17-1 での唯一の例外」節参照: ここだけ env を
        // 直接読む。
        let profile_lock: Option<ProfileLockGuard> = if skip_profile_lock {
            None
        } else {
            let root = resolve_hub_root_from_env();
            let guard = resolve_profile_paths(&root, &profile_id)
                .map_err(ProfileLockError::from)
                .and_then(|paths| match &given_dirs {
                    Some(dirs) => try_acquire_profile_lock_in(&paths, host_kind, dirs.clone()),
                    None => try_acquire_profile_lock(&paths, host_kind),
                })
                .map_err(HubStartError::ProfileLock)?;
            Some(guard)
        };

        // #1121 PR2d: env の検証と profile 排他が済んでから、Windows Shell だけは
        // 利用者の TLS を用意する。明示 env（不完全なら既に失敗）・注入済みの組が優先。
        #[cfg(windows)]
        let (tls_config, profile_lock, desktop_tls_initial_status) = {
            // start の future が drop されても、blocking pool のファイル操作が終わるまでは
            // closure が排他を保つ。JoinError のときもこちらの握りは残るので TLS 無しで続けられる。
            let profile_lock = Arc::new(profile_lock);
            let loaded = crate::hub_tls_prepare::desktop::load_for_shell(
                host_kind,
                skip_profile_lock,
                tls_config.is_some(),
                profile_lock.clone(),
            )
            .await;
            let mut initial_status = None;
            let tls_config = match loaded {
                Some(Ok(identity)) => Some(TlsPlan::Desktop(identity)),
                Some(Err(found)) => {
                    initial_status = Some(found.status());
                    for line in found.log_lines() {
                        log_err_line(&line);
                    }
                    None
                }
                None => tls_config,
            };
            (tls_config, profile_lock, initial_status)
        };

        #[cfg(not(windows))]
        let profile_lock = Arc::new(profile_lock);

        // #661 661-1・#623 PR2a: 握った組を渡されたときだけ、profile の中の設定 DB は本体・
        // `-wal`・`-shm` を握ってから開く（`start` の経路 = デスクトップ・コンソールは以前と
        // 同じパスのまま）。握りは最初の接続より前から、停止で pool を閉じ終えるまで持つ
        // （`RunningHub::db_pins`）。
        let (db_path, db_pins) = match &given_dirs {
            Some(dirs) => match profile_db(dirs, db_path)
                .map_err(|err| HubStartError::ProfileLock(ProfileLockError::Dirs(err)))?
            {
                ProfileDb::Path(path) => (path, None),
                ProfileDb::Pinned(pinned) => {
                    (pinned.path().to_string_lossy().into_owned(), Some(pinned))
                }
            },
            None => (db_path, None),
        };

        // 固定保管庫と結び付ける DB を確定してから、DB 初期化の前に LAN TLS を検査し bind。
        // 以後の失敗では Pending が落ちるだけでソケットが閉じる。受付は起動の最後に始める。
        let lan_tls = match lan_config {
            Some(config) => Some(
                config
                    .bind(
                        host_kind,
                        &profile_id,
                        db_pins.is_some(),
                        given_dirs.as_ref(),
                    )
                    .await
                    .map_err(HubStartError::Tls)?,
            ),
            None => None,
        };
        let issuer_eligible = identity::issuer_eligible(
            host_kind,
            &profile_id,
            db_pins.is_some(),
            given_dirs.as_ref(),
            tls_config.as_ref(),
        )
        .map_err(HubStartError::InitDb)?;

        // R2b-1d（docs/hub/banto-hub-connection-settings-design.md §6.1）: 2-a〜2-c。レジストリは
        // `drivers` を `HubSessions` へ渡す前に写しておく（予行の preflight・入口の
        // `with_registry`・予約接続が使う）。
        let registry = drivers.registry.clone();
        // #623 PR3b: 握った組なら、0025 の前の一時ファイルも握った `config` のハンドル基準で扱う
        // （`db_pins` が `Some` なのは `given_dirs` が `Some` のときだけ）。
        let pool = match db_pins.as_ref().zip(given_dirs.as_ref()) {
            Some((pinned, dirs)) => {
                init_db_pinned(
                    pinned,
                    &dirs.config,
                    dirs.checked_access.as_ref(),
                    &registry,
                )
                .await
            }
            None => init_db_with_registry(&db_path, &registry).await,
        }
        .map_err(|err| match err {
            InitDbError::Legacy(legacy) => HubStartError::LegacyDatabase(legacy),
            InitDbError::Upgrade(crate::upgrade::UpgradeError::Preflight(refusal)) => {
                HubStartError::ConnectionSettingsPreflight {
                    db_path: refusal.db_path,
                    rows: refusal.rows,
                    problems: refusal.problems,
                }
            }
            InitDbError::Upgrade(err) => HubStartError::Upgrade(err),
            InitDbError::Storage(err) => HubStartError::InitDb(err),
        })?;

        // #623 PR2a のレビュー（P2）: pool を開いた後の起動の失敗は、どれも pool を閉じ終えて
        // から握りを離す（停止と同じ [`close_db_then_release`]。sqlx は pool を落とすだけでは
        // 接続の終わりを待たない）。profile の排他と握ったフォルダも、閉じ終えるまで持つ。
        // DB の初期化（`init_db_pinned` → `init_db_on`）の中の失敗は、そこで pool を閉じて
        // から返るので、上の `?` で握りを落としてよい。
        let started = Self::start_on_db(StartOnDb {
            pool: pool.clone(),
            lan_tls,
            issuer_eligible,
            #[cfg(windows)]
            tls_keep_alive: profile_lock.clone(),
            #[cfg(windows)]
            desktop_tls_initial_status,
            registry,
            drivers,
            tls_config,
            port_override,
            bind_override,
            data_dir_override,
            profile_id,
            #[cfg(windows)]
            host_kind,
            db_path,
            given_dirs: &given_dirs,
        })
        .await;
        match started {
            Ok(mut hub) => {
                hub.db_pins = db_pins;
                hub._profile_lock = profile_lock.as_ref().is_some().then_some(profile_lock);
                hub._profile_dirs = given_dirs;
                Ok(hub)
            }
            Err(err) => {
                let db_closed = close_db_then_release(&pool, db_pins).await;
                if db_closed {
                    drop(profile_lock);
                    drop(given_dirs);
                    Err(err)
                } else {
                    // #623 PR2a のレビュー（P1）: 閉じ終えられなかったら、握ったフォルダも
                    // プロセスの終わりまで持つ（DB の握りと同じ。返らない接続が残っている間に
                    // 名前を空けない）。呼ぶ側には `DbLeftOpen` で伝え、サービスは緩めない。
                    // 同じく profile の排他も離さない（返らない接続が残る間に同じ profile で
                    // 次の Hub を起動させない。#623 PR2a のレビュー P2）。
                    std::mem::forget(profile_lock);
                    std::mem::forget(given_dirs);
                    Err(HubStartError::DbLeftOpen(Box::new(err)))
                }
            }
        }
    }

    /// [`HubRuntime::start_inner`] の、設定 DB を開いた後の手順。失敗して返ると、呼ぶ側が
    /// pool を閉じ終えてから握りを離す。返す [`RunningHub`] の `db_pins`・`_profile_lock`・
    /// `_profile_dirs` は空で、呼ぶ側が入れる。
    async fn start_on_db(on_db: StartOnDb<'_>) -> Result<RunningHub, HubStartError> {
        let StartOnDb {
            pool,
            mut lan_tls,
            issuer_eligible,
            #[cfg(windows)]
            tls_keep_alive,
            #[cfg(windows)]
            mut desktop_tls_initial_status,
            registry,
            drivers,
            tls_config,
            port_override,
            bind_override,
            data_dir_override,
            profile_id,
            #[cfg(windows)]
            host_kind,
            db_path,
            given_dirs,
        } = on_db;

        // R2b-1d（設計 §5.3 の最後の行、毎回の起動）: 秘密値の行と `settings` の参照の
        // 突き合わせ。参照があって行が無い接続はログに出す（読む側は `Unreadable {
        // Missing }` として空のパスワードで繋がない）。参照の無い行は消す。失敗しても
        // 起動は止めない（読む側の判断は行ごとに同じ）。後処理より先に行う: 消した参照の無い
        // `plain-v1` の行は migration 0026 のトリガが清掃を記録するので、同じ起動の後処理の
        // `VACUUM` で空きページと WAL から消える（#778 のレビュー P2）。
        match crate::upgrade::check_secret_integrity(&pool).await {
            Ok(report) => crate::upgrade::log_integrity(&report),
            Err(err) => log_err_line(&format!(
                "banto-hub: [WARN] 秘密値の整合の確認に失敗しました: {err}"
            )),
        }

        // R2b-1e（設計 §6.1 の 3・§6.5・§5.8、毎回の起動・冪等）: 秘密値の後処理。Windows は
        // `plain-v1` の行と未適用キューを DPAPI で封印し直し、履歴の行からパスワードを外し、
        // 清掃待ちの印があれば VACUUM する。どの失敗も起動を止めない（行は今の守りのまま
        // 残り、状態の画面に出る。次の起動でやり直す）。Windows 以外は平文（`plain-v1`）で
        // 保存していることをログに 1 行出す。
        let connection_secrets = crate::secrets::ConnectionSecrets::platform_default();
        if connection_secrets.seal_scheme() == crate::secrets::SecretScheme::PlainV1 {
            log_err_line(&format!(
                "banto-hub: [WARN] {}（postgres 接続のパスワードは DB に plain-v1 で置きます）",
                crate::secrets::PLAINTEXT_STORAGE_WARNING
            ));
        }
        let upkeep = crate::upgrade::secrets_upkeep(&pool, &connection_secrets).await;
        crate::upgrade::log_upkeep(&upkeep);

        // T6-2 (docs/hub/tag-server-design.md §4.2/§4.3(a)): auto-provision the
        // reserved `calc`/`mem` virtual connections BEFORE the startup
        // catalog commit below, so an operator can start creating computed/internal tags
        // immediately - the registry's own `UNIQUE` constraint on `name` is
        // what then protects both names from ever being claimed by a real
        // connection (`banto_tags::plc_connection`'s module doc "virtual"
        // section).
        ensure_virtual_connection(&pool, &registry, CALC_CONNECTION_NAME).await;
        ensure_virtual_connection(&pool, &registry, MEM_CONNECTION_NAME).await;

        let events = event_channel();
        let users = UsersService::new(Db::Sqlite(pool.clone()))
            .with_reserved_usernames(crate::local_admin::reserved_usernames());
        let registered = identity::has_apps(&pool)
            .await
            .map_err(HubStartError::InitDb)?;
        let (users, issuer) =
            identity::open(Db::Sqlite(pool.clone()), users, registered, issuer_eligible)
                .map_err(HubStartError::InitDb)?;
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        // banto v8（ADR-0034 §2・§4・§9）: 組み込みの `admin` の行がちょうど 1 つ、予約名と
        // 同じ名前のアカウントが無いことを確かめ、組み込みの行の id を読む（名前では引かない）。
        // 満たさない DB は名前と対処を書いたエラーで起動を止める（直さない）。
        let startup_users = users.check_startup().await.map_err(HubStartError::InitDb)?;

        // PORT/BANTO_BIND/BANTO_HUB_DATA (via `*_override`) override the
        // persisted settings, which in turn fall back to their own defaults
        // (8722/127.0.0.1/"./data") - same layering `banto-serve.rs` uses
        // for chronogazer's port/bind. Read BEFORE constructing
        // `CollectorManager` so the collector and the retention sweep below
        // agree on the same `data_dir`.
        let server_config = settings
            .hub_server_config()
            .await
            .map_err(HubStartError::ServerConfig)?;
        let store_config = settings
            .store_config()
            .await
            .map_err(HubStartError::StoreConfig)?;
        let port: u16 = port_override.unwrap_or(server_config.port);
        let bind = bind_override.unwrap_or(server_config.bind);
        let data_dir = data_dir_override.unwrap_or_else(|| PathBuf::from(store_config.data_dir));
        // #661 661-1: profile の `data\` なら、握ったフォルダの本当のパスに揃え、状態ファイルは
        // そのハンドルで書く。外（`BANTO_HUB_DATA` など）はパスのまま。
        let held_data = given_dirs
            .as_ref()
            .filter(|dirs| is_profile_dir(&data_dir, &dirs.data))
            .map(|dirs| dirs.data.clone());
        let data_dir = match &held_data {
            Some(dir) => dir.final_path().to_path_buf(),
            None => data_dir,
        };
        // #623 PR4b: tstore の日付ファイルも、profile の `data\` なら握ったフォルダの中で
        // 握ったまま開く・消す（`expected` は運用モードの形、サービスでだけ `Some`）。
        // 外はパスのまま。
        let tstore_place = match &held_data {
            Some(dir) => banto_tstore::DataPlace::Managed {
                dir: dir.clone(),
                expected: given_dirs
                    .as_ref()
                    .and_then(|dirs| dirs.checked_access.clone()),
            },
            None => banto_tstore::DataPlace::Path(data_dir.clone()),
        };
        // #634: OPC UA の鍵と証明書の置き場は、profile を握っていれば profile の `data\` の
        // 本当のパスの下（`BANTO_HUB_DATA` で tstore を外へ移していても profile の中）、
        // 握っていなければ実効のデータのフォルダの下（`crate::opcua_pki` のモジュール doc）。
        let opcua_pki_dir = crate::opcua_pki::pki_dir(match &given_dirs {
            Some(dirs) => dirs.data.final_path(),
            None => &data_dir,
        });
        // 置き場の許可リストに入れる「profile の利用者」は、握った profile のフォルダの DACL の
        // 候補を、この profile の id の戻す相手の記録（HKLM の `Owners`）か、記録が無ければ
        // アカウントの種類で絞る（`crate::opcua_pki` のモジュール doc）。
        let opcua_profile = given_dirs
            .as_ref()
            .map(|dirs| crate::opcua_pki::PkiProfile {
                dir: dirs.profile.final_path().to_path_buf(),
                id: profile_id.clone(),
                // #623 PR6: サービス（運用モード）だけ、起動の前に置き場の木を握る。
                pin: dirs
                    .checked_access
                    .clone()
                    .map(|access| crate::opcua_pki::PkiPinBase {
                        profile: dirs.profile.clone(),
                        data: dirs.data.clone(),
                        access,
                    }),
            });

        // #437（banto ADR-0019）: 監査は保留つきで組む - DB に書けない・
        // 応答しない監査はデータディレクトリの保留ファイルに退避し、`record` は
        // 3 秒で戻る（`crate::audit_spool` のモジュール doc）。保留の置き場所が
        // データディレクトリなので、その実効値が決まったここで組む（以前は
        // `users`/`settings` と並べて組んでいたが、`auth` を含めて上の設定の
        // 読み取りでは使っていない）。マイグレーション（`init_db`、`0008` の
        // `pending_id` を含む）は済んでいるので、前回の実行で残った保留を
        // ここで 1 回流し込み、以後は定期実行に任せる（ハンドルは
        // `RunningHub::shutdown` で abort する）。
        let audit = crate::audit_spool::build_audit_service(Db::Sqlite(pool.clone()), &data_dir);
        match audit.flush_spool().await {
            Ok(report) => {
                if report.flushed > 0
                    || report.remaining > 0
                    || report.quarantined > 0
                    || report.error.is_some()
                {
                    log_line(&format!(
                        "banto-hub: 監査の保留: 起動時に {} 件を DB へ流し込みました\
                         （残り {} 件、読めずに隔離 {} 件{}）",
                        report.flushed,
                        report.remaining,
                        report.quarantined,
                        report
                            .error
                            .as_ref()
                            .map(|err| format!("、中断: {err}"))
                            .unwrap_or_default()
                    ));
                }
            }
            Err(err) => log_err_line(&format!(
                "banto-hub: [WARN] 監査の保留ディレクトリを読めませんでした: {err}"
            )),
        }
        // 定期の流し込み（`crate::audit_spool::spawn_flusher`）は、ここでは起こさない。以降にも
        // 失敗しうる起動手順（ローカル管理モードの読み込み・bind 検査・サーバー起動）が
        // あり、そこで失敗して戻ると `JoinHandle` が捨てられて「止まらないまま
        // 残る」ため（デスクトップのトレイ再試行で起動のたびに積み上がる。#557 の
        // レビュー指摘）。最後に失敗しうる手順（サーバー起動）の後で起こす。
        let auth = user_auth_state(users.clone(), audit.clone())
            .with_builtin_admin_id(startup_users.builtin_admin_id);

        // ローカル管理モードとロックダウン（docs/hub/tag-server-design.md §5.6・
        // 2026-08-30 オーナー決定）: DB の永続状態からロックダウン済みかを
        // 解決する（`LocalAdminService::load`・`crate::local_admin`の
        // モジュール doc 参照 - フラグ未設定は常にローカル管理モード、ユーザーの
        // 有無は判定に関与しない）。
        let local_admin = LocalAdminService::load(settings.clone(), users.clone(), auth.clone())
            .await
            .map_err(HubStartError::LocalAdmin)?;
        if let Some(pending) = &mut lan_tls {
            pending.authorize(&bind).map_err(HubStartError::Tls)?;
        }
        identity::check_startup(
            registered,
            issuer.is_some(),
            local_admin.is_locked_down(),
            &bind,
        )
        .map_err(HubStartError::LocalAdmin)?;

        if let Some(warning) = crate::local_admin::lan_delivery_warning(
            &bind,
            lan_tls.is_some(),
            local_admin.is_locked_down(),
        ) {
            log_line(warning);
        }

        // 起動ログへの警告（実装指示5・設計 §5.6「未ロックダウンの間は…
        // 起動ログにも出す」）: 未ロックダウンで起動したときは、ローカル管理
        // モードで動いていることを一目で分かるように警告を出す。
        if !local_admin.is_locked_down() {
            log_line(
                "banto-hub: [WARN] ローカル管理モード: この PC からはログインなしで（ローカル管理の grant で）\
                 管理 UI / 管理 REST を操作できます。運用に入る前に管理 UI からロックダウンを\
                 実行してください\
                 （docs/hub/tag-server-design.md §5.6「ローカル管理モードとロックダウン」）。",
            );
        }

        let clock = Arc::new(SystemClock);
        // T2-2 (docs/hub/tag-server-design.md §6-5): constructed here, OUTSIDE
        // `CollectorManager`, so a broker-managed session (SLMP, Modbus TCP)
        // survives every catalog commit and run apply
        // (`CollectorManager::commit_catalog`/`apply_run`) - see
        // `HubSessions`'s doc comment.
        // Held as its own `Arc` (not only the clone `CollectorManager` gets)
        // so this binary can call `sessions.shutdown()` after
        // `manager.shutdown()` on the way out - see this module's doc
        // comment ("シャットダウン順序").
        //
        // R2b-3a-2 (docs/hub/driver/banto-hub-driver-io-design.md §4.2): the broker opens
        // a connection's secrets (only its driver's `secret_keys()`) just
        // before each dial, through this opener over the same database.
        let sessions = Arc::new(HubSessions::with_secret_opener(
            banto_broker::BackoffConfig::default(),
            drivers,
            Arc::new(crate::secrets::ConnectionSecretOpener::new(
                pool.clone(),
                crate::secrets::ConnectionSecrets::platform_default(),
            )),
        ));

        // T9-2 (docs/archive/ux-plan.md §1): constructed here, OUTSIDE
        // `CollectorManager`, for the same reason `sessions` is - a
        // simulator started for a `simulation = true` broker-routed
        // connection must survive every run apply
        // (`CollectorManager::apply_run`, see `BrokerSimRegistry`'s doc
        // comment). Held as its own `Arc` so this
        // binary can call `sim_registry.shutdown()` at the correct point on
        // the way out - see this module's doc comment ("シャットダウン順序")
        // for why that is AFTER `sessions.shutdown()`.
        let sim_registry = Arc::new(BrokerSimRegistry::new());

        // T6-2 (docs/hub/tag-server-design.md §4.2): constructed here, OUTSIDE
        // `CollectorManager`, for the same reason `sessions` is - the
        // computed engine's plan and `ServerTagStore`'s values must outlive
        // every single catalog commit, and the background evaluation loop below
        // needs its own `Arc` clone independent of `CollectorManager`'s
        // lifecycle.
        let server_store = Arc::new(ServerTagStore::new());
        let computed_engine = Arc::new(ComputedEngine::new(server_store.clone()));

        // T6-2 (design §4.2 "retain フラグで再起動時の最終値復元"): seed
        // every persisted internal-tag value BEFORE the startup
        // catalog commit/eval loop start touching the store - quality Good,
        // timestamp = the time it was saved (design: "起動時にロードして
        // ServerTagStore を初期化(品質 Good・時刻は保存時刻)"). A tag_id
        // with no persisted row here simply stays absent from the store,
        // which `hub::read_current` already reads as Bad (design:
        // "retain=false は起動時 Bad") - no special-casing needed.
        match load_retained_values(&pool).await {
            Ok(rows) => {
                for (tag_id, value, ptime_ms) in rows {
                    server_store.set(
                        &format!("tag:{tag_id}"),
                        Some(value),
                        Quality::Good,
                        ptime_ms,
                    );
                }
            }
            Err(err) => {
                log_err_line(&format!("banto-hub: retain 値の復元に失敗しました: {err}"));
            }
        }

        let manager = Arc::new(
            CollectorManager::new(
                pool.clone(),
                data_dir.clone(),
                clock.clone(),
                CollectorOptions::default(),
                sessions.clone(),
                sim_registry.clone(),
                computed_engine.clone(),
            )
            .with_data_place(tstore_place)
            .with_diag_log(DiagLog::new(log_line, log_err_line)),
        );

        // #1295: Hub の id を起動時に 1 回だけ読む（無ければ作る）。壊れた値は起動を止める。
        manager.hub_id().await.map_err(HubStartError::InitDb)?;

        // 再起動で未反映の印を失わない。起動直後の通常のカタログ読込は行うが、
        // 版を確認した管理者の再反映・是正が完了するまで公開しない。
        let pending: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM hub_config_bundle_pending)")
                .fetch_one(&pool)
                .await
                .map_err(banto_storage::storage_error)
                .map_err(HubStartError::InitDb)?;
        manager.set_bundle_pending(pending);
        if pending {
            log_err_line(
                "banto-hub: 設定が未反映です。収集と公開を停止して再反映または是正を待ちます",
            );
        }

        // T14-3: startup commits the catalog/preflight only. The desktop host
        // remains stopped; the Windows service host explicitly starts
        // Configured mode through `RunningHub::controller()`.
        match RegistrySnapshot::load(&pool).await {
            Ok(snapshot) => {
                if let Err(err) = manager.commit_catalog(&snapshot).await {
                    log_err_line(&format!(
                        "banto-hub: 起動時 catalog の commit に失敗しました: {err}"
                    ));
                }
            }
            Err(err) => log_err_line(&format!(
                "banto-hub: 起動時レジストリ snapshot の取得に失敗しました: {err}"
            )),
        }

        // T6-2 (design §4.2「評価タイミング」): the computed-tag 250ms
        // evaluation loop - same fixed tick (`EVAL_TICK_MS`,
        // `crate::subscribe_core`) the WS/gRPC subscription evaluators use.
        // T14-1: the `JoinHandle` is now captured (`eval_handle`) instead of
        // discarded - see this module's doc comment ("T14-1 での唯一の
        // 挙動変化"). Still runs for the process/runtime lifetime otherwise
        // (not tied to any collection start/stop - design §9 "D7").
        // 停止は `abort()` のまま: このループは `manager` のメモリ上の値を評価するだけで、
        // DB・ファイルを触らない（sqlx の接続を途中で落とす恐れが無い）ので、合図で止める形にしない。
        let eval_handle: JoinHandle<()> = {
            let eval_manager = manager.clone();
            let eval_engine = computed_engine.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(EVAL_TICK_MS as u64));
                tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
                loop {
                    tick.tick().await;
                    let map = eval_manager.tag_map();
                    let now_ms = eval_manager.clock().now_ms();
                    let current = eval_manager.current_values();
                    eval_engine.evaluate_tick(&map, current.as_ref(), now_ms);
                }
            })
        };

        // Retention sweep (design §3.3: 既定7日、起動時+日次). Best-effort:
        // a prune failure must never stop the server from starting or
        // running. 24h の周期のタスクは `spawn_prune_task`（起動手順がすべて済んだ後に起こす）。
        prune_once(&settings, &manager, clock.as_ref()).await;

        // Audit-log retention sweep (docs/hub/banto-hub-remaining-plan.md
        // P3-a): startup-once, same as the tstore sweep above - see
        // [`audit_prune_once`]'s doc comment for why this rides along on
        // the tstore sweep's existing 24h loop below rather than staying
        // "startup + opportunistic-on-list only" like chronogazer/
        // relay-wright. Best-effort: a failure here must never stop the
        // server from starting.
        audit_prune_once(&settings, &audit).await;

        // R2b-1d（設計 §4.2）: Hub の入口（REST・MCP・未適用キューの適用・Sink とブリッジの
        // 設定）の接続のサービスはレジストリつき。`manager.plc_connections()` と同じもの。
        let plc_connections = PlcConnectionService::with_registry(pool.clone(), registry.clone());
        // R2b-2b（アドレス設計 §3.1）: グループとタグのサービスもレジストリつき
        // （`manager.collection_groups()` / `manager.tags()` と同じもの）。
        let collection_groups =
            CollectionGroupService::with_registry(pool.clone(), registry.clone());
        let tags = TagService::with_registry(pool.clone(), registry.clone());
        let api_keys = ApiKeysService::new(pool.clone());

        // T2-4 (docs/hub/tag-server-design.md §6-6)。2026-09-09 オーナー決定
        // (#340) で「起動時は必ず disabled」ルールを撤回し、永続値を復元する。
        // #433 (2026-09-24): 停止の状態は DB とデータディレクトリ内の状態
        // ファイルの 2 か所に記録し、起動時は「どちらか一方でも停止（または
        // 読めない）なら停止」で起動する（`crate::write_control` のモジュール
        // doc 参照）。食い違いはログに出し、管理画面にも同じ注意書きを出す
        // （`WriteControl::persistence_warning`）。
        let write_state_file = crate::write_control::state_file_path(&data_dir);
        let write_decision = load_startup_decision(&pool, &write_state_file).await;
        if let Some(warning) = &write_decision.warning {
            log_err_line(&format!("banto-hub: [WARN] 書き込み受付: {warning}"));
        }
        log_line(&format!(
            "banto-hub: 書き込み受付は{}で起動しました（状態ファイル: {}）",
            if write_decision.enabled {
                "有効"
            } else {
                "停止"
            },
            write_state_file.display()
        ));
        let write_control = Arc::new(match held_data {
            Some(dir) => WriteControl::restore_in(write_decision, dir),
            None => WriteControl::restore(write_decision, write_state_file),
        });
        let controller = Arc::new(CollectionController::new(manager.clone()));
        let write_audit = WriteAuditService::new(pool.clone());
        // #1546: 書込み監査の剪定の最初の guard（`MAX(id)`）。**書込みの受付が始まる前**に読む:
        // `write_audit` の複製を持つ口（gRPC の `apply`・REST・MCP・管理画面の書込み・
        // 拒否の書き手）はすべてこの行より後で作る・起こすので、いま DB にある行は前の
        // プロセスのもの（結果待ちの暫定行は無い）。以後の行は guard より新しく、次の回まで消えない。
        let write_audit_prune_guard = write_audit.max_id().await;
        // #1546: 書込み監査の保持の剪定の起こしは、失敗しうる起動手順がすべて済んだ後
        // （`spawn_rejection_writer` の隣）。guard は上のとおり書込みの受付の前に読んである。

        // T3 (docs/hub/tag-server-design.md §5.3): construct stopped, then
        // apply the persisted settings - `enabled` comes straight from
        // settings (`SettingsService::mqtt_config`, applied a few lines
        // below), read fresh on every startup. MQTT publish has no
        // "restart always disables" safety rule like the write path does
        // (design has no such requirement for T3; publishing is read-only
        // against the tag space).
        let mqtt = Arc::new(MqttPublisher::new_with_controller(
            manager.clone(),
            controller.clone(),
        ));
        let mqtt_settings = settings.mqtt_config().await.unwrap_or_else(|err| {
            log_err_line(&format!(
                "banto-hub: MQTT 設定の読み取りに失敗しました: {err}"
            ));
            crate::settings::MqttSettings::default()
        });
        mqtt.apply(&mqtt_settings).await;

        // T4 (docs/hub/tag-server-design.md §5.4): gRPC は既定
        // disabled(§8「grpc.enabled(既定 false)」) - MqttPublisher と同じ
        // 「停止状態で構築 → 永続設定を apply」パターン。
        let grpc_service = GrpcService::new(
            manager.clone(),
            api_keys.clone(),
            audit.clone(),
            write_audit.clone(),
            write_control.clone(),
        )
        .with_controller(controller.clone());
        let grpc_server = Arc::new(GrpcServer::new(grpc_service));
        let grpc_settings = settings.grpc_config().await.unwrap_or_else(|err| {
            log_err_line(&format!(
                "banto-hub: gRPC 設定の読み取りに失敗しました: {err}"
            ));
            crate::settings::GrpcSettings::default()
        });
        grpc_server.apply(&grpc_settings).await;
        let opcua =
            crate::opcua::OpcUaPublisher::new(manager.clone(), opcua_pki_dir, opcua_profile);
        let opcua_settings = crate::settings::read_opcua_config(&manager.pool()).await;
        let opcua_settings_loaded = opcua_settings.is_ok();
        let opcua_settings = opcua_settings.unwrap_or_else(|err| {
            log_err_line(&format!(
                "banto-hub: OPC UA 設定の読み取りに失敗しました: {err}"
            ));
            crate::settings::OpcUaSettings::default()
        });
        // #1017: 読み違えた値で黙って匿名を通さない（「求める」と読む）。知らせるのは起動の 1 回だけ。
        if matches!(
            crate::settings::opcua_require_api_key_is_invalid(&manager.pool()).await,
            Ok(true)
        ) {
            log_err_line(
                "banto-hub: [WARN] OPC UA の「API キーを求める」の保存値が true でも false でもないため、求める設定として扱います（匿名の接続を断ります）。OPC UA の設定を保存し直してください",
            );
        }
        // #1017: エンドポイントの選択のキーが無い DB（更新の後の最初の起動）では、読んだ値を
        // ここで 1 回だけ保存する。無効のまま更新した Hub で、後から有効にしたときに
        // 「更新の前から有効」と読まれて平文が開かないようにする。管理 API を開く前なので
        // 設定の保存とは重ならない。失敗しても読んだ値で続ける（次の起動でまた試す）。上の
        // 読み取りに失敗したときは、既定値で決めてしまわないよう保存しない。
        if opcua_settings_loaded {
            match settings.fix_opcua_endpoints(&opcua_settings).await {
                // 全部無いのは更新の後の最初の起動。一部だけ欠けていたときは知らせる。
                Ok(filled) if (1..3).contains(&filled.len()) => {
                    let filled: Vec<String> = filled
                        .iter()
                        .map(|(key, value)| format!("{key}={value}"))
                        .collect();
                    log_err_line(&format!(
                        "banto-hub: [WARN] OPC UA のエンドポイントの選択の一部が無かったため、既定値で補って保存しました: {}",
                        filled.join(", ")
                    ));
                }
                Ok(_) => {}
                Err(err) => log_err_line(&format!(
                    "banto-hub: [WARN] OPC UA のエンドポイントの選択を保存できませんでした（読んだ値で続けます）: {err}"
                )),
            }
        }

        // セキュリティヘッダー（banto #500）は最後（最外）に掛け、静的 UI・
        // `/api/*`・SSE・WebSocket の upgrade 応答のすべてに付ける（ヘッダーを
        // 足すだけで、ルーティング・認証・本文には触らない）。loopback の
        // 接続元にだけ CSP の `connect-src` に Tauri IPC を足す
        // （[`hub_security_headers`]、#505）。
        let audit_for_spool = audit.clone();
        // H2: 時計合わせのスケジューラの監査（REST と同じ監査サービス）。
        let audit_for_clock_sync = audit.clone();
        let audit_for_prune = audit.clone();
        let opcua_admin = opcua_settings_router(
            manager.clone(),
            opcua.clone(),
            audit.clone(),
            auth.clone(),
            events.clone(),
        );
        let local = local_admin.state();
        let (issuer_routes, lan_participants) = match issuer {
            Some(role) => {
                let (all, participants) =
                    identity::routes(role, audit.clone(), auth.clone(), local_admin.state());
                (
                    Some(with_hub_security_headers(all)),
                    Some(with_hub_security_headers(
                        crate::rest::with_local_admin_boundary(participants, local.clone()),
                    )),
                )
            }
            None => (None, None),
        };
        let app = with_hub_security_headers(crate::rest::with_local_admin_boundary(
            api_router_with_controller(
                users,
                audit,
                plc_connections,
                collection_groups,
                tags,
                api_keys,
                manager.clone(),
                controller.clone(),
                auth,
                local_admin,
                events,
                write_control,
                write_audit.clone(),
                mqtt.clone(),
                grpc_server.clone(),
                profile_id,
            )
            .layer(axum::Extension(opcua.clone()))
            .merge(opcua_admin)
            .merge(static_router::<FrontendAssets>()),
            local,
        ));
        let app = match &lan_tls {
            Some(pending) => app.layer(axum::Extension(pending.status.clone())),
            None => app,
        };
        let shell_router = app.clone();

        // #1710: DB 登録の受付を、管理者が選んでいたときだけ戻す。デスクトップ版・サービス版・
        // コンソールの起動はどれもここを通り、設定 DB を開くだけの道具や試験は通らない。
        // 失敗しても停止のまま起動を続ける。
        match crate::db_resources::resume_commands_at_startup(&manager).await {
            Ok(true) => log_line("banto-hub: DB 登録の受付を自動で再開しました"),
            Ok(false) => {}
            Err(crate::db_resources::Error::Conflict) => log_err_line(
                "banto-hub: [WARN] DB 登録の調査中の案件があるため、受付を停止のまま起動します",
            ),
            Err(_) => log_err_line(
                "banto-hub: [WARN] DB 登録の受付を自動で再開できませんでした。停止のまま起動します",
            ),
        }

        // #947（banto ADR-0035 §9、tyaro/banto#981）: 平文・TLS（とその作り直しの世代）の
        // 待ち受けを 1 つの書き込みの台帳に入れる。枠を共有し、終了で全部の門を先に閉じ、止めた
        // 世代に残った書き込みも待つ（`crate::tls_listener` のモジュール doc「書き込みの切り離し」）。
        let listener_writes = WriteLedger::new();
        // Plain listener keeps the configured port; shell UI uses its own HTTPS origin.
        let server = match serve_plain(
            ServerConfig {
                bind: bind.clone(),
                port,
            },
            app.clone(),
            &listener_writes,
        )
        .await
        {
            Ok(server) => server,
            Err(err) => {
                // ここまでに起こした背景タスクを残さない（`JoinHandle` を捨てても
                // タスクは止まらない。#557 のレビュー指摘）。
                eval_handle.abort();
                mqtt.shutdown().await;
                grpc_server.shutdown().await;
                opcua.shutdown().await;
                return Err(HubStartError::ServerStart { port, source: err });
            }
        };
        // `Some(line)` は既定の TLS を待ち受けたときの行（ログは下でまとめて出す）。
        let mut default_tls_line: Option<String> = None;
        #[cfg(windows)]
        let mut desktop_tls_monitor = None;
        #[cfg(windows)]
        let desktop_selected = matches!(&tls_config, Some(TlsPlan::Desktop(_)))
            || desktop_tls_initial_status.is_some();
        let tls_server = match tls_config {
            Some(TlsPlan::Explicit(config)) => {
                match tls_listener::start_sharing(&config, app.clone(), &listener_writes).await {
                    Ok(listener) => Some(listener),
                    Err(err) => {
                        server.stop().await;
                        eval_handle.abort();
                        mqtt.shutdown().await;
                        grpc_server.shutdown().await;
                        opcua.shutdown().await;
                        return Err(HubStartError::Tls(err.to_string()));
                    }
                }
            }
            Some(plan) => {
                let tls_app = identity::tls_router(&plan, &app, issuer_routes);
                let mut identity = match plan {
                    TlsPlan::Default(identity) => identity,
                    #[cfg(windows)]
                    TlsPlan::Desktop(identity) => identity,
                    TlsPlan::Explicit(_) => unreachable!("explicit TLS handled above"),
                };
                // #644 PR1b・オーナー決定 B: 既定の 8723 を取れない（別のプロセスが先に取った）
                // ときも Hub は TLS 無しで起動し、理由と対処をログに出す。
                #[cfg(windows)]
                let serving = banto_hub_tls_trust::CertThumbprint::of_pem(identity.cert_pem()).ok();
                let (cert, key) = identity.take_pem();
                let config = TlsConfig::in_memory(identity.port(), cert, key);
                match tls_listener::start_sharing(&config, tls_app, &listener_writes).await {
                    Ok(listener) => {
                        let listening_line = identity.listening_line(listener.local_addr());
                        #[cfg(windows)]
                        if desktop_selected {
                            if let Some(serving) = serving {
                                default_tls_line = Some(listening_line);
                                desktop_tls_monitor =
                                    Some(crate::hub_tls_prepare::desktop::watch::spawn(
                                        listener,
                                        config,
                                        app.clone(),
                                        serving,
                                        tls_keep_alive.clone(),
                                    ));
                                // 所有者は monitor。停止時に listener を回収して通常の順序で閉じる。
                                None
                            } else {
                                listener.revoker().revoke();
                                listener.stop().await;
                                log_err_line("[WARN] banto-hub: 既定 TLS の拇印を取得できないため待ち受けを停止しました");
                                None
                            }
                        } else {
                            default_tls_line = Some(listening_line);
                            Some(listener)
                        }
                        #[cfg(not(windows))]
                        {
                            default_tls_line = Some(listening_line);
                            Some(listener)
                        }
                    }
                    Err(err) => {
                        let lines = bind_failure_lines(config.port(), &err.to_string());
                        #[cfg(windows)]
                        let lines = if host_kind == HubHostKind::Shell {
                            crate::hub_tls_prepare::desktop::bind_failure_lines(
                                config.port(),
                                &err.to_string(),
                            )
                        } else {
                            lines
                        };
                        for line in lines {
                            log_err_line(&line);
                        }
                        #[cfg(windows)]
                        if host_kind == HubHostKind::Shell && desktop_selected {
                            let initial = crate::hub_tls_prepare::desktop::watch::DesktopTlsStatus {
                                remedy: None,
                                address: None,
                                reason: Some(format!("127.0.0.1:{} で TLS を待ち受けられません: {err}。ポートを使用しているアプリを確認してください。次の周期で安全性を確認できれば再開します", config.port())),
                                requires_recreation: false, can_resume: true,
                            };
                            desktop_tls_initial_status = Some(initial.clone());
                            desktop_tls_monitor =
                                Some(crate::hub_tls_prepare::desktop::watch::spawn_idle(
                                    shell_router.clone(),
                                    Some(config),
                                    initial,
                                    tls_keep_alive.clone(),
                                    listener_writes.clone(),
                                ));
                        }
                        None
                    }
                }
            }
            None => None,
        };
        #[cfg(windows)]
        if desktop_selected && desktop_tls_monitor.is_none() {
            let initial = desktop_tls_initial_status.clone().unwrap_or(
                crate::hub_tls_prepare::desktop::watch::DesktopTlsStatus {
                    remedy: None,
                    address: None,
                    reason: Some("既定 TLS は待ち受けていません".into()),
                    requires_recreation: false,
                    can_resume: false,
                },
            );
            desktop_tls_monitor = Some(crate::hub_tls_prepare::desktop::watch::spawn_idle(
                shell_router.clone(),
                None,
                initial,
                tls_keep_alive,
                listener_writes.clone(),
            ));
        }
        // REST が先にポートを確保する。同じポートを OPC UA に指定しても
        // 失敗するのはオプションの OPC UA だけで、Hub 本体は継続する。
        opcua.initialize(&opcua_settings).await;

        // 発行元を開けた保護済みの既定サービスで、8723 も起動できた場合だけ。
        // シェル・平文には足さず、管理の口は 8723 に残す。
        let lan_tls_server = lan_tls.map(|pending| {
            let lan_app = identity::lan_router(app, lan_participants, tls_server.is_some());
            pending.serve(lan_app, &listener_writes)
        });

        // 背景タスクの順序の約束（#557 のレビュー指摘）: 起動手順のうち失敗しうる
        // ものがすべて済んでから起こす。先に起こしたものは、失敗する経路で
        // abort する（上のサーバー起動の失敗側）。
        // 流し込みの周期は Hub の側で持つ（banto のものは止める合図の口が無い。
        // `crate::audit_spool`）。止めるのは合図（abort しない）。
        let audit_spool_task = crate::audit_spool::spawn_flusher(&audit_for_spool);
        // #945 の総点検: 拒否の監査を周期で DB へ書く書き手。終了のときに止めて書き切る
        // （`shutdown_and_report`）。#945 のレビュー: 上の約束どおり、失敗しうる起動手順が
        // すべて済んでから起こす（先に起こすと、起動の失敗で `RejectionWriter` が捨て
        // られても見張りのタスクが pool を持ったまま残る）。gRPC（`grpc_server.apply`）と
        // REST（サーバー起動）はこれより前に要求を受け始めるが、拒否は表に足すだけなので、
        // 書き手が起きる前の拒否も表に残り、最初の周期で書かれる（書き手を起こすまでは
        // 「書き手が止まっている」のログも出さない）。
        let rejection_writer = write_audit.spawn_rejection_writer();
        // #1546: 書込み監査の保持の剪定。専用の 1 時間周期のタスク（最初の回もこの中で行い、
        // 起動を待たせない）。失敗しうる起動手順がすべて済んでから起こす（起動の失敗で
        // 残さない）。止めるのは合図（`shutdown_and_report`。DB を触るので abort しない）。
        let write_audit_prune_task = crate::write_audit::retention::spawn(
            crate::write_audit::retention::RetentionPruner::new(
                write_audit.clone(),
                settings.clone(),
                write_audit_prune_guard,
                clock.clone(),
            ),
        );
        // tstore・監査ログの 24 時間ごとの剪定。同じく起動手順がすべて済んでから起こす
        // （起動の失敗で残さない）。止めるのは合図（abort しない。`shutdown_and_report`）。
        let prune_task = spawn_prune_task(
            settings.clone(),
            manager.clone(),
            clock.clone(),
            audit_for_prune,
        );
        // H2（tyaro/banto-industrial#1053、`crate::clock_sync`）: PLC の時計合わせの
        // スケジューラ。上の約束どおり、失敗しうる起動手順がすべて済んでから起こす。
        // 止めるのは合図（`RunningHub::shutdown_and_report`。DB を触るので abort しない）。
        let clock_sync_scheduler =
            crate::clock_sync::spawn_scheduler(manager.clone(), audit_for_clock_sync);
        // #1710: DB 登録の監査の障害からの復帰。起動時の判定（`resume_commands_at_startup`）は
        // 済んでいて、そこでの障害・停止の合図も残っている。失敗しうる起動手順がすべて済んで
        // から起こす。止めるのは合図（DB を触るので abort しない。`shutdown_and_report`）。
        let db_command_recovery_task = crate::db_resources::spawn_recovery(manager.clone());
        // #1017: OPC UA で使われたキーの点検と、利用者を断った監査の書き出し。同じく最後に起こす。
        // 監査の書込みが詰まっても点検が遅れないよう、別のタスクにする。
        // 止めるのは合図（DB を触るので abort しない。`shutdown_and_report`）。
        let opcua_key_watch = opcua.spawn_key_watch();
        let opcua_denial_writer = opcua.spawn_denial_writer();

        log_line(&format!("banto-hub: DB at {db_path}"));
        log_line(&format!("banto-hub: data dir at {}", data_dir.display()));
        log_line("banto-hub: listening at:");
        for url in listening_urls(server.local_addr()) {
            log_line(&format!("  {url}"));
        }
        if let Some(line) = &default_tls_line {
            log_line(line);
        } else if let Some(listener) = &tls_server {
            log_line(&format!(
                "banto-hub: TLS listening at https://{}",
                listener.local_addr()
            ));
        }
        if grpc_settings.enabled {
            log_line(&format!(
                "banto-hub: gRPC (docs/hub/tag-server-design.md §5.4) listening on port {}",
                grpc_settings.port
            ));
        } else {
            log_line(
                "banto-hub: gRPC is DISABLED - enable it from the admin UI settings page (PUT /api/grpc-settings)",
            );
        }
        // banto v8（ADR-0034 §7）: 初回セットアップ（`POST /api/auth/setup`）は無い。
        // 最初の管理者はサービスを止めて `banto-hub create-admin` で作る。
        log_line("banto-hub: first admin account: stop the hub and run `banto-hub create-admin --username <name>` (password on stdin)");
        // このメッセージはコンソール専用の案内文だが、`HubRuntime::start`は
        // コンソール/サービス両モード共通のコードパスなので、サービスモード
        // のログファイルにもそのまま出力される（実際に押せる Ctrl-C は無いが、
        // 実害のない案内文がログに1行残るだけ）。「コンソールモードの出力は
        // 一切変更しない」という要件を優先し、モード分岐は入れていない
        // （旧 `hub_run::run`から挙動不変）。
        log_line("banto-hub: press Ctrl-C to stop");

        Ok(RunningHub {
            shell_router: Some(shell_router),
            shell_attachment: None,
            mqtt,
            grpc_server,
            opcua,
            controller,
            db_source: manager.db_source_engine(),
            manager,
            sessions,
            sim_registry,
            server,
            tls_server,
            lan_tls_server,
            listener_writes,
            #[cfg(windows)]
            desktop_tls_monitor,
            #[cfg(windows)]
            desktop_tls_initial_status,
            eval_handle,
            prune_task,
            write_audit_prune_task,
            audit_spool_task,
            db_command_recovery_task,
            opcua_key_watch,
            opcua_denial_writer,
            pool,
            write_audit,
            rejection_writer,
            clock_sync_scheduler,
            _profile_lock: None,
            _profile_dirs: None,
            db_pins: None,
        })
    }
}

/// TLS の待受の決め方（#644 PR1b）。
enum TlsPlan {
    /// 環境変数で指定（bind の失敗は起動の失敗）。
    Explicit(TlsConfig),
    /// サービスの既定（bind の失敗は TLS 無しで続ける）。
    Default(DefaultHubTls),
    #[cfg(windows)]
    Desktop(DefaultHubTls),
}

/// [`HubRuntime::start_on_db`] に渡す、設定 DB を開くまでに決めたもの。
struct StartOnDb<'a> {
    pool: SqlitePool,
    lan_tls: Option<lan::Pending>,
    issuer_eligible: bool,
    #[cfg(windows)]
    tls_keep_alive: Arc<Option<ProfileLockGuard>>,
    #[cfg(windows)]
    desktop_tls_initial_status: Option<crate::hub_tls_prepare::desktop::watch::DesktopTlsStatus>,
    registry: Arc<banto_driver_api::DriverRegistry>,
    drivers: crate::broker_glue::HubDrivers,
    tls_config: Option<TlsPlan>,
    port_override: Option<u16>,
    bind_override: Option<String>,
    data_dir_override: Option<PathBuf>,
    profile_id: String,
    #[cfg(windows)]
    host_kind: HubHostKind,
    db_path: String,
    given_dirs: &'a Option<ProfileDirs>,
}

#[cfg(test)]
thread_local! {
    /// テスト専用: [`close_db_then_release`] が閉じ終えられなかった（時間切れ）ことにする
    /// （このスレッドで呼んだ分だけ。返らない接続を確実に作る口が無いため）。
    static FAKE_DB_CLOSE_TIMEOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// テスト専用: [`BACKGROUND_TASK_STOP_TIMEOUT`] の代わりの上限（このスレッドで呼んだ停止
    /// だけ。残るタスクを待ちきれない場面を短く作るため）。
    static FAKE_BACKGROUND_TASK_STOP_TIMEOUT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// 背景のタスクの終わりを待つ上限（本番は [`BACKGROUND_TASK_STOP_TIMEOUT`]）。
fn background_task_stop_timeout() -> Duration {
    #[cfg(test)]
    if let Some(limit) = FAKE_BACKGROUND_TASK_STOP_TIMEOUT.with(std::cell::Cell::get) {
        return limit;
    }
    BACKGROUND_TASK_STOP_TIMEOUT
}

/// 設定 DB の pool を [`DB_CLOSE_TIMEOUT`] のうちに閉じ、閉じ終えたら握り（`pins`）を離す
/// （#661 661-1・#623 PR2a。停止の [`RunningHub::shutdown_and_report`] と、DB を開いた後の
/// 起動の失敗の両方）。閉じ終えられなければ握りは離さない（返らない接続が残っている間に
/// 名前を空けない。ハンドルはプロセスの終わりに閉じる）。閉じ終えたかを返す。
async fn close_db_then_release(
    pool: &SqlitePool,
    pins: Option<banto_safe_root::sqlite::PinnedSqlite>,
) -> bool {
    let db_closed = tokio::time::timeout(DB_CLOSE_TIMEOUT, pool.close())
        .await
        .is_ok();
    #[cfg(test)]
    let db_closed = db_closed && !FAKE_DB_CLOSE_TIMEOUT.with(std::cell::Cell::get);
    if !db_closed {
        log_err_line(&format!(
            "banto-hub: [WARN] 設定 DB を {} 秒のうちに閉じ終えられませんでした（返らない接続があります）",
            DB_CLOSE_TIMEOUT.as_secs()
        ));
    }
    if let Some(pins) = pins {
        if db_closed {
            drop(pins);
        } else {
            std::mem::forget(pins);
        }
    }
    db_closed
}

/// [`HubRuntime::start`]が返す、稼働中の banto-hub の1インスタンス。
/// teardown に必要なものを保持する - [`RunningHub::shutdown`]がそれらを
/// 使ってこのモジュール doc の「シャットダウン順序」節どおりに畳む。
/// T14-2 の収集状態機械を保持し、[`Self::controller`] から外部ホストへ
/// [`CollectionController`] を提供する。
pub struct RunningHub {
    shell_router: Option<axum::Router>,
    shell_attachment: Option<crate::shell_transport::Attachment>,
    mqtt: Arc<MqttPublisher>,
    grpc_server: Arc<GrpcServer>,
    opcua: Arc<crate::opcua::OpcUaPublisher>,
    controller: Arc<CollectionController>,
    manager: Arc<CollectorManager>,
    sessions: Arc<HubSessions>,
    sim_registry: Arc<BrokerSimRegistry>,
    server: RunningServer,
    tls_server: Option<RunningTlsServer>,
    lan_tls_server: Option<RunningTlsServer>,
    /// 平文・TLS（作り直しの世代も）の待ち受けを入れた書き込みの台帳（#947、banto
    /// ADR-0035 §9、tyaro/banto#981）。終了で全部の門を先に閉じ、止めた世代に残った書き込みも待つ。
    listener_writes: WriteLedger,
    #[cfg(windows)]
    desktop_tls_monitor: Option<crate::hub_tls_prepare::desktop::watch::Monitor>,
    #[cfg(windows)]
    desktop_tls_initial_status: Option<crate::hub_tls_prepare::desktop::watch::DesktopTlsStatus>,
    /// computed 250ms 評価ループの `JoinHandle`（T14-1 で捕捉。このモジュール
    /// doc の「T14-1 での唯一の挙動変化」節参照）。
    eval_handle: JoinHandle<()>,
    /// tstore・監査ログの剪定 24h ループ（[`spawn_prune_task`]）。止めるのは合図（abort しない。
    /// ファイルと DB を消す）。
    prune_task: SignalledTask,
    /// #1546: 書込み監査の保持の剪定（1 時間周期）のタスク。止めるのは合図（abort しない）。
    write_audit_prune_task: crate::write_audit::retention::RetentionTask,
    /// #437: 監査の保留の定期の流し込み（[`crate::audit_spool::spawn_flusher`]）。
    /// 監査サービス（延いては DB の pool）の複製を持つので、pool を閉じる前に終わりを待つ。
    /// 止めるのは合図（abort しない）。保留が無い構成でも回る（何もしない）。
    audit_spool_task: SignalledTask,
    /// #1710: DB 登録の監査の障害からの復帰（`crate::db_resources::spawn_recovery`）。
    /// 止めるのは合図（abort しない）。
    db_command_recovery_task: SignalledTask,
    /// #1017: [`crate::opcua::OpcUaPublisher::spawn_key_watch`]。
    opcua_key_watch: SignalledTask,
    /// #1017: [`crate::opcua::OpcUaPublisher::spawn_denial_writer`]。
    opcua_denial_writer: SignalledTask,
    /// 外部 DB 連携 S2: DB Source のポーリングエンジン
    /// （`crate::hub::CollectorManager` が所有する `Arc` の複製 -
    /// [`RunningHub::shutdown`] が接続タスクを止めるために持つ）。
    db_source: Arc<crate::db_source::DbSourceEngine>,
    /// T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・P2）: 保持するだけの
    /// フィールド - `RunningHub`（延いては[`RunningHub::shutdown`]消費後の
    /// `self`）が drop される時点で`ProfileLockGuard`自身の`Drop`が
    /// Windows mutex handle の`CloseHandle`／非 Windows lock file の fd
    /// close（`flock`自動解放）を行う。`skip_profile_lock: true`で構築した
    /// 場合は`None`。例外: [`RunningHub::shutdown_and_report`] で設定 DB を閉じ終えられ
    /// なかったか、ファイル・DB を扱うタスクが残ったとき（[`HubShutdownReport`] のどちらかが
    /// `false`）は drop で離さず、プロセスの終わりまで持つ。
    _profile_lock: Option<Arc<Option<ProfileLockGuard>>>,
    /// 設定 DB の pool（#661 661-1）。[`RunningHub::shutdown`] の最後に閉じる
    /// （[`RunningHub::shutdown_and_report`]）。
    pool: SqlitePool,
    /// 書込み監査（拒否の表の残りを数えてログに出すために持つ。#945 の総点検）。
    write_audit: WriteAuditService,
    /// 拒否の監査の周期の書き手（pool を閉じる前に止めて書き切る。#945 の総点検）。
    rejection_writer: RejectionWriter,
    /// H2: PLC の時計合わせのスケジューラ（`crate::clock_sync::spawn_scheduler`）。
    /// [`RunningHub::shutdown_and_report`] の冒頭で合図を出して新しい回を止め、
    /// broker を止めた後に終わりを待つ（走っている回を全部待つ。どれも broker が
    /// 止まればすぐ終わる）。
    clock_sync_scheduler: crate::clock_sync::ClockSyncScheduler,
    /// [`HubRuntime::start_with_profile_dirs`] に渡された握ったフォルダの組（#661 661-1。
    /// 排他を取ったときは `_profile_lock` も同じハンドルを持つ）。`start` では `None`。
    _profile_dirs: Option<ProfileDirs>,
    /// profile の設定 DB の本体・`-wal`・`-shm` の握り（#623 PR2a。[`profile_db`]）。最初の
    /// 接続より前から持ち、[`RunningHub::shutdown_and_report`] で pool を閉じ終えた後に離す。
    /// 閉じ終えられなかった（[`DB_CLOSE_TIMEOUT`]）ときは離さず、プロセスの終わりまで持つ
    /// （返らない接続が残っている。サービスは緩めずに終わる）。profile の外の DB・`start`
    /// の経路では `None`。
    db_pins: Option<banto_safe_root::sqlite::PinnedSqlite>,
}

/// [`RunningHub::shutdown_and_report`] の結果（#661 661-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubShutdownReport {
    /// 設定 DB の pool を [`DB_CLOSE_TIMEOUT`] のうちに閉じ終えたか。`false` なら、
    /// どこかが接続を返さずに上限を過ぎた（661-2 のサービスは ACL を緩める前に見る）。
    pub db_closed: bool,
    /// ファイル・DB を扱う背景のタスク（書込み監査の剪定・24 時間の剪定・監査の流し込み）と
    /// 切り離したタスク（`crate::detached`）が、それぞれの上限のうちにすべて終わったか。
    /// `false` なら、DB を閉じた後も profile のファイルを触るタスクが残りうる（サービスは
    /// ACL を緩める前に見る）。
    pub tasks_finished: bool,
}

/// 停止の最後に設定 DB の pool を閉じるのを待つ上限（#661 661-1）。`close` は貸し出し中の
/// 接続が返るのを待つので、返らない接続があっても停止を止めない。デスクトップの終了の
/// 予算（15 秒）の中に収まる長さ。
pub const DB_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// 終了のとき、拒否の監査の書き手を止めて表を書き切るのを待つ上限（#945 の総点検）。
pub const WRITE_AUDIT_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// 終了のとき、書込み監査の剪定のタスクの終わりを待つ上限（#1546）。合図の後は
/// 走っている 1 文だけを待つ。
pub const WRITE_AUDIT_PRUNE_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// 24 時間の剪定（tstore・監査ログ）と監査の保留の流し込みの終わりを待つ上限（abort しない）。
/// 収集の停止（`manager.shutdown()`）が、剪定の対象の一覧の作成と進行中の 1 ファイル分の削除を待つ時間は含まない
/// （そちらに上限は無い。モジュール doc の「シャットダウン順序」節）。
pub const BACKGROUND_TASK_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// 終了のとき、時計合わせのスケジューラの終わりを待つ上限（H2）。broker を止めた
/// 後に待つので、走っている回（全部を待つ）は監査を書くだけで終わる。
pub const CLOCK_SYNC_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// 終了のとき、REST・MCP・取り込みの handler が切り離したタスク（`crate::detached`）の
/// 終わりを待つ上限。過ぎても abort せず、残りの数をログに出して先へ進む。
pub const DETACHED_STOP_TIMEOUT: Duration = Duration::from_secs(5);

impl RunningHub {
    /// Attach this runtime to the process-owned HTTPS origin. Its attachment is
    /// detached before shutdown starts, without closing the shell's socket.
    pub fn attach_shell_transport(
        &mut self,
        transport: &Arc<crate::shell_transport::ShellTransport>,
    ) {
        self.shell_attachment = Some(
            transport.attach(
                self.shell_router
                    .as_ref()
                    .expect("running Hub router")
                    .clone(),
                self.manager.detached().clone(),
            ),
        );
    }
    /// axum サーバーの実バインドアドレス（`port: 0`で OS にポートを
    /// 選ばせた場合も実際の値が返る）。旧 `hub_run.rs`が `server.local_addr()`
    /// を直接使っていたのと同じ（設計 §3「D1」の `local_addr()`）。
    pub fn local_addr(&self) -> std::net::SocketAddr {
        self.server.local_addr()
    }

    /// The dedicated loopback TLS address, when configured.
    pub fn tls_local_addr(&self) -> Option<std::net::SocketAddr> {
        #[cfg(windows)]
        if let Some(monitor) = &self.desktop_tls_monitor {
            return monitor.status().address;
        }
        self.tls_server.as_ref().map(RunningTlsServer::local_addr)
    }

    /// 管理 UI・REST・WebSocket 用の LAN TLS。固定 loopback TLS と独立している。
    pub fn lan_tls_local_addr(&self) -> Option<std::net::SocketAddr> {
        self.lan_tls_server
            .as_ref()
            .map(RunningTlsServer::local_addr)
    }

    /// 8723 の TLS を失効で止める口（#1121 PR2c。サービスの Hub の周期の確かめが使う）。TLS を
    /// 待ち受けていなければ `None`（デスクトップの監視中は一時停止中も同じ共有ハンドルを返す）。
    /// 共有ハンドルは取得後の復帰先も止める。止めると、その証明書で張られた接続もすぐ切り、そのプロセスでは
    /// 再開しない（`crate::tls_listener` のモジュール doc「失効による停止」）。通常の停止
    /// （[`Self::shutdown_and_report`]）の挙動は変えない。
    pub fn tls_revoker(&self) -> Option<TlsRevoker> {
        #[cfg(windows)]
        if let Some(monitor) = &self.desktop_tls_monitor {
            return monitor.revoker();
        }
        self.tls_server.as_ref().map(RunningTlsServer::revoker)
    }

    /// デスクトップ既定 TLS の状態と理由（表示は PR3 で接続する）。
    #[cfg(windows)]
    pub fn desktop_tls_status(
        &self,
    ) -> Option<crate::hub_tls_prepare::desktop::watch::DesktopTlsStatus> {
        self.desktop_tls_monitor
            .as_ref()
            .map(|monitor| monitor.status())
            .or_else(|| self.desktop_tls_initial_status.clone())
    }

    #[cfg(windows)]
    pub fn desktop_tls_recreation(
        &self,
    ) -> Option<crate::hub_tls_prepare::desktop::watch::RecreationHandle> {
        self.desktop_tls_monitor
            .as_ref()
            .map(|monitor| monitor.recreation_handle())
    }

    /// Obtain the process-wide serialized collection controller.
    pub fn controller(&self) -> Arc<CollectionController> {
        self.controller.clone()
    }

    /// このモジュール doc の「シャットダウン順序」節どおりに teardown する。
    /// 呼び出し側（ホスト）は自分の停止トリガー（Ctrl-C / SCM Stop /
    /// トレイ）を待ってからこれを呼ぶこと。
    ///
    /// 最後に設定 DB の pool を閉じる（#661 661-1。結果が要るときは
    /// [`Self::shutdown_and_report`]）。
    pub async fn shutdown(self) {
        let _ = self.shutdown_and_report().await;
    }

    /// [`Self::shutdown`] と同じ順で畳み、最後に設定 DB の pool を閉じて（上限
    /// [`DB_CLOSE_TIMEOUT`]）、閉じ終えたかを返す（#661 661-1。661-2 のサービスは、
    /// 閉じ終えてから ACL を緩める）。閉じ終えられなかったか、ファイル・DB を扱うタスクが
    /// 残ったら（[`HubShutdownReport::tasks_finished`]）、profile の排他と握ったフォルダを
    /// プロセスの終わりまで離さない（閉じ終えられなければ DB の握りも）。
    pub async fn shutdown_and_report(mut self) -> HubShutdownReport {
        // Detach before any collector, transport or DB shutdown.
        let detached_stop_timeout = if let Some(attachment) = self.shell_attachment.take() {
            let started = tokio::time::Instant::now();
            attachment.detach().await;
            // Share the existing detached-task budget rather than adding
            // another wait to the desktop host's shutdown deadline.
            DETACHED_STOP_TIMEOUT.saturating_sub(started.elapsed())
        } else {
            DETACHED_STOP_TIMEOUT
        };
        self.shell_router.take();
        // 周期の検査/再 bind を先に待ち切り、以後の停止や profile の解放と競合させない。
        #[cfg(windows)]
        if let Some(monitor) = &mut self.desktop_tls_monitor {
            monitor.signal_stop();
        }
        log_line("banto-hub: shutting down");
        // #392 A2 レビュー（2026-10-12）: 終了の受付の**取り消せない**印を立て、以降の収集の
        // 開始（REST/MCP はこの関数の最後の `server.stop()` まで受け付けて
        // いる）を 409 で断る。この印は誰も下ろさない（トレイの `AskAgain` が
        // 下ろすのは確認のための一時的な印だけ。`crate::controller` の doc
        // 「終了の受付」）。トレイの「アプリを終了」は確認の段階で一時的な印を
        // 立てており、ここで取り消せない方に上げる。Windows サービスの停止は
        // ここが最初。既に受け付けられて走っている開始（印を立てる前の
        // もの）は、ここでは待たない - 従来どおり下の `manager.shutdown()` が
        // 止める。
        let _ = self.controller.begin_shutdown();
        // H2: 時計合わせの新しい回を出さない（待たない。終わりは broker を止めた後に待つ）。
        self.clock_sync_scheduler.signal_stop();
        // #1546: 書込み監査の剪定にも止める合図だけを出す（待つのは pool を閉じる前）。
        self.write_audit_prune_task.signal_stop();
        // 24 時間の剪定と監査の流し込みにも合図だけを出す（終わりは pool を閉じる前に待つ）。
        self.prune_task.signal_stop();
        self.audit_spool_task.signal_stop();
        // #1710: DB 登録の受付を、終了の途中で自動で戻さない（終わりは pool を閉じる前に待つ）。
        self.db_command_recovery_task.signal_stop();
        // handler が切り離す保存・監査のタスク（時計合わせの PUT・POST も）の受付を閉じる
        // （以後は 503 で何もしない）。走っているものは `server.stop()` の後・pool を閉じる
        // 前に待つ（このモジュール doc の「シャットダウン順序」節「切り離したタスク」）。
        self.manager.detached().close();
        // 取り込みの WS を close 1001 `server_shutdown` で閉じさせ、以後に開く WS も同じく
        // 閉じる（2026-11-07 オーナー決定）。upgrade 済みの WS は `server.stop()` では閉じない
        // ので、ここで合図する。冒頭に置くのは、閉じる手順（相手の close の返事を待つ、上限
        // `ingest::ws::WRITER_DRAIN_TIMEOUT`）と切断の監査を残りの停止と並べて進め、下の
        // 切り離したタスクの待ちより前に終わらせるため（再接続して来たブリッジも断られる）。
        self.manager.ingest_hub().shutdown();
        // T14-1（このモジュール doc の「T14-1 での唯一の挙動変化」節・設計 §3「D1」・§9「D7」）:
        // computed 評価ループは DB・ファイルを触らないので abort で止める。位置は「消費者を先に
        // 止める」既存方針と揃え、`mqtt.shutdown()` より前（`manager` の読み取り専用消費者）。
        // 24 時間の剪定と監査の流し込みは DB・ファイルを触るので abort せず、冒頭で合図だけを
        // 出した（終わりは pool を閉じる前に待つ）。
        self.eval_handle.abort();
        // 外部 DB 連携 S2: DB Source の接続タスクは `ServerTagStore` への
        // 書き手なので、`manager.shutdown()` より前で止める（このモジュール
        // doc の「シャットダウン順序」節「DB Source の位置」参照）。
        self.db_source.shutdown().await;

        // T3: stop the MQTT publisher (a consumer of `manager`) before
        // `manager.shutdown()` - same dependency-order reasoning as
        // `manager.shutdown()` before `sessions.shutdown()` below (stop the
        // dependent first, then the thing it depends on).
        self.mqtt.shutdown().await;
        // T4: gRPC サーバーも `manager` の消費者(read-only)なので、mqtt と
        // 同じ理由で `manager.shutdown()` より先に止める。
        self.grpc_server.shutdown().await;
        self.opcua.shutdown().await;
        // 新しい照合はもう来ないので、点検を止め、残った照合の終わりを待って断った記録の残りを
        // 書かせる（終わりは pool を閉じる前に待つ。上限はこの合図から数える）。
        self.opcua_key_watch.signal_stop();
        self.opcua_denial_writer.signal_stop();
        let opcua_denials_deadline = tokio::time::Instant::now()
            + crate::opcua_keys::LOGIN_LIMIT
            + background_task_stop_timeout();
        self.manager.shutdown().await;
        self.sessions.shutdown().await;
        // H2: broker を止めたので、走っていた時計合わせの回も終わっている（`TaskGone`
        // → 結果不明として監査）。pool を閉じる前にスケジューラの終わりを待つ。
        if !self
            .clock_sync_scheduler
            .stop_and_join(CLOCK_SYNC_STOP_TIMEOUT)
            .await
        {
            log_err_line(&format!(
                "banto-hub: [WARN] 時計合わせのスケジューラが {} 秒のうちに止まりませんでした",
                CLOCK_SYNC_STOP_TIMEOUT.as_secs()
            ));
        }
        // T9-2: simulators must outlive both the collector's tasks
        // (`manager`) and the broker sessions that may be dialing them
        // (`sessions`), so they are stopped last - see this module's doc
        // comment ("シャットダウン順序").
        self.sim_registry.shutdown().await;
        // #947（banto ADR-0035 §9、tyaro/banto#981）: 平文・TLS の待ち受けを台帳
        // （`WriteLedger::stop_all_until`）で止める。**全部の門を先に閉じ**（`close_all`。以後
        // どの口も書き込みを始めない。監視が持つ TLS の listener も台帳に入っているので閉じる。
        // 終了と同時に進んだ作り直しの世代は、停止が要求された状態で始まる）、それから並行に
        // 待つ（待ちは足し算でなく最も遅い 1 つ分）。証明書の作り直し・失効で前に止めた TLS の
        // 世代に残った書き込みも、台帳の枠で数えるので同じ締め切りで待つ。終了の途中で監視が
        // 失効で止めた世代（その停止は書き込みを待たない）の書き込みも、枠に数えられたまま
        // なので取りこぼさない。TLS の listener の停止はそれぞれのログを出す
        // （`RunningTlsListener::stop`）。
        self.listener_writes.close_all();
        #[cfg(windows)]
        let monitor = self.desktop_tls_monitor.take();
        let tls_server = self.tls_server.take();
        let lan_tls_server = self.lan_tls_server.take();
        let server = self.server;
        let listener_writes = self.listener_writes.clone();
        let stop_monitor = async {
            #[cfg(windows)]
            if let Some(monitor) = monitor {
                monitor.stop().await;
            }
        };
        let stop_tls = async {
            if let Some(tls_server) = tls_server {
                tls_server.stop().await;
            }
        };
        let deadline = tokio::time::Instant::now() + banto_server::DETACHED_WRITES_STOP_TIMEOUT;
        let stop_lan_tls = async {
            if let Some(listener) = lan_tls_server {
                listener.stop().await;
            }
        };
        let (_, _, _, outcome) = tokio::join!(
            stop_monitor,
            stop_tls,
            stop_lan_tls,
            listener_writes.stop_all_until([server], deadline)
        );
        if let Some(remaining) = outcome
            .servers
            .into_iter()
            .next()
            .and_then(|plain| plain.remaining())
        {
            log_err_line(&format!(
                "banto-hub: [WARN] 平文の待ち受けを止めた後も書き込みが {} 件走っています: {}",
                remaining.count(),
                remaining.operations().join(", ")
            ));
        }
        // 監視・TLS の停止は台帳の待ちと並べたので、その後の値を読み直す（門は閉じてあるので、
        // 走っている数は減るだけ）。
        let running = listener_writes.budget().running();
        if running > 0 {
            log_err_line(&format!(
                "banto-hub: [WARN] 待ち受けを止めた後も、受理した書き込みが {} 件走ったまま終了へ進みます（止めずに走らせます。ADR-0035）: {}",
                running,
                outcome.remaining.join(", ")
            ));
        }
        // サーバーを止めたので新しい handler は来ない。切断で捨てられた handler のものも
        // 含め、切り離したタスク（監査を書く）の終わりを pool を閉じる前に待つ。上限を
        // 過ぎても abort しない（DB を触るタスクを `abort()` で止めない）。
        let detached = self.manager.detached();
        let detached_done = detached.wait(detached_stop_timeout).await;
        if !detached_done {
            log_err_line(&format!(
                "banto-hub: [WARN] 切り離した保存・監査のタスクが {} 秒のうちに終わりませんでした（{} 件が残ったまま終了へ進みます）",
                detached_stop_timeout.as_secs_f64(),
                detached.pending()
            ));
        }
        // 背景の剪定・流し込みの終わりを、pool を閉じる前に並べて待つ（合図は冒頭で出してある。
        // 足し算にならないよう `join!`。上限を過ぎても abort しない）。
        // - #1546 書込み監査の剪定。
        // - 24 時間の剪定: 上の `manager.shutdown()` は、走っている剪定がロックを放すのを待って
        //   いる。剪定は冒頭の合図で次の日付ファイルの前に止まるので、待つのは対象の一覧の
        //   作成（列挙の全体）か、進行中の 1 ファイル分まで。その I/O の待ちに上限は無く、下の 5 秒には含まない（飛ばすと収集の
        //   書き切りを失う）。合図が先なので、新しい回は始まらない。
        // - 監査の流し込み: 監査を書く切り離したタスクの待ちの後。流し込みは行が入ってから
        //   ファイルを消すので、途中で上限を過ぎても失われない（次の起動で流し直す）。
        // - DB 登録の監査の復帰: 走っている 1 回（1 つの取引）だけを待つ。
        // - OPC UA のキーの点検: 走っている 1 回だけを待つ（起動し直しの待ちは
        //   `opcua.shutdown()` で終わっている）。
        // - OPC UA の断った記録: 残った照合と、最後の書き出し。
        let (
            write_audit_prune_done,
            prune_done,
            spool_done,
            recovery_done,
            opcua_keys_done,
            opcua_denials_done,
        ) = tokio::join!(
            self.write_audit_prune_task
                .stop_and_join(WRITE_AUDIT_PRUNE_STOP_TIMEOUT),
            self.prune_task
                .stop_and_join(background_task_stop_timeout()),
            self.audit_spool_task
                .stop_and_join(background_task_stop_timeout()),
            self.db_command_recovery_task
                .stop_and_join(background_task_stop_timeout()),
            self.opcua_key_watch
                .stop_and_join(background_task_stop_timeout()),
            self.opcua_denial_writer.stop_and_join(
                opcua_denials_deadline.saturating_duration_since(tokio::time::Instant::now())
            ),
        );
        let (opcua_logins, opcua_unwritten) = self.opcua.denials_left();
        let tasks_finished = detached_done
            && write_audit_prune_done
            && prune_done
            && spool_done
            && recovery_done
            && opcua_keys_done
            && opcua_denials_done
            && opcua_logins == 0;
        if !write_audit_prune_done {
            log_err_line(&format!(
                "banto-hub: [WARN] 書込み監査の剪定のタスクが {} 秒のうちに止まりませんでした",
                WRITE_AUDIT_PRUNE_STOP_TIMEOUT.as_secs()
            ));
        }
        if !prune_done {
            log_err_line(&format!(
                "banto-hub: [WARN] tstore・監査ログの剪定のタスクが {} 秒のうちに止まりませんでした",
                BACKGROUND_TASK_STOP_TIMEOUT.as_secs()
            ));
        }
        if !spool_done {
            log_err_line(&format!(
                "banto-hub: [WARN] 監査の保留の流し込みのタスクが {} 秒のうちに止まりませんでした",
                BACKGROUND_TASK_STOP_TIMEOUT.as_secs()
            ));
        }
        if !recovery_done {
            log_err_line(&format!(
                "banto-hub: [WARN] DB 登録の監査の復帰のタスクが {} 秒のうちに止まりませんでした",
                BACKGROUND_TASK_STOP_TIMEOUT.as_secs()
            ));
        }
        if !opcua_keys_done {
            log_err_line(&format!(
                "banto-hub: [WARN] OPC UA のキーの点検のタスクが {} 秒のうちに止まりませんでした",
                BACKGROUND_TASK_STOP_TIMEOUT.as_secs()
            ));
        }
        if !opcua_denials_done || opcua_logins > 0 || opcua_unwritten > 0 {
            log_err_line(&format!(
                "banto-hub: [WARN] OPC UA の利用者を断った記録を書き切れないまま終了へ進みます（書けていない断り {opcua_unwritten} 件、終わっていない照合 {opcua_logins} 件）"
            ));
        }
        // #945 の総点検: 書込みの入口（REST・gRPC・MCP）が止まったので、拒否の監査の
        // 書き手を止めて、表の残りを書き切ってから pool を閉じる（閉じたあとでは書けず
        // 失われる）。DB が詰まっていても止めないよう上限で切り上げ、残りは 1 行のログに
        // まとめる。
        if tokio::time::timeout(WRITE_AUDIT_FLUSH_TIMEOUT, self.rejection_writer.shutdown())
            .await
            .is_err()
        {
            log_err_line(&format!(
                "banto-hub: [WARN] 拒否の監査を {} 秒のうちに書き切れませんでした（{} 件を記録できずに終了します）",
                WRITE_AUDIT_FLUSH_TIMEOUT.as_secs(),
                self.write_audit.unwritten_rejections()
            ));
        }
        // #661 661-1: 書き手（サーバー・収集・監査の流し込み）を止めた後に、設定 DB を
        // 閉じる（WAL を畳んでファイルを離す）。返らない接続があっても上限で切り上げる。
        // #623 PR2a: 閉じ終えたら握りを離す（[`close_db_then_release`]）。握りは設定 DB の名前を
        // 守る物なので、離すかは `db_closed` だけで決める: 閉じた pool からは新しい接続を
        // 開けず、残ったタスクも設定 DB には触れない。
        let db_closed = close_db_then_release(&self.pool, self.db_pins.take()).await;
        if !(db_closed && tasks_finished) {
            // 閉じ終えられなかったか、ファイルを扱うタスクが残ったら、profile の排他と握った
            // フォルダも離さない（`self` の drop で離れないよう忘れる。返らない接続・残った
            // タスクが profile を触る間に同じ profile で次の Hub を起動させない。#623 PR2a の
            // レビュー P2）。
            std::mem::forget(self._profile_lock.take());
            std::mem::forget(self._profile_dirs.take());
        }
        HubShutdownReport {
            db_closed,
            tasks_finished,
        }
    }
}

/// 設定 DB の開き方（#623 PR2a、[`profile_db`]）。
enum ProfileDb {
    /// profile の外（`BANTO_DB` など）: 渡されたパスのまま開く。
    Path(String),
    /// profile の `config\banto-hub.sqlite3`: 本体・`-wal`・`-shm` を握った組で開く。
    Pinned(banto_safe_root::sqlite::PinnedSqlite),
}

/// 設定 DB の開き方（#661 661-1・#623 PR2a、[`HubRuntime::start_with_profile_dirs`]）。
/// profile の `config\banto-hub.sqlite3`（渡された綴りか本当のパス）なら、`dirs.config` で
/// 本体・`-wal`・`-shm` を無ければ空で作って握る（`ManagedDir::pin_sqlite`。`-journal` は
/// 握らず作らず、在るならリンク・reparse point・フォルダでないかを確かめる）。それ以外
/// （`BANTO_DB` が profile の外など）はそのまま返す。
///
/// 運用モードの形に締めた組（サービス、`checked_access`）なら、`config` と各ファイルの
/// 記述子がその形かも確かめる（`pin_sqlite_checked`。締めた後に外から変えられていたら開かない）。
fn profile_db(dirs: &ProfileDirs, db_path: String) -> Result<ProfileDb, ProfileDirsError> {
    let path = Path::new(&db_path);
    let in_config = path == dirs.config.path().join(DB_FILE_NAME)
        || path == dirs.config.final_path().join(DB_FILE_NAME);
    if !in_config {
        return Ok(ProfileDb::Path(db_path));
    }
    let pinned = match &dirs.checked_access {
        Some(expected) => dirs.config.pin_sqlite_checked(DB_FILE_NAME, expected),
        None => dirs.config.pin_sqlite(DB_FILE_NAME),
    }
    .map_err(|error| ProfileDirsError::Reopen {
        name: DB_FILE_NAME.to_string(),
        error,
    })?;
    Ok(ProfileDb::Pinned(pinned))
}

/// `path` が握ったフォルダ `dir` そのもの（渡された綴りか本当のパス）か（#661 661-1）。
fn is_profile_dir(path: &Path, dir: &banto_safe_root::ManagedDir) -> bool {
    path == dir.path() || path == dir.final_path()
}

/// T6-2 (docs/hub/tag-server-design.md §4.2/§4.3(a)): create the reserved
/// `"virtual"`-protocol connection named `name` if no connection with that
/// name exists yet - idempotent across restarts (checked by name first
/// rather than relying on the registry's `UNIQUE` constraint to reject a
/// duplicate `create`, so a normal restart never even attempts - and logs -
/// a doomed insert). `host`/`port` are left at their virtual-protocol
/// defaults (empty/`0` - `banto_tags::plc_connection`'s relaxed validation
/// for `"virtual"`). A failure here (e.g. a corrupt registry) is logged and
/// never fatal - same "must not prevent the server from starting" posture
/// as the startup catalog commit in [`HubRuntime::start`].
async fn ensure_virtual_connection(
    pool: &SqlitePool,
    registry: &Arc<banto_driver_api::DriverRegistry>,
    name: &str,
) {
    let already_exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM plc_connections WHERE name = ?")
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|err| {
                log_err_line(&format!(
                    "banto-hub: 予約接続 {name} の存在確認に失敗しました: {err}"
                ));
                0
            });
    if already_exists > 0 {
        return;
    }

    // R2b-1d（設計 §4.2）: 予約接続もレジストリつきの入口で作る（`virtual` は
    // `crate::computed::driver::VirtualDriver`、host が登録する）。
    let svc = PlcConnectionService::with_registry(pool.clone(), registry.clone());
    if let Err(err) = svc
        .create_settings(ConnectionSettingsInput {
            name: name.to_string(),
            protocol: VIRTUAL_PROTOCOL.to_string(),
            enabled: true,
            simulation: false,
            secrets: Default::default(),
            settings: Default::default(),
        })
        .await
    {
        log_err_line(&format!(
            "banto-hub: 予約接続 {name} の自動プロビジョニングに失敗しました: {err}"
        ));
    }
}

/// tstore・監査ログの 24 時間ごとの剪定のタスク（起動時の 1 回目は呼び出し側が済ませる）。
/// 止めるのは合図（abort しない。ファイルと DB を消すので、途中で落とさない）。
fn spawn_prune_task(
    settings: SettingsService,
    manager: Arc<CollectorManager>,
    clock: Arc<dyn banto_tstore::Clock>,
    audit: AuditLogService,
) -> SignalledTask {
    spawn_prune_task_every(settings, manager, clock, audit, PRUNE_INTERVAL)
}

/// [`spawn_prune_task`] の周期を指定する版。合図は周期の待ちと、2 つの剪定の間で見る
/// （剪定の future は `select!` に入れず、走っている回は終わるまで待つ）。tstore の剪定の中では
/// 日付ファイルの間でも見る。
fn spawn_prune_task_every(
    settings: SettingsService,
    manager: Arc<CollectorManager>,
    clock: Arc<dyn banto_tstore::Clock>,
    audit: AuditLogService,
    period: Duration,
) -> SignalledTask {
    SignalledTask::spawn(move |mut stop| async move {
        let mut interval = tokio::time::interval(period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        interval.tick().await; // 最初の tick は即時。起動時の剪定は済んでいる
        while next_tick_or_stop(&mut interval, &mut stop).await {
            let stop_in_prune = stop.clone();
            prune_once_until(&settings, &manager, clock.as_ref(), move || {
                *stop_in_prune.borrow()
            })
            .await;
            if *stop.borrow() {
                break;
            }
            audit_prune_once(&settings, &audit).await;
        }
    })
}

/// One retention sweep (design §3.3): read the configured retention days
/// and delete tstore files older than that, today computed from `clock`.
/// Errors are logged, never fatal. If the settings read itself fails the
/// sweep is skipped (not defaulted - a default could delete history the
/// operator configured to keep) and retried next cycle; an *unset* value is
/// a different case, defaulted inside `store_config`.
///
/// T19 S2-d（UX-39）: `retention_days` is now `Option<i64>` -
/// `None`（無制限）means the operator explicitly chose "don't prune", so
/// this sweep is skipped entirely rather than calling
/// [`banto_tstore::prune_files`] with some sentinel day count. Likewise, if
/// the stored value doesn't fit in the `u32` [`banto_tstore::prune_files`]
/// expects, the sweep is skipped (not defaulted to some day count) - see the
/// comment at the `u32::try_from` call below.
async fn prune_once(
    settings: &SettingsService,
    manager: &CollectorManager,
    clock: &dyn banto_tstore::Clock,
) {
    prune_once_until(settings, manager, clock, || false).await;
}

/// [`prune_once`] の、日付ファイルの間で止められる版
/// （[`CollectorManager::prune_data_files_until`]）。
async fn prune_once_until(
    settings: &SettingsService,
    manager: &CollectorManager,
    clock: &dyn banto_tstore::Clock,
    stop: impl Fn() -> bool + Send + Sync + 'static,
) {
    let retention_days = match settings.store_config().await {
        Ok(config) => config.retention_days,
        // 読めなかったときは既定日数にせず、この周期は何も消さない（次の周期で
        // 再試行する）。無制限や長い保持日数の設定なのに既定の日数で消すと、
        // 履歴を失う（ChronoGazer の #540 `SweepOutcome::SettingsUnreadable` と
        // 同じ）。「未設定なら既定」は `store_config` 自身がやる別の話。
        Err(err) => {
            log_err_line(&format!(
                "banto-hub: 保持設定の読み取りに失敗したため、今回の剪定をスキップしました（次の周期で再試行）: {err}"
            ));
            return;
        }
    };
    let Some(retention_days) = retention_days else {
        log_line("banto-hub: tstore 保持期間は無制限のため剪定をスキップしました");
        return;
    };
    // 剪定は不可逆な削除なので、保持日数が`u32`に収まらない想定外の値
    // （`parse_retention`は上限クランプをしないため、DBを直接編集された
    // 等で`u32::MAX`超の値が入り得る）のときは、削除する側ではなく
    // 保持する側（上の無制限スキップと同じくスキップ）に倒す。
    let Ok(retention_days) = u32::try_from(retention_days) else {
        log_err_line(&format!(
            "banto-hub: tstore 保持日数の値が想定外のため剪定をスキップしました: {retention_days}"
        ));
        return;
    };
    let today = LocalDate::from_epoch_ms(clock.now_ms(), clock.utc_offset_ms());
    // 収集中は書き込み側を通して消す（開いている日付のファイルを消さない、#541）。
    match manager
        .prune_data_files_until(retention_days, today, stop)
        .await
    {
        Ok(report) => {
            if !report.deleted.is_empty() {
                log_line(&format!(
                    "banto-hub: tstore 保持期間剪定: {} ファイル削除",
                    report.deleted.len()
                ));
            }
        }
        Err(err) => log_err_line(&format!(
            "banto-hub: tstore 保持期間剪定に失敗しました: {err}"
        )),
    }
}

/// One audit-log retention sweep (docs/hub/banto-hub-remaining-plan.md P3-a
/// 追補、2026-08-12): read the configured retention policy (days/rows) and
/// call [`AuditLogService::prune`]. Mirrors [`prune_once`]'s shape
/// (best-effort - a settings-read failure or a prune failure is only
/// logged, never fatal / never stops the caller's loop).
///
/// Called from three places, matching chronogazer/relay-wright's "no
/// separate background task" reasoning MINUS the "no periodic task" part -
/// banto-hub is a 24/7 headless collector (unlike the Tauri-shell reference
/// apps, which are desktop apps a human restarts often), so a deployment
/// that never opens the audit-log viewer and never restarts would otherwise
/// never prune at all. The 24h periodic tstore sweep below already exists
/// for the same class of problem (design §3.3), so audit-log retention now
/// rides along on it instead of inventing a second timer:
/// - once at startup ([`HubRuntime::start`]),
/// - every tick of the existing 24h tstore retention loop
///   ([`HubRuntime::start`]'s `prune_task`), and
/// - opportunistically before every `POST /api/audit-log/list` without
///   `asOfId` (the list handler of banto's
///   `banto_server::routes::audit_log_router`, I3') - kept for low-latency
///   effect on an admin who just changed the retention policy and
///   immediately reopens the viewer, even though the 24h loop now makes it
///   non-load-bearing.
async fn audit_prune_once(settings: &SettingsService, audit: &AuditLogService) {
    let config = match settings.audit_config().await {
        Ok(config) => config,
        Err(err) => {
            log_err_line(&format!(
                "banto-hub: 監査ログの保持設定の読み取りに失敗しました: {err}"
            ));
            return;
        }
    };
    if let Err(err) = audit
        .prune(config.retention_days, config.retention_rows)
        .await
    {
        log_err_line(&format!("banto-hub: 監査ログの剪定に失敗しました: {err}"));
    }
}

/// The URLs a client can use to reach a server that is ACTUALLY listening on
/// `addr` (its `RunningServer::local_addr()`) - for the startup log's
/// "listening at" list. banto v2.0.0 移行（PR1a オーナーレビュー P3）: the
/// bind setting is a free string handed to `TcpListener::bind`, so a host
/// name such as `localhost` binds fine but `lan_urls_for_bind` cannot parse
/// it as an IP and would list nothing. The bound address is always an IP;
/// an unspecified `0.0.0.0` bind stays `0.0.0.0` here, so every interface is
/// still listed. (An IPv6 bound address lists nothing, by banto's
/// `lan_urls_for_bind` policy - IPv6 is out of scope for now.)
fn listening_urls(addr: std::net::SocketAddr) -> Vec<String> {
    lan_urls_for_bind(&addr.ip().to_string(), addr.port())
}

/// Hub の HTTP 応答に付けるセキュリティヘッダー（banto の `SecurityHeaders`、
/// #500・#505）。既定は banto の厳格な CSP（`connect-src 'self'`）で、
/// **TCP の接続元と要求の宛先（`Host`／`:authority`）の両方が loopback の
/// 要求にだけ**（`request_is_loopback_local`、banto v5.1.0）`connect-src` に
/// Tauri IPC（`ipc:`・`http://ipc.localhost`、`TAURI_IPC_CONNECT_SRC`）を足す。
///
/// なぜ広げるか: デスクトップ版（`banto-hub-shell`）は起動後に窓を
/// `http://127.0.0.1:<port>/` へ navigate するので、管理画面には窓の CSP では
/// なくこの応答の CSP が掛かる。`/status` の「Windows サービス」カードが使う
/// Tauri IPC の fetch が `connect-src 'self'` に止められ、読み込むたびに CSP
/// 違反が出ていた（Tauri が postMessage に切り替えるので動作はしていた）。
///
/// なぜ接続元と宛先の AND か: 接続元は TCP の接続から決まり、リモートの
/// ページやリンクからは選べない。ただし同一ホストのリバースプロキシ
/// （`reverse_proxy 127.0.0.1:8722` の Caddy など）の後ろでは全要求の接続元が
/// loopback になるので、接続元だけでは LAN の閲覧者にも広がってしまう。
/// ブラウザは移った URL から `Host` を付けるので、`Host` を保つプロキシ経由の
/// LAN の閲覧者は公開名や LAN のアドレスを出して厳格なまま、シェルは
/// `127.0.0.1` へ移るので広がる。`Host` は相手が決められるが、AND なので
/// 狭める方向にしか働かない。`X-Forwarded-Host`・`Forwarded` は見ない。
/// 広げた CSP を普通のブラウザが受け取っても、`ipc:` は扱えない scheme で、
/// `http://ipc.localhost` は**閲覧者自身の** loopback の 80/443 番を指すだけ
/// （外への持ち出し先にはならない）。運用条件（プロキシは `Host` を保つ、
/// 共有キャッシュは `Host` ごとに分ける）は docs/hub/banto-hub-operations.md §6・
/// tag-server-design.md §5.6、banto の `security_headers.rs` 冒頭の doc を参照。
pub(crate) fn hub_security_headers() -> SecurityHeaders {
    SecurityHeaders::new()
        .extra_connect_src(TAURI_IPC_CONNECT_SRC)
        .expect("TAURI_IPC_CONNECT_SRC is a fixed, valid set of CSP sources")
        .extra_connect_src_when(request_is_loopback_local)
}

/// `router` に [`hub_security_headers`] を最外で掛ける。
fn with_hub_security_headers(router: axum::Router) -> axum::Router {
    with_security_headers_using(router, hub_security_headers())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_db;

    /// PR1a オーナーレビュー P3: the startup log's URLs come from the bound
    /// address - a loopback bind lists exactly that URL, and an unspecified
    /// bind still lists the loopback one (plus one per LAN interface).
    #[test]
    fn listening_urls_come_from_the_bound_address() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        assert_eq!(
            listening_urls(addr),
            vec![format!("http://127.0.0.1:{}", addr.port())]
        );

        let listener = std::net::TcpListener::bind("0.0.0.0:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        assert_eq!(addr.ip().to_string(), "0.0.0.0");
        assert!(
            listening_urls(addr).contains(&format!("http://127.0.0.1:{}", addr.port())),
            "{:?}",
            listening_urls(addr)
        );
    }

    /// T14-1 実装指示 §7「テスト」の最小 smoke テスト:
    /// `HubRuntime::start` → `local_addr()` → `shutdown()` が一時 DB /
    /// 一時 data_dir を使って一巡できることを確認する - レジストリが空
    /// （PLC 接続0件）でも起動時の catalog の commit は成功する
    /// （`crate::hub::tests::commit_and_apply_on_an_empty_registry_is_not_an_error`
    /// と同じ前提）。`port_override: Some(0)`で OS に空きポートを選ばせる
    /// ので、他のテストとの bind 競合が起きない。
    ///
    /// `crate::test_support`のモジュール doc: `TempDir::drop`のリトライは
    /// マルチスレッドランタイムを要する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_port_exclusion_uses_resolved_persisted_plain_port() {
        let dir = crate::test_support::TempDir::new("shell-persisted-port");
        let mut config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dir
                .path()
                .join("hub.sqlite3")
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".into()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test".into(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let hub = HubRuntime::start(config.clone()).await.unwrap();
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let persisted = holder.local_addr().unwrap().port();
        SettingsService::new(Db::Sqlite(hub.pool.clone()))
            .set_hub_server_config(&crate::settings::ServerSettings {
                port: persisted,
                bind: "127.0.0.1".into(),
            })
            .await
            .unwrap();
        hub.shutdown().await;
        drop(holder);
        config.port_override = None;
        let hub = HubRuntime::start(config).await.unwrap();
        assert_eq!(
            hub.local_addr().port(),
            persisted,
            "shell initialization must use this resolved port, not its default probe port"
        );
        let transport =
            crate::shell_transport::ShellTransport::start_avoiding(&[hub.local_addr().port()])
                .await
                .unwrap();
        assert_ne!(
            transport.local_addr().port(),
            persisted,
            "shell origin must exclude the resolved persisted plain port"
        );
        assert!(
            std::net::TcpListener::bind(hub.local_addr()).is_err(),
            "Hub retains its configured plain listener"
        );
        transport.stop_for_test().await;
        hub.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_local_addr_then_shutdown_round_trip() {
        let dir = crate::test_support::TempDir::new("hub-runtime-smoke");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let data_dir = dir.path().join("data");

        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(data_dir),
            profile_id: "test".to_string(),
            host_kind: HubHostKind::Console,
            // T17-1: このテストは既存の start->shutdown ラウンドトリップ
            // だけを検証する - profile 排他自体は下の
            // `start_fails_with_profile_lock_when_another_guard_already_holds_it`
            // が別途検証するので、ここでは無関係な profile ロック競合を
            // 避けるため skip する（このモジュール doc の`skip_profile_lock`
            // フィールド doc comment参照）。
            skip_profile_lock: true,
            default_tls: None,
        };

        let hub = HubRuntime::start(config)
            .await
            .expect("HubRuntime::start should succeed against a fresh temp DB");

        let addr = hub.local_addr();
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
        assert_ne!(addr.port(), 0, "the OS should have assigned a real port");

        hub.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn config_bundle_pending_survives_restart_and_blocks_edits_and_collection() {
        use crate::controller::{CollectionState, RunMode};
        let dir = crate::test_support::TempDir::new("hub-runtime-config-bundle");
        let config = || HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dir
                .path()
                .join("registry.sqlite3")
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let hub = HubRuntime::start(config()).await.unwrap();
        let revision = {
            let mut conn = hub.pool.acquire().await.unwrap();
            crate::config_bundle::snapshot::load(&mut conn, hub.manager.registry())
                .await
                .unwrap()
                .revision
        };
        sqlx::query("INSERT INTO hub_config_bundle_pending(id,hub_version,bundle,revision,declaration) VALUES(1,?,'test',?,'{}')")
            .bind(env!("CARGO_PKG_VERSION"))
            .bind(revision)
            .execute(&hub.pool).await.unwrap();
        // REST を既に通過して DB を待っていた編集でも設定を変更できない。
        let error = sqlx::query("UPDATE plc_connections SET name=name")
            .execute(&hub.pool)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("reflection pending"), "{error}");
        hub.shutdown().await;

        let hub = HubRuntime::start(config()).await.unwrap();
        assert!(hub.controller.bundle_pending());
        assert!(hub
            .controller
            .commit_catalog_and_apply_live()
            .await
            .is_err());
        for mode in [RunMode::Configured, RunMode::AllSimulation] {
            let status = hub.controller.start(mode).await.unwrap();
            assert_eq!(status.state, CollectionState::Stopped);
            assert_eq!(status.run_id, None);
        }
        assert!(hub.manager.sessions().connection_ids().is_empty());
        assert!(hub
            .manager
            .if_publication_current(hub.manager.revision(), || ())
            .is_none());
        hub.shutdown().await;
    }

    /// #1710: 製品の起動の手順だけが、選ばれていた受付を戻す。設定 DB を開くだけでは戻らない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_command_acceptance_resumes_only_when_chosen() {
        use crate::db_resources::{command_status, set_command_acceptance, AcceptanceInput};
        let dir = crate::test_support::TempDir::new("hub-runtime-db-acceptance");
        let db_path = dir.path().join("registry.sqlite3");
        let config = || HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db_path.to_string_lossy().into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        for auto_resume in [true, false] {
            let hub = HubRuntime::start(config()).await.unwrap();
            let state = command_status(&hub.manager).await.unwrap();
            assert_eq!(state["enabled"], false);
            let input = AcceptanceInput {
                enabled: true,
                transactions_ended: true,
                replay_prevented: true,
                auto_resume,
            };
            set_command_acceptance(&hub.manager, "admin", input)
                .await
                .unwrap();
            hub.shutdown().await;

            let pool = crate::db::init_db(&db_path).await.unwrap();
            let saved: (bool, bool) =
                sqlx::query_as("SELECT enabled,auto_resume FROM hub_db_command_control")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(saved, (false, auto_resume));
            pool.close().await;

            let hub = HubRuntime::start(config()).await.unwrap();
            let state = command_status(&hub.manager).await.unwrap();
            assert_eq!(state["enabled"], auto_resume);
            assert_eq!(state["autoResume"], auto_resume);
            let stop = AcceptanceInput {
                enabled: false,
                transactions_ended: false,
                replay_prevented: false,
                auto_resume: false,
            };
            set_command_acceptance(&hub.manager, "admin", stop)
                .await
                .unwrap();
            hub.shutdown().await;
        }
    }

    /// #1710: 製品の起動が復帰の処理を始めていて、保存できなかった停止を保存し直す。
    /// 最初の間隔（5 秒）をそのまま待つ。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_command_recovery_runs_with_the_hub() {
        use crate::db_resources::{command_status, set_command_acceptance, AcceptanceInput};
        let dir = crate::test_support::TempDir::new("hub-runtime-db-recovery");
        let db_path = dir.path().join("registry.sqlite3");
        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db_path.to_string_lossy().into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .unwrap();
        let pool = hub.manager.pool();
        sqlx::raw_sql(
            "CREATE TRIGGER full BEFORE INSERT ON hub_db_audit
            BEGIN SELECT RAISE(ABORT,'test: full'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let stop = AcceptanceInput {
            enabled: false,
            transactions_ended: false,
            replay_prevented: false,
            auto_resume: false,
        };
        assert!(set_command_acceptance(&hub.manager, "admin", stop)
            .await
            .is_err());
        let state = command_status(&hub.manager).await.unwrap();
        assert_eq!(state["stopUnsaved"], true);
        sqlx::raw_sql("DROP TRIGGER full")
            .execute(&pool)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(120), async {
            while command_status(&hub.manager).await.unwrap()["stopUnsaved"] == true {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("停止が保存されない");
        let report = hub.shutdown_and_report().await;
        assert!(report.db_closed && report.tasks_finished, "{report:?}");
    }

    fn plain_profile_dirs(dir: &crate::test_support::TempDir) -> ProfileDirs {
        let paths = resolve_profile_paths(dir.path(), "dirs").expect("valid profile id");
        crate::profile_lock::open_profile_dirs(
            &crate::profile_lock::plain_profile_root_spec(&paths),
            None,
        )
        .expect("open dirs")
    }

    /// #661 661-1: 握った組を渡して起動し、止めると設定 DB を閉じ終える（閉じた後は
    /// DB のファイルを消せる - Windows では開いたままだと消せない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_with_profile_dirs_then_shutdown_closes_the_db() {
        let dir = crate::test_support::TempDir::new("hub-runtime-profile-dirs");
        let dirs = plain_profile_dirs(&dir);
        let db = dirs.config.path().join(DB_FILE_NAME);
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db.to_string_lossy().into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: "dirs".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };

        let hub = HubRuntime::start_with_profile_dirs(config, dirs.clone())
            .await
            .expect("start with profile dirs");
        let report = hub.shutdown_and_report().await;
        assert!(report.db_closed, "{report:?}");
        assert!(db.is_file());
        std::fs::remove_file(&db).expect("閉じた DB は消せる");
    }

    /// #623 PR2a: 握った（Guarded）profile の設定 DB は、本体・`-wal`・`-shm` を握ったまま
    /// 開く。稼働中は 3 つとも改名・削除できず、停止の `close` は数秒待たずに閉じ終える
    /// （`SQLITE_FCNTL_PERSIST_WAL`）。閉じた後はチェックポイント済みの `-wal`・`-shm` が残り、それがあるまま
    /// 起動し直しても行は残る。停止の後は握りを離している（消せる）。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guarded_profile_db_is_pinned_until_the_pool_is_closed() {
        let dir = crate::test_support::TempDir::new("hub-runtime-pinned-db");
        let paths = resolve_profile_paths(dir.path(), "pinned").expect("valid profile id");
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        let mut spec = crate::profile_lock::plain_profile_root_spec(&paths);
        spec.mode = banto_safe_root::root::Mode::Guarded;
        spec.owners = vec![banto_safe_root::acl::current_user_sid().expect("今の利用者の SID")];
        let open = || crate::profile_lock::open_profile_dirs(&spec, None).expect("open dirs");
        let config = |dirs: &ProfileDirs| HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dirs
                .config
                .path()
                .join(DB_FILE_NAME)
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: "pinned".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let names = |dirs: &ProfileDirs| {
            ["", "-wal", "-shm"].map(|suffix| {
                dirs.config
                    .final_path()
                    .join(format!("{DB_FILE_NAME}{suffix}"))
            })
        };

        let dirs = open();
        let files = names(&dirs);
        let hub = HubRuntime::start_with_profile_dirs(config(&dirs), dirs)
            .await
            .expect("start");
        assert!(hub.db_pins.as_ref().expect("握っていない").is_held());
        sqlx::query("CREATE TABLE pin_probe (v INTEGER)")
            .execute(&hub.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO pin_probe VALUES (42)")
            .execute(&hub.pool)
            .await
            .unwrap();
        for file in &files {
            assert!(file.is_file(), "{file:?} が無い");
            let moved = file.with_extension("moved");
            assert!(
                std::fs::rename(file, &moved).is_err(),
                "{file:?} を改名できた"
            );
            assert!(std::fs::remove_file(file).is_err(), "{file:?} を消せた");
        }
        let started = std::time::Instant::now();
        let report = hub.shutdown_and_report().await;
        let took = started.elapsed();
        assert!(report.db_closed, "{report:?}");
        assert!(
            took < Duration::from_secs(2),
            "停止に {took:?}（close が共有違反を待った？）"
        );
        assert!(
            files[1].is_file() && files[2].is_file(),
            "PERSIST_WAL なら -wal・-shm を消さない"
        );
        assert!(!dir
            .path()
            .join("profiles")
            .join("pinned")
            .join("config")
            .join(format!("{DB_FILE_NAME}-journal"))
            .exists());

        // 残った `-wal`・`-shm` があるまま起動し直す。
        let dirs = open();
        let hub = HubRuntime::start_with_profile_dirs(config(&dirs), dirs)
            .await
            .expect("restart");
        let v: i64 = sqlx::query_scalar("SELECT v FROM pin_probe")
            .fetch_one(&hub.pool)
            .await
            .unwrap();
        assert_eq!(v, 42);
        assert!(hub.shutdown_and_report().await.db_closed);
        // 握りを離したので消せる（profile のフォルダの握りも停止で離している）。
        for file in &files {
            std::fs::remove_file(file).unwrap_or_else(|e| panic!("{file:?} を消せない: {e}"));
        }
    }

    /// #623 PR2a のレビュー（P2）: Guarded の profile で、設定 DB を開いた後に起動が失敗した
    /// ら、`Err` が返った時点で接続も握りも残っていない（本体・`-wal`・`-shm` を消せる。
    /// PERSIST_WAL の接続が開いたままなら `-wal` は消せない）。`legacy` なら DB の初期化の
    /// 中（旧形式の DB → `LegacyDatabase`）、でなければ初期化の後
    /// （使用中の loopback ポート → `ServerStart`）で失敗させる。
    #[cfg(windows)]
    async fn guarded_start_failure_releases_the_db(id: &str, legacy: bool) -> HubStartError {
        let (err, files, _dir) = guarded_start_failure(id, legacy, false).await;
        for file in &files {
            assert!(file.is_file(), "{file:?} が無い（握る前に失敗した？）");
            std::fs::remove_file(file).unwrap_or_else(|e| panic!("{file:?} を消せない: {e}"));
        }
        err
    }

    /// Guarded の profile で起動を失敗させ、失敗と、設定 DB の本体・`-wal`・`-shm` のパスを
    /// 返す（[`guarded_start_failure_releases_the_db`] の `legacy` と同じ）。`take_lock` なら
    /// profile の排他も取って起動する（`BANTO_HUB_ROOT` をテスト用の root にする間は
    /// [`PROFILE_ENV_LOCK`] で他のテストと重ならないようにする）。
    #[cfg(windows)]
    async fn guarded_start_failure(
        id: &str,
        legacy: bool,
        take_lock: bool,
    ) -> (HubStartError, [PathBuf; 3], crate::test_support::TempDir) {
        let dir = crate::test_support::TempDir::new(&format!("hub-runtime-fail-{id}"));
        let paths = resolve_profile_paths(dir.path(), id).expect("valid profile id");
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        let mut spec = crate::profile_lock::plain_profile_root_spec(&paths);
        spec.mode = banto_safe_root::root::Mode::Guarded;
        spec.owners = vec![banto_safe_root::acl::current_user_sid().expect("今の利用者の SID")];
        let dirs = crate::profile_lock::open_profile_dirs(&spec, None).expect("open dirs");
        let db = dirs.config.final_path().join(DB_FILE_NAME);
        if legacy {
            // migration の記録が無く `users` がある = 2026-10-02 より前の形式。
            let pool = banto_storage::connect_sqlite(&db)
                .await
                .expect("旧形式を作る");
            sqlx::query("CREATE TABLE users (id INTEGER)")
                .execute(&pool)
                .await
                .unwrap();
            pool.close().await;
        }
        let files = ["", "-wal", "-shm"].map(|suffix| {
            dirs.config
                .final_path()
                .join(format!("{DB_FILE_NAME}{suffix}"))
        });
        let holder = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db.to_string_lossy().into_owned(),
            port_override: Some(holder.local_addr().unwrap().port()),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: id.to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: !take_lock,
            default_tls: None,
        };
        let env_guard = PROFILE_ENV_LOCK.lock().await;
        if take_lock {
            std::env::set_var("BANTO_HUB_ROOT", dir.path().as_os_str());
        }
        let started = HubRuntime::start_with_profile_dirs(config, dirs).await;
        if take_lock {
            std::env::remove_var("BANTO_HUB_ROOT");
        }
        drop(env_guard);
        let err = match started {
            Ok(_) => panic!("起動が失敗するはず"),
            Err(err) => err,
        };
        (err, files, dir)
    }

    /// #623 PR2a のレビュー（P1）: 設定 DB を開いた後に起動が失敗し、続く close も時間切れに
    /// なったら（テスト専用の [`FAKE_DB_CLOSE_TIMEOUT`]）、`DbLeftOpen` で元の失敗を包んで
    /// 返し、本体・`-wal`・`-shm` の握りを離さない（どれも消せない）。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guarded_start_failure_with_close_timeout_keeps_the_db_pinned() {
        // `start_with_profile_dirs` はこのテストのスレッドの上で await される（block_on）。
        FAKE_DB_CLOSE_TIMEOUT.with(|fake| fake.set(true));
        let (err, files, _dir) = guarded_start_failure("fail-close", false, false).await;
        FAKE_DB_CLOSE_TIMEOUT.with(|fake| fake.set(false));
        assert!(err.db_left_open(), "{err:?}");
        match &err {
            HubStartError::DbLeftOpen(inner) => assert!(
                matches!(**inner, HubStartError::ServerStart { .. }),
                "{inner:?}"
            ),
            other => panic!("DbLeftOpen のはず: {other:?}"),
        }
        for file in &files {
            assert!(file.is_file(), "{file:?} が無い（握る前に失敗した？）");
            assert!(
                std::fs::remove_file(file).is_err(),
                "{file:?} を消せた（握りを離している）"
            );
        }
    }

    /// テスト専用: `BANTO_HUB_ROOT` を書き換えて `skip_profile_lock: false` で起動するテストが
    /// 並行して走っても env が重ならないようにする。
    static PROFILE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// #623 PR2a のレビュー（P2）: 起動の失敗で設定 DB を閉じ終えられなかったら、profile の排他も
    /// 離さない（返らない接続が残る間に同じ profile で次の Hub を起動させない）。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guarded_start_failure_with_close_timeout_keeps_the_profile_lock() {
        FAKE_DB_CLOSE_TIMEOUT.with(|fake| fake.set(true));
        let (err, _files, dir) = guarded_start_failure("fail-close-lock", false, true).await;
        FAKE_DB_CLOSE_TIMEOUT.with(|fake| fake.set(false));
        assert!(err.db_left_open(), "{err:?}");
        let paths = resolve_profile_paths(dir.path(), "fail-close-lock").expect("valid id");
        assert!(
            try_acquire_profile_lock(&paths, HubHostKind::Console).is_err(),
            "排他を離している（返らない接続が残るのに次の Hub が起動できる）"
        );
    }

    /// 対照: 閉じ終えられた起動の失敗では、profile の排他は離れて取り直せる。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guarded_start_failure_releases_the_profile_lock_when_the_db_closed() {
        let (err, _files, dir) = guarded_start_failure("fail-lock-free", false, true).await;
        assert!(!err.db_left_open(), "{err:?}");
        let paths = resolve_profile_paths(dir.path(), "fail-lock-free").expect("valid id");
        let _again = try_acquire_profile_lock(&paths, HubHostKind::Console)
            .expect("閉じ終えたなら排他は取り直せる");
    }

    /// 握ったフォルダと profile の排他を持つ Hub を起動する（停止で排他が離れるかの試験用）。
    #[cfg(windows)]
    async fn start_holding_the_profile_lock(
        dir: &crate::test_support::TempDir,
        id: &str,
    ) -> (RunningHub, crate::profile_paths::ProfilePaths) {
        let paths = resolve_profile_paths(dir.path(), id).expect("valid id");
        std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
        let dirs = crate::profile_lock::open_profile_dirs(
            &crate::profile_lock::plain_profile_root_spec(&paths),
            None,
        )
        .expect("open dirs");
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dirs
                .config
                .path()
                .join(DB_FILE_NAME)
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: id.to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: false,
            default_tls: None,
        };
        let env_guard = PROFILE_ENV_LOCK.lock().await;
        std::env::set_var("BANTO_HUB_ROOT", dir.path().as_os_str());
        let started = HubRuntime::start_with_profile_dirs(config, dirs).await;
        std::env::remove_var("BANTO_HUB_ROOT");
        drop(env_guard);
        (started.expect("start"), paths)
    }

    /// 停止の経路: 正常に止まれば profile の排他は離れる。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clean_shutdown_releases_the_profile_lock() {
        let dir = crate::test_support::TempDir::new("hub-runtime-clean-lock");
        let (hub, paths) = start_holding_the_profile_lock(&dir, "clean-lock").await;
        assert!(try_acquire_profile_lock(&paths, HubHostKind::Console).is_err());
        let report = hub.shutdown_and_report().await;
        assert!(report.db_closed && report.tasks_finished, "{report:?}");
        assert!(
            try_acquire_profile_lock(&paths, HubHostKind::Console).is_ok(),
            "正常に止まったのに排他が残っている"
        );
    }

    /// 停止の経路: ファイルを扱うタスクが上限を超えて残ったら、設定 DB を閉じ終えても
    /// `tasks_finished` は偽で、profile の排他は離れない。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_with_a_leftover_task_keeps_the_profile_lock() {
        let dir = crate::test_support::TempDir::new("hub-runtime-leftover-lock");
        let (mut hub, paths) = start_holding_the_profile_lock(&dir, "leftover-lock").await;
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        // 合図を見ずに走り続けるタスク（1 ファイルの I/O が返らない剪定に当たる）。
        hub.prune_task = SignalledTask::spawn(|_stop| async move {
            let _ = released.await;
        });
        FAKE_BACKGROUND_TASK_STOP_TIMEOUT.with(|fake| fake.set(Some(Duration::from_millis(50))));
        let report = hub.shutdown_and_report().await;
        FAKE_BACKGROUND_TASK_STOP_TIMEOUT.with(|fake| fake.set(None));
        assert!(report.db_closed, "{report:?}");
        assert!(!report.tasks_finished, "{report:?}");
        assert!(
            try_acquire_profile_lock(&paths, HubHostKind::Console).is_err(),
            "排他を離している（タスクが残るのに次の Hub が起動できる）"
        );
        drop(release);
    }

    /// 剪定の途中で停止に入ると、残りのファイルを消し切らずに停止が終わる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shutdown_stops_a_prune_between_files() {
        let dir = crate::test_support::TempDir::new("hub-runtime-prune-stop");
        let dirs = plain_profile_dirs(&dir);
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dirs
                .config
                .path()
                .join(DB_FILE_NAME)
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: "dirs".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let mut hub = HubRuntime::start_with_profile_dirs(config, dirs.clone())
            .await
            .expect("start with profile dirs");
        // 起動時の剪定の後に置く。
        let old = ["20200101-001.sqlite3", "20200102-001.sqlite3"]
            .map(|name| hub.manager.data_dir().join(name));
        for path in &old {
            std::fs::write(path, b"").unwrap();
        }
        let (reached_tx, mut reached_rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = hub.manager.clone();
        let first = old[0].clone();
        hub.prune_task = SignalledTask::spawn(move |stop| async move {
            let _ = manager
                .prune_data_files_until(7, LocalDate::new(2026, 7, 12), move || {
                    if first.exists() {
                        return false;
                    }
                    // 1 つ目を消した後: 停止の合図が出るまで、ロックを持ったまま留まる。
                    let _ = reached_tx.send(());
                    while !*stop.borrow() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    true
                })
                .await;
        });
        reached_rx.recv().await.expect("1 つ目を消した");
        let report = tokio::time::timeout(Duration::from_secs(60), hub.shutdown_and_report())
            .await
            .expect("剪定が止まらず、停止が進まない");
        assert!(report.db_closed && report.tasks_finished, "{report:?}");
        assert!(!old[0].exists());
        assert!(old[1].exists(), "残りは次の回に任せる");
    }

    /// 停止の経路: 設定 DB を閉じ終えられなかったら（`db_closed == false`）、`RunningHub` を
    /// drop しても profile の排他は離れない。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_with_close_timeout_keeps_the_profile_lock() {
        let dir = crate::test_support::TempDir::new("hub-runtime-shutdown-lock");
        let (hub, paths) = start_holding_the_profile_lock(&dir, "stop-lock").await;
        FAKE_DB_CLOSE_TIMEOUT.with(|fake| fake.set(true));
        let report = hub.shutdown_and_report().await;
        FAKE_DB_CLOSE_TIMEOUT.with(|fake| fake.set(false));
        assert!(!report.db_closed, "{report:?}");
        assert!(
            try_acquire_profile_lock(&paths, HubHostKind::Console).is_err(),
            "排他を離している（返らない接続が残るのに次の Hub が起動できる）"
        );
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guarded_start_failure_in_db_init_releases_the_db() {
        let err = guarded_start_failure_releases_the_db("fail-init", true).await;
        assert!(matches!(err, HubStartError::LegacyDatabase(_)), "{err:?}");
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn guarded_start_failure_after_db_init_releases_the_db() {
        let err = guarded_start_failure_releases_the_db("fail-after", false).await;
        assert!(matches!(err, HubStartError::ServerStart { .. }), "{err:?}");
    }

    /// #947（banto ADR-0035 §9、tyaro/banto#981）: Hub の終了は、作り直しで前に止めた待ち受けの
    /// 世代に残った書き込みを、台帳（`WriteLedger`）の同じ締め切りの中で待ってから、設定 DB を
    /// 閉じる判断へ進む。終了の最中に台帳へ入った新しい世代は、書き込みを受けない（ラッチ）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_waits_for_a_stopped_generation_before_closing_the_db() {
        let dir = crate::test_support::TempDir::new("hub-runtime-ledger");
        let dirs = plain_profile_dirs(&dir);
        let db = dirs.config.path().join(DB_FILE_NAME);
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db.to_string_lossy().into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: "dirs".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let hub = HubRuntime::start_with_profile_dirs(config, dirs.clone())
            .await
            .expect("start with profile dirs");
        let pool = hub.pool.clone();
        let ledger = hub.listener_writes.clone();
        let local = || ServerConfig {
            bind: "127.0.0.1".to_string(),
            port: 0,
        };
        // 前の世代（証明書の作り直しで止めた TLS の世代に当たる）: 書き込みを 1 つ残したまま、
        // 書き込みを待たずに止める（失効の停止と同じ）。
        let old = bind_server(local())
            .await
            .unwrap()
            .with_write_ledger(&ledger)
            .serve(axum::Router::new());
        let held = old
            .hold_write_for_test("POST /old")
            .expect("書き込みを受けない");
        let stopped = old
            .stop_within(std::time::Duration::ZERO, std::time::Duration::ZERO)
            .await;
        assert!(
            stopped.remaining().is_some(),
            "書き込みを残したまま止められなかった"
        );

        let shutdown = tokio::spawn(hub.shutdown_and_report());
        // 終了が台帳を閉じるまで待つ（その前の手順は書き込みと関係ない）。
        let closed_by = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while !ledger.is_closed() {
            assert!(
                tokio::time::Instant::now() < closed_by,
                "終了が台帳を閉じない"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // 終了の最中に台帳へ入った世代: 停止が要求された状態で始まり、書き込みを受けない。
        let renewed = bind_server(local())
            .await
            .unwrap()
            .with_write_ledger(&ledger)
            .serve(axum::Router::new());
        assert!(!renewed.is_serving(), "終了の最中の世代が稼働中だった");
        assert!(
            renewed.hold_write_for_test("POST /renewed").is_none(),
            "終了の最中の世代が書き込みを受けた"
        );
        renewed.stop().await;
        // 前の世代の書き込みが残る間は、終了は DB を閉じる手前で待つ。
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!shutdown.is_finished(), "残りの書き込みを待たずに終了した");
        assert!(!pool.is_closed(), "書き込みが残っているのに DB を閉じた");
        drop(held);
        let report = tokio::time::timeout(std::time::Duration::from_secs(20), shutdown)
            .await
            .expect("書き込みが終わっても終了が進まない")
            .unwrap();
        assert!(report.db_closed, "{report:?}");
        assert!(pool.is_closed());
        assert_eq!(ledger.budget().running(), 0);
    }

    /// #945 の総点検: 終了のとき、書き手を止めて拒否の表の残りを、pool を閉じる前に
    /// 書き切る（閉じたあとでは書けずに失われる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_writes_the_rejection_table_before_closing_the_db() {
        let dir = crate::test_support::TempDir::new("hub-runtime-audit-drain");
        let dirs = plain_profile_dirs(&dir);
        let db = dirs.config.path().join(DB_FILE_NAME);
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db.to_string_lossy().into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: "dirs".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let hub = HubRuntime::start_with_profile_dirs(config, dirs.clone())
            .await
            .expect("start with profile dirs");
        // 周期（2 秒）を待たずに終了しても、表に足した拒否はすべて残る。
        let key = crate::write_audit::RejectingKey {
            id: 1,
            name: "k",
            prefix: "pfx",
            channel: crate::write_audit::ExternalChannel::Rest,
        };
        for i in 0..20 {
            hub.write_audit.record_rejection(
                key,
                0,
                &format!("no_such_tag_{i}"),
                crate::write_audit::WriteRejectionReason::NotFound,
            );
        }
        // 窓の中の同じ組は 1 行にまとまり、件数は終了の書き切りで最後の値になる。
        for _ in 0..5 {
            hub.write_audit.record_rejection(
                key,
                0,
                "no_such_tag_0",
                crate::write_audit::WriteRejectionReason::NotFound,
            );
        }
        let report = hub.shutdown_and_report().await;
        assert!(report.db_closed, "{report:?}");
        let pool = SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&db)
                .read_only(true),
        )
        .await
        .expect("reopen");
        let n: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit WHERE result = 'rejected'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let detail: Option<String> = sqlx::query_scalar(
            "SELECT detail FROM hub_write_audit WHERE external_name_snapshot = 'no_such_tag_0'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        pool.close().await;
        assert_eq!(n, 20, "終了前に表へ足した拒否はすべて残る");
        assert_eq!(detail.as_deref(), Some("not_found（60 秒の窓で計 6 件）"));
    }

    /// #693 レビュー: 監査の保留の場所が普通のファイルでも、握った組を渡した起動は
    /// 保留なしで続く（`audit_spool` の方針。DB の初期化より前に止まらない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_with_unusable_audit_spool_runs_without_spool() {
        let dir = crate::test_support::TempDir::new("hub-runtime-bad-spool");
        let paths = resolve_profile_paths(dir.path(), "dirs").expect("valid profile id");
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        std::fs::write(
            paths.data_dir.join(crate::audit_spool::SPOOL_DIR_NAME),
            b"not a directory",
        )
        .unwrap();
        let dirs = plain_profile_dirs(&dir);
        assert!(dirs.audit_spool.is_none());
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dirs
                .config
                .path()
                .join(DB_FILE_NAME)
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dirs.data.path().to_path_buf()),
            profile_id: "dirs".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let hub = HubRuntime::start_with_profile_dirs(config, dirs)
            .await
            .expect("a bad audit-spool must not stop the start");
        hub.shutdown().await;
    }

    /// #661 661-1・#623 PR2a: profile の `config\banto-hub.sqlite3` だけを握った組にし、外の
    /// パス（`BANTO_DB`）はそのまま。`data\` も綴り・本当のパスのどちらでも中とみなす。
    #[test]
    fn profile_paths_are_rewritten_only_inside_the_profile() {
        let dir = crate::test_support::TempDir::new("hub-runtime-profile-db-path");
        let dirs = plain_profile_dirs(&dir);

        let inside = dirs.config.path().join(DB_FILE_NAME);
        let ProfileDb::Pinned(pinned) =
            profile_db(&dirs, inside.to_string_lossy().into_owned()).expect("inside")
        else {
            panic!("profile の中の DB を握らなかった");
        };
        assert_eq!(pinned.path(), dirs.config.final_path().join(DB_FILE_NAME));
        assert!(!pinned.is_held(), "Plain は握らない");

        let outside = dir.path().join("elsewhere.sqlite3");
        let kept = outside.to_string_lossy().into_owned();
        assert!(matches!(
            profile_db(&dirs, kept.clone()).unwrap(),
            ProfileDb::Path(path) if path == kept
        ));
        assert!(matches!(
            profile_db(&dirs, "./banto-hub.sqlite3".to_string()).unwrap(),
            ProfileDb::Path(path) if path == "./banto-hub.sqlite3"
        ));

        assert!(is_profile_dir(dirs.data.path(), &dirs.data));
        assert!(is_profile_dir(dirs.data.final_path(), &dirs.data));
        assert!(!is_profile_dir(&dir.path().join("data"), &dirs.data));
    }

    /// オプションの OPC UA が bind に失敗しても REST/Hub は起動する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opcua_busy_port_does_not_stop_hub() {
        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-busy");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        let holder = std::net::TcpListener::bind("127.0.0.1:0").expect("hold port");
        let busy = holder.local_addr().expect("port").port();
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        settings
            .set_opcua_config(&crate::settings::OpcUaSettings {
                enabled: true,
                port: busy,
                ..Default::default()
            })
            .await
            .expect("save OPC UA settings");
        pool.close().await;

        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-busy".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("Hub REST must start despite OPC UA bind failure");
        assert_ne!(hub.local_addr().port(), busy);
        // #634: bind の失敗は状態の API（`GET /api/opcua-status`）に理由つきで出る。
        let status = hub.opcua.status();
        assert_eq!(status.state, crate::opcua::OpcUaState::Failed);
        assert!(status.error.is_some_and(|error| !error.is_empty()));
        tokio::time::timeout(Duration::from_secs(10), hub.shutdown())
            .await
            .expect("shutdown");
    }

    /// #1017: エンドポイントの選択のキーが無い DB は、更新の後の最初の起動で 1 回だけ保存
    /// される。無効のまま更新した Hub は、後から有効にしても平文を開かない。更新の前から
    /// 有効だった Hub は平文のまま続く。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opcua_endpoint_choices_are_fixed_by_the_first_start_after_an_update() {
        const KEYS: [&str; 3] = [
            "opcua.secure_endpoint",
            "opcua.sign_only_endpoint",
            "opcua.plain_endpoint",
        ];
        for (was_enabled, first, enabled_after) in [
            (false, ["true", "false", "false"], (true, false, false)),
            (true, ["false", "false", "true"], (false, false, true)),
        ] {
            let dir = crate::test_support::TempDir::new("hub-runtime-opcua-endpoints");
            let db_path = dir
                .path()
                .join("registry.sqlite3")
                .to_string_lossy()
                .into_owned();
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .expect("reserve OPC port")
                .local_addr()
                .expect("port")
                .port();
            let pool = init_db(&db_path).await.expect("init DB");
            let settings = SettingsService::new(Db::Sqlite(pool.clone()));
            settings
                .set_many(&[
                    ("opcua.enabled", if was_enabled { "true" } else { "false" }),
                    ("opcua.port", port.to_string().as_str()),
                ])
                .await
                .expect("settings of the previous version");
            pool.close().await;

            let start = || {
                HubRuntime::start(HubConfig {
                    drivers: crate::test_support::test_drivers(),
                    db_path: db_path.clone(),
                    port_override: Some(0),
                    bind_override: Some("127.0.0.1".to_owned()),
                    data_dir_override: Some(dir.path().join("data")),
                    profile_id: "test-opcua-endpoints".to_owned(),
                    host_kind: HubHostKind::Console,
                    skip_profile_lock: true,
                    default_tls: None,
                })
            };
            let hub = start().await.expect("first start after the update");
            assert_eq!(
                hub.opcua.status().state,
                if was_enabled {
                    crate::opcua::OpcUaState::Running
                } else {
                    crate::opcua::OpcUaState::Stopped
                }
            );
            hub.shutdown().await;

            let pool = init_db(&db_path).await.expect("reopen DB");
            let settings = SettingsService::new(Db::Sqlite(pool.clone()));
            for (key, value) in KEYS.iter().zip(first) {
                assert_eq!(
                    settings.get(key).await.expect("get").as_deref(),
                    Some(value),
                    "{key}"
                );
            }
            settings.set("opcua.enabled", "true").await.expect("enable");
            pool.close().await;

            let hub = start().await.expect("second start");
            assert_eq!(hub.opcua.status().state, crate::opcua::OpcUaState::Running);
            hub.shutdown().await;
            let pool = init_db(&db_path).await.expect("reopen DB");
            let config = crate::settings::read_opcua_config(&pool)
                .await
                .expect("settings");
            assert!(config.enabled);
            assert_eq!(
                (
                    config.secure_endpoint,
                    config.sign_only_endpoint,
                    config.plain_endpoint
                ),
                enabled_after,
                "was_enabled={was_enabled}"
            );
            pool.close().await;
        }
    }

    /// #1017: 「API キーを求める」の壊れた値は求めると読む。平文も開く組み合わせになれば OPC UA
    /// だけが理由つきで失敗し、Hub は動く。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreadable_opcua_key_choice_with_plain_fails_only_opcua() {
        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-key-choice");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        SettingsService::new(Db::Sqlite(pool.clone()))
            .set_many(&[
                ("opcua.enabled", "true"),
                ("opcua.secure_endpoint", "true"),
                ("opcua.sign_only_endpoint", "false"),
                ("opcua.plain_endpoint", "true"),
                ("opcua.require_api_key", "tru"),
            ])
            .await
            .expect("settings");
        pool.close().await;
        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-key-choice".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("Hub は起動する");
        let status = hub.opcua.status();
        assert_eq!(status.state, crate::opcua::OpcUaState::Failed);
        let reason = status.error.expect("reason");
        assert!(reason.contains("requireApiKey"), "{reason}");
        tokio::net::TcpStream::connect(hub.server.local_addr())
            .await
            .expect("REST は待ち受けている");
        let report = hub.shutdown_and_report().await;
        assert!(report.db_closed && report.tasks_finished);
    }

    /// OPC UA の管理 API の試験用: 生の HTTP/1.0 で 1 回呼び、状態と JSON を返す。
    async fn call_path(
        addr: std::net::SocketAddr,
        path: &str,
        operation: &str,
        method: &str,
        token: Option<&str>,
        body: Option<&serde_json::Value>,
        response_timeout: Duration,
    ) -> (u16, serde_json::Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let payload = body.map(serde_json::Value::to_string).unwrap_or_default();
        let authorization = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        // 本文に `revision`（GET・PUT の応答の版）があれば、PUT の `If-Match` に使う。
        let if_match = body
            .filter(|_| method == "PUT")
            .and_then(|body| body["revision"].as_str())
            .map(|revision| format!("If-Match: \"{revision}\"\r\n"))
            .unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.0\r\nHost: {addr}\r\nX-Banto-Client: banto\r\n{authorization}{if_match}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .unwrap_or_else(|error| panic!("{operation}: connect REST: {error}"));
        stream
            .write_all(request.as_bytes())
            .await
            .unwrap_or_else(|error| panic!("{operation}: write REST: {error}"));
        let mut response = Vec::new();
        tokio::time::timeout(response_timeout, stream.read_to_end(&mut response))
            .await
            .unwrap_or_else(|_| {
                panic!("{operation}: REST response timed out after {response_timeout:?}")
            })
            .unwrap_or_else(|error| panic!("{operation}: read REST response: {error}"));
        let raw = std::str::from_utf8(&response)
            .unwrap_or_else(|error| panic!("{operation}: UTF-8 REST response: {error}"));
        let (head, body) = raw
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("{operation}: HTTP response has no header/body separator"));
        let status = head
            .split_whitespace()
            .nth(1)
            .unwrap_or_else(|| panic!("{operation}: HTTP response has no status"))
            .parse()
            .unwrap_or_else(|error| panic!("{operation}: invalid HTTP status: {error}"));
        let json = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    /// PR #650 のオーナーレビュー P2: async の worker が 1 本でも、本物の starter が
    /// listener を起動している（同期の処理をしている）間に、有効化の PUT と
    /// 状態の GET が応答し、`starting` が見える。2 本の worker と非同期の待ちでは
    /// この停止は見えないので、worker 1 本で書く。
    ///
    /// #634 の Nit: 鍵を再利用すると起動が速くなり、鍵の生成の遅さに頼った「最初の
    /// GET が `starting`」は不安定になる。そこで、本物の starter の blocking 用の
    /// スレッドの中に、テストだけの**同期の**門（`crate::opcua::start_gate`）を置き、
    /// 門を開けるまで起動を止める。
    ///
    /// 反証: `real_starter` の `spawn_blocking` をやめて同期の処理をそのまま worker で
    /// 走らせると、門の同期の待ちが唯一の worker を塞ぎ、PUT・GET が上限内に返らずに
    /// 落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn opcua_put_and_status_respond_during_a_real_start_on_one_worker() {
        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-one-worker");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        UsersService::new(Db::Sqlite(pool.clone()))
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup admin");
        pool.close().await;
        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-one-worker".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("start Hub");
        let addr = hub.local_addr();
        let (status, login) = call_path(
            addr,
            "/api/auth/login",
            "login",
            "POST",
            None,
            Some(&serde_json::json!({"username": "testadmin", "password": "password123"})),
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(status, 200, "{login}");
        let token = login["token"].as_str().expect("admin token").to_owned();
        let (status, mut settings) = call_path(
            addr,
            "/api/opcua-settings",
            "read settings",
            "GET",
            Some(&token),
            None,
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(status, 200);
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("reserve OPC port")
            .local_addr()
            .expect("OPC port")
            .port();
        settings["enabled"] = serde_json::json!(true);
        settings["port"] = serde_json::json!(port);
        let gate = crate::opcua::start_gate::hold(port);

        let (status, _) = call_path(
            addr,
            "/api/opcua-settings",
            "enable OPC UA (must not wait for the blocking start)",
            "PUT",
            Some(&token),
            Some(&settings),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(status, 200);
        let (status, first) = call_path(
            addr,
            "/api/opcua-status",
            "status during the start",
            "GET",
            Some(&token),
            None,
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(first["state"], "starting", "{first}");
        // 門を閉じたまま、もう一度読んでも応答し、まだ起動中。
        let (status, second) = call_path(
            addr,
            "/api/opcua-status",
            "status while the start is held",
            "GET",
            Some(&token),
            None,
            Duration::from_secs(2),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(second["state"], "starting", "{second}");
        gate.send(()).expect("release the start");

        let started = tokio::time::Instant::now();
        loop {
            let (_, body) = call_path(
                addr,
                "/api/opcua-status",
                "status until running",
                "GET",
                Some(&token),
                None,
                Duration::from_secs(10),
            )
            .await;
            match body["state"].as_str() {
                Some("running") => break,
                Some("starting") => {}
                other => panic!("unexpected OPC UA state {other:?}: {body}"),
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "OPC UA listener did not start within 60s: {body}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("OPC UA listener started");
        hub.shutdown().await;
    }

    /// 実 Hub の管理 API が保存・即時反映し、不正値を永続化しない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opcua_admin_settings_round_trip_and_reconfigure_listener() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn call(
            addr: std::net::SocketAddr,
            operation: &str,
            method: &str,
            token: Option<&str>,
            body: Option<&serde_json::Value>,
            response_timeout: Duration,
        ) -> (u16, serde_json::Value) {
            call_path(
                addr,
                "/api/opcua-settings",
                operation,
                method,
                token,
                body,
                response_timeout,
            )
            .await
        }

        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-admin");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        UsersService::new(Db::Sqlite(pool.clone()))
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup admin");
        pool.close().await;

        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-admin".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("start Hub");
        let addr = hub.local_addr();
        let login_payload = r#"{"username":"testadmin","password":"password123"}"#;
        let login_request = format!(
            "POST /api/auth/login HTTP/1.0\r\nHost: {addr}\r\nX-Banto-Client: banto\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{login_payload}",
            login_payload.len()
        );
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect login");
        stream
            .write_all(login_request.as_bytes())
            .await
            .expect("write login");
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
            .await
            .expect("login response timeout")
            .expect("read login");
        let raw = std::str::from_utf8(&response).expect("UTF-8 login response");
        let (_, body) = raw.split_once("\r\n\r\n").expect("login HTTP response");
        let login: serde_json::Value = serde_json::from_str(body).expect("login JSON");
        let token = login["token"].as_str().expect("admin token");

        assert_eq!(
            call(
                addr,
                "unauthenticated GET",
                "GET",
                None,
                None,
                Duration::from_secs(10)
            )
            .await
            .0,
            401
        );
        let (status, initial) = call(
            addr,
            "read initial settings",
            "GET",
            Some(token),
            None,
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(initial["enabled"], false);
        assert!(hub.opcua.endpoint_and_namespace().await.is_none());

        let mut invalid = initial.clone();
        invalid["port"] = serde_json::json!(0);
        assert_eq!(
            call(
                addr,
                "reject invalid settings",
                "PUT",
                Some(token),
                Some(&invalid),
                Duration::from_secs(10),
            )
            .await
            .0,
            422
        );
        assert_eq!(
            call(
                addr,
                "verify settings unchanged after invalid PUT",
                "GET",
                Some(token),
                None,
                Duration::from_secs(10),
            )
            .await
            .1,
            initial
        );

        // #1017: エンドポイントの選択は必須（黙って既定で埋めない）。何も開かない設定も断る。
        assert_eq!(initial["secureEndpoint"], true, "{initial}");
        assert_eq!(initial["signOnlyEndpoint"], false, "{initial}");
        assert_eq!(initial["plainEndpoint"], false, "{initial}");
        let mut lacking = initial.clone();
        lacking
            .as_object_mut()
            .expect("object")
            .remove("plainEndpoint");
        let mut closed = initial.clone();
        closed["enabled"] = serde_json::json!(true);
        closed["secureEndpoint"] = serde_json::json!(false);
        for refused in [&lacking, &closed] {
            assert_eq!(
                call(
                    addr,
                    "reject missing or closed endpoints",
                    "PUT",
                    Some(token),
                    Some(refused),
                    Duration::from_secs(10),
                )
                .await
                .0,
                422,
                "{refused}"
            );
        }

        let holder = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve OPC port");
        let opcua_port = holder.local_addr().expect("OPC port").port();
        drop(holder);
        let mut enabled = initial.clone();
        enabled["enabled"] = serde_json::json!(true);
        enabled["port"] = serde_json::json!(opcua_port);
        // #634: 有効化の PUT は保存して起動を始めたらすぐ返る（他の PUT と同じ
        // 10 秒の上限）。listener の起動は Windows CI で 10 秒を超えることがある
        // （一時 RSA 鍵の生成を含む）ので、起動済みは状態の API で待つ
        // （ハング検出用の有限な上限）。
        let (status, mut enabled) = call(
            addr,
            "enable OPC UA listener",
            "PUT",
            Some(token),
            Some(&enabled),
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(status, 200);
        let started = tokio::time::Instant::now();
        let running = loop {
            let (status, body) = call_path(
                addr,
                "/api/opcua-status",
                "read OPC UA status",
                "GET",
                Some(token),
                None,
                Duration::from_secs(10),
            )
            .await;
            assert_eq!(status, 200);
            match body["state"].as_str() {
                Some("running") => break body,
                Some("starting") => {}
                other => panic!("unexpected OPC UA state {other:?}: {body}"),
            }
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "OPC UA listener did not start within 60s: {body}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!(
            running["endpoint"],
            serde_json::json!(format!("opc.tcp://127.0.0.1:{opcua_port}/"))
        );
        assert!(running["error"].is_null());
        assert_eq!(
            call(
                addr,
                "verify enabled settings",
                "GET",
                Some(token),
                None,
                Duration::from_secs(10),
            )
            .await
            .1,
            enabled
        );
        assert!(hub.opcua.endpoint_and_namespace().await.is_some());
        tokio::net::TcpStream::connect(("127.0.0.1", opcua_port))
            .await
            .expect("OPC UA listener started");

        enabled["enabled"] = serde_json::json!(false);
        let (status, disabled) = call(
            addr,
            "disable OPC UA listener",
            "PUT",
            Some(token),
            Some(&enabled),
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(
            call(
                addr,
                "verify disabled settings",
                "GET",
                Some(token),
                None,
                Duration::from_secs(10),
            )
            .await
            .1,
            disabled
        );
        assert!(hub.opcua.endpoint_and_namespace().await.is_none());
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", opcua_port))
            .await
            .is_err());
        let (status, stopped) = call_path(
            addr,
            "/api/opcua-status",
            "read OPC UA status after disable",
            "GET",
            Some(token),
            None,
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(stopped["state"], "stopped");
        assert_eq!(
            call_path(
                addr,
                "/api/opcua-status",
                "unauthenticated OPC UA status",
                "GET",
                None,
                None,
                Duration::from_secs(10),
            )
            .await
            .0,
            401
        );
        hub.shutdown().await;
    }

    /// Hub の internal 値が実際の OPC UA Read と購読まで届く結合テスト。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opcua_reads_and_subscribes_to_hub_internal_value() {
        use opcua::{
            client::{ClientBuilder, DataChangeCallback, IdentityToken},
            crypto::SecurityPolicy,
            types::{
                AttributeId, DateTime, MessageSecurityMode, MonitoredItemCreateRequest, NodeId,
                ReadValueId, StatusCode, TimestampsToReturn, UserTokenPolicy, Variant, WriteValue,
            },
        };

        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-read");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        ensure_virtual_connection(
            &pool,
            &crate::test_support::test_drivers().registry,
            MEM_CONNECTION_NAME,
        )
        .await;
        let connection_id: i64 =
            sqlx::query_scalar("SELECT id FROM plc_connections WHERE name = ?")
                .bind(MEM_CONNECTION_NAME)
                .fetch_one(&pool)
                .await
                .expect("mem connection");
        let group = CollectionGroupService::new(pool.clone())
            .create(banto_tags::CollectionGroupInput {
                name: "opcua-group".to_owned(),
                plc_connection_id: connection_id,
                period_ms: 100,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("group");
        TagService::new(pool.clone())
            .create(banto_tags::TagInput {
                comment: None,
                name: "temperature".to_owned(),
                collection_group_id: group.id,
                address: String::new(),
                data_type: "f32".to_owned(),
                string_length: None,
                string_encoding: "utf8".to_owned(),
                raw_lo: None,
                raw_hi: None,
                eng_lo: None,
                eng_hi: None,
                unit: None,
                decimals: 0,
                enabled: true,
                writable: false,
                write_kind: None,
                tag_kind: banto_tags::INTERNAL_TAG_KIND.to_owned(),
                expression: None,
                retain: false,
                expected_revision: None,
            })
            .await
            .expect("internal tag");
        let port_holder = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve OPC port");
        let opcua_port = port_holder.local_addr().expect("port").port();
        drop(port_holder);
        SettingsService::new(Db::Sqlite(pool.clone()))
            .set_opcua_config(&crate::settings::OpcUaSettings {
                enabled: true,
                port: opcua_port,
                secure_endpoint: false,
                plain_endpoint: true,
                ..Default::default()
            })
            .await
            .expect("save OPC UA settings");
        pool.close().await;

        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-read".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("start Hub");
        let (endpoint, namespace) = hub
            .opcua
            .endpoint_and_namespace()
            .await
            .expect("OPC UA is listening");
        let entry = hub
            .manager
            .tag_map()
            .get("mem.opcua-group.temperature")
            .expect("catalog entry")
            .clone();
        let id = NodeId::new(namespace, entry.external_name.clone());

        let pki = tempfile::tempdir().expect("client PKI");
        let mut client = ClientBuilder::new()
            .application_name("banto-hub-opcua-test")
            .application_uri("urn:banto:hub:opcua:test")
            .create_sample_keypair(true)
            .pki_dir(pki.path())
            .trust_server_certs(true)
            .verify_server_certs(false)
            .client()
            .expect("client");
        let (session, event_loop) = client
            .connect_to_matching_endpoint(
                (
                    endpoint.as_str(),
                    SecurityPolicy::None.to_str(),
                    MessageSecurityMode::None,
                    UserTokenPolicy::anonymous(),
                ),
                IdentityToken::Anonymous,
            )
            .await
            .expect("connect");
        let task = event_loop.spawn();
        assert!(
            tokio::time::timeout(Duration::from_secs(10), session.wait_for_connection())
                .await
                .expect("connection timeout")
        );
        // 平文だけの設定では、None / Anonymous のエンドポイントしか開かない。
        let endpoints = client
            .get_server_endpoints_from_url(endpoint.as_str())
            .await
            .expect("GetEndpoints");
        assert!(!endpoints.is_empty());
        assert!(
            endpoints
                .iter()
                .all(|e| e.security_mode == MessageSecurityMode::None),
            "{endpoints:?}"
        );
        let read = || async {
            session
                .read(
                    &[ReadValueId {
                        node_id: id.clone(),
                        attribute_id: AttributeId::Value as u32,
                        ..Default::default()
                    }],
                    TimestampsToReturn::Both,
                    0.0,
                )
                .await
                .expect("Read")
                .remove(0)
        };
        let initial = read().await;
        assert_eq!(initial.status(), StatusCode::Bad);
        assert_eq!(initial.source_timestamp, None);

        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let subscription = session
            .create_subscription(
                Duration::from_millis(100),
                30,
                10,
                0,
                0,
                true,
                DataChangeCallback::new(move |value, _| {
                    let _ = sender.send(value);
                }),
            )
            .await
            .expect("subscription");
        let request: MonitoredItemCreateRequest = id.clone().into();
        session
            .create_monitored_items(subscription, TimestampsToReturn::Both, vec![request])
            .await
            .expect("monitored item");
        // MonitoredItem の登録応答だけでは初期通知の配達前のことがある。
        // Bad を受け取ってから Good に変え、移行通知を取り逃がさない。
        let subscribed_initial = tokio::time::timeout(Duration::from_secs(15), receiver.recv())
            .await
            .expect("initial DataChange timeout")
            .expect("subscription closed");
        assert_eq!(subscribed_initial.status(), StatusCode::Bad);
        hub.manager.server_store().set(
            &entry.tag_key,
            Some(12.5),
            Quality::Good,
            1_700_000_000_000,
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let value = receiver.recv().await.expect("subscription closed");
                if value.status() == StatusCode::Good {
                    assert_eq!(value.value, Some(Variant::Double(12.5)));
                    break;
                }
            }
        })
        .await
        .expect("Good DataChange timeout");
        let current = read().await;
        assert_eq!(current.status(), StatusCode::Good);
        assert_eq!(current.value, Some(Variant::Double(12.5)));
        let source_at = |ms| {
            let time = std::time::UNIX_EPOCH + Duration::from_millis(ms);
            DateTime::from(
                banto_opcua_server::model::SampleTimestamps::new(Some(time), time)
                    .source_ticks()
                    .expect("OPC UA timestamp"),
            )
        };
        assert_eq!(current.source_timestamp, Some(source_at(1_700_000_000_000)));

        let writes = session
            .write(&[WriteValue::value_attr(id.clone(), Variant::Double(99.0))])
            .await
            .expect("Write response");
        assert!(matches!(
            writes.as_slice(),
            [StatusCode::BadNotWritable | StatusCode::BadUserAccessDenied]
        ));
        assert_eq!(read().await.value, Some(Variant::Double(12.5)));
        // 同じ現在値のまま複数回の照合・購読周期が経過しても、公開時刻だけで
        // DataChange を発生させない。
        assert!(
            tokio::time::timeout(Duration::from_millis(800), receiver.recv())
                .await
                .is_err(),
            "unchanged value must not trigger DataChange"
        );

        // Hub の250ms照合とは別に100msの MonitoredItem を作る。
        // 採取時刻が前値から50msだけ進んだ更新は次の照合・サンプリングまで
        // 待たされるが、通知時刻を SourceTimestamp に上書きしてはならない。
        let (sampled_sender, mut sampled_receiver) = tokio::sync::mpsc::unbounded_channel();
        let sampled_subscription = session
            .create_subscription(
                Duration::from_millis(100),
                30,
                10,
                0,
                0,
                true,
                DataChangeCallback::new(move |value, _| {
                    let _ = sampled_sender.send(value);
                }),
            )
            .await
            .expect("100ms subscription");
        let mut sampled_request: MonitoredItemCreateRequest = id.clone().into();
        sampled_request.requested_parameters.sampling_interval = 100.0;
        let sampled_items = session
            .create_monitored_items(
                sampled_subscription,
                TimestampsToReturn::Both,
                vec![sampled_request],
            )
            .await
            .expect("100ms monitored item");
        assert_eq!(sampled_items[0].result.revised_sampling_interval, 100.0);
        let sampled_initial =
            tokio::time::timeout(Duration::from_secs(10), sampled_receiver.recv())
                .await
                .expect("100ms initial DataChange timeout")
                .expect("100ms subscription closed");
        assert_eq!(sampled_initial.value, Some(Variant::Double(12.5)));
        assert_eq!(
            sampled_initial.source_timestamp,
            Some(source_at(1_700_000_000_000))
        );
        hub.manager.server_store().set(
            &entry.tag_key,
            Some(12.75),
            Quality::Good,
            1_700_000_000_050,
        );
        let sampled_update = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let value = sampled_receiver
                    .recv()
                    .await
                    .expect("100ms subscription closed");
                if value.value == Some(Variant::Double(12.75)) {
                    break value;
                }
            }
        })
        .await
        .expect("100ms changed DataChange timeout");
        assert_eq!(sampled_update.status(), StatusCode::Good);
        assert_eq!(
            sampled_update.source_timestamp,
            Some(source_at(1_700_000_000_050))
        );
        assert_eq!(
            read().await.source_timestamp,
            sampled_update.source_timestamp
        );

        hub.manager.server_store().set_with_observation_time(
            &entry.tag_key,
            Some(12.75),
            Quality::Stale,
            1_700_000_000_050,
            1_700_000_001_000,
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let value = receiver.recv().await.expect("subscription closed");
                if value.status() == StatusCode::UncertainLastUsableValue {
                    assert_eq!(value.value, Some(Variant::Double(12.75)));
                    assert_eq!(value.source_timestamp, Some(source_at(1_700_000_001_000)));
                    break;
                }
            }
        })
        .await
        .expect("Stale DataChange timeout");

        hub.manager
            .server_store()
            .set(&entry.tag_key, None, Quality::Bad, 1_700_000_002_000);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let value = receiver.recv().await.expect("subscription closed");
                if value.status() == StatusCode::Bad {
                    assert_eq!(value.value, Some(Variant::Empty));
                    assert_eq!(value.source_timestamp, Some(source_at(1_700_000_002_000)));
                    break;
                }
            }
        })
        .await
        .expect("Bad DataChange timeout");

        hub.manager.server_store().set(
            &entry.tag_key,
            Some(13.5),
            Quality::Good,
            1_700_000_003_000,
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if receiver.recv().await.expect("subscription closed").status() == StatusCode::Good
                {
                    break;
                }
            }
        })
        .await
        .expect("Good recovery timeout");

        let pool = hub.manager.pool();
        sqlx::query("UPDATE tags SET enabled = 0 WHERE id = ?")
            .bind(entry.ids.2)
            .execute(&pool)
            .await
            .expect("disable tag");
        hub.controller()
            .commit_catalog_and_apply_live()
            .await
            .expect("publish disabled tag");
        let disabled = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("disabled DataChange timeout")
            .expect("subscription closed");
        assert_eq!(disabled.status(), StatusCode::Bad);
        assert_eq!(disabled.value, Some(Variant::Empty));
        assert_eq!(read().await.status(), StatusCode::Bad);
        assert!(hub.manager.tag_map().get(&entry.external_name).is_some());

        sqlx::query("UPDATE tags SET enabled = 1 WHERE id = ?")
            .bind(entry.ids.2)
            .execute(&pool)
            .await
            .expect("re-enable tag");
        hub.controller()
            .commit_catalog_and_apply_live()
            .await
            .expect("publish enabled tag");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if receiver.recv().await.expect("subscription closed").status() == StatusCode::Good
                {
                    break;
                }
            }
        })
        .await
        .expect("re-enabled DataChange timeout");
        assert_eq!(read().await.value, Some(Variant::Double(13.5)));

        sqlx::query("UPDATE tags SET name = 'renamed' WHERE id = ?")
            .bind(entry.ids.2)
            .execute(&pool)
            .await
            .expect("rename tag");
        hub.controller()
            .commit_catalog_and_apply_live()
            .await
            .expect("publish renamed tag");
        let old = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("rename DataChange timeout")
            .expect("subscription closed");
        assert_eq!(old.status(), StatusCode::BadNodeIdUnknown);
        assert_eq!(read().await.status(), StatusCode::BadNodeIdUnknown);

        let renamed_id = NodeId::new(namespace, "mem.opcua-group.renamed");
        let renamed_read = session
            .read(
                &[ReadValueId {
                    node_id: renamed_id.clone(),
                    attribute_id: AttributeId::Value as u32,
                    ..Default::default()
                }],
                TimestampsToReturn::Both,
                0.0,
            )
            .await
            .expect("Read renamed tag")
            .remove(0);
        assert_eq!(renamed_read.status(), StatusCode::Good);
        assert_eq!(renamed_read.value, Some(Variant::Double(13.5)));

        let (renamed_sender, mut renamed_receiver) = tokio::sync::mpsc::unbounded_channel();
        let renamed_subscription = session
            .create_subscription(
                Duration::from_millis(100),
                30,
                10,
                0,
                0,
                true,
                DataChangeCallback::new(move |value, _| {
                    let _ = renamed_sender.send(value);
                }),
            )
            .await
            .expect("renamed subscription");
        session
            .create_monitored_items(
                renamed_subscription,
                TimestampsToReturn::Both,
                vec![renamed_id.clone().into()],
            )
            .await
            .expect("renamed monitored item");
        let renamed_initial =
            tokio::time::timeout(Duration::from_secs(10), renamed_receiver.recv())
                .await
                .expect("renamed initial DataChange timeout")
                .expect("renamed subscription closed");
        assert_eq!(renamed_initial.status(), StatusCode::Good);

        TagService::new(pool)
            .delete(entry.ids.2)
            .await
            .expect("delete tag");
        hub.controller()
            .commit_catalog_and_apply_live()
            .await
            .expect("publish deleted tag");
        let deleted = tokio::time::timeout(Duration::from_secs(10), renamed_receiver.recv())
            .await
            .expect("delete DataChange timeout")
            .expect("renamed subscription closed");
        assert_eq!(deleted.status(), StatusCode::BadNodeIdUnknown);
        let deleted_read = session
            .read(
                &[ReadValueId {
                    node_id: renamed_id,
                    attribute_id: AttributeId::Value as u32,
                    ..Default::default()
                }],
                TimestampsToReturn::Both,
                0.0,
            )
            .await
            .expect("Read deleted tag")
            .remove(0);
        assert_eq!(deleted_read.status(), StatusCode::BadNodeIdUnknown);

        session.disconnect().await.expect("disconnect");
        task.abort();
        hub.shutdown().await;
    }

    /// #1324 段 2（banto-opcua ADR-0007・ADR-0008）: スケーリングなしの数値は元の型、
    /// スケーリング付きは Double で公開し、説明・単位・EURange を属性で出す。string は出さない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opcua_publishes_native_types_and_metadata() {
        use opcua::{
            client::{ClientBuilder, IdentityToken},
            crypto::SecurityPolicy,
            types::{
                AttributeId, BrowseDescription, BrowseDirection, DataTypeId, DataValue,
                EUInformation, LocalizedText, MessageSecurityMode, NodeId, Range, ReadValueId,
                ReferenceTypeId, StatusCode, TimestampsToReturn, UserTokenPolicy, Variant,
            },
        };

        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-types");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        let conn = PlcConnectionService::new(pool.clone())
            .create(banto_tags::PlcConnectionInput {
                name: "sim".to_owned(),
                protocol: "modbus-tcp".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: 15032,
                unit_id: 1,
                enabled: true,
                simulation: true,
                word_order: "low_high".to_owned(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("connection");
        let group = CollectionGroupService::new(pool.clone())
            .create(banto_tags::CollectionGroupInput {
                name: "g".to_owned(),
                plc_connection_id: conn.id,
                period_ms: 100,
                enabled: true,
                default_writable: false,
                query_sql: None,
            })
            .await
            .expect("group");
        let tag_input = |name: &str, address: &str, data_type: &str| banto_tags::TagInput {
            comment: None,
            name: name.to_owned(),
            collection_group_id: group.id,
            address: address.to_owned(),
            data_type: data_type.to_owned(),
            string_length: None,
            string_encoding: "utf8".to_owned(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            enabled: true,
            writable: false,
            write_kind: None,
            tag_kind: banto_tags::PLC_TAG_KIND.to_owned(),
            expression: None,
            retain: false,
            expected_revision: None,
        };
        let tags = TagService::new(pool.clone());
        // スケーリングなし: 元の型（Int16）、説明と単位は付くがレンジは付かない。
        tags.create(banto_tags::TagInput {
            comment: Some("炉内温度".to_owned()),
            unit: Some("℃".to_owned()),
            ..tag_input("raw", "40001", "i16")
        })
        .await
        .expect("raw tag");
        // スケーリング付き: Double、EURange は工学値の範囲。
        tags.create(banto_tags::TagInput {
            unit: Some("%".to_owned()),
            raw_lo: Some(0.0),
            raw_hi: Some(4000.0),
            eng_lo: Some(0.0),
            eng_hi: Some(100.0),
            ..tag_input("scaled", "40002", "i16")
        })
        .await
        .expect("scaled tag");
        // 説明・単位なし。
        tags.create(tag_input("plain", "40003", "u16"))
            .await
            .expect("plain tag");
        tags.create(tag_input("flag", "00001", "bit"))
            .await
            .expect("bit tag");
        let port_holder = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve OPC port");
        let opcua_port = port_holder.local_addr().expect("port").port();
        drop(port_holder);
        SettingsService::new(Db::Sqlite(pool.clone()))
            .set_opcua_config(&crate::settings::OpcUaSettings {
                enabled: true,
                port: opcua_port,
                secure_endpoint: false,
                plain_endpoint: true,
                ..Default::default()
            })
            .await
            .expect("save OPC UA settings");
        pool.close().await;

        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-types".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("start Hub");
        let (endpoint, namespace) = hub
            .opcua
            .endpoint_and_namespace()
            .await
            .expect("OPC UA is listening");

        let pki = tempfile::tempdir().expect("client PKI");
        let mut client = ClientBuilder::new()
            .application_name("banto-hub-opcua-types-test")
            .application_uri("urn:banto:hub:opcua:types-test")
            .create_sample_keypair(true)
            .pki_dir(pki.path())
            .trust_server_certs(true)
            .verify_server_certs(false)
            .client()
            .expect("client");
        let (session, event_loop) = client
            .connect_to_matching_endpoint(
                (
                    endpoint.as_str(),
                    SecurityPolicy::None.to_str(),
                    MessageSecurityMode::None,
                    UserTokenPolicy::anonymous(),
                ),
                IdentityToken::Anonymous,
            )
            .await
            .expect("connect");
        let task = event_loop.spawn();
        assert!(
            tokio::time::timeout(Duration::from_secs(10), session.wait_for_connection())
                .await
                .expect("connection timeout")
        );
        let node = |name: &str| NodeId::new(namespace, format!("sim.g.{name}"));
        let read = |node: NodeId, attribute: AttributeId| {
            let session = session.clone();
            async move {
                session
                    .read(
                        &[ReadValueId {
                            node_id: node,
                            attribute_id: attribute as u32,
                            ..Default::default()
                        }],
                        TimestampsToReturn::Both,
                        0.0,
                    )
                    .await
                    .expect("Read")
                    .remove(0)
            }
        };
        let property = |node: NodeId, name: &'static str| {
            let session = session.clone();
            async move {
                let result = session
                    .browse(
                        &[BrowseDescription {
                            node_id: node,
                            browse_direction: BrowseDirection::Forward,
                            reference_type_id: ReferenceTypeId::HasProperty.into(),
                            include_subtypes: false,
                            result_mask: 63,
                            ..Default::default()
                        }],
                        0,
                        None,
                    )
                    .await
                    .expect("Browse");
                result[0]
                    .references
                    .iter()
                    .flatten()
                    .find(|r| r.browse_name.name.as_ref() == name)
                    .map(|r| r.node_id.node_id.clone())
            }
        };
        fn extension<T: Send + Sync + Clone + 'static>(value: &DataValue) -> T {
            match &value.value {
                Some(Variant::ExtensionObject(object)) => {
                    object.inner_as::<T>().expect("expected struct").clone()
                }
                other => panic!("not an ExtensionObject: {other:?}"),
            }
        }
        let data_type = |value: DataValue| match value.value {
            Some(Variant::NodeId(id)) => *id,
            other => panic!("not a NodeId: {other:?}"),
        };

        // 型。
        assert_eq!(
            data_type(read(node("raw"), AttributeId::DataType).await),
            NodeId::from(DataTypeId::Int16)
        );
        assert_eq!(
            data_type(read(node("scaled"), AttributeId::DataType).await),
            NodeId::from(DataTypeId::Double)
        );
        assert_eq!(
            data_type(read(node("plain"), AttributeId::DataType).await),
            NodeId::from(DataTypeId::UInt16)
        );
        assert_eq!(
            data_type(read(node("flag"), AttributeId::DataType).await),
            NodeId::from(DataTypeId::Boolean)
        );

        // 説明・単位。レンジはスケーリングなしのタグには無い。
        assert_eq!(
            read(node("raw"), AttributeId::Description).await.value,
            Some(Variant::LocalizedText(Box::new(LocalizedText::from(
                "炉内温度"
            ))))
        );
        let units: EUInformation = extension(
            &read(
                property(node("raw"), "EngineeringUnits")
                    .await
                    .expect("EngineeringUnits"),
                AttributeId::Value,
            )
            .await,
        );
        assert_eq!(units.display_name.text.as_ref(), "℃");
        assert!(property(node("raw"), "EURange").await.is_none());

        // スケーリング付きは EURange（工学値の範囲）。
        let range: Range = extension(
            &read(
                property(node("scaled"), "EURange").await.expect("EURange"),
                AttributeId::Value,
            )
            .await,
        );
        assert_eq!((range.low, range.high), (0.0, 100.0));
        let scaled_units: EUInformation = extension(
            &read(
                property(node("scaled"), "EngineeringUnits")
                    .await
                    .expect("EngineeringUnits"),
                AttributeId::Value,
            )
            .await,
        );
        assert_eq!(scaled_units.display_name.text.as_ref(), "%");

        // 属性なしのタグには何も付かない。
        assert!(property(node("plain"), "EngineeringUnits").await.is_none());
        assert!(property(node("plain"), "EURange").await.is_none());
        assert!(property(node("flag"), "EngineeringUnits").await.is_none());
        let missing = read(node("nope"), AttributeId::Value).await;
        assert_ne!(missing.status(), StatusCode::Good);

        task.abort();
        hub.shutdown().await;
    }

    /// #1324 段 2（ADR-0008）: 属性の更新。説明だけの変更は同じノードのまま書き換え（NodeId と
    /// 購読が続く）、単位が増える（ノードの形が変わる）ときは削除して登録し直す。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opcua_updates_metadata_in_place_and_re_adds_when_the_shape_changes() {
        use opcua::{
            client::{ClientBuilder, DataChangeCallback, IdentityToken},
            crypto::SecurityPolicy,
            types::{
                AttributeId, BrowseDescription, BrowseDirection, EUInformation, LocalizedText,
                MessageSecurityMode, NodeId, ReadValueId, ReferenceTypeId, StatusCode,
                TimestampsToReturn, UserTokenPolicy, Variant,
            },
        };

        let dir = crate::test_support::TempDir::new("hub-runtime-opcua-metadata");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        ensure_virtual_connection(
            &pool,
            &crate::test_support::test_drivers().registry,
            MEM_CONNECTION_NAME,
        )
        .await;
        let connection_id: i64 =
            sqlx::query_scalar("SELECT id FROM plc_connections WHERE name = ?")
                .bind(MEM_CONNECTION_NAME)
                .fetch_one(&pool)
                .await
                .expect("mem connection");
        let group = CollectionGroupService::new(pool.clone())
            .create(banto_tags::CollectionGroupInput {
                name: "opcua-group".to_owned(),
                plc_connection_id: connection_id,
                period_ms: 100,
                enabled: true,
                default_writable: false,
                query_sql: None,
            })
            .await
            .expect("group");
        let tag_input =
            |name: &str, address: &str, comment: &str, unit: Option<&str>| banto_tags::TagInput {
                comment: Some(comment.to_owned()),
                name: name.to_owned(),
                collection_group_id: group.id,
                address: address.to_owned(),
                data_type: "f32".to_owned(),
                string_length: None,
                string_encoding: "utf8".to_owned(),
                raw_lo: None,
                raw_hi: None,
                eng_lo: None,
                eng_hi: None,
                unit: unit.map(str::to_owned),
                decimals: 0,
                enabled: true,
                writable: false,
                write_kind: None,
                tag_kind: banto_tags::INTERNAL_TAG_KIND.to_owned(),
                expression: None,
                retain: false,
                expected_revision: None,
            };
        let tags = TagService::new(pool.clone());
        let comment_tag = tags
            .create(tag_input("commented", "", "旧い説明", None))
            .await
            .expect("commented tag");
        let unit_tag = tags
            .create(tag_input("unitless", "", "", None))
            .await
            .expect("unitless tag");
        let port_holder = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve OPC port");
        let opcua_port = port_holder.local_addr().expect("port").port();
        drop(port_holder);
        SettingsService::new(Db::Sqlite(pool.clone()))
            .set_opcua_config(&crate::settings::OpcUaSettings {
                enabled: true,
                port: opcua_port,
                secure_endpoint: false,
                plain_endpoint: true,
                ..Default::default()
            })
            .await
            .expect("save OPC UA settings");

        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-opcua-metadata".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("start Hub");
        let (endpoint, namespace) = hub
            .opcua
            .endpoint_and_namespace()
            .await
            .expect("OPC UA is listening");

        let pki = tempfile::tempdir().expect("client PKI");
        let mut client = ClientBuilder::new()
            .application_name("banto-hub-opcua-metadata-test")
            .application_uri("urn:banto:hub:opcua:metadata-test")
            .create_sample_keypair(true)
            .pki_dir(pki.path())
            .trust_server_certs(true)
            .verify_server_certs(false)
            .client()
            .expect("client");
        let (session, event_loop) = client
            .connect_to_matching_endpoint(
                (
                    endpoint.as_str(),
                    SecurityPolicy::None.to_str(),
                    MessageSecurityMode::None,
                    UserTokenPolicy::anonymous(),
                ),
                IdentityToken::Anonymous,
            )
            .await
            .expect("connect");
        let task = event_loop.spawn();
        assert!(
            tokio::time::timeout(Duration::from_secs(10), session.wait_for_connection())
                .await
                .expect("connection timeout")
        );
        let node = |name: &str| NodeId::new(namespace, format!("mem.opcua-group.{name}"));
        let read = |node: NodeId, attribute: AttributeId| {
            let session = session.clone();
            async move {
                session
                    .read(
                        &[ReadValueId {
                            node_id: node,
                            attribute_id: attribute as u32,
                            ..Default::default()
                        }],
                        TimestampsToReturn::Both,
                        0.0,
                    )
                    .await
                    .expect("Read")
                    .remove(0)
            }
        };
        let units_node = |node: NodeId| {
            let session = session.clone();
            async move {
                let result = session
                    .browse(
                        &[BrowseDescription {
                            node_id: node,
                            browse_direction: BrowseDirection::Forward,
                            reference_type_id: ReferenceTypeId::HasProperty.into(),
                            include_subtypes: false,
                            result_mask: 63,
                            ..Default::default()
                        }],
                        0,
                        None,
                    )
                    .await
                    .expect("Browse");
                result[0]
                    .references
                    .iter()
                    .flatten()
                    .find(|r| r.browse_name.name.as_ref() == "EngineeringUnits")
                    .map(|r| r.node_id.node_id.clone())
            }
        };
        let description =
            |text: &str| Some(Variant::LocalizedText(Box::new(LocalizedText::from(text))));
        // 条件が成り立つまで（reconcile の反映を）待つ。
        async fn until<F, Fut>(what: &str, mut check: F)
        where
            F: FnMut() -> Fut,
            Fut: std::future::Future<Output = bool>,
        {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                if check().await {
                    return;
                }
                assert!(tokio::time::Instant::now() < deadline, "timeout: {what}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        // internal タグには値が無いので、サーバー側の値の置き場に入れる。値は動かし続ける。
        let set_values = |n: f64| {
            for name in ["commented", "unitless"] {
                let key = hub
                    .manager
                    .tag_map()
                    .get(&format!("mem.opcua-group.{name}"))
                    .expect("catalog entry")
                    .tag_key
                    .clone();
                hub.manager.server_store().set(
                    &key,
                    Some(n),
                    Quality::Good,
                    1_700_000_000_000 + n as i64,
                );
            }
        };
        set_values(1.0);
        until("first Good value", || async {
            read(node("commented"), AttributeId::Value).await.status() == StatusCode::Good
        })
        .await;
        assert_eq!(
            read(node("commented"), AttributeId::Description)
                .await
                .value,
            description("旧い説明")
        );
        // 値を購読しておく（説明の更新でノードが作り直されても続くかを見る）。
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let subscription = session
            .create_subscription(
                Duration::from_millis(100),
                30,
                10,
                0,
                0,
                true,
                DataChangeCallback::new(move |value, _| {
                    let _ = sender.send(value);
                }),
            )
            .await
            .expect("subscription");
        session
            .create_monitored_items(
                subscription,
                TimestampsToReturn::Both,
                vec![node("commented").into()],
            )
            .await
            .expect("monitored item");
        let first = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("initial DataChange timeout")
            .expect("subscription closed");
        assert_eq!(first.status(), StatusCode::Good);

        // (a) 説明だけの変更 → 同じノードのまま Description が変わる。
        tags.update(
            comment_tag.id,
            tag_input("commented", "", "新しい説明", None),
        )
        .await
        .expect("update comment");
        hub.controller()
            .commit_catalog_and_apply_live()
            .await
            .expect("publish comment");
        until("Description follows the comment", || async {
            read(node("commented"), AttributeId::Description)
                .await
                .value
                == description("新しい説明")
        })
        .await;
        assert_eq!(
            read(node("commented"), AttributeId::Value).await.status(),
            StatusCode::Good
        );
        // 値の購読は届き続ける。ノードを作り直していれば BadNodeIdUnknown が来る。
        // （模擬 PLC のランプで値は動き続ける。）
        while receiver.try_recv().is_ok() {}
        set_values(2.0);
        let after = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("DataChange after the comment update")
            .expect("subscription closed");
        assert_eq!(after.status(), StatusCode::Good);
        assert_eq!(after.value, Some(Variant::Double(2.0)));

        // (b) 単位が増える（ノードの形が変わる）→ 削除・登録し直しで単位が読める。
        assert!(units_node(node("unitless")).await.is_none());
        tags.update(unit_tag.id, tag_input("unitless", "", "", Some("℃")))
            .await
            .expect("add unit");
        hub.controller()
            .commit_catalog_and_apply_live()
            .await
            .expect("publish unit");
        until("EngineeringUnits appears", || async {
            units_node(node("unitless")).await.is_some()
        })
        .await;
        let units_id = units_node(node("unitless")).await.expect("units node");
        match read(units_id.clone(), AttributeId::Value).await.value {
            Some(Variant::ExtensionObject(object)) => {
                let info = object.inner_as::<EUInformation>().expect("EUInformation");
                assert_eq!(info.display_name.text.as_ref(), "℃");
            }
            other => panic!("not an ExtensionObject: {other:?}"),
        }
        until("value is Good again", || async {
            read(node("unitless"), AttributeId::Value).await.status() == StatusCode::Good
        })
        .await;

        // (c) 収集グループの公開停止。listener と同じ監視項目を保ったまま、
        // タグと属性が一覧・読取りから消え、再公開で最新の内部値に戻る。
        let publish = async |opcua: bool| {
            hub.manager
                .replace_group_publication(
                    group.id,
                    serde_json::from_value(serde_json::json!({
                        "opcua":opcua,"rest":true,"grpc":true,"mcp":true,"mqtt":true
                    }))
                    .unwrap(),
                    None,
                    &crate::audit::AuditActor::account("testadmin", 1, None, "admin"),
                )
                .await
                .expect("update OPC UA publication");
        };
        // banto-opcua は再登録時のため空になったフォルダー自体は残す。
        let children = || async {
            let result = session
                .browse(
                    &[BrowseDescription {
                        node_id: NodeId::new(namespace, "mem.opcua-group"),
                        browse_direction: BrowseDirection::Forward,
                        reference_type_id: ReferenceTypeId::HasComponent.into(),
                        include_subtypes: false,
                        result_mask: 63,
                        ..Default::default()
                    }],
                    0,
                    None,
                )
                .await
                .expect("Browse group");
            result[0].references.iter().flatten().count()
        };
        assert_eq!(children().await, 2);
        publish(false).await;
        let removed = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("removal DataChange timeout")
            .expect("subscription closed");
        assert_eq!(removed.status(), StatusCode::BadNodeIdUnknown);
        until("the group is empty", || async { children().await == 0 }).await;
        for hidden in [node("commented"), node("unitless"), units_id] {
            assert_eq!(
                read(hidden, AttributeId::Value).await.status(),
                StatusCode::BadNodeIdUnknown
            );
        }
        set_values(3.0);
        assert!(hub
            .manager
            .published(crate::hub::Route::Rest)
            .get("mem.opcua-group.commented")
            .is_some());
        // 非公開中に内部で値が動いても、複数の同期周期にわたり監視へは流さない。
        assert!(
            tokio::time::timeout(Duration::from_millis(750), receiver.recv())
                .await
                .is_err()
        );
        publish(true).await;
        let restored = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("republish DataChange timeout")
            .expect("subscription closed");
        assert_eq!(restored.status(), StatusCode::Good);
        assert_eq!(restored.value, Some(Variant::Double(3.0)));
        until("both tags return", || async { children().await == 2 }).await;
        assert_eq!(
            read(node("commented"), AttributeId::Value).await.value,
            Some(Variant::Double(3.0))
        );
        assert!(units_node(node("unitless")).await.is_some());

        session.disconnect().await.expect("disconnect");
        task.abort();
        pool.close().await;
        hub.shutdown().await;
    }

    /// #479: シェルが組むのと同じ `HubConfig`（`HubHostKind::Shell`）でも、`PORT`
    /// 相当の明示（`port_override`）があれば埋まったポートで起動に失敗する
    /// （退避しない）。退避せず固定のポートで起動することで
    /// 押さえる（既定の 8722 を埋めることはテストにできない）。失敗後に背景タスク・
    /// ロックが残らず、同じ構成の再起動が通ること（空きが出れば）も確かめる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shell_start_with_explicit_busy_port_fails_and_leaves_nothing_behind() {
        let dir = crate::test_support::TempDir::new("hub-runtime-shell-explicit-port");
        let holder = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
        let busy = holder.local_addr().unwrap().port();
        let make = |port: u16| HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dir
                .path()
                .join("registry.sqlite3")
                .to_string_lossy()
                .into_owned(),
            port_override: Some(port),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test".to_string(),
            host_kind: HubHostKind::Shell,
            skip_profile_lock: true,
            default_tls: None,
        };

        let err = match HubRuntime::start(make(busy)).await {
            Ok(_) => panic!("an explicit busy port must not fall back"),
            Err(err) => err,
        };
        assert!(matches!(err, HubStartError::ServerStart { .. }), "{err:?}");
        assert_eq!(err.failed_plain_port(), Some(busy));
        assert_eq!(
            HubStartError::DbLeftOpen(Box::new(err)).failed_plain_port(),
            Some(busy)
        );

        // 失敗した起動が何も残していない: 同じ DB・data_dir でもう一度起動できる。
        let hub = HubRuntime::start(make(0))
            .await
            .expect("restart after a failed bind should succeed");
        hub.shutdown().await;
        drop(holder);
    }

    /// #644 PR1b: サービスの既定の TLS（メモリ上の PEM）で 127.0.0.1 に待ち受ける。既定の
    /// ポートを別のプロセスが先に取っていれば、Hub は TLS 無しで起動する（オーナー決定 B。
    /// 8723 そのものは埋めず、テストが握った任意のポートを使う）。環境変数
    /// `BANTO_HUB_TLS_*` は設定しない前提（設定されていればそちらが優先される）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_tls_listens_or_starts_without_tls_when_its_port_is_taken() {
        use crate::hub_tls_prepare::load::DefaultHubTls;
        if hub_tls_env_present() {
            eprintln!("BANTO_HUB_TLS_* is set; skipping the default TLS test");
            return;
        }
        let dir = crate::test_support::TempDir::new("hub-runtime-default-tls");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let identity = crate::hub_tls_prepare::generate_identity(now).unwrap();
        let default_tls = DefaultHubTls::from_checked_pem(
            0,
            identity.cert_pem.as_bytes().to_vec(),
            zeroize::Zeroizing::new(identity.key_pem.as_bytes().to_vec()),
            dir.path().join("hub-cert.pem"),
            now,
        )
        .unwrap();
        let make = |host_kind, tls: DefaultHubTls| HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: dir
                .path()
                .join("registry.sqlite3")
                .to_string_lossy()
                .into_owned(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test".to_string(),
            host_kind,
            skip_profile_lock: true,
            default_tls: Some(tls),
        };

        for host_kind in [HubHostKind::Service, HubHostKind::Shell] {
            let hub = HubRuntime::start(make(host_kind, default_tls.clone()))
                .await
                .expect("default TLS should start");
            assert!(
                hub._profile_lock.is_none(),
                "skip_profile_lock must not store an empty guard"
            );
            let tls_addr = hub.tls_local_addr().expect("default TLS should listen");
            assert_eq!(tls_addr.ip().to_string(), "127.0.0.1");
            assert_ne!(tls_addr.port(), 0);
            hub.shutdown().await;

            let holder = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
            let busy = holder.local_addr().unwrap().port();
            let hub = HubRuntime::start(make(host_kind, default_tls.clone().with_port(busy)))
                .await
                .expect("a taken default TLS port must not stop the Hub");
            assert_eq!(hub.tls_local_addr(), None);
            hub.shutdown().await;
            drop(holder);
        }
    }

    /// #500: `HubRuntime::start` が組み立てる Router（コンソール/サービス/
    /// デスクトップ版の共通経路）の応答に、banto のセキュリティヘッダーが
    /// 付く。静的 UI（`/`）と `/api/*` の JSON の両方を、実際にバインドした
    /// ソケットへの素の HTTP/1.0 要求で確かめる（`with_security_headers` を
    /// 外すとここが落ちる）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn served_responses_carry_security_headers() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = crate::test_support::TempDir::new("hub-runtime-security-headers");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-security-headers".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };
        let hub = HubRuntime::start(config)
            .await
            .expect("HubRuntime::start should succeed against a fresh temp DB");
        let addr = hub.local_addr();

        for path in ["/", "/api/auth/status"] {
            let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
            stream
                .write_all(
                    format!(
                        "GET {path} HTTP/1.0
Host: {addr}

"
                    )
                    .as_bytes(),
                )
                .await
                .expect("write");
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.expect("read");
            let head = String::from_utf8_lossy(&raw).to_ascii_lowercase();
            let head = head
                .split(
                    "

",
                )
                .next()
                .unwrap_or_default();
            // #505: このテストの接続元は loopback（`127.0.0.1`）なので、CSP は
            // `connect-src` に Tauri IPC を足したもの（デスクトップ版の窓が
            // navigate する経路）。LAN からの要求が厳格なままであることは
            // `hub_security_headers_widen_connect_src_only_for_loopback_local_requests`。
            let widened = format!(
                "content-security-policy: {}",
                hub_security_headers()
                    .content_security_policy()
                    .to_ascii_lowercase()
            );
            assert!(widened.contains("connect-src 'self' ipc: http://ipc.localhost;"));
            for expected in [
                "x-content-type-options: nosniff",
                "x-frame-options: deny",
                "referrer-policy: same-origin",
                widened.as_str(),
            ] {
                assert!(
                    head.contains(expected),
                    "{path}: missing `{expected}` in {head}"
                );
            }
        }

        hub.shutdown().await;
    }

    /// #505: [`hub_security_headers`] は TCP の接続元と要求の宛先（`Host`）の
    /// 両方が loopback の要求にだけ `connect-src` に Tauri IPC を足す
    /// （`request_is_loopback_local`、banto v5.1.0）。LAN（非 loopback）からの
    /// 要求、接続元が分からない要求（`ConnectInfo` の無い起動経路）、`Host` が
    /// loopback でない要求（Host を保つ同一ホストのプロキシ経由の LAN の
    /// 閲覧者）、`Host` の無い要求には banto の厳格な CSP をそのまま返す。
    /// ほかの 3 つのヘッダーは変わらない。`HubRuntime::start` がこの設定を
    /// 掛けていることは `served_responses_carry_security_headers`（実ソケット・
    /// loopback）が見る。
    #[tokio::test]
    async fn hub_security_headers_widen_connect_src_only_for_loopback_local_requests() {
        use std::net::SocketAddr;

        use axum::body::Body;
        use axum::extract::ConnectInfo;
        use axum::http::{header, Request};
        use axum::routing::get;
        use tower::ServiceExt;

        let router =
            with_hub_security_headers(axum::Router::new().route("/", get(|| async { "ok" })));
        let widened = SecurityHeaders::new()
            .extra_connect_src(TAURI_IPC_CONNECT_SRC)
            .expect("valid sources")
            .content_security_policy();
        assert_ne!(widened, banto_server::CONTENT_SECURITY_POLICY);

        let csp_for = |peer: Option<&str>, host: Option<&str>| {
            let router = router.clone();
            let mut builder = Request::builder().uri("/");
            if let Some(host) = host {
                builder = builder.header(header::HOST, host);
            }
            let mut request = builder.body(Body::empty()).expect("request");
            if let Some(peer) = peer {
                let addr: SocketAddr = peer.parse().expect("socket addr");
                request.extensions_mut().insert(ConnectInfo(addr));
            }
            async move {
                let response = router.oneshot(request).await.expect("response");
                let headers = response.headers();
                assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
                assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
                assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
                headers[header::CONTENT_SECURITY_POLICY]
                    .to_str()
                    .expect("ascii")
                    .to_owned()
            }
        };

        // デスクトップ版のシェル（同じ機械の WebView）= loopback の接続元 +
        // loopback の宛先（`http://127.0.0.1:<port>/`）。
        assert_eq!(
            csp_for(Some("127.0.0.1:50000"), Some("127.0.0.1:8722")).await,
            widened
        );
        assert_eq!(
            csp_for(Some("[::1]:50000"), Some("localhost:8722")).await,
            widened
        );
        // 厳格なまま: LAN のブラウザ（直接つなぐ。宛先が loopback でも接続元が
        // LAN）、同一ホストのプロキシが Host を保つ LAN の閲覧者（接続元は
        // loopback・宛先は公開名）、Host の無い要求、接続元が分からない要求。
        for (peer, host, why) in [
            (
                Some("192.168.11.20:50000"),
                Some("192.168.11.5:8722"),
                "LAN peer",
            ),
            (
                Some("10.0.0.5:50000"),
                Some("127.0.0.1:8722"),
                "LAN peer, loopback Host",
            ),
            (
                Some("127.0.0.1:50000"),
                Some("hub.example.lan"),
                "same-host proxy preserving Host",
            ),
            (Some("127.0.0.1:50000"), None, "no Host"),
            (None, Some("127.0.0.1:8722"), "no ConnectInfo"),
        ] {
            assert_eq!(
                csp_for(peer, host).await,
                banto_server::CONTENT_SECURITY_POLICY,
                "{why}: peer {peer:?} host {host:?} must keep the strict CSP"
            );
        }
    }

    /// 未ロックダウンでも既定の loopback で起動できる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_succeeds_with_loopback_bind_when_not_locked_down() {
        let dir = crate::test_support::TempDir::new("hub-runtime-local-admin-allow");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let data_dir = dir.path().join("data");

        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(data_dir),
            profile_id: "test-local-admin-allow".to_string(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        };

        let hub = HubRuntime::start(config).await.expect(
            "HubRuntime::start should succeed for a loopback bind even while not locked down",
        );
        hub.shutdown().await;
    }

    /// T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・P2）: `skip_profile_lock:
    /// false`で、対象 profile を既に別のガードが保持している場合、
    /// `HubRuntime::start`は DB を一度も開かずに`HubStartError::ProfileLock`
    /// で失敗する（設計 §1 P2「失敗時は安全側で起動拒否」）。
    ///
    /// `BANTO_HUB_ROOT`を一時ディレクトリへ向けて`start`内部の root 解決
    /// （このモジュール doc「T17-1 での唯一の例外」節）を決定的にする -
    /// `BANTO_HUB_ROOT`を書き換えて排他を取るテストは [`PROFILE_ENV_LOCK`] で
    /// 順に走らせ、並行実行で env が重ならないようにする。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_fails_with_profile_lock_when_another_guard_already_holds_it() {
        let dir = crate::test_support::TempDir::new("hub-runtime-profile-lock");
        let root = dir.path().join("root");
        let profile_id = "locked-profile";

        let paths = resolve_profile_paths(&root, profile_id).expect("valid profile id");
        let _existing_lock = try_acquire_profile_lock(&paths, HubHostKind::Console)
            .expect("first acquire should succeed");

        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let config = HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path,
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_string()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: profile_id.to_string(),
            host_kind: HubHostKind::Service,
            skip_profile_lock: false,
            default_tls: None,
        };

        let env_guard = PROFILE_ENV_LOCK.lock().await;
        std::env::set_var("BANTO_HUB_ROOT", root.to_string_lossy().as_ref());
        let result = HubRuntime::start(config).await;
        std::env::remove_var("BANTO_HUB_ROOT");
        drop(env_guard);

        match result {
            Err(HubStartError::ProfileLock(_)) => {}
            Err(other) => panic!("expected ProfileLock error, got: {other}"),
            Ok(hub) => {
                hub.shutdown().await;
                panic!("expected HubRuntime::start to fail while the profile lock is held");
            }
        }
    }

    /// P3-a 追補（2026-08-12、docs/hub/banto-hub-remaining-plan.md）:
    /// [`audit_prune_once`] is the exact function [`HubRuntime::start`]
    /// calls both once at startup and on every tick of the 24h
    /// [`spawn_prune_task`] loop - the periodic
    /// interval itself cannot be waited out in a test, so this pins down
    /// the shared function the loop actually invokes: given a retention
    /// policy that caps rows below the seeded count, calling it once
    /// prunes down to that cap, proving the wiring this function exists for
    /// (settings → `AuditLogService::prune`) is correct independent of
    /// which of the three call sites triggers it.
    #[tokio::test]
    async fn audit_prune_once_prunes_down_to_the_configured_row_cap() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        let audit = AuditLogService::new(Db::Sqlite(pool.clone()));

        for i in 0..5 {
            sqlx::query(
                "INSERT INTO audit_log (actor_username, actor_role, action, resource, entity_id, detail, origin, result) \
                 VALUES ('admin', 'admin', 'create', 'items', ?, NULL, 'rest', 'ok')",
            )
            .bind(i.to_string())
            .execute(&pool)
            .await
            .unwrap();
        }

        settings
            .set_audit_config(&crate::settings::AuditSettings {
                retention_days: None,
                retention_rows: Some(2),
            })
            .await
            .expect("set_audit_config");

        audit_prune_once(&settings, &audit).await;

        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 2);
    }

    /// 剪定のタスク: 周期で回り（監査ログの保持の行数に収まる）、合図が先に出ていれば次の回を
    /// 始めない。
    #[tokio::test]
    async fn the_prune_task_runs_each_round_and_a_raised_signal_prevents_the_next() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
        let dir = crate::test_support::TempDir::new("prune-task");
        let clock = manual_clock_at(LocalDate::new(2026, 7, 12));
        let manager = Arc::new(test_manager(&pool, &dir.path().join("data"), clock.clone()));
        settings
            .set_audit_config(&crate::settings::AuditSettings {
                retention_days: None,
                retention_rows: Some(2),
            })
            .await
            .expect("set_audit_config");
        let insert = |n: i32| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO audit_log (actor_username, actor_role, action, resource, entity_id, detail, origin, result) \
                     VALUES ('admin', 'admin', 'create', 'items', ?, NULL, 'rest', 'ok')",
                )
                .bind(n.to_string())
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        let count = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit_log")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        for i in 0..5 {
            insert(i).await;
        }
        let mut task = spawn_prune_task_every(
            settings.clone(),
            manager.clone(),
            clock.clone(),
            audit.clone(),
            Duration::from_millis(10),
        );
        tokio::time::timeout(Duration::from_secs(30), async {
            while count().await != 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a periodic round prunes the audit log");
        assert!(task.stop_and_join(Duration::from_secs(10)).await);

        // 止めた後は、周期が来ても次の回を始めない。
        for i in 5..8 {
            insert(i).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(count().await, 5, "no round after the stop");

        // 合図が先に出ているタスクは、1 回も回さない。
        let mut task =
            spawn_prune_task_every(settings, manager, clock, audit, Duration::from_millis(1));
        assert!(task.stop_and_join(Duration::from_secs(10)).await);
        assert_eq!(count().await, 5);
    }

    /// A settings read failure (simulated here by a plain misconfigured
    /// `SettingsService`... in practice `SettingsService::audit_config`
    /// only fails on a real storage error, which is hard to induce without
    /// a broken pool) is out of scope for this test - the important
    /// behavior already covered by [`prune_once`]'s call sites in
    /// `HubRuntime::start` is "never panics, never aborts the loop", which
    /// [`audit_prune_once_prunes_down_to_the_configured_row_cap`]'s
    /// successful round trip already exercises the non-error path of. A
    /// `None`/`None` policy (unlimited on both dimensions) must be a no-op,
    /// matching [`crate::audit::AuditLogService::prune`]'s own
    /// `prune_with_both_none_is_a_no_op` unit test.
    #[tokio::test]
    async fn audit_prune_once_with_unlimited_policy_is_a_no_op() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        let audit = AuditLogService::new(Db::Sqlite(pool.clone()));

        sqlx::query(
            "INSERT INTO audit_log (actor_username, actor_role, action, resource, entity_id, detail, origin, result) \
             VALUES ('admin', 'admin', 'create', 'items', '1', NULL, 'rest', 'ok')",
        )
        .execute(&pool)
        .await
        .unwrap();

        settings
            .set_audit_config(&crate::settings::AuditSettings {
                retention_days: None,
                retention_rows: None,
            })
            .await
            .expect("set_audit_config");

        audit_prune_once(&settings, &audit).await;

        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_log")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1);
    }

    // --- T19 S2-d (docs/hub/banto-hub-t19-design.md §5.1、UX-39):
    // `prune_once`が`StoreSettings.retention_days`の`Option<i64>`化に
    // 追従していること（`Some`は従来どおり剪定、`None`＝無制限は剪定
    // しない）を、`audit_prune_once`の上の2テストと対になる形で固定する。

    fn manual_clock_at(today: LocalDate) -> Arc<dyn banto_tstore::Clock> {
        // 正午 UTC・オフセット0 - `today`がそのままローカル日付になる
        // （`LocalDate::from_epoch_ms`のdoc comment参照）、境界からは
        // 十分離れているので日付計算の丸め誤差を気にしなくてよい。
        let now_ms = today.to_days_since_epoch() * 86_400_000 + 12 * 3_600_000;
        Arc::new(banto_tstore::ManualClock::new(now_ms, 0))
    }

    /// 剪定の呼び出し口（`CollectorManager::prune_data_files`）を通すための、
    /// 収集を始めていない管理役。
    fn test_manager(
        pool: &sqlx::SqlitePool,
        data_dir: &std::path::Path,
        clock: Arc<dyn banto_tstore::Clock>,
    ) -> CollectorManager {
        CollectorManager::new(
            pool.clone(),
            data_dir.to_path_buf(),
            clock,
            CollectorOptions::default(),
            Arc::new(HubSessions::new(
                banto_broker::BackoffConfig::default(),
                crate::test_support::test_drivers(),
            )),
            Arc::new(BrokerSimRegistry::new()),
            Arc::new(ComputedEngine::new(Arc::new(ServerTagStore::new()))),
        )
    }

    fn touch_test_data_file(data_dir: &std::path::Path, date: LocalDate, seq: u32) {
        std::fs::create_dir_all(data_dir).expect("create data dir");
        std::fs::write(
            data_dir.join(format!("{}-{:03}.sqlite3", date.to_yyyymmdd(), seq)),
            b"",
        )
        .expect("touch data file");
    }

    #[tokio::test]
    async fn prune_once_deletes_aged_out_files_with_a_finite_policy() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        settings
            .set_store_config(&crate::settings::StoreSettings {
                data_dir: "./data".to_string(),
                retention_days: Some(7),
            })
            .await
            .expect("set_store_config");

        let dir = crate::test_support::TempDir::new("prune-once-finite");
        let data_dir = dir.path().join("data");
        let today = LocalDate::new(2026, 7, 12);
        touch_test_data_file(&data_dir, LocalDate::new(2026, 6, 1), 1); // aged out
        touch_test_data_file(&data_dir, today, 1); // kept

        let clock = manual_clock_at(today);
        let manager = test_manager(&pool, &data_dir, clock.clone());
        prune_once(&settings, &manager, clock.as_ref()).await;

        let remaining = banto_tstore::list_data_files(&data_dir).expect("list_data_files");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].date, today);
    }

    /// UX-39 オーナー決定2（無制限の選択肢）: `retention_days: None`のとき
    /// `prune_once`は`banto_tstore::prune_files`を一切呼ばない - 古い
    /// ファイルがそのまま残ることで間接的に確認する。
    #[tokio::test]
    async fn prune_once_with_unlimited_policy_is_a_no_op() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        settings
            .set_store_config(&crate::settings::StoreSettings {
                data_dir: "./data".to_string(),
                retention_days: None,
            })
            .await
            .expect("set_store_config");

        let dir = crate::test_support::TempDir::new("prune-once-unlimited");
        let data_dir = dir.path().join("data");
        let today = LocalDate::new(2026, 7, 12);
        touch_test_data_file(&data_dir, LocalDate::new(2000, 1, 1), 1);

        let clock = manual_clock_at(today);
        let manager = test_manager(&pool, &data_dir, clock.clone());
        prune_once(&settings, &manager, clock.as_ref()).await;

        let remaining = banto_tstore::list_data_files(&data_dir).expect("list_data_files");
        assert_eq!(
            remaining.len(),
            1,
            "unlimited retention must delete nothing"
        );
    }

    /// レビュー指摘の安全化: 保持日数が`u32`に収まらない想定外の値
    /// （`parse_retention`は上限クランプをしないため、保存経路を通らず
    /// 直接キーへ書き込まれた等で`u32::MAX`超の値が入り得る）のとき、
    /// `prune_once`は`banto_tstore::prune_files`を呼ばず（＝デフォルト
    /// 7日等にフォールバックせず）何も削除しない - 不可逆な削除を伴う
    /// 剪定の失敗方向は「保持する側」でなければならない。
    #[tokio::test]
    async fn prune_once_with_out_of_range_retention_days_is_a_no_op() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        settings
            .set_store_config(&crate::settings::StoreSettings {
                data_dir: "./data".to_string(),
                retention_days: Some(u32::MAX as i64 + 1),
            })
            .await
            .expect("set_store_config");

        let dir = crate::test_support::TempDir::new("prune-once-out-of-range");
        let data_dir = dir.path().join("data");
        let today = LocalDate::new(2026, 7, 12);
        touch_test_data_file(&data_dir, LocalDate::new(2000, 1, 1), 1);

        let clock = manual_clock_at(today);
        let manager = test_manager(&pool, &data_dir, clock.clone());
        prune_once(&settings, &manager, clock.as_ref()).await;

        let remaining = banto_tstore::list_data_files(&data_dir).expect("list_data_files");
        assert_eq!(
            remaining.len(),
            1,
            "out-of-range retention_days must delete nothing"
        );
    }

    /// 保持設定が読めないとき、`prune_once` は既定の日数で消さずスキップする
    /// （無制限・長い保持の設定が、読み取り失敗で既定の 7 日として扱われて
    /// 履歴を失うのを防ぐ。ChronoGazer #540 と同じ）。
    #[tokio::test]
    async fn prune_once_with_unreadable_settings_deletes_nothing() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));

        let dir = crate::test_support::TempDir::new("prune-once-unreadable");
        let data_dir = dir.path().join("data");
        let today = LocalDate::new(2026, 7, 12);
        touch_test_data_file(&data_dir, LocalDate::new(2026, 6, 1), 1); // 既定 7 日なら消える

        let clock = manual_clock_at(today);
        let manager = test_manager(&pool, &data_dir, clock.clone());
        // 設定テーブルを壊して読み取りを失敗させる。
        sqlx::query("DROP TABLE settings")
            .execute(&pool)
            .await
            .expect("drop settings");
        assert!(
            settings.store_config().await.is_err(),
            "読み取りが失敗する前提"
        );

        prune_once(&settings, &manager, clock.as_ref()).await;

        let remaining = banto_tstore::list_data_files(&data_dir).expect("list_data_files");
        assert_eq!(
            remaining.len(),
            1,
            "settings read failure must not fall back to the default retention"
        );
    }

    /// Hub の終了（`shutdown_and_report`）は開いている取り込みの WS を close 1001
    /// `server_shutdown` で閉じ、その `ingest_disconnected`（`reason: server_shutdown`）を
    /// 設定 DB を閉じる前に書き切る（2026-11-07 オーナー決定）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_closes_an_open_ingest_socket_and_audits_it() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let dir = crate::test_support::TempDir::new("hub-runtime-ingest-shutdown");
        let db_path = dir
            .path()
            .join("registry.sqlite3")
            .to_string_lossy()
            .into_owned();
        let pool = init_db(&db_path).await.expect("init DB");
        UsersService::new(Db::Sqlite(pool.clone()))
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup admin");
        pool.close().await;

        let hub = HubRuntime::start(HubConfig {
            drivers: crate::test_support::test_drivers(),
            db_path: db_path.clone(),
            port_override: Some(0),
            bind_override: Some("127.0.0.1".to_owned()),
            data_dir_override: Some(dir.path().join("data")),
            profile_id: "test-ingest-shutdown".to_owned(),
            host_kind: HubHostKind::Console,
            skip_profile_lock: true,
            default_tls: None,
        })
        .await
        .expect("start Hub");
        let addr = hub.local_addr();
        let bound = Duration::from_secs(10);
        let (status, login) = call_path(
            addr,
            "/api/auth/login",
            "login",
            "POST",
            None,
            Some(&serde_json::json!({ "username": "testadmin", "password": "password123" })),
            bound,
        )
        .await;
        assert_eq!(status, 200, "{login}");
        let token = login["token"].as_str().expect("token").to_owned();
        let post = |path: &'static str, body: serde_json::Value| {
            let token = token.clone();
            async move {
                let (status, json) =
                    call_path(addr, path, path, "POST", Some(&token), Some(&body), bound).await;
                assert!(status == 200 || status == 201, "{path}: {status} {json}");
                json
            }
        };
        let conn = post(
            "/api/plc-connections",
            serde_json::json!({ "name": "Bridge1", "protocol": "push", "enabled": true }),
        )
        .await;
        let conn_id = conn["id"].as_i64().expect("connection id");
        let group = post(
            "/api/collection-groups",
            serde_json::json!({ "name": "g", "plcConnectionId": conn_id, "periodMs": 100 }),
        )
        .await;
        post(
            "/api/tags",
            serde_json::json!({ "name": "t", "collectionGroupId": group["id"],
                "address": "line1.temp", "dataType": "f32", "enabled": true }),
        )
        .await;
        let issued = post(
            "/api/api-keys",
            serde_json::json!({ "name": "bridge", "scopes": [format!("ingest:#{conn_id}")] }),
        )
        .await;
        let key = issued["key"].as_str().expect("key").to_owned();

        let mut request = format!("ws://{addr}/api/v1/ingest/{conn_id}/stream")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {key}").parse().unwrap());
        let (mut client, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("ws handshake");
        let welcome = tokio::time::timeout(bound, client.next())
            .await
            .expect("welcome within the bound");
        assert!(
            matches!(&welcome, Some(Ok(WsMessage::Text(text))) if text.contains("welcome")),
            "{welcome:?}"
        );
        // 送り手は読み続ける（close に返事を返す）。
        let reader = tokio::spawn(async move {
            while let Some(msg) = client.next().await {
                if let Ok(WsMessage::Close(Some(frame))) = msg {
                    return Some((u16::from(frame.code), frame.reason.to_string()));
                }
            }
            None
        });

        let report = hub.shutdown_and_report().await;
        assert!(report.db_closed);
        let close = tokio::time::timeout(bound, reader)
            .await
            .expect("the socket ends")
            .expect("reader task");
        assert_eq!(close, Some((1001, "server_shutdown".to_owned())));

        let pool = init_db(&db_path).await.expect("reopen DB");
        let reasons: Vec<String> = sqlx::query_scalar(
            "SELECT json_extract(detail, '$.reason') FROM audit_log \
             WHERE origin = 'ingest' AND action = 'ingest_disconnected'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(reasons, vec!["server_shutdown".to_owned()]);
        pool.close().await;
    }
}
