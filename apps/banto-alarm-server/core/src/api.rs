//! HTTP の口。P2 は `GET /api/v1/status` だけ（認証は P4。それまで待ち受けはループバック
//! だけ。crate doc「認証が入るまで外に出さない」）。
//!
//! ```json
//! {
//!   "version": "0.3.0-alpha.7",
//!   "hub_id": null,
//!   "history_id": "…",
//!   "session": { "id": "…", "generation": 3 },
//!   "engine": { "state": "not_applied" }
//! }
//! ```

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::store::SessionInfo;

/// 判定の Engine の状態。P2 は定義を受ける口が無いので「未適用」だけ。P3 以降で足す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    /// 定義が適用されていない（判定していない）。
    NotApplied,
}

/// `engine` の欄。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineStatus {
    pub state: EngineState,
}

/// `GET /api/v1/status` の本文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub version: &'static str,
    pub hub_id: Option<String>,
    pub history_id: String,
    pub session: SessionInfo,
    pub engine: EngineStatus,
}

/// 口が読む状態（起動のときに決まり、P2 では変わらない）。
#[derive(Debug)]
pub struct AppState {
    pub status: Status,
}

/// ルーター。
pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/v1/status", get(status))
        .with_state(state)
}

async fn status(State(state): State<Arc<AppState>>) -> Json<Status> {
    Json(state.status.clone())
}
