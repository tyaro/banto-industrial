//! #1584 設定宣言と保存済み設定の比較だけを行う。適用経路はまだ開かない。
use super::{
    middleware, require_session, require_session_role, ApiError, Arc, AuditLogService, AuthGate,
    AuthState, BantoError, CollectionController, CollectionState, CollectorManager, FieldError,
    IntoResponse, OperationKind, Response, Role, Router, SessionRoleGuard, State, StatusCode,
};
use crate::config_bundle::{diff, parse, snapshot};
use axum::{
    body::Bytes,
    extract::{rejection::QueryRejection, Query},
    http::{header, HeaderMap},
    routing::put,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone)]
struct Admin {
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    instance: Option<[u8; 32]>,
}

pub(super) fn router(
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    auth: AuthState,
    audit: AuditLogService,
) -> Router {
    // 別 Hub・再起動後に同一内容でも以前の確認結果を使い回せないようにする。
    let mut nonce = [0; 32];
    let instance = getrandom::fill(&mut nonce).ok().map(|()| nonce);
    Router::new()
        .route("/api/config-bundle", put(preview))
        .with_state(Admin {
            manager,
            controller,
            instance,
        })
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "config_bundle",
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
        ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Mode {
    dry_run: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    dry_run: bool,
    saved_revision: String,
    applied_revision: Option<String>,
    applied: bool,
    #[serde(flatten)]
    diff: diff::Diff,
    blockers: Vec<&'static str>,
}

fn invalid(error: FieldError) -> ApiError {
    ApiError(BantoError::Validation {
        field_errors: vec![error],
    })
}

fn unavailable() -> ApiError {
    ApiError(BantoError::Storage("設定の差分を確認できません".into()))
}

/// 管理者セッションと X-Banto-Client が必要。設定宣言 v1 の確認専用。
/// add/change/remove は保存済み設定との差分。反映版は未追跡のため
/// appliedRevision は null、applied は false を返す。
#[utoipa::path(put, path="/api/config-bundle", tag="config-bundle",
    params(("dryRun"=bool, Query, description="true のみ指定可能")),
    request_body=Object,
    responses(
        (status=200, body=Object, description="差分・保存版・適用を妨げる条件",
            headers(("ETag"=String,description="この Hub・保存版・正規化した宣言と確認結果に対応する強いタグ"))),
        (status=401,description="管理セッションが必要"),
        (status=403,description="管理者権限または CSRF ヘッダーが必要"),
        (status=415,description="application/json が必要"),
        (status=422,description="宣言または確認モードの指定が不正")
    )
)]
async fn preview(
    State(admin): State<Admin>,
    mode: Result<Query<Mode>, QueryRejection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(mode, Ok(Query(Mode { dry_run: true }))) {
        return Err(invalid(FieldError {
            field: "dryRun".into(),
            message: "確認専用です。dryRun=true を指定してください".into(),
        }));
    }
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    {
        return Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response());
    }
    let registry = admin.manager.registry();
    let desired = parse(registry, &body).map_err(invalid)?;
    let mut tx = admin
        .manager
        .pool()
        .begin()
        .await
        .map_err(|_| unavailable())?;
    let saved = snapshot::load(&mut tx, registry)
        .await
        .map_err(|_| unavailable())?;
    tx.rollback().await.map_err(|_| unavailable())?;
    let diff = diff::compare(&saved, &desired).map_err(invalid)?;
    let mut blockers = Vec::new();
    if admin.controller.status().state != CollectionState::Stopped {
        blockers.push("collectionRunning");
    }
    if saved.pending {
        blockers.push("pendingChanges");
    }
    if diff.word_block_in_use() {
        blockers.push("wordBlockInUse");
    }
    let reply = Preview {
        dry_run: true,
        saved_revision: saved.revision,
        applied_revision: None,
        applied: false,
        diff,
        blockers,
    };
    let bytes = serde_json::to_vec(&reply).map_err(|_| unavailable())?;
    // 固定長の起動識別子と宣言ダイジェストに、保存版を含む実際の応答バイト列を結び付ける。
    let canonical = serde_json::to_vec(&desired).map_err(|_| unavailable())?;
    let digest = Sha256::new()
        .chain_update(admin.instance.ok_or_else(unavailable)?)
        .chain_update(Sha256::digest(canonical))
        .chain_update(&bytes)
        .finalize();
    let etag = format!("\"{}\"", hex::encode(digest));
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
            (header::ETAG, etag.as_str()),
        ],
        bytes,
    )
        .into_response())
}
