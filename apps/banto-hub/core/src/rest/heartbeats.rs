//! 生存信号の状態の一覧 `GET /api/heartbeats`（#1502 段 1b、docs/hub/hub-heartbeat-write-design.md
//! §6.2）。
//!
//! タグの `write_kind` が `heartbeat` のタグごとに、Hub のメモリに持つ状態（`crate::heartbeat`、
//! 再起動で空に戻る）を返す。まだ書かれていないタグも、`firstOkAt` などが `null` の行として出す。
//! 途絶えの判定はしない（§2 の 4）。見る人は `lastOkAt`（または `secondsSinceLastOk`）で判断する。
//!
//! 状態は書いたときの書込み先にひも付く（`crate::heartbeat` の「書込み先の世代」、PR #1524 の
//! レビュー P2）。読むたびにタグの今の書込み先を `crate::write_path::heartbeat_current_target`
//! （管理 UI の書込み先と同じ一組を DB から読む）で作り、同じ世代の状態だけを返す。違えば
//! （シミュレータで書いた後に実機へ戻して、まだ書いていないなど）`lastOkAt` が `null`・
//! `okCount` が 0 の行にする。`target` は今の送り先の種類。
//!
//! ## 認証（U1、2026-12-11 オーナー決定）
//!
//! - admin ロールのセッション: 全部の生存信号のタグ。
//! - API キー（`bh_`）: REST で公開された生存信号のタグだけ。
//!   旧方式ではさらに `write:{外部名}` の完全一致が必要。該当しなければ
//!   空の一覧（200）。使えないキーの応答はタグ空間と同じ（失効・期限切れ・存在しないは 401、
//!   トリップは 403 `key_tripped`）。
//! - それ以外のセッションは 403、トークンが無ければ 401。
//!
//! 判定の形は `super::sink::require_sink_admin`（admin のセッションか API キー）と同じで、
//! `/api/v1/*`・`POST /mcp`・`/api/sink/*` と同じく CSRF のレイヤーの外側に置く（GET だけ）。

use super::{
    actor_for_token, api_key_rejection_response, api_key_verdict, bearer_token, forbidden_response,
    get, unauthorized_response, ApiKeysService, Arc, AuthState, CollectionController,
    CollectorManager, FromStr, HeaderMap, IntoResponse, Json, Response, Role, Router, Serialize,
    State, WriteAuditService,
};
use crate::api_keys::HubScopeChecks;
use crate::heartbeat::{HeartbeatFailure, HeartbeatWriter};
use utoipa::ToSchema;

#[derive(Clone)]
pub(super) struct HeartbeatsState {
    manager: Arc<CollectorManager>,
    /// 今の書込み先の全部シミュレーションの運転を見るため（レガシー互換の口は `None`）。
    collection_controller: Option<Arc<CollectionController>>,
    write_audit: WriteAuditService,
    api_keys: ApiKeysService,
    auth: AuthState,
}

pub(super) fn heartbeats_router(
    manager: Arc<CollectorManager>,
    collection_controller: Option<Arc<CollectionController>>,
    write_audit: WriteAuditService,
    api_keys: ApiKeysService,
    auth: AuthState,
) -> Router {
    Router::new()
        .route("/api/heartbeats", get(heartbeats_list))
        .with_state(HeartbeatsState {
            manager,
            collection_controller,
            write_audit,
            api_keys,
            auth,
        })
}

/// `GET /api/heartbeats` の 1 行（§6.1。wire は camelCase）。
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HeartbeatEntry {
    /// タグの id。
    tag_id: i64,
    /// 外部名 `{connection}.{group}.{tag}`。
    external_name: String,
    /// 今の送り先の種類（`plc` / `simulator`。internal タグ・読めないときは `null`）。下の状態は
    /// この送り先（今の書込み先）へ書いたものだけ。
    target: Option<&'static str>,
    /// 最後に成功した API キー（まだ成功が無ければ `null`）。
    writer: Option<HeartbeatWriter>,
    /// Hub の起動後の最初の成功の時刻（UTC の RFC 3339）。
    first_ok_at: Option<String>,
    /// 最後の成功の時刻（UTC の RFC 3339）。
    last_ok_at: Option<String>,
    /// Hub の起動後の成功の回数。
    ok_count: u64,
    /// 最後に書いた値（bit は 0/1）。
    last_value: Option<f64>,
    /// 最後の失敗（無ければ `null`）。
    last_failure: Option<HeartbeatFailure>,
    /// 最後の成功の後の連続した失敗の回数。
    consecutive_failures: u64,
    /// 最後の成功からの経過の秒数（Hub の単調な時計で測る。成功が無ければ `null`）。
    seconds_since_last_ok: Option<f64>,
}

