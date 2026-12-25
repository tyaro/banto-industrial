//! ローカル管理モード/ロックダウン（設計 §5.6・2026-08-30 オーナー決定）:
//! `GET /api/local-admin/status` と `POST /api/local-admin/lock-down`。
//!
//! `rest.rs` から中身を変えずに移したもの（docs/hub/driver/banto-hub-driver-refactor-plan.md §8.1、
//! P0-1 の手順 8）。認証・ガード・監査の補助は親の `rest.rs` にあり、`use super::{...}` で
//! 使う。外から使われるパス（`crate::rest::X`）は親の re-export で保つ。

use super::{
    get, json, middleware, post, record_write, require_session, require_session_role, ApiError,
    AuditActor, AuditLogService, AuthGate, AuthState, Extension, Json, LocalAdminService,
    OperationKind, Role, Router, SessionRoleGuard, State,
};

// --- ローカル管理モード/ロックダウン (設計 §5.6・2026-08-30 オーナー決定) --------
//
// `GET /api/local-admin/status`: 現在ロックダウン済みかどうか。ローカル管理
// モード中は管理 UI がまだログインできない（ログインという概念自体が
// バイパスされている）ため、**この読み取りだけは`require_session`
// の対象外にして常に未認証で叩けるようにする** - 実装指示「未認証でも
// 取得できる必要がある」のとおり。読み取り専用のため監査エントリは
// 記録しない（`crate::audit`のモジュール doc「read routes are never
// audited」と同じ規約）。
//
// `POST /api/local-admin/lock-down`: ローカル管理モード → ロックダウン済みへの
// 唯一の正方向遷移（`LocalAdminService::lock_down`）。他の admin
// エンドポイントと同じ`SessionRoleGuard`（admin ちょうど）+
// `require_session`を掛ける - ローカル管理モード中はその
// ガード自体が素通しになるので実質誰でも叩けるが、ロックダウン済みに
// なった後は admin セッションが無いと叩けなくなる（＝ロックダウン後に
// 再度ロックダウンし直すことはできるが admin 権限が要る、という自然な
// 挙動）。
//
// ローカル管理モードへ戻す REST エンドポイントは意図的に存在しない
// （`crate::local_admin`のモジュール doc「REST では絶対に公開しない
// こと」参照 - 設計 §5.6「UI・REST からは解除できない」・
// `banto-hub-elev.exe`経由限定）。

#[derive(Clone)]
struct LocalAdminRouteState {
    local_admin: LocalAdminService,
    audit: AuditLogService,
}

async fn local_admin_status(
    State(state): State<LocalAdminRouteState>,
) -> Json<crate::local_admin::LocalAdminStatus> {
    Json(crate::local_admin::LocalAdminStatus {
        locked_down: state.local_admin.is_locked_down(),
    })
}

/// `POST /api/local-admin/lock-down`。`LocalAdminService::lock_down` が
/// 「フラグの保存 → 同じ関数内でローカル管理 grant の失効」を行う（ADR-0017 §5）。
/// 呼び出し元の actor は**ロックダウンの前に**確定する: ローカル管理の grant
/// セッションからの操作なら、ロックダウンの中で自分のトークンも失効するので、
/// 後から引くと `None` になる（banto v8 ではゲートが認可の時点で作った写し
/// `Extension<AuditActor>` を使うので、失効の後でも残る）。監査の detail には失効させた
/// 件数を `revokedGrants` として残す（発行は監査しないので、閉じた側に件数を残す）。
async fn local_admin_lock_down(
    State(state): State<LocalAdminRouteState>,
    Extension(actor): Extension<AuditActor>,
) -> Result<Json<crate::local_admin::LocalAdminStatus>, ApiError> {
    let revoked = state.local_admin.lock_down().await?;
    record_write(
        &state.audit,
        &actor,
        "lock_down",
        "local_admin",
        Some("1"),
        Some(json!({ "revokedGrants": revoked })),
    )
    .await;
    Ok(Json(crate::local_admin::LocalAdminStatus {
        locked_down: true,
    }))
}

