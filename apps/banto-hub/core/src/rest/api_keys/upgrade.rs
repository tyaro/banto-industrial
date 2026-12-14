//! 旧方式のキーを 1 件ずつ確認して切り替える。管理セッション専用。
use super::{
    shutting_down_response, ApiError, ApiKeysAdminState, AuditActor, BantoError, Extension,
    IntoResponse, Json, Path, Response, State,
};
use crate::api_keys::{is_expired, parse_ingest_scope, ApiKeyContext, ApiKeyMode, HubScopeChecks};
use crate::audit::{record_on_sqlite, AuditEntry};
use crate::hub::Route;
use banto_storage::storage_error;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Confirmation {
    confirm: bool,
    expected_token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadGroup {
    group_id: i64,
    connection: String,
    group: String,
    routes: Vec<Route>,
    additional_tag_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WriteTag {
    tag_id: i64,
    external_name: String,
    routes: Vec<Route>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    id: i64,
    name: String,
    prefix: String,
    scopes: Vec<String>,
    retained_scopes: Vec<String>,
    expires_at: Option<i64>,
    revoked_at: Option<String>,
    tripped_at: Option<String>,
    expired: bool,
    read_group_count: usize,
    read_groups: Vec<ReadGroup>,
    write_tag_count: usize,
    write_tags: Vec<WriteTag>,
    legacy_read_only_keys: Vec<String>,
    write_enabled: bool,
    write_target_check_enabled: bool,
    expected_token: String,
}

fn conflict() -> BantoError {
    BantoError::Conflict {
        message: "キーまたは公開範囲・書込みの状態が変わりました。権限の増分を再確認してください。"
            .into(),
        current: None,
    }
}

fn scopes_from(json: &str) -> Result<Vec<String>, BantoError> {
    serde_json::from_str(json)
        .map_err(|_| BantoError::Storage("API キーのスコープが不正です".into()))
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: i64,
    name: String,
    prefix: String,
    scopes: String,
    expires_at: Option<String>,
    revoked_at: Option<String>,
    tripped_at: Option<String>,
    mode: String,
}

impl KeyRow {
    fn expiry(&self) -> Option<i64> {
        self.expires_at.as_deref().and_then(|s| s.parse().ok())
    }
    fn context(&self) -> Result<ApiKeyContext, BantoError> {
        Ok(ApiKeyContext {
            id: self.id,
            name: self.name.clone(),
            prefix: self.prefix.clone(),
            scopes: scopes_from(&self.scopes)?,
            mode: Some(ApiKeyMode::Legacy),
            last_used_at_ms: None,
        })
    }
}

// 呼び出し側が catalog の差し替えとキー更新を直列化済み。
// 書込可の件数には全体の一時停止中も再開後に使える権限を含める。
async fn preview_on(
    state: &ApiKeysAdminState,
    conn: &mut SqliteConnection,
    id: i64,
) -> Result<Preview, BantoError> {
    let row = sqlx::query_as::<_, KeyRow>(
        "SELECT id, name, prefix, scopes, expires_at, revoked_at, tripped_at, mode
         FROM api_keys WHERE id=?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(storage_error)?
    .ok_or_else(|| BantoError::NotFound {
        resource: "api_keys".into(),
        id: id.to_string(),
    })?;
    if row.mode != "legacy" {
        return Err(conflict());
    }
    let ctx = row.context()?;
    let expires_at = row.expiry();
    let now = state.manager.clock().now_ms();
    let enabled_persisted: bool =
        sqlx::query_scalar("SELECT enabled_persisted FROM write_control_state WHERE id=1")
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_error)?;
    let peers = sqlx::query_as::<_, KeyRow>(
        "SELECT id, name, prefix, scopes, expires_at, revoked_at, tripped_at, mode
         FROM api_keys WHERE mode='legacy' AND id<>? AND revoked_at IS NULL ORDER BY id",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .map_err(storage_error)?;
    let mut tags = BTreeMap::new();
    let (map, revision) = state.manager.catalog_with_revision();
    let views = [Route::Rest, Route::Grpc, Route::Mcp].map(|r| (r, state.manager.published(r)));
    for tag in map.iter() {
        let routes = views
            .iter()
            .filter_map(|(r, view)| view.get(&tag.external_name).map(|_| *r))
            .collect::<Vec<_>>();
        if !routes.is_empty() {
            tags.insert(tag.ids.2, (tag, routes));
        }
    }

    let mut groups = BTreeMap::new();
    let mut writes = Vec::new();
    for (tag, routes) in tags.values() {
        if !ctx.can_read_value(&tag.external_name) {
            groups
                .entry(tag.ids.1)
                .or_insert_with(|| ReadGroup {
                    group_id: tag.ids.1,
                    connection: tag.connection.clone(),
                    group: tag.group.clone(),
                    routes: routes.clone(),
                    additional_tag_count: 0,
                })
                .additional_tag_count += 1;
        }
        if tag.writable && !ctx.has_write_scope(&tag.external_name) {
            writes.push(WriteTag {
                tag_id: tag.ids.2,
                external_name: tag.external_name.clone(),
                routes: routes.clone(),
            });
        }
    }
    // トリップは管理者が解除できるため、期限内の旧方式のキーは一時停止中も残数に含める。
    let mut legacy_read_only_keys = Vec::new();
    for peer in peers {
        if is_expired(now, peer.expiry()) {
            continue;
        }
        let other = peer.context()?;
        if other.has_any_read()
            && other
                .scopes
                .iter()
                .all(|s| s == "read" || s.starts_with("read:"))
            && tags
                .values()
                .any(|(tag, _)| other.can_read_value(&tag.external_name))
        {
            legacy_read_only_keys.push(peer.name);
        }
    }
    let retained_scopes = ctx
        .scopes
        .iter()
        .filter(|s| *s == "admin" || parse_ingest_scope(s).is_some())
        .cloned()
        .collect();
    let mut preview = Preview {
        id,
        name: row.name,
        prefix: row.prefix,
        scopes: ctx.scopes,
        retained_scopes,
        expires_at,
        revoked_at: row.revoked_at,
        tripped_at: row.tripped_at,
        expired: is_expired(now, expires_at),
        read_group_count: groups.len(),
        read_groups: groups.into_values().collect(),
        write_tag_count: writes.len(),
        write_tags: writes,
        legacy_read_only_keys,
        write_enabled: state.write_control.is_enabled(),
        write_target_check_enabled: true,
        expected_token: String::new(),
    };
    // 同数の入れ替えや別経路への公開変更も、安定した ID 順の確認内容に含める。
    let mut digest = Sha256::new();
    digest.update(
        serde_json::to_vec(&(revision, enabled_persisted, &row.mode, &preview))
            .map_err(|err| BantoError::Other(err.to_string()))?,
    );
    for item in tags.values() {
        digest.update(serde_json::to_vec(item).map_err(|err| BantoError::Other(err.to_string()))?);
    }
    preview.expected_token = hex::encode(digest.finalize());
    Ok(preview)
}

pub(super) async fn preview(
    State(state): State<ApiKeysAdminState>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let _guard = state.manager.lock_publication_update().await;
    let mut tx = state.manager.pool().begin().await.map_err(storage_error)?;
    let result = preview_on(&state, &mut tx, id).await?;
    tx.commit().await.map_err(storage_error)?;
    Ok(Json(result).into_response())
}

pub(super) async fn upgrade(
    State(state): State<ApiKeysAdminState>,
    Path(id): Path<i64>,
    Extension(actor): Extension<AuditActor>,
    Json(body): Json<Confirmation>,
) -> Result<Response, ApiError> {
    if !body.confirm {
        return Err(ApiError(BantoError::BadRequest(
            "権限の増分を確認してください".into(),
        )));
    }
    let detached = state.manager.detached().clone();
    let Some(task) = detached.spawn(commit(state, id, actor, body)) else {
        return Ok(shutting_down_response());
    };
    let result = task
        .await
        .map_err(|err| ApiError(BantoError::Other(format!("API キー切替タスク: {err}"))))??;
    Ok(Json(result).into_response())
}

async fn commit(
    state: ApiKeysAdminState,
    id: i64,
    actor: AuditActor,
    body: Confirmation,
) -> Result<serde_json::Value, BantoError> {
    let _guard = state.manager.lock_publication_update().await;
    let mut tx = state
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_error)?;
    let before = preview_on(&state, &mut tx, id).await?;
    if before.expected_token != body.expected_token || before.revoked_at.is_some() || before.expired
    {
        return Err(conflict());
    }
    let scopes = serde_json::to_string(&before.retained_scopes)
        .map_err(|err| BantoError::Other(err.to_string()))?;
    let result = sqlx::query(
        "UPDATE api_keys SET mode='published', scopes=?
         WHERE id=? AND mode='legacy' AND revoked_at IS NULL",
    )
    .bind(scopes)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(storage_error)?;
    if result.rows_affected() != 1 {
        return Err(conflict());
    }
    let detail = serde_json::json!({
        "name": before.name,
        "prefix": before.prefix,
        "beforeScopes": before.scopes,
        "scopes": before.retained_scopes,
        "readGroupCount": before.read_group_count,
        "writeTagCount": before.write_tag_count,
        "writeEnabled": before.write_enabled,
    });
    record_on_sqlite(
        &mut tx,
        &AuditEntry::by(
            Some(&actor),
            "rest",
            "upgrade",
            "api_keys",
            Some(&id.to_string()),
            Some(detail),
            "ok",
        ),
    )
    .await?;
    // 緊急停止はこの操作の完了を待たせない。ライブの受付状態をコミット直前にも確認する。
    if before.write_enabled != state.write_control.is_enabled()
        || is_expired(state.manager.clock().now_ms(), before.expires_at)
    {
        return Err(conflict());
    }
    tx.commit().await.map_err(storage_error)?;
    Ok(serde_json::json!({"id":id,"mode":ApiKeyMode::Published,"scopes":before.retained_scopes}))
}