/// 誰が読んでいるか（[`authorize`]）。
enum Viewer {
    /// admin ロールのセッション: 全部。
    Admin,
    /// API キー: REST 公開中。旧方式はさらに `write:{外部名}` が必要。
    ApiKey(crate::api_keys::ApiKeyContext),
}

#[allow(clippy::result_large_err)]
async fn authorize(
    state: &HeartbeatsState,
    headers: &HeaderMap,
    key_only: bool,
) -> Result<Viewer, Response> {
    let Some(token) = bearer_token(headers) else {
        return Err(unauthorized_response());
    };
    if token.starts_with("bh_") {
        let now_ms = state.manager.clock().now_ms();
        match api_key_verdict(state.api_keys.check(token, now_ms).await) {
            Ok(ctx) => {
                if let Err(err) = state
                    .api_keys
                    .touch_last_used(ctx.id, now_ms, ctx.last_used_at_ms)
                    .await
                {
                    eprintln!(
                        "banto-hub: 生存信号の一覧の API キーの last_used_at 更新に失敗しました: {err}"
                    );
                }
                state.manager.publication_activity.rest.record(ctx.id);
                Ok(Viewer::ApiKey(ctx))
            }
            Err((rejection, _denied)) => Err(api_key_rejection_response(rejection)),
        }
    } else if key_only {
        Err(forbidden_response())
    } else {
        match actor_for_token(headers, &state.auth) {
            Some(identity)
                if Role::from_str(&identity.role)
                    .map(|role| role.at_least(Role::Admin))
                    .unwrap_or(false) =>
            {
                Ok(Viewer::Admin)
            }
            Some(_) => Err(forbidden_response()),
            None => Err(unauthorized_response()),
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/heartbeats",
    responses(
        (status = 200, description = "生存信号のタグ（write_kind = heartbeat）の状態の一覧。admin のセッションは全部、API キーは REST で公開されたタグだけ。旧方式のキーはさらに write:{外部名} の完全一致が必要。状態は Hub のメモリだけにあり、再起動で空に戻る", body = [HeartbeatEntry]),
        (status = 401, description = "トークンが無い・使えない API キー"),
        (status = 403, description = "admin でないセッション / key_tripped"),
    ),
    tag = "heartbeats",
)]
pub(super) async fn heartbeats_list(
    State(state): State<HeartbeatsState>,
    key_only: Option<axum::Extension<super::local_admin::ApiKeyOnly>>,
    headers: HeaderMap,
) -> Response {
    let viewer = match authorize(&state, &headers, key_only.is_some()).await {
        Ok(viewer) => viewer,
        Err(resp) => return resp,
    };
    let map = state
        .manager
        .rest_catalog(matches!(&viewer, Viewer::ApiKey(_)));
    let heartbeats = state.write_audit.heartbeats();
    let mut entries: Vec<HeartbeatEntry> = Vec::new();
    for entry in map
        .iter()
        .filter(|entry| entry.heartbeat)
        .filter(|entry| match &viewer {
            Viewer::Admin => true,
            Viewer::ApiKey(ctx) => ctx.has_write_scope(&entry.external_name),
        })
    {
        let tag_id = entry.ids.2;
        let current = crate::write_path::heartbeat_current_target(
            &state.manager,
            state.collection_controller.as_deref(),
            tag_id,
        )
        .await;
        let snap = heartbeats.snapshot_for(tag_id, current.as_ref());
        entries.push(HeartbeatEntry {
            tag_id,
            external_name: entry.external_name.clone(),
            target: snap.target,
            writer: snap.writer,
            first_ok_at: snap.first_ok_at,
            last_ok_at: snap.last_ok_at,
            ok_count: snap.ok_count,
            last_value: snap.last_value,
            last_failure: snap.last_failure,
            consecutive_failures: snap.consecutive_failures,
            seconds_since_last_ok: snap.seconds_since_last_ok,
        });
    }
    Json(entries).into_response()
}
