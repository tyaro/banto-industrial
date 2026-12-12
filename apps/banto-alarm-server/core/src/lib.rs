//! `banto-alarm-server-core`: 警報サーバー（docs/alarm-server/alarm-server-design.md、#1439・#725）の芯。
//!
//! 運転の警報（確認〔ACK〕の要るもの）を、Hub・記録計・SCADA の画面とは別の常駐の
//! プロセスで判定し、確認の状態と短い期間の履歴を持つ（設計 §1）。実行ファイル
//! `banto-alarm-server` は `apps/banto-alarm-server/host` にあり、このライブラリを
//! 組み立てて動かすだけ（Hub の `core`・`host` の分け方と同じ。統合の試験が同じ起動の
//! 手順をプロセス内で回せるようにするため）。
//!
//! ## 試験用の feature `update-test-fixture`（P7c-2a）
//!
//! 更新の手順（設計 §6「P7c で決めたこと」）を CI の実 SCM で試すための「新しい版」を作る
//! feature。版の文字列に `+update-test-fixture` が付き、旧い版の知らない migration 9000001 を
//! 1 つ持つ（[`store::migrator`]）。**この feature は更新の試験だけのもので、リリース
//! （`scripts/build-release.ps1`）では有効にしない。**
//!
//! ## この段（P2、設計 §10）で持つもの
//!
//! - **設定**（[`config`]）: `banto-alarm-server.toml`。待ち受けのアドレス（既定
//!   `127.0.0.1:8725`）・データのフォルダ・`hub_id`。
//! - **二重起動の拒否**（[`lock`]）: データのフォルダごとに `banto-instance-lock`。
//!   mutex 名は `Global\BantoAlarmServer.<データのフォルダの範囲の id>`（Hub の
//!   `Global\BantoHub.<profile-id>` と同じ形）。
//! - **SQLite**（[`store`]）: データのフォルダの `alarm-server.db`。migration は
//!   `migrations-sqlite/`（Hub と同じ置き方、`sqlx::migrate!`）。P2 で使うのは
//!   履歴の id（作るときに 1 度だけ決め、再起動では変わらない）と、起動ごとの session
//!   （session id と単調に増える世代番号）だけ。適用済みの定義・condition の最後の
//!   状態・イベントの表は §7.1 に沿って作るだけで、書き込みは P3 以降。
//! - **HTTP**（[`api`]）: `GET /api/v1/status` だけ。
//!
//! ## P3a で足したもの
//!
//! - **判定を回す部分**（[`runtime`]）: 入力の口（Hub の値・通信の状態・ACK）→
//!   `banto-alarm` の Engine → イベントと最後の状態を 1 つのトランザクションで保存
//!   （[`store::write_transition`]）→ 書けたときだけ確定。起動のときに最後の状態から戻す。
//! - 定義はデータのフォルダの仮のファイルから読んでいた（P5a で消した）。
//! - status の `engine` は判定の task の今の状態（動作中・未適用・評価不能と理由）。
//!
//! ## P3b で足したもの
//!
//! - **Hub の購読**（[`hub`]）: 設定の `[hub]` の Hub を `banto-tagclient` で購読し、定義が
//!   参照するタグの値・品質・時刻と接続の状態を判定の入力の口へ入れる。`hub_id` が設定と
//!   違えば判定しない（Engine 単位の評価不能「別の Hub」）。再接続のときは今の値で照合し直す。
//! - 起動の直後（Hub につながる前）は Engine 単位の未接続から始める（設計 §7.1「P3b で
//!   決めたこと」）。
//! - 保存に失敗した値・通信の状態の入力を持って入れ直す（[`runtime`]）。
//! - status の `hub`（購読の様子）。
//!
//! ## P4a で足したもの（認証）
//!
//! - **banto の認証**（[`auth`]）: 利用者・ログインのセッション・権限（`alarm.read`・
//!   `alarm.ack`・`alarm.define`、banto#697）・監査を、Hub・ChronoGazer と同じ banto の部品で
//!   持つ（設計 U1 の決定 a）。DB は同じ SQLite（`migrations-sqlite/` の `0002`〜`0015`・`0017` は
//!   上流の写し、警報サーバーの表は `0101` から）。
//! - **API キー**（[`api_keys`]）: 接頭辞 `al`、スコープは `alarm.read` だけ（ACK はキーでは
//!   受けない、A8）。
//! - **最初の管理者**（[`first_admin`]）: 実行ファイルの `create-admin`。
//! - `GET /api/v1/status` は版と `engine.state` だけを認証なしで返し、詳細は
//!   `GET /api/v1/status/detail`（`alarm.read`）。
//!
//! ## P4b で足したもの（snapshot と変化の配信）
//!
//! - **snapshot と配信**（[`alarms`]）: `GET /api/v1/alarms/snapshot` と WebSocket の
//!   `GET /api/v1/alarms/stream`（どちらも `alarm.read`）。保存を確定した状態だけを出し、
//!   変化には session の世代・session id・Engine の変更の連番を付ける（設計 §6「P4b で
//!   決めたこと」）。
//! - condition に表示の情報を添える（P5a で temp-scada の定義の `name`・`message`・
//!   `severity` に揃えた）。
//!
//! ## P4c-1 で足したもの（ACK）
//!
//! - **ACK の口**（[`ack`]）: `POST /api/v1/alarms/ack`（`alarm.ack` のログインのセッション
//!   だけ）。見ている回 (`id`・`occurrence`・`recurrence`) の列を受け、判定の task で 1 件
//!   ずつ当てて、保存を確定した後の結果を項目ごとに返す。押した人はセッションのアカウント
//!   から取る（設計 §6「P4c-1 で決めたこと」）。
//!
//! ## P4c-2 で足したもの（履歴と古い順の追いつき）
//!
//! - **履歴と追いつきの口**（[`history`]）: `GET /api/v1/alarms/history`（絞り込んで新しい
//!   順、通番のカーソル）と `GET /api/v1/alarms/events?after=<履歴の id>:<通番>`（古い順。
//!   消えた通番の範囲 `gap` と、履歴の作り直し `reset` を区別して返す）。どちらも
//!   `alarm.read`（設計 §6「P4c-2 で決めたこと」）。保持（古いイベントを消す処理）はまだ無い。
//!
//! ## P5a で足したもの（定義の適用）
//!
//! - **定義の適用の口**（[`apply`]）: `GET`・`PUT /api/v1/definitions/{hubId}`。`PUT` は
//!   `alarm.define` のログインのセッションだけ（API キーは 403）。版の前提は `If-Match`（最初は
//!   `If-None-Match: *`）、hash は正規化した定義の列の SHA-256（[`definitions`]）。
//! - **適用は 1 トランザクション**（[`runtime`] の「定義の適用」）: 適用済みの写し・定義の
//!   変更と削除で終えた回の `ended`・適用のイベント `definitionsApplied`・最後の状態を書けたら
//!   Engine を差し替える。文言・名前・優先度だけの変更は回を終えない（U9=a）。
//! - **購読の差し替え**（[`hub`] の「定義の適用」）: 参照するタグが変われば購読を作り直す。
//! - 起動は `applied_definitions` から読む（無ければ未適用）。`hub_id` があれば定義が未適用
//!   でも判定の task を動かし、適用を待つ。
//!
//! ## P5b で足したもの（別の Project への引き継ぎ）
//!
//! - **引き継ぎの口**（[`apply`]）: `POST /api/v1/definitions/{hubId}/takeover`。`PUT` と同じ
//!   守り方（`alarm.define` のログインのセッションだけ）で、本文に引き継ぐ元の
//!   `from_project_id`、`If-Match` が必須。
//! - **効果**（[`runtime`] の「別の Project への引き継ぎ」）: 今の condition を全部
//!   `projectReplaced` で終え、新しい定義で初期値待ちから始め、タグが同じでも購読の世代を
//!   進める。写し・`ended`・引き継ぎのイベント `projectTakenOver`・最後の状態は 1 トランザクション。
//!
//! ## 平文はループバックだけ、LAN は TLS（P7b-3）
//!
//! パスワードとトークンを平文で LAN に流さないよう、平文の待ち受け `listen` はループバック
//! （`127.0.0.0/8`・`::1`）に限り、それ以外を設定したら起動のときに断る
//! （[`config::ConfigError::NonLoopbackListen`]）。LAN へは TLS の待ち受け `tls_listen`
//! （IPv4、[`tls_listen`]）で出す。身元は置き場の `tls\` の自己署名か設定の `[tls]` の管理者の
//! PEM（[`place::tls::listen_identity`]）で、期限切れ・まだ有効でない証明書では起動しない
//! （設計 §6「P7b で決めたこと」）。平文と TLS は同じ router・同じ認証で、書き込みの枠を共有する。
//!
//! ## 起動と終了の順（[`server::start`]）
//!
//! 待ち受けのアドレスの確かめ → データのフォルダを作る → 二重起動の排他を取る →
//! DB を開いて migration → 履歴の id を読む（無ければ決める）→ session を 1 つ進める →
//! 認証の起動の検査（組み込みの `admin` の行）→ 待ち受けを開く（平文と、`tls_listen` があれば
//! TLS）。止めるときは逆に、HTTP を閉じ（平文と TLS を並べて。処理中の応答は返し切る。待ち受けは banto の
//! `BoundServer::serve` で、書き込みは切断から切り離して最後まで走らせ、終わるのを待つ）→ DB を閉じ →
//! 最後に排他を放す（DB を閉じる前に別のプロセスが同じフォルダを開かないように）。
//!
//! ## P7a で足したもの（保護された既定の置き場）
//!
//! - **置き場**（[`place`]）: 既定は `<ProgramData>\BantoAlarmServer\`（設定ファイルとデータ）。
//!   SYSTEM と Administrators だけが開ける置き場でなければ起動しない（Hub のサイドカーの #630 と
//!   同じ規則）。`--data-dir`・`--config` で指した場所にも同じ確かめをかけ、外すのはコンソールの
//!   `--allow-unprotected-place`（開発・試験）だけ。置き場を作る・直すのは管理者の
//!   `install`・`prepare-place`。Windows サービスの登録は実行ファイル（host）の `install`。
//!
//! ## 後の段で足すもの
//!
//! 履歴の保持（古いイベントを消す処理。期限・件数は U11）、インストーラ（P7c）。

pub mod ack;
pub mod alarms;
pub mod api;
pub mod api_keys;
pub mod apply;
pub mod auth;
pub mod config;
pub mod definitions;
pub mod first_admin;
pub mod history;
pub mod hub;
mod ids;
pub mod lock;
pub mod place;
pub mod restore;
pub mod runtime;
pub mod server;
pub mod store;
pub mod tls_identity;
pub mod tls_listen;
pub mod tls_watch;
pub mod update;

pub use config::{Config, ConfigError, DEFAULT_LISTEN, DEFAULT_PORT, DEFAULT_TLS_PORT};
pub use server::{
    run, start, start_with_hub_link, start_with_hub_links, start_with_tls, RunError, RunningServer,
    StartError,
};
pub use store::SessionInfo;

/// この実行ファイルの版（workspace の版）。`GET /api/v1/status` の `version`。
#[cfg(not(feature = "update-test-fixture"))]
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// 試験用の新しい版（feature `update-test-fixture`、冒頭の注意）。
#[cfg(feature = "update-test-fixture")]
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+update-test-fixture");
