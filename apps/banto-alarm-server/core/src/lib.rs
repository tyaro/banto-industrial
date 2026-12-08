//! `banto-alarm-server-core`: 警報サーバー（docs/alarm-server/alarm-server-design.md、#1439・#725）の芯。
//!
//! 運転の警報（確認〔ACK〕の要るもの）を、Hub・記録計・SCADA の画面とは別の常駐の
//! プロセスで判定し、確認の状態と短い期間の履歴を持つ（設計 §1）。実行ファイル
//! `banto-alarm-server` は `apps/banto-alarm-server/host` にあり、このライブラリを
//! 組み立てて動かすだけ（Hub の `core`・`host` の分け方と同じ。統合の試験が同じ起動の
//! 手順をプロセス内で回せるようにするため）。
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
//! - **仮の定義**（[`definitions`]）: データのフォルダの `alarm-definitions.json`。P5 の
//!   適用の API で消す。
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
//! ## 認証が入るまで外に出さない
//!
//! 認証（設計 U1、P4）が入るまで、status は認証なしで返す。その代わり待ち受けは
//! ループバック（`127.0.0.0/8`・`::1`）に限り、それ以外を設定したら起動のときに断る
//! （[`config::ConfigError::NonLoopbackListen`]）。P4 で認証を入れるときにこの制限を
//! 見直す。
//!
//! ## 起動と終了の順（[`server::start`]）
//!
//! 待ち受けのアドレスの確かめ → データのフォルダを作る → 二重起動の排他を取る →
//! DB を開いて migration → 履歴の id を読む（無ければ決める）→ session を 1 つ進める →
//! 待ち受けを開く。止めるときは逆に、HTTP を閉じ（処理中の応答は返し切る）→ DB を閉じ →
//! 最後に排他を放す（DB を閉じる前に別のプロセスが同じフォルダを開かないように）。
//!
//! ## 後の段で足すもの
//!
//! snapshot・配信・ACK・履歴の API と認証（P4）、定義の適用の API（P5）、Windows
//! サービスの登録と設定ファイルの保護された置き場（P7。今は Hub の sink のような ACL の
//! 確かめはしない）。

pub mod api;
pub mod config;
pub mod definitions;
pub mod hub;
mod ids;
pub mod lock;
pub mod runtime;
pub mod server;
pub mod store;

pub use config::{Config, ConfigError, DEFAULT_LISTEN, DEFAULT_PORT};
pub use server::{run, start, start_with_hub_link, RunError, RunningServer, StartError};
pub use store::SessionInfo;

/// この実行ファイルの版（workspace の版）。`GET /api/v1/status` の `version`。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
