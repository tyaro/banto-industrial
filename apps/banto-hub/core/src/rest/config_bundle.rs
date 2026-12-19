//! #1584 設定宣言の比較と、確認済みの変更の一括適用。
use super::{
    middleware, require_session, require_session_role, ApiError, Arc, AuditLogService, AuthGate,
    AuthState, BantoError, CollectionController, CollectionState, CollectorManager, FieldError,
    IntoResponse, OperationKind, Response, Role, Router, SessionRoleGuard, State, StatusCode,
};
use super::{AuditActor, Extension, Json, ServerEvent};
use crate::audit::{record_on_sqlite, AuditEntry};
use crate::config_bundle::{diff, ownership, parse, save, snapshot, Bundle};
use axum::{
    body::Bytes,
    extract::{rejection::QueryRejection, Query},
    http::{header, HeaderMap},
    routing::put,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use tokio::sync::broadcast;

#[derive(Clone)]
struct Admin {
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    applied: Arc<Mutex<Option<(String, u64)>>>,
    events: broadcast::Sender<ServerEvent>,
    instance: Option<[u8; 32]>,
}

pub(super) fn router(
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    events: broadcast::Sender<ServerEvent>,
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
            applied: Arc::default(),
            events,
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
    saved: bool,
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
    ApiError(BantoError::Storage(
        "設定の確認または適用に失敗しました".into(),
    ))
}

/// 管理者セッションと X-Banto-Client が必要。dryRun=true で確認し、同じ宣言を
/// dryRun=false と If-Match で適用する。差分なしは saved=false で終了する。
/// applied はこの起動中に反映した版と現在の保存版・公開世代の一致を表す。
#[utoipa::path(put, path="/api/config-bundle", tag="config-bundle",
    params(("dryRun"=bool, Query, description="true で差分確認、false で停止中に適用"),
           ("If-Match"=Option<String>, Header, description="適用には確認時の強い ETag 1 個が必須")),
    request_body=Object,
    responses(
        (status=200, body=Object, description="差分・保存版・適用を妨げる条件",
            headers(("ETag"=String,description="確認時に返す、この Hub・保存版・正規化した宣言と確認結果に対応する強いタグ"))),
        (status=401,description="管理セッションが必要"),
        (status=403,description="管理者権限または CSRF ヘッダーが必要"),
        (status=409,body=Object,description="収集中・未適用変更あり・保護された設定または未対応の削除指定"),
        (status=412,description="再確認が必要"),
        (status=415,description="application/json が必要"),
        (status=422,description="宣言または確認モードの指定が不正"),
        (status=428,description="If-Match が必要"),
        (status=500,description="設定の確認・保存または監査に失敗")
    )
)]
async fn preview(
    State(admin): State<Admin>,
    Extension(actor): Extension<AuditActor>,
    mode: Result<Query<Mode>, QueryRejection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let Ok(Query(Mode { dry_run })) = mode else {
        return Err(invalid(FieldError {
            field: "dryRun".into(),
            message: "dryRun に true または false を指定してください".into(),
        }));
    };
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
    if !dry_run {
        let mut tags = headers.get_all(header::IF_MATCH).iter();
        let Some(tag) = tags.next() else {
            return Ok(StatusCode::PRECONDITION_REQUIRED.into_response());
        };
        if tags.next().is_some() {
            return Ok(StatusCode::PRECONDITION_FAILED.into_response());
        }
        let manager = admin.manager.clone();
        let Some(task) = manager
            .detached()
            .spawn(apply(admin, actor, desired, tag.clone()))
        else {
            return Ok(super::shutting_down_response());
        };
        return task.await.map_err(|_| unavailable())?;
    }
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
    let (reply, etag) = comparison(&admin, &saved, &desired)?;
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::ETAG, etag.as_str()),
        ],
        Json(reply),
    )
        .into_response())
}

fn changed(diff: &diff::Diff) -> bool {
    !diff.add.is_empty() || !diff.change.is_empty() || !diff.remove.is_empty()
}

fn comparison(
    admin: &Admin,
    saved: &snapshot::Snapshot,
    desired: &Bundle,
) -> Result<(Preview, String), ApiError> {
    let diff = diff::compare(saved, desired).map_err(invalid)?;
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
    if desired.prune && changed(&diff) {
        blockers.push("pruneUnsupported");
    }
    let applied_revision = admin
        .applied
        .lock()
        .map_err(|_| unavailable())?
        .as_ref()
        .filter(|(_, generation)| *generation == admin.manager.configured_revision())
        .map(|(revision, _)| revision.clone());
    let reply = Preview {
        dry_run: true,
        saved: false,
        saved_revision: saved.revision.clone(),
        applied: applied_revision.as_ref() == Some(&saved.revision),
        applied_revision,
        diff,
        blockers,
    };
    let bytes = serde_json::to_vec(&reply).map_err(|_| unavailable())?;
    // 固定長の起動識別子と宣言ダイジェストに、保存版を含む実際の応答バイト列を結び付ける。
    let canonical = serde_json::to_vec(desired).map_err(|_| unavailable())?;
    let digest = Sha256::new()
        .chain_update(admin.instance.ok_or_else(unavailable)?)
        .chain_update(Sha256::digest(canonical))
        .chain_update(&bytes)
        .finalize();
    let etag = format!("\"{}\"", hex::encode(digest));
    Ok((reply, etag))
}