pub(super) fn local_admin_router(
    local_admin: LocalAdminService,
    audit: AuditLogService,
    auth: AuthState,
) -> Router {
    let state = LocalAdminRouteState {
        local_admin: local_admin.clone(),
        audit: audit.clone(),
    };

    // status は未認証で読める必要がある（設計 §5.6）ので、他の admin
    // ルーターと違い `require_session`/`SessionRoleGuard` を一切
    // 掛けない - `require_banto_client_header`（CSRF、`admin`ルーター全体に
    // 掛かる）だけは他の admin エンドポイントと同様に適用される
    // （`X-Banto-Client`ヘッダはログイン資格情報ではなく「自前のフロント
    // エンドから来た」ことを示すだけなので、未ログインの `GET
    // /api/auth/status`等と同じく問題ない - このファイル冒頭の
    // 「二系統に分かれたルーター」節参照）。
    let status_route = Router::new()
        .route("/api/local-admin/status", get(local_admin_status))
        .with_state(state.clone());

    let lock_down_route = Router::new()
        .route("/api/local-admin/lock-down", post(local_admin_lock_down))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "local_admin",
                audit,
            },
            require_session_role,
        ))
        .layer(middleware::from_fn_with_state(
            AuthGate {
                auth,
                operation: OperationKind::Normal,
            },
            require_session,
        ));

    status_route.merge(lock_down_route)
}

/// LAN から読むときはセッションへの切り替えを許さない。API キーの検証・
/// 権限判定・監査は各経路の本来の認証処理に任せる。
#[derive(Clone, Copy)]
pub(super) struct ApiKeyOnly;

/// #1470: 静的 UI・管理の追加経路を含むホストの組み立ての最後に掛ける。
/// 未ロックダウン時の管理は TCP の接続元で制限する。Host・転送ヘッダーは見ない。
pub(crate) fn with_local_admin_boundary(
    router: Router,
    local: crate::local_admin::LocalAdminState,
) -> Router {
    router.layer(middleware::from_fn_with_state(local, restrict_lan))
}

async fn restrict_lan(
    State(local): State<crate::local_admin::LocalAdminState>,
    mut request: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    use axum::extract::{ConnectInfo, MatchedPath};
    use axum::http::Method;

    if local.is_locked_down()
        || request
            .extensions()
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .is_some_and(|peer| banto_server::is_loopback_peer(peer.0))
    {
        return next.run(request).await;
    }
    // 生の URL の前方一致にせず、ルーターが選んだ経路とメソッドの組だけ許す。
    // 経路不明（静的 UI の fallback を含む）や今後追加する管理経路は閉じる。
    let path = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("", MatchedPath::as_str);
    match (request.method(), path) {
        (
            &Method::GET | &Method::HEAD,
            "/api/auth/status"
            | "/api/v1/openapi.json"
            | "/api/v1/swagger-ui"
            | "/api/v1/swagger-ui/"
            | "/api/v1/swagger-ui/{*rest}",
        ) => {}
        // DB 照会・登録は専用キーと TLS を経路内で別途確認する。管理経路は開けない。
        (
            &Method::GET,
            "/api/v1/datasets"
            | "/api/v1/datasets/{name}/schema"
            | "/api/v1/db-commands"
            | "/api/v1/db-commands/{name}/schema",
        )
        | (&Method::POST, "/api/v1/datasets/{name}/rows" | "/api/v1/db-commands/{name}/execute") => {
        }
        // 取込は専用の認証がもともと API キーのみを許可する。
        (&Method::GET, "/api/v1/ingest/{id}/stream")
        | (&Method::POST, "/api/v1/ingest/{id}/values") => {}
        (
            &Method::GET | &Method::HEAD,
            "/api/heartbeats"
            | "/api/v1/status"
            | "/api/v1/events"
            | "/api/v1/tags"
            | "/api/v1/values"
            | "/api/v1/values/{tag}"
            | "/api/v1/values/{tag}/read-now"
            | "/api/v1/stream",
        )
        | (
            &Method::POST,
            "/api/v1/values/{tag}"
            | "/api/v1/values/batch"
            | "/api/v1/values/sequence"
            | "/api/v1/values/write-together"
            | "/api/v1/values/read-now",
        ) => {
            request.extensions_mut().insert(ApiKeyOnly);
        }
        _ => return super::forbidden_response(),
    }
    next.run(request).await
}
