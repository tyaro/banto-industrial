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

mod recovery;
use recovery::{Correction, Pending};
#[derive(Clone)]
pub(super) struct Admin {
    reflecting: Arc<tokio::sync::Mutex<()>>,
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    applied: Arc<Mutex<Option<(String, u64)>>>,
    events: broadcast::Sender<ServerEvent>,
    instance: Option<[u8; 32]>,
}

impl Admin {
    pub(super) fn new(
        manager: Arc<CollectorManager>,
        controller: Arc<CollectionController>,
        events: broadcast::Sender<ServerEvent>,
    ) -> Self {
        // ETag を別 Hub・再起動後に使い回させない。
        let mut nonce = [0; 32];
        let instance = getrandom::fill(&mut nonce).ok().map(|()| nonce);
        Self {
            manager,
            controller,
            events,
            instance,
            applied: Arc::default(),
            reflecting: Arc::default(),
        }
    }
}

pub(super) fn router(admin: Admin, auth: AuthState, audit: AuditLogService) -> Router {
    Router::new()
        .route("/api/config-bundle", put(preview))
        .route("/api/config-bundle/correction", put(correction))
        .with_state(admin)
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
    read_only_tags: Vec<diff::ReadOnlyTag>,
    /// 保存前の設定と比べて計算したもの。本適用の応答でも同じ。
    newly_writable: Vec<diff::NewlyWritableGroup>,
    /// 本適用の応答では、反映の後に残っているもの。
    held_groups: Vec<diff::HeldGroup>,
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
        (status=200, body=Object, description="差分・保存版・適用を妨げる条件・新しく書けるようになるタグ（newlyWritable）・書込みを止めているグループ（heldGroups）",
            headers(("ETag"=String,description="確認時に返す、この Hub・保存版・正規化した宣言と確認結果に対応する強いタグ"))),
        (status=401,description="管理セッションが必要"),
        (status=403,description="管理者権限または CSRF ヘッダーが必要"),
        (status=409,body=Object,description="収集中・未適用変更あり・保護された設定または参照の残る削除指定"),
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
    request(admin, actor, mode, headers, body, false).await
}

/// 未反映の設定を同じ束の新しい宣言で是正する。
#[utoipa::path(put, path="/api/config-bundle/correction", tag="config-bundle",
    params(("dryRun"=bool, Query, description="true で差分確認、false で是正"),
           ("If-Match"=Option<String>, Header, description="是正確認で得た ETag")),
    request_body=Object,
    responses(
        (status=200, body=Object, description="是正理由・失敗版・宣言を照合した結果"),
        (status=401,description="管理セッションが必要"),
        (status=403,description="管理者権限または CSRF ヘッダーが必要"),
        (status=409,description="未反映の対象束でない、または停止・整合性の条件を満たさない"),
        (status=412,description="保存版または確認内容の不一致"),
        (status=415,description="application/json が必要"),
        (status=422,description="是正理由・版・宣言または確認モードが不正"),
        (status=428,description="If-Match が必要"),
        (status=500,description="保全・保存または監査に失敗")
    )
)]
async fn correction(
    State(admin): State<Admin>,
    Extension(actor): Extension<AuditActor>,
    mode: Result<Query<Mode>, QueryRejection>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    request(admin, actor, mode, headers, body, true).await
}

