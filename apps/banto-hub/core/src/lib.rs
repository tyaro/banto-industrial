//! banto-hub の domain/service 層 (docs/hub/tag-server-design.md, 特に §3〜§5)。
//!
//! banto-hub は「タグサーバー」— I1（banto-tags）のタグレジストリと
//! I3b（banto-collect）の収集エンジンを1プロセスに束ね、REST でタグ空間
//! （現在値キャッシュ）を外部公開する、**Tauri を使わないヘッドレス axum
//! サーバー**（設計 §3.1）。ChronoGazer / relay-wright とは別プロセスで
//! 24/365 稼働する — 収集の寿命を UI プロセスから切り離すのが狙い
//! （設計 §0）。
//!
//! ## この crate が新規実装しないもの（設計 §3.2 の核心）
//!
//! 「タグ空間」に相当するものは `banto_collect::CurrentValuesHandle`
//! （現在値 + 品質のキャッシュ）が既にそのものであり、この crate は
//! 既存の I 系資産（banto-tags / banto-plc / banto-tstore / banto-collect /
//! banto_server）を束ね直すだけで成立する。banto-hub 自身が新しく持つのは
//! 「外部名 `{connection}.{group}.{tag}` ↔ 内部 `tag_key` のマッピング」
//! （[`hub::TagMap`]）と「レジストリ変更を検知して Collector を作り直す
//! 手順」（[`hub::CollectorManager`]）の2つだけ。
//!
//! ## モジュール構成（apps/chronogazer/core の構造を踏襲）
//!
//! - [`db`]: SQLite 起動 - この app 自身のスキーマ（settings/users/
//!   audit_log）→ `banto_tags::migrate` → `banto_collect::migrate` の順で
//!   1つの共有プールに適用する
//! - [`settings`]: 汎用の key/value 設定（banto の `SettingsService`）と、
//!   その上の hub 用の型付きラッパ（`server.bind`/`server.port`/`data.dir`/
//!   `retention.days`/`mqtt.*`/`grpc.*`）。hub は常時サーバーなので
//!   ChronoGazer の `server.enabled` トグルは持たない
//! - [`users`] / [`audit`]: ローカルアカウント（RBAC: admin/editor/viewer）と
//!   監査ログ。I3'（2026-10-04）から banto の `banto-admin-services` のものを
//!   そのまま使う（下の re-export）。[`audit_spool`]: DB に書けない監査を
//!   データディレクトリの保留ファイルに退避し、復旧後に流し込む配線（#437、
//!   banto ADR-0019）
//! - [`assets`]: 管理 UI 静的ファイルの埋め込み枠（`embed-ui` feature）。
//!   T0 では中身（フロントエンド）は作らない — 枠だけ用意する
//! - [`computed`]: T6-2（設計 §4.2/§4.3(a)）。演算タグ・内部タグの評価
//!   エンジン（[`computed::ComputedEngine`]）とタグ空間ストア
//!   （[`computed::ServerTagStore`]）。`hub::CollectorManager::commit_catalog` が
//!   catalog/`Collector` と同じ all-or-nothing で式のコンパイル・DAG 検証
//!   結果を commit する
//! - [`broker_glue`]: T2-2（設計 §6-5）。broker 管理対象接続の収集読み取りを
//!   `banto-broker`（I6）経由にするアダプタ（R2b-3a-3 で
//!   [`banto_collect::BrokerReadClient`] へ移った）と、`CollectorManager` の外で生存するブローカーセッション directory
//!   （[`broker_glue::HubSessions`]）。T2-2 当時は SLMP 専用で Modbus 接続は
//!   直接クライアントのままだったが、#337（2026-09-08）で Modbus TCP の
//!   収集読み取りも同じ broker セッションへ相乗りした（1接続 = 1ソケット）
//! - [`events`]: 管理 UI の SSE 用 `banto_server::ServerEvent` チャンネル。
//!   `banto_collect::CollectEvent` とは別物（そちらは `/api/v1/events` が
//!   `collect_events` テーブルを直接読む）
//! - [`hub`]: 中核。[`hub::CollectorManager`] が Collector のライフサイクル
//!   （起動時1回 + レジストリ書き込み後の全体再構築、設計 §4.3 の
//!   「T0 は全体再構築で開始してよい」に従う）と revision カウンタを持ち、
//!   [`hub::TagMap`] が外部名 catalog のスナップショットを保持する
//! - [`rest`]: `api_router` - 管理系（auth/users/audit/I1 CRUD/api-keys、
//!   CSRF 必須）と `/api/v1/*` タグ空間 API（機械クライアント向け、CSRF
//!   不要、設計 §5.1/§5.6。API キー + セッション bearer の併用認証、
//!   `/api/v1/openapi.json` は認証不要）の2系統。`GET /api/v1/stream`
//!   （[`stream`] の WebSocket アップグレード）もこの認証層の下で公開する
//! - [`api_keys`]: `/api/v1/*` 用のスコープ付き API キー基盤（設計
//!   §5.6、T0-2）。発行・一覧・失効の service 層と、キー生成/ハッシュ/
//!   スコープ構文検証の純関数群
//! - [`stream`]: T1（設計 §5.2）。`/api/v1/stream` の WebSocket ハンドラ・
//!   購読の状態機械・250ms 評価ループ。`hub::CollectorManager` の
//!   `current_values`/`tag_map`/`subscribe_events`/`subscribe_revision` を
//!   読むだけの消費者で、収集エンジンには一切書き込まない
//! - [`write_control`]: T2-4（設計 §6-6）。書き込み受付フラグ - 既定で
//!   有効、プロセス再起動では永続値を復元し、収集操作では変わらない
//!   （非常停止スイッチ。2026-09-09 オーナー決定 #340）
//! - [`write_audit`]: T2-4（設計 §6-3）。`hub_write_audit` の
//!   log-before-write アクセス経路
//! - [`mqtt`]: T3（設計 §5.3）。外部 MQTT ブローカーへ接続するクライアント
//!   モードの発行機能（rumqttc）。[`hub::CollectorManager`] を読むだけの
//!   消費者（設計 §3.4「収集に背圧をかけない」） - `crate::stream`と同じ
//!   立ち位置
//! - [`pending_changes`]: TAG-P0-3（2026-08-11 方針改定）。運転中編集の
//!   提案変更（pending queue）を保持する service 層。実行構成への反映
//!   （手動 apply）と破棄（cancel）の前提となる永続化基盤
//! - [`clock_sync`]: H2（tyaro/banto-industrial#1053）。PLC の時計合わせの
//!   接続ごとの設定（`hub_clock_sync`）・時刻表のスケジューラ・実行・監査・
//!   直近の結果
//! - [`clock_read`]: H3（同 #1053）。PLC の時計の読取りの結果の分類・PLC と PC の
//!   時刻の差・REST の GET と MCP の使い回し（実行は [`clock_sync::ClockSync`]）
//! - [`runtime`]: T14-1（docs/archive/banto-hub-t14-design.md §3「D1」）。
//!   composition root（[`runtime::HubRuntime::start`]/
//!   [`runtime::RunningHub::shutdown`]）- DB初期化〜各サービス構築〜
//!   axumサーバー起動〜シャットダウン順序を1箇所に持ち、`bin/banto-hub.rs`
//!   （コンソール）と `bin/banto_hub/win_service.rs`（Windows サービス）の
//!   両ホストから呼ばれる薄い composition root。以前は bin 側の
//!   `hub_run::run(shutdown)` だった
//! - [`mcp`]: T19 S5（docs/hub/banto-hub-t19-design.md §3.7、UX-41）。MCP
//!   （Model Context Protocol）サーバー - 既存の axum サーバーへ `POST /mcp`
//!   （自前の最小 JSON-RPC 2.0、新規クレート依存なし）として統合する。
//!   認証は既存の `bh_` API キー機構を流用し、書き込みツールは
//!   `crate::write_path::execute_write` をそのまま呼んでゲートを一切
//!   迂回しない。`crate::local_admin::LocalAdminState::is_locked_down`
//!   と連動し、ロックダウン後は書き込みを実行せずアドバイザリのみを返す
//!   （[`mcp`]のモジュール doc comment参照）
//! - [`hub_log`]: T14-1 でバイナリクレートからこの lib へ移設した出力
//!   ヘルパー（[`runtime`] が composition root としてここに来たため）。
//!   `println!`/`eprintln!` の薄いラッパーで、Windows サービスモードの
//!   間だけ同じ内容をファイルにもミラーする（[`hub_log`] のモジュール doc
//!   参照）
//! - [`service_manager`]: T17-0（docs/hub/banto-hub-t17-design.md §3/§4）。
//!   SCM 状態取得＋start/stop/restart/autostart 操作のホスト非依存ロジック
//!   層（[`service_manager::ServiceManager`] trait）。テスト用の
//!   [`service_manager::MockServiceManager`]（常に利用可能）と実 SCM を
//!   叩く`WindowsServiceManager`（`#[cfg(windows)]`）の2実装を持つ。
//!   `bin/banto_hub/win_service.rs`の既存`install`/`uninstall`CLI 自体は
//!   このモジュールに置き換えていない（挙動不変、モジュール doc 参照）
//! - [`profile_paths`]: T17-1（docs/hub/banto-hub-t17-design.md §3「T17-1」・
//!   P1）。3ホスト共通の profile 絶対パス解決（`{root}/profiles/
//!   <profile-id>/{config,data,logs}`、desktop-plan §11）と、それを使う
//!   [`profile_paths::build_hub_config_from_env`]（`bin/banto-hub.rs`・
//!   `bin/banto_hub/win_service.rs`・`apps/banto-hub/src-tauri`の3ホストが
//!   共通で呼ぶ`HubConfig`組み立て関数 - 各ホストが個別に持っていた
//!   `build_hub_config`はこの1関数へ統合した）
//! - [`profile_lock`][]: T17-1（同§3・P2）。`HubRuntime::start`冒頭で取る
//!   profile 排他 - Windows は`Global\BantoHub.<profile-id>`named mutex、
//!   非 Windows は profile ディレクトリの`flock`自体を排他の実体にする
//!   （[`profile_lock::try_acquire_profile_lock`]）
//! - [`desktop_log`]: #661 661-5。デスクトップのログ（`logs\banto-hub-desktop-YYYY-MM-DD.log`）。
//!   設定モードへの切り替えの開始・完了と終了コード 5 の案内を、起きた時刻で書く
//! - [`profile_mode`]・[`profile_owners`]: #661 661-2。サービスが profile を運用モードの
//!   形に締めてから動き、止めたら緩める段の判定・文言（純関数）と、緩めるときに「変更」を
//!   戻す相手の HKLM の記録（REG_MULTI_SZ）の読み書き（661-3 の昇格ヘルパーも使う）
//! - [`profile_grant`]: profile ACL（docs/hub/banto-hub-desktop-plan.md §11）。
//!   LocalSystem（Windows サービス）が先に作成した profile ディレクトリ・DB が
//!   対話ユーザーから readonly になる実機不具合（docs/hub/banto-hub-t16-design.md
//!   §3 実機メモ「attempt to write a readonly database」）を、profile owner への
//!   「変更」で解消する。#626（2026-10-16）で昇格の境界として作り直した: 確かめ
//!   （profile-id の許可リスト・利用者の SID と`SidTypeUser`・マシンの環境だけの
//!   ルート・稼働中か）を全部通してから、辿らずに開いたハンドルへ保護された DACL を
//!   書く（`banto_safe_root::acl`の`pin_dir`・`reset_acl`）。`Users`グループ全体には
//!   一切権限を与えない。呼び出し元は
//!   [`service_elevated::ElevatedAction::GrantProfileAcl`]（UAC helper 経由）と
//!   `service-install`
//! - [`sink_config_prepare`]: `banto-hub-elev prepare-sink-config`（#630 PR-2）。
//!   banto-hub-sink の設定ファイル（Hub の API キー入り）の置き場
//!   `%ProgramData%\BantoHub\sink\` を、確かめ終えてから SYSTEM・Administrators だけの
//!   保護された DACL・所有者 Administrators に整え、中の設定ファイルを整え直し、`.example`
//!   を差し替える
//! - [`hub_tls_prepare`]: `banto-hub-elev prepare-hub-tls`（#644 PR1a）。Hub の loopback TLS の
//!   鍵（ECDSA P-256）と自己署名の証明書（10 年）を `%ProgramData%\BantoHub\tls\` に、作るのと
//!   同時に保護された DACL（鍵は SYSTEM・Administrators だけ、証明書と置き場は利用者に読み取り）を
//!   付けて作る。既にあれば確かめて保つ。作り直しは `--renew`。Hub の Windows サービスは
//!   `BANTO_HUB_TLS_*` が無ければ、ここを書き込みなしで確かめて読み（[`hub_tls_prepare::load`]、
//!   #644 PR1b）、127.0.0.1:8723 で TLS を待ち受ける（読めない・8723 を取れないときは TLS 無しで
//!   起動してサービスログに理由と対処を出す）
//! - [`hub_health`]: T17-3（docs/hub/banto-hub-t17-design.md §3「T17-3」・§4）。
//!   設計 §4 に記述だけがあった[`hub_health::HubHealthProbe`] trait を実装
//!   した - fallback UI（T16-2）が「別 profile/version」「mutex 所有者不明」
//!   等を判定するための health/所有権確認。テスト用の
//!   [`hub_health::MockHubHealthProbe`]を持つ（実 HTTP probe は
//!   [`http_hub_health`]、T16-2 で追加）
//! - [`http_hub_health`]: T16-2（docs/hub/banto-hub-t16-design.md §3
//!   「T16-2」）。[`hub_health::HubHealthProbe`]の実 HTTP 実装
//!   （[`http_hub_health::HttpHubHealthProbe`]）- `GET /api/v1/openapi.json`
//!   への素朴な TCP/HTTP 往復（新規クレート依存なし）＋期待 profile の
//!   `profile.lock`診断で health/所有権を判定する
//! - [`pinned_hub_health`]: #644 PR4（2026-11-14）。デスクトップシェルの Service モードが使う
//!   [`hub_health::HubHealthProbe`]（[`pinned_hub_health::PinnedHubHealthProbe`]）- Hub の TLS の口
//!   （127.0.0.1:8723）の相手が `%ProgramData%\BantoHub\tls\` の証明書と完全に一致するときだけ
//!   `Healthy`。「消えた」（`Unreachable`）は従来どおり平文の口で決める
//! - [`host_switch`]: T17-3（同§3）。Desktop↔Service 切替トランザクションの
//!   状態機械（[`host_switch::HostSwitchEngine`]）- 切替の各段階
//!   （[`host_switch::SwitchPhase`]）と失敗到達（[`host_switch::FaultStage`]）
//!   を型で表現し、二重接続を起こさないことをテストで固定する。進行状態の
//!   所有者はシェル（ネイティブ側）- このモジュール自身はタイマー・スレッドを
//!   持たない（モジュール doc 参照）
//! - [`service_operators`]: T17-2 スライス1（docs/hub/banto-hub-t17-design.md
//!   §3「T17-2」・P3）。ローカルグループ`BantoHub Operators`
//!   （[`service_operators::OPERATORS_GROUP_NAME`]）へのメンバーシップ判定
//!   （[`service_operators::is_current_process_operator`]）- T16-2/
//!   `host_switch`の`HostSwitchConfig::can_operate_service`スタブを実際の
//!   判定へ置き換えるための関数。グループ**作成**・サービス SDDL 付与・
//!   UAC helper 本体は次スライス（[`service_elevated`]、モジュール doc 参照）
//! - [`service_install`]: T17-2 スライス2（同§3）。`bin/banto_hub/
//!   win_service.rs`にあった Windows サービスの`install`/`uninstall`本体を
//!   この lib crate へ移設したもの - `banto-hub.exe`（従来どおり）と
//!   `banto-hub-elev.exe`（[`service_elevated`]）の両方から同じ登録・
//!   登録解除ロジックを呼べるようにするため
//! - [`service_elevated`]: T17-2 スライス2（同§3・P3）＋ profile ACL 追加
//!   スライス（desktop-plan §11）。UAC 昇格ヘルパー
//!   `banto-hub-elev.exe`（`bin/banto-hub-elev.rs`）の実装本体。固定7
//!   アクション（[`service_elevated::ElevatedAction`]）で、ローカルグループ
//!   `BantoHub Operators`の作成・メンバー追加（`setup-operators`）、
//!   `BantoHub`サービスへの限定 DACL 付与（`grant-service-acl`）、profile
//!   ディレクトリへの owner DACL 付与（`grant-profile-acl`、
//!   [`profile_grant`]へ委譲）を行う - [`service_operators`]が残した
//!   「グループ作成・SDDL 付与は次スライス」を引き継ぐ。#392 B3-3a で
//!   [`service_operators`]と合わせて Win32 の呼び出し（グループ・メンバー・
//!   サービス DACL の ACE・トークンのメンバーシップ）を共有 crate
//!   `banto-service-elev`へ移した（アクション・引数の検証・手順・文言は
//!   ここに残る。挙動は不変）
//!
//! - [`host_provided`]: R2b-1a。`push`・`postgres`・`virtual` を `DriverKind::HostProvided`
//!   で返す `host_provided_drivers()`（host がレジストリへ足す。R2b-1d から入口・計画・
//!   移行の preflight が読む）。
//! - [`upgrade`]: R2b-1d・R2b-1e。戻せない移行（`banto-tags` の 0025）の前の残り物の掃除・
//!   写しでの予行と preflight・パスワードを除いたバックアップと、毎回の起動の秘密値の後処理
//!   （Windows での `plain-v1` の封印し直し・未適用キューの封印・履歴の行からの除去・清掃待ちの
//!   印を見た `VACUUM`）と整合の確認（docs/hub/banto-hub-connection-settings-design.md §6.1〜§6.5・
//!   §5.3）。
//! - [`ingest`]: R2a（docs/hub/banto-hub-ingest-design.md）。取り込み口 `push`
//!   （外の送り手が Hub へ値を送り込む接続）。静的な部分の
//!   [`ingest::driver::PushDriver`]（`DriverBase`。R2b-1a から host が `HostProvided` でレジストリに登録する、[`host_provided`]）と、
//!   受信側の [`ingest::IngestHub`]（保持値・Live の判定・epoch。Hub の収集の
//!   `ExternalSource`、R2a-1c）。REST の送信口 `POST /api/v1/ingest/{id}/values`
//!   （[`ingest::rest`]）と、WebSocket（R2a-2d）も使う共通部品（認証の層
//!   [`ingest::auth`]・検証 [`ingest::validate`]・上限 [`ingest::limits`]・監査
//!   [`ingest::audit`]）は R2a-2c。WebSocket の送信口
//!   `GET /api/v1/ingest/{id}/stream`（[`ingest::ws`]、1 接続に 1 本・再検証・背圧）は
//!   R2a-2d
//! - [`secrets`]: R2b-1b（docs/hub/banto-hub-connection-settings-design.md §5）。接続の秘密値の
//!   封印と開封（[`secrets::ConnectionSecrets`]。Windows は `banto-secret-store` の
//!   `DpapiMachine` で `dpapi-machine-v1`、それ以外は `plain-v1`）。entropy に参照とキーを
//!   入れ、`Debug`・エラーに平文と blob を出さない。R2b-1d で DB・REST・MCP・キュー・読む側へ
//!   配線し、R2b-1e から本番の経路はすべて `ConnectionSecrets::platform_default`
//!
//! T0/T1 のスコープ外（設計冒頭の指示どおり実装しない）: gRPC、管理 UI
//! フロントエンドの中身の一部、演算タグ、接続単位の部分再構成。書き込み
//! 経路（`write:` スコープの受理・保存は T0-2 で実装済み、実際の書き込み
//! エンドポイントと安全ゲート一式は T2-4 で実装した - `crate::rest` の
//! `POST /api/v1/values/{tag}` と上記3モジュール）。MQTT publish は T3 で
//! 実装済み（[`mqtt`]）。

