//! OPC UA サーバーが受け付けた・断った直近の接続の記録（`GET /api/opcua-connections`、#1017、
//! docs/hub/opcua-security-design.md §4）。土台のサーバーがメモリに持つものを写すだけで、
//! サーバーが起動し直すと消える。管理者のログインのセッションだけが読める。
//!
//! **断った相手が送ってきた利用者名は、応答に出さない。** 確かめていない文字で、API キーや
//! パスワードを名前の欄に入れた相手の秘密がそのまま入りうる。出すのは照合に通ったときの名前だけ
//! （`apiKeyName`）。[`crate::opcua_keys`] は、DB で一致したキーの名前と同じときしか通さない。
//! `UserRejection::Internal` の中身も、内部の理由なので符号だけにする。

use axum::http::header;

use super::{get, Arc, IntoResponse, Json, Response, Router, State};
use crate::opcua::{ConnectionLogState, OpcUaPublisher};
use banto_opcua_server::model::UserRejection;
use banto_opcua_server::{SecurityEvent, SecurityEventKind};
use serde::Serialize;
use utoipa::ToSchema;

/// 権限で断ったときの監査のリソース名。
pub(super) const RESOURCE: &str = "opcua_connections";

/// 土台が持つ件数の上限。土台は `SECURITY_LOG_CAPACITY` を公開していないので、
/// `RunningServer::security_events` の説明にある値を写す。
const CAPACITY: usize = 256;

/// `GET /api/opcua-connections` の応答。
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct OpcUaConnectionsResponse {
    /// 今の状態（`stopped`・`starting`・`running`・`stopping`・`failed`）。`running` でなければ
    /// 記録は無い。`stopping` は停止を待っている途中で、記録はもう読めないが、前の接続が
    /// 切れたことはまだ確かめていない。
    state: ConnectionLogState,
    /// 残す件数の上限。超えたら古いものから捨てる。
    capacity: usize,
    /// 新しい順。
    events: Vec<OpcUaConnectionEvent>,
}

/// 接続（セッション）を受け付けた・断った記録の 1 件。相手の証明書で断ったものは含まない。
/// 平文の接続に利用者名を送ってきて断ったものも含まない（async-opcua が、土台の記録より手前で断る）。
#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct OpcUaConnectionEvent {
    /// 記録した時刻（UNIX ミリ秒）。
    at: i64,
    /// `accepted`・`rejected`。`kind` が `other` なら `unknown`。
    outcome: &'static str,
    /// `anonymous_accepted`・`anonymous_rejected`・`user_accepted`・`user_rejected`・
    /// `user_name_not_accepted`・`other`。
    kind: &'static str,
    /// SecurityPolicy の名前（`None`・`Basic256Sha256`・`Aes128_Sha256_RsaOaep`・
    /// `Aes256_Sha256_RsaPss`）。
    security_policy: String,
    /// `None`（平文）・`Sign`（署名だけ）・`SignAndEncrypt`（署名と暗号化）。
    security_mode: String,
    /// `user_rejected` の理由。`unknown_user`・`wrong_password`・`not_permitted`・`timed_out`・
    /// `internal`・`other`。
    reason: Option<&'static str>,
    /// `user_accepted` のときの、照合に通った API キーの名前。断った相手が送った名前は出さない。
    api_key_name: Option<String>,
}

impl From<SecurityEvent> for OpcUaConnectionEvent {
    fn from(event: SecurityEvent) -> Self {
        let (outcome, kind, reason) = describe(&event.kind);
        let api_key_name = match event.kind {
            SecurityEventKind::UserAccepted { user_name } => Some(user_name),
            _ => None,
        };
        Self {
            // 1970 年より前は時計の狂い。並べて出せればよいので 0 にする。
            at: event
                .at
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| {
                    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
                }),
            outcome,
            kind,
            security_policy: event.security_policy.to_string(),
            security_mode: event.security_mode.to_string(),
            reason,
            api_key_name,
        }
    }
}

/// `outcome`・`kind`・`reason`。
fn describe(kind: &SecurityEventKind) -> (&'static str, &'static str, Option<&'static str>) {
    match kind {
        SecurityEventKind::AnonymousAccepted => ("accepted", "anonymous_accepted", None),
        SecurityEventKind::AnonymousRejected => ("rejected", "anonymous_rejected", None),
        SecurityEventKind::UserAccepted { .. } => ("accepted", "user_accepted", None),
        SecurityEventKind::UserRejected { reason, .. } => {
            ("rejected", "user_rejected", Some(reason_code(reason)))
        }
        SecurityEventKind::UserNameNotAccepted { .. } => {
            ("rejected", "user_name_not_accepted", None)
        }
        _ => ("unknown", "other", None),
    }
}

fn reason_code(reason: &UserRejection) -> &'static str {
    match reason {
        UserRejection::UnknownUser => "unknown_user",
        UserRejection::WrongPassword => "wrong_password",
        UserRejection::NotPermitted => "not_permitted",
        UserRejection::TimedOut => "timed_out",
        UserRejection::Internal(_) => "internal",
        _ => "other",
    }
}

/// 認証のレイヤーは `opcua_settings_router` が掛ける。
pub(super) fn routes(publisher: Arc<OpcUaPublisher>) -> Router {
    Router::new()
        .route("/api/opcua-connections", get(list))
        .with_state(publisher)
}

/// 受け付けた・断った直近の接続。新しい順。
#[utoipa::path(get, path = "/api/opcua-connections", tag = "opcua-connections",
    responses((status = 200, body = OpcUaConnectionsResponse, description = "直近 256 件。OPC UA が起動し直すと消える。証明書で断った相手は含まない（`GET /api/opcua-certificates` の `pending`）。平文の接続に利用者名を送ってきて断った相手も含まない。管理者セッション・X-Banto-Client 必須")))]
async fn list(State(publisher): State<Arc<OpcUaPublisher>>) -> Response {
    let (state, events) = publisher.security_events();
    let events = events.into_iter().rev().map(Into::into).collect();
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(OpcUaConnectionsResponse {
            state,
            capacity: CAPACITY,
            events,
        }),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_a_stable_code() {
        let user_name = || "hub-api-key-in-the-name".to_owned();
        let rejected = |reason| SecurityEventKind::UserRejected {
            user_name: user_name(),
            reason,
        };
        for (kind, expected) in [
            (
                SecurityEventKind::AnonymousAccepted,
                ("accepted", "anonymous_accepted", None),
            ),
            (
                SecurityEventKind::AnonymousRejected,
                ("rejected", "anonymous_rejected", None),
            ),
            (
                SecurityEventKind::UserAccepted {
                    user_name: user_name(),
                },
                ("accepted", "user_accepted", None),
            ),
            (
                SecurityEventKind::UserNameNotAccepted {
                    user_name: user_name(),
                },
                ("rejected", "user_name_not_accepted", None),
            ),
            (
                rejected(UserRejection::UnknownUser),
                ("rejected", "user_rejected", Some("unknown_user")),
            ),
            (
                rejected(UserRejection::WrongPassword),
                ("rejected", "user_rejected", Some("wrong_password")),
            ),
            (
                rejected(UserRejection::NotPermitted),
                ("rejected", "user_rejected", Some("not_permitted")),
            ),
            (
                rejected(UserRejection::TimedOut),
                ("rejected", "user_rejected", Some("timed_out")),
            ),
            (
                rejected(UserRejection::Internal("secret".to_owned())),
                ("rejected", "user_rejected", Some("internal")),
            ),
        ] {
            assert_eq!(describe(&kind), expected, "{kind:?}");
        }
    }
}