async fn request(
    admin: Admin,
    actor: AuditActor,
    mode: Result<Query<Mode>, QueryRejection>,
    headers: HeaderMap,
    body: Bytes,
    correct: bool,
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
    let (desired, correction) = if correct {
        let correction = Correction::decode(&body)?;
        let bytes = serde_json::to_vec(&correction.configuration).map_err(|_| unavailable())?;
        (parse(registry, &bytes).map_err(invalid)?, Some(correction))
    } else {
        (parse(registry, &body).map_err(invalid)?, None)
    };
    if !dry_run {
        let mut tags = headers.get_all(header::IF_MATCH).iter();
        let Some(tag) = tags.next() else {
            return Ok(StatusCode::PRECONDITION_REQUIRED.into_response());
        };
        if tags.next().is_some() {
            return Ok(StatusCode::PRECONDITION_FAILED.into_response());
        }
        let manager = admin.manager.clone();
        let Some(task) =
            manager
                .detached()
                .spawn(apply(admin, actor, desired, tag.clone(), correction))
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
    let pending = Pending::read(&mut tx).await?;
    tx.rollback().await.map_err(|_| unavailable())?;
    if let Err(code) =
        admin.check_correction(correction.as_ref(), pending.as_ref(), &saved, &desired)
    {
        return Ok(code.into_response());
    }
    let (reply, etag) = comparison(
        &admin,
        &saved,
        &desired,
        pending.as_ref(),
        correction.as_ref(),
    )?;
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::ETAG, etag.as_str()),
        ],
        Json(reply),
    )
        .into_response())
}

/// 宣言したグループと、宣言したタグのグループのうち、書込みを止めているもの（`hub::group_write`）。
/// 内部 ID・停止の版の組と、名前を返す。
fn held_groups(
    manager: &CollectorManager,
    saved: &snapshot::Snapshot,
    desired: &Bundle,
) -> (Vec<(i64, u64)>, Vec<diff::HeldGroup>) {
    let held = manager.held_among(saved.declared_groups(desired).map(|(id, _)| id));
    let names = saved
        .declared_groups(desired)
        .filter(|(id, _)| held.iter().any(|(held, _)| held == id))
        .map(|(_, g)| diff::HeldGroup {
            connection: g.connection.clone(),
            group: g.name.clone(),
        })
        .collect();
    (held, names)
}

