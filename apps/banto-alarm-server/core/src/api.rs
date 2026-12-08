//! HTTP の口。今は `GET /api/v1/status` だけ（認証は P4。それまで待ち受けはループバック
//! だけ。crate doc「認証が入るまで外に出さない」）。`engine` は判定の task が変えるたびに
//! 今の値を返す（P3a）。
//!
//! ```json
//! {
//!   "version": "0.3.0-alpha.7",
//!   "hub_id": null,
//!   "history_id": "…",
//!   "session": { "id": "…", "generation": 3 },
//!   "engine": { "state": "unavailable", "reason": "hub_mismatch" },
//!   "hub": { "connection": "live", "observed_hub_id": "…", "hub_id_matches": false }
//! }
//! ```
//!
//! `engine.state` は `not_applied`（定義が無い）・`running`（判定している）・
//! `unavailable`（Engine 単位の評価不能。`reason` は `disconnected`・`receive_lost`・
//! `hub_mismatch`）。
//! `hub` は Hub の購読（P3b）の今の様子（購読していなければ null）。`connection` は
//! `banto-tagclient` の接続の状態の名前、`last_error` はその理由、`observed_hub_id` は
//! つないだ Hub が返した `hub_id`、`hub_id_matches` はそれが設定と同じか（まだ確かめて
//! いなければ null）。
//! 判定の結果を保存できなかった直後は `store_error` に理由が入る（次に保存できたら消える）。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use banto_alarm::EngineUnavailable;
use tokio::sync::watch;

use crate::store::SessionInfo;

/// 判定の Engine の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    /// 定義が適用されていない（判定していない）。
    NotApplied,
    /// 判定している（condition ごとの初期値待ち・評価不能は含む）。
    Running,
    /// Engine 単位の評価不能（直前の状態を持ったまま、新しい発報・復帰は起こさない）。
    Unavailable,
}

/// Engine 単位の評価不能の理由（設計 §3.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    Disconnected,
    ReceiveLost,
    /// つないだ Hub の `hub_id` が設定と違う・返さない（P3b、設計 §3.3「別の Hub」）。
    HubMismatch,
}

impl From<EngineUnavailable> for UnavailableReason {
    fn from(reason: EngineUnavailable) -> Self {
        match reason {
            EngineUnavailable::Disconnected => Self::Disconnected,
            EngineUnavailable::ReceiveLost => Self::ReceiveLost,
            EngineUnavailable::HubMismatch => Self::HubMismatch,
        }
    }
}

/// `engine` の欄。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineStatus {
    pub state: EngineState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<UnavailableReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_error: Option<String>,
}

impl EngineStatus {
    /// 定義が無い。
    pub fn not_applied() -> Self {
        Self {
            state: EngineState::NotApplied,
            reason: None,
            store_error: None,
        }
    }
}

/// `GET /api/v1/status` の本文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub version: &'static str,
    pub hub_id: Option<String>,
    pub history_id: String,
    pub session: SessionInfo,
    pub engine: EngineStatus,
    pub hub: Option<HubLinkStatus>,
}

/// `hub` の欄（P3b。モジュール doc）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HubLinkStatus {
    pub connection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub observed_hub_id: Option<String>,
    pub hub_id_matches: Option<bool>,
}

/// 口が読む状態。`status` は起動のときに決まり、`engine` は判定の task が変える。
#[derive(Debug)]
pub struct AppState {
    pub status: Status,
    pub engine: watch::Receiver<EngineStatus>,
    pub hub: watch::Receiver<Option<HubLinkStatus>>,
}

/// ルーター。
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/v1/status", get(status))
        .with_state(state)
}

async fn status(State(state): State<Arc<AppState>>) -> Json<Status> {
    let mut status = state.status.clone();
    status.engine = state.engine.borrow().clone();
    status.hub = state.hub.borrow().clone();
    Json(status)
}
