//! HTTP の口。
//!
//! | 口 | 認証 | 中身 |
//! | --- | --- | --- |
//! | `GET /api/v1/status` | なし | 死活の確認の最小限: `{"version": "…", "engine": {"state": "running"}}`（[`PublicStatus`]） |
//! | `GET /api/v1/status/detail` | `alarm.read`（セッションか API キー） | 下の [`Status`] の全部 |
//! | `/api/auth/*`・`/api/users*`・`/api/permissions`・`/api/audit-log*`・`/api/api-keys*` | banto の流儀（[`crate::auth::admin_router`]） | ログイン・利用者・権限・監査・API キー |
//!
//! 認証なしで返すのは、版と `engine.state` だけ（P4a）。SCADA がログインの前に「警報
//! サーバーが動いているか・判定しているか」を出せるように残し、`hub_id`・つないでいる Hub・
//! 評価不能の理由と数・`store_error`・履歴の id・session は `alarm.read` の詳細に移した
//! （Hub の `/api/v1/status` は全部が認証つき。警報サーバーは死活の分だけ開けた）。
//!
//! 詳細（`GET /api/v1/status/detail`）の本文。`engine` は判定の task が変えるたびに今の値を
//! 返す（P3a）。
//!
//! ```json
//! {
//!   "version": "0.3.0-alpha.7",
//!   "hub_id": null,
//!   "history_id": "…",
//!   "session": { "id": "…", "generation": 3 },
//!   "engine": {
//!     "state": "reconciling",
//!     "pending_reconcile": 2,
//!     "unavailable_conditions": { "initial_value": 2, "stale": 0, "bad": 1, "unresolved": 0,
//!                                 "no_value": 0, "type_mismatch": 0, "non_finite": 0 }
//!   },
//!   "hub": { "connection": "live", "observed_hub_id": "…", "hub_id_matches": false },
//!   "tls": { "listen": "0.0.0.0:8726", "fingerprint": "AB:CD:…", "not_after_ms": 2080000000000,
//!            "expires_soon": false, "expired": false }
//! }
//! ```
//!
//! `engine.state` は `not_applied`（定義が無い）・`reconciling`（起動の後・Engine 単位の
//! 評価不能が明けた後、定義が参照するタグの最初の値をまだ全部は判定して保存し終えていない。
//! `pending_reconcile` が残りのタグの数）・`running`（照合し終えて判定している）・
//! `unavailable`（Engine 単位の評価不能。`reason` は `disconnected`・`receive_lost`・
//! `hub_mismatch`）。`pending_reconcile` は Engine 単位の評価不能の間は出さない。
//! `unavailable_conditions` は condition 単位の評価不能の数を理由ごとに出す（Engine の
//! 状態とは別。`running` でも Bad・未解決の点はここに数える）。詳しくは
//! [`crate::runtime`] の「照合し直し」。
//! `hub` は Hub の購読（P3b）の今の様子（購読していなければ null）。`connection` は
//! `banto-tagclient` の接続の状態の名前、`last_error` はその理由、`observed_hub_id` は
//! つないだ Hub が返した `hub_id`、`hub_id_matches` はそれが設定と同じか（まだ確かめて
//! いなければ null）。
//! 判定の結果を保存できなかった直後は `store_error` に理由が入る（次に保存できたら消える）。
//! `tls` は TLS の待ち受け（P7b-3）の様子（`tls_listen` が無ければ null）。`listen` は実際に
//! 待ち受けているアドレス、`fingerprint` は証明書（DER）の SHA-256 の大文字の 16 進のコロン区切り
//! （SCADA が固定する値。`prepare-tls`・`tls-fingerprint` と同じ書式）、`not_after_ms` は期限
//! （UNIX エポックのミリ秒）。`expires_soon` は要求のときに期限まで 30 日以内か切れていれば真、
//! `expired` は切れていれば真（起動の後に切れた。証明書を作り直して再起動する）。無認証の
//! `GET /api/v1/status` には出さない。

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::auth::{self, AlarmPermission, Auth};

use banto_alarm::{EngineUnavailable, Unavailable};
use tokio::sync::watch;

use crate::store::SessionInfo;

/// 判定の Engine の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    /// 定義が適用されていない（判定していない）。
    NotApplied,
    /// 起動の後・Engine 単位の評価不能が明けた後で、定義が参照するタグの最初の値を
    /// まだ全部は判定して保存し終えていない（`pending_reconcile` が残り）。
    Reconciling,
    /// 照合し終えて判定している（condition 単位の評価不能は `unavailable_conditions`）。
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
    /// 照合し直しの残りのタグの数（Engine 単位の評価不能・定義が無いときは出さない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_reconcile: Option<usize>,
    /// condition 単位の評価不能の数（定義が無いときは出さない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_conditions: Option<UnavailableConditions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_error: Option<String>,
}