fn comparison(
    admin: &Admin,
    saved: &snapshot::Snapshot,
    desired: &Bundle,
    pending: Option<&Pending>,
    correction: Option<&Correction>,
) -> Result<(Preview, String), ApiError> {
    let diff = diff::compare(saved, desired).map_err(invalid)?;
    let read_only_tags = diff::read_only_tags(admin.manager.registry(), saved, desired);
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
    if diff.prune_blocked() {
        blockers.push("pruneBlocked");
    }
    if pending.is_some() && correction.is_none() {
        blockers.push(if admin.reflecting.try_lock().is_err() {
            "reflectionInProgress"
        } else {
            "reflectionPending"
        });
    }
    let applied_revision = if let Some(pending) = pending {
        pending.applied_revision.clone()
    } else {
        admin
            .applied
            .lock()
            .map_err(|_| unavailable())?
            .as_ref()
            .filter(|(_, generation)| *generation == admin.manager.configured_revision())
            .map(|(revision, _)| revision.clone())
    };
    let (held, held_groups) = held_groups(&admin.manager, saved, desired);
    let newly_writable = diff::newly_writable(
        admin.manager.registry(),
        saved,
        desired,
        &diff,
        &held_groups,
    );
    let reply = Preview {
        dry_run: true,
        saved: false,
        saved_revision: saved.revision.clone(),
        // そのグループの書込みを止めている間は、宣言どおりに動いていない。
        applied: pending.is_none()
            && applied_revision.as_ref() == Some(&saved.revision)
            && held_groups.is_empty(),
        applied_revision,
        diff,
        read_only_tags,
        newly_writable,
        held_groups,
        blockers,
    };
    let bytes = serde_json::to_vec(&reply).map_err(|_| unavailable())?;
    // 固定長の起動識別子と宣言ダイジェストに、保存版を含む実際の応答バイト列を結び付ける。
    // 適用は停止を解くので、確認の後に起きた（起き直した）停止でも変わるように、停止の版も入れる。
    // 版が重ならないのは 1 回の起動の中だけだが、起動識別子も入るので足りる。
    let canonical = serde_json::to_vec(&(
        desired,
        correction.map(|c| ("correct", &c.expected_saved_revision, &c.reason)),
        &held,
    ))
    .map_err(|_| unavailable())?;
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
    correction: Option<Correction>,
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
    let pending = Pending::read(&mut tx).await?;
    if let Err(code) =
        admin.check_correction(correction.as_ref(), pending.as_ref(), &before, &desired)
    {
        return Ok(code.into_response());
    }
    let mut reply = match comparison(
        &admin,
        &before,
        &desired,
        pending.as_ref(),
        correction.as_ref(),
    ) {
        Ok((reply, etag)) if tag.as_bytes() == etag.as_bytes() => reply,
        // 確認後の親削除などで比較自体が成立しない場合も再確認を求める。
        Ok(_) | Err(ApiError(BantoError::Validation { .. })) => {
            return Ok(StatusCode::PRECONDITION_FAILED.into_response())
        }
        Err(e) => return Err(e),
    };
    reply.dry_run = false;
    let cache = [(header::CACHE_CONTROL, "no-store")];
    if !reply.diff.changed() {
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
    let _reflecting = admin.reflecting.lock().await;
    if let Some(c) = &correction {
        c.archive(&mut tx, &before).await?;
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
    // 書けない生存信号は、`save_error` で丸めずにタグ名を示す（何も保存しない）。
    let saved = banto_collect::RegistrySnapshot::load_connection(&mut tx)
        .await
        .map_err(|_| unavailable())?;
    super::reject_new_unwritable_heartbeats(&old, &saved)?;
    let catalog = super::preflight_transaction(&mut tx, &old)
        .await
        .map_err(|e| save_error(e.0))?;
    manager
        .prepare_bundle_catalog(&mut tx, &catalog, mqtt_stopped)
        .await
        .map_err(save_error)?;
    let after = snapshot::load(&mut tx, registry)
        .await
        .map_err(|_| unavailable())?;
    if diff::compare(&after, &desired)
        .map_err(|_| unavailable())?
        .changed()
    {
        return Err(unavailable());
    }
    Pending::insert(
        &mut tx,
        &desired,
        &after.revision,
        reply.applied_revision.as_deref(),
    )
    .await?;
    let mut detail = json!({
        "bundle": desired.bundle,
        "beforeRevision": before.revision,
        "afterRevision": after.revision,
        "addCount": reply.diff.add.len(),
        "changeCount": reply.diff.change.len(),
        "removeCount": reply.diff.remove.len()
    });
    let permissions = reply.diff.group_permission_changes();
    if !permissions.is_empty() {
        detail["groupWritableChanges"] = json!(permissions);
    }
    if !reply.newly_writable.is_empty() {
        detail["newlyWritable"] = diff::newly_writable_detail(&reply.newly_writable);
    }
    if let Some(c) = &correction {
        detail["reason"] = json!(c.reason);
    }
    record_on_sqlite(
        &mut tx,
        &AuditEntry::by(
            Some(&actor),
            "rest",
            if correction.is_some() {
                "correct"
            } else {
                "apply"
            },
            "config_bundle",
            Some(&desired.bundle),
            Some(detail),
            "ok",
        ),
    )
    .await
    .map_err(|_| unavailable())?;
    manager.set_bundle_pending(true);
    if tx.commit().await.is_err() {
        // SQLite の確定に失敗した場合も永続状態を確かめるまで外部利用を閉じる。
        if matches!(
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM hub_config_bundle_pending)")
                .fetch_one(&pool)
                .await,
            Ok(false)
        ) {
            manager.set_bundle_pending(false);
        }
        return Err(unavailable());
    }
    let reflected = matches!(
        admin.reflect(&after.revision, None).await,
        Ok(recovery::Reflection::Complete)
    );
    admin.controller.refresh_status();
    let _ = admin.events.send(ServerEvent::ResourceChanged {
        resource: "config_bundle".into(),
    });
    // 反映で解ける停止は宣言したグループだけ。タグだけを宣言したグループが止まっていれば、
    // 反映が済んでも宣言どおりには書けない。
    (_, reply.held_groups) = held_groups(manager, &after, &desired);
    reply.saved_revision = after.revision.clone();
    if reflected {
        reply.applied_revision = Some(after.revision);
    } else {
        reply.blockers.push("reflectionPending");
    }
    reply.applied = reflected && reply.held_groups.is_empty();
    reply.saved = true;
    Ok((cache, Json(reply)).into_response())
}