fn save_error(e: BantoError) -> ApiError {
    if matches!(e, BantoError::Validation { .. }) {
        invalid(FieldError {
            field: "$".into(),
            message: "保存後の設定が整合しません".into(),
        })
    } else {
        unavailable()
    }
}

async fn apply(
    admin: Admin,
    actor: AuditActor,
    desired: Bundle,
    tag: header::HeaderValue,
) -> Result<Response, ApiError> {
    // 差分ゼロなら稼働中でも書き込みなしで完了できる。変更時だけ停止保持を必須にする。
    let stopped = admin.controller.try_hold_stopped();
    let manager = &admin.manager;
    let _publication = manager.lock_publication_update().await;
    let registry = manager.registry();
    let pool = manager.pool();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| unavailable())?;
    let before = snapshot::load(&mut tx, registry)
        .await
        .map_err(|_| unavailable())?;
    let mut reply = match comparison(&admin, &before, &desired) {
        Ok((reply, etag)) if tag.as_bytes() == etag.as_bytes() => reply,
        // 確認後の親削除などで比較自体が成立しない場合も再確認を求める。
        Ok(_) | Err(ApiError(BantoError::Validation { .. })) => {
            return Ok(StatusCode::PRECONDITION_FAILED.into_response())
        }
        Err(e) => return Err(e),
    };
    reply.dry_run = false;
    let cache = [(header::CACHE_CONTROL, "no-store")];
    if !changed(&reply.diff) {
        tx.rollback().await.map_err(|_| unavailable())?;
        return Ok((cache, Json(reply)).into_response());
    }
    if (stopped.is_none() || admin.controller.is_quitting())
        && !reply.blockers.contains(&"collectionRunning")
    {
        reply.blockers.push("collectionTransition");
    }
    if !reply.blockers.is_empty() {
        return Ok((StatusCode::CONFLICT, cache, Json(reply)).into_response());
    }
    let old = super::registry_before(&mut tx, registry)
        .await
        .map_err(|_| unavailable())?;
    let mqtt_stopped =
        sqlx::query_scalar("SELECT group_id FROM hub_group_publication WHERE route='mqtt'")
            .fetch_all(&mut *tx)
            .await
            .map_err(|_| unavailable())?;
    save::save(&mut tx, &pool, registry, &before, &desired)
        .await
        .map_err(save_error)?;
    ownership::claim(&mut tx, &before, &desired, registry)
        .await
        .map_err(save_error)?;
    let catalog = super::preflight_transaction(&mut tx, &old)
        .await
        .map_err(|e| save_error(e.0))?;
    let prepared = manager
        .prepare_bundle_catalog(&mut tx, &catalog, mqtt_stopped)
        .await
        .map_err(save_error)?;
    let after = snapshot::load(&mut tx, registry)
        .await
        .map_err(|_| unavailable())?;
    if changed(&diff::compare(&after, &desired).map_err(|_| unavailable())?) {
        return Err(unavailable());
    }
    let detail = json!({
        "bundle": desired.bundle,
        "beforeRevision": before.revision,
        "afterRevision": after.revision,
        "addCount": reply.diff.add.len(),
        "changeCount": reply.diff.change.len(),
        "removeCount": reply.diff.remove.len()
    });
    record_on_sqlite(
        &mut tx,
        &AuditEntry::by(
            Some(&actor),
            "rest",
            "apply",
            "config_bundle",
            Some(&desired.bundle),
            Some(detail),
            "ok",
        ),
    )
    .await
    .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    // COMMIT 後は await や再読込を挟まず、停止と公開更新の排他を保ったまま公開する。
    let generation = manager.publish_catalog(&catalog, prepared);
    *admin.applied.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((after.revision.clone(), generation));
    admin.controller.refresh_status();
    let _ = admin.events.send(ServerEvent::ResourceChanged {
        resource: "config_bundle".into(),
    });
    reply.saved_revision = after.revision.clone();
    reply.applied_revision = Some(after.revision);
    reply.applied = true;
    reply.saved = true;
    Ok((cache, Json(reply)).into_response())
}