/// condition 単位の評価不能の、理由ごとの数（`banto_alarm::Unavailable` の種類）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct UnavailableConditions {
    pub initial_value: usize,
    pub stale: usize,
    pub bad: usize,
    pub unresolved: usize,
    pub no_value: usize,
    pub type_mismatch: usize,
    pub non_finite: usize,
}

impl UnavailableConditions {
    /// 1 つ数える。
    pub fn count(&mut self, reason: Unavailable) {
        let slot = match reason {
            Unavailable::InitialValue => &mut self.initial_value,
            Unavailable::Stale => &mut self.stale,
            Unavailable::Bad => &mut self.bad,
            Unavailable::Unresolved => &mut self.unresolved,
            Unavailable::NoValue => &mut self.no_value,
            Unavailable::TypeMismatch => &mut self.type_mismatch,
            Unavailable::NonFinite => &mut self.non_finite,
        };
        *slot += 1;
    }
}

impl EngineStatus {
    /// 定義が無い。
    pub fn not_applied() -> Self {
        Self {
            state: EngineState::NotApplied,
            reason: None,
            pending_reconcile: None,
            unavailable_conditions: None,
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
    pub tls: Option<TlsStatus>,
}

/// `tls` の欄（P7b-3。モジュール doc）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TlsStatus {
    pub listen: std::net::SocketAddr,
    pub fingerprint: String,
    pub not_after_ms: i64,
    pub expires_soon: bool,
    pub expired: bool,
    /// notBefore・notAfter（Unix 秒）。`expires_soon`・`expired` を決め直すためだけに持つ。
    #[serde(skip)]
    pub not_before_unix: i64,
    #[serde(skip)]
    pub not_after_unix: i64,
}

impl TlsStatus {
    /// 待ち受けのアドレスと確かめた身元から、`now_unix` の時点の様子を作る。
    pub fn new(
        listen: std::net::SocketAddr,
        identity: &crate::tls_identity::CheckedIdentity,
        now_unix: i64,
    ) -> Self {
        let mut status = Self {
            listen,
            fingerprint: identity.fingerprint.colon_hex(),
            not_after_ms: identity.not_after_unix.saturating_mul(1000),
            expires_soon: false,
            expired: false,
            not_before_unix: identity.not_before_unix,
            not_after_unix: identity.not_after_unix,
        };
        status.refresh(now_unix);
        status
    }

    /// `expires_soon`・`expired` を `now_unix` の時点に決め直す。
    pub fn refresh(&mut self, now_unix: i64) {
        use crate::tls_identity::{validity_at, Validity};
        let validity = validity_at(now_unix, self.not_before_unix, self.not_after_unix);
        self.expired = validity == Validity::Expired;
        self.expires_soon = matches!(validity, Validity::Expired | Validity::ExpiresSoon { .. });
    }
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

/// 認証なしの `GET /api/v1/status` の本文（モジュール doc）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicStatus {
    pub version: &'static str,
    pub engine: PublicEngine,
}

/// [`PublicStatus`] の `engine`（状態だけ。理由・数は詳細）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PublicEngine {
    pub state: EngineState,
}

/// ルーター。警報の口（`alarm.read` などが要る物）は [`auth::protect`] で包んで足す
/// （P4b・P4c も同じ）。
pub fn router(state: Arc<AppState>, auth: &Auth) -> Router {
    let public = Router::new()
        .route("/api/v1/status", get(public_status))
        .with_state(state.clone());
    let read = auth::protect(
        Router::new()
            .route("/api/v1/status/detail", get(status_detail))
            .with_state(state),
        AlarmPermission::Read,
        auth,
    );
    Router::new()
        .merge(public)
        .merge(read)
        .merge(auth::admin_router(auth))
}

async fn public_status(State(state): State<Arc<AppState>>) -> Json<PublicStatus> {
    Json(PublicStatus {
        version: state.status.version,
        engine: PublicEngine {
            state: state.engine.borrow().state,
        },
    })
}

async fn status_detail(State(state): State<Arc<AppState>>) -> Json<Status> {
    let mut status = state.status.clone();
    status.engine = state.engine.borrow().clone();
    status.hub = state.hub.borrow().clone();
    if let Some(tls) = &mut status.tls {
        tls.refresh(crate::place::tls::now_unix());
    }
    Json(status)
}