pub mod api_keys;
pub mod assets;
pub mod audit_spool;
pub mod background_task;
mod bind_exclusive;
pub mod broker_glue;
pub mod clock_read;
pub mod clock_sync;
pub mod computed;
pub mod config_bundle;
pub mod controller;
pub mod db;
pub mod db_resources;
pub mod db_source;
pub mod desktop_log;
pub mod detached;
pub mod diag_log;
pub mod events;
pub mod first_admin;
pub mod grpc;
pub mod heartbeat;
pub mod host_provided;
pub mod host_switch;
pub mod http_hub_health;
pub mod hub;
pub mod hub_health;
pub mod hub_id;
pub mod hub_log;
pub mod hub_tls_prepare;
pub mod identity_store;
pub mod ingest;
pub mod lan_tls;
pub mod local_admin;
pub mod mcp;
pub mod mqtt;
pub mod opcua;
pub mod opcua_certificates;
pub mod opcua_disable;
pub(crate) mod opcua_keys;
pub mod opcua_pki;
pub mod pending_changes;
pub mod pinned_hub_health;
pub mod profile_grant;
pub mod profile_lock;
pub mod profile_mode;
pub mod profile_owners;
pub mod profile_paths;
pub mod read_path;
pub mod rest;
pub mod runtime;
pub mod secrets;
pub mod service_elevated;
pub mod service_install;
pub mod service_manager;
pub mod service_operators;
pub mod settings;
pub mod shell_transport;
pub mod sink;
pub mod sink_config_prepare;
pub mod stream;
pub mod subscribe_core;
pub mod system_info;
#[cfg(test)]
pub(crate) mod test_support;
mod tls_listener;
/// R2b-1d（docs/hub/banto-hub-connection-settings-design.md §6.1〜§6.4）: 戻せない移行
/// （`banto-tags` の 0025）の前の掃除・写しでの予行と preflight・バックアップ・
/// 起動時の秘密値の整合の確認。
pub mod upgrade;
/// #335（2026-09-15 追補）: `value_source_for_tag`/`effective_simulation_for_tag`
/// を `crate::rest` と `crate::mqtt` が共有するための crate 内限定モジュール
/// （`pub(crate) mod`）。
pub(crate) mod value_source;
pub(crate) mod word_blocks;
pub mod write_audit;
pub mod write_control;
pub mod write_path;
pub(crate) mod write_permission;
/// #1280（docs/hub/hub-manual-write-design.md §4.3）: 管理画面からの手動書き込みの
/// 書き込み先の識別子と、確認のモーダルに見せる書き込み先。
pub mod write_target;

// I3'（2026-10-04）: 領域に依らないサービス（アカウント・監査ログ）は自前の
// コピーをやめ、banto の `banto-admin-services` のものをそのまま使う（独自
// 実装は banto に寄せる、2026-10-01 オーナー方針。ChronoGazer の I2a #498 と
// 同じ re-export）。`crate::{audit,users}::*` のパスは変わらずに解決する
// （`Role` も `users::Role` として引ける）。`settings` だけは hub 固有の設定
// キーの型付きラッパを足すため自前のモジュールにして、その中で banto の
// `SettingsService` を re-export している。
// 自前のコピーに入っていなかった banto v2.1.0 のセキュリティ修正 - 初回
// セットアップの原子化（banto #277）、未認証ログアウト・失敗ログインの監査の
// 増幅（banto #278）- は、`crate::rest` が使う banto のルーターと合わせて
// これで入る。
pub use banto_admin_services::{audit, users};

pub use host_provided::{host_provided_drivers, register_host_provided};

pub use controller::{
    CollectionController, CollectionState, CollectionStatus, RunContext, RunId, RunMode,
};
