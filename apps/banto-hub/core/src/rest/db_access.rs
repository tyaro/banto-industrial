//! DB 専用キーの利用 API 共通。TLS は実際の待受で識別し、セッションや
//! タグ用キーに切り替えない。DB ごとの認可と操作の監査は db_resources 側。
use super::{
    bearer_token, datasets, db_commands, middleware, Arc, CollectorManager, IntoResponse, Json,
    Response, Router, State, StatusCode,
};
use crate::db_resources as db;
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{ConnectInfo, MatchedPath, Request};
use axum::http::{header, HeaderValue, Method};
use serde_json::json;
use std::{net::SocketAddr, time::Duration};
use tokio::time::{timeout_at, Instant};

const MAX_REQUEST: usize = 1024 * 1024;
pub(super) const MAX_RESULT: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) struct DatasetTls;

#[derive(Clone)]
pub(super) struct Input {
    pub(super) secret: String,
    pub(super) body: Bytes,
    pub(super) deadline: Instant,
    pub(super) disconnect: Option<tokio::sync::watch::Receiver<()>>,
}

pub(super) fn router(manager: Arc<CollectorManager>) -> Router {
    datasets::routes()
        .merge(db_commands::routes())
        .layer(middleware::from_fn_with_state(manager.clone(), boundary))
        .with_state(manager)
}

async fn boundary(
    State(manager): State<Arc<CollectorManager>>,
    request: Request,
    next: middleware::Next,
) -> Response {
    let mut response = dispatch(&manager, request, next).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn dispatch(
    manager: &CollectorManager,
    request: Request,
    next: middleware::Next,
) -> Response {
    let pool = &manager.pool();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut parts, body) = request.into_parts();
    let (command, action) = match parts
        .extensions
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
    {
        Some("/api/v1/datasets") => (false, "list"),
        Some("/api/v1/datasets/{name}/schema") => (false, "schema"),
        Some("/api/v1/datasets/{name}/rows") => (false, "rows"),
        Some("/api/v1/db-commands") => (true, "command_list"),
        Some("/api/v1/db-commands/{name}/schema") => (true, "command_schema"),
        Some("/api/v1/db-commands/{name}/execute") => (true, "execute"),
        _ => return (StatusCode::NOT_FOUND, Json(json!({"code":"not_found"}))).into_response(),
    };
    let loopback = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| banto_server::is_loopback_peer(peer.0));
    let expected = if matches!(action, "rows" | "execute") {
        Method::POST
    } else {
        Method::GET
    };
    let receive = async {
        if !loopback && parts.extensions.get::<DatasetTls>().is_none() {
            return Err((StatusCode::FORBIDDEN, "https_required"));
        }
        if parts.method != expected {
            return Err((StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"));
        }
        let secret = bearer_token(&parts.headers)
            .filter(|s| {
                s.starts_with("bdb_")
                    && s.len() == 68
                    && parts.headers.get_all(header::AUTHORIZATION).iter().count() == 1
            })
            .ok_or((StatusCode::UNAUTHORIZED, "unauthorized"))?
            .to_owned();
        // serde の Value へ変換すると重複キーが失われる。受信バイトをそのまま渡す。
        let body = to_bytes(body, MAX_REQUEST)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "request_too_large"))?;
        // BoundServer が切り離す POST のうち、DB 登録だけは接続が特定できる場合に限る。
        let disconnect = if action == "execute" {
            Some(
                parts
                    .extensions
                    .get::<crate::runtime::connections::Connections>()
                    .zip(parts.extensions.get::<ConnectInfo<SocketAddr>>())
                    .and_then(|(connections, peer)| connections.subscribe(peer.0))
                    .ok_or((StatusCode::SERVICE_UNAVAILABLE, "client_disconnected"))?,
            )
        } else {
            None
        };
        // #1692: 再反映待ちの 409 は `rest.rs` の `guard_bundle_recovery` が execute だけ
        // 通すので、ここで必ず断る。外すと再反映待ちの間に登録が走る。
        if action == "execute" && manager.bundle_pending() {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "reflection_pending"));
        }
        Ok(Input {
            secret,
            body,
            deadline,
            disconnect,
        })
    };
    let input = match timeout_at(deadline - Duration::from_millis(200), receive)
        .await
        .unwrap_or(Err((StatusCode::GATEWAY_TIMEOUT, "timeout")))
    {
        Ok(input) => input,
        Err((status, code)) => {
            // 監査不能でも元の拒否を維持する。
            if command {
                let _ = timeout_at(deadline, db::command_rejected(pool, action, code)).await;
            } else {
                let _ = timeout_at(deadline, db::dataset_rejected(pool, action, code)).await;
            }
            let body = if action == "execute" {
                json!({"code":code,"outcome":"failed","started":false})
            } else {
                json!({"code":code})
            };
            return (status, Json(body)).into_response();
        }
    };
    parts.extensions.insert(input);
    let call = next.run(Request::from_parts(parts, Body::empty()));
    if action == "execute" {
        // 以降は登録側が同じ期限で COMMIT 送信前後を区別する。外側で打ち切って
        // 送信後の結果不明や確認済みの成功を failed に変えてはいけない。
        call.await
    } else {
        timeout_at(deadline, call).await.unwrap_or_else(|_| {
            (StatusCode::GATEWAY_TIMEOUT, Json(json!({"code":"timeout"}))).into_response()
        })
    }
}
