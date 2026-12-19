//! 収集グループの CRUD（`/api/collection-groups`）と `describe`（外部 DB 連携 S3）、および
//! 収集グループの作成・更新ペイロード（`CollectionGroupPayload`）。
//!
//! `rest.rs` から中身を変えずに移したもの（docs/hub/driver/banto-hub-driver-refactor-plan.md §8.1、
//! P0-1 の手順 4）。I1 CRUD の共通層は `rest/crud.rs` にあり、認証・ガード・監査の補助は
//! 親の `rest.rs` にある。どちらも `use super::{...}` で使う。外から使われるパス
//! （`crate::rest::X`）は親の re-export で保つ。

use crate::hub::publication::{Activity, GroupPublication, RecentCount, Settings, RECENT_WINDOW};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct PublicationSources {
    pub(super) mqtt: Arc<crate::mqtt::MqttPublisher>,
    pub(super) grpc: Arc<crate::grpc::GrpcServer>,
}

/// 経路全体の目安。タグやキーの名前、接続先やエラーの詳細は渡さない。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RouteActivity {
    websocket_subscriptions: usize,
    grpc_subscriptions: usize,
    rest_recent_keys: RecentCount,
    mcp_recent_keys: RecentCount,
    window_seconds: u64,
    grpc_running: bool,
    mqtt_running: bool,
    mqtt_connected: bool,
    opcua_state: Option<crate::opcua::OpcUaState>,
}

impl PublicationSources {
    async fn snapshot(
        &self,
        activity: &Activity,
        opcua: Option<Extension<Arc<crate::opcua::OpcUaPublisher>>>,
    ) -> RouteActivity {
        let grpc_running = self.grpc.running().await;
        let mqtt_running = self.mqtt.running().await;
        RouteActivity {
            websocket_subscriptions: activity.websocket.count(),
            grpc_subscriptions: activity.grpc.count(),
            rest_recent_keys: activity.rest.count(),
            mcp_recent_keys: activity.mcp.count(),
            window_seconds: RECENT_WINDOW.as_secs(),
            grpc_running,
            mqtt_running,
            mqtt_connected: self.mqtt.connected(),
            opcua_state: opcua.map(|Extension(p)| p.status().state),
        }
    }
}

use banto_core::BantoError;

use super::{
    commit_catalog_and_notify, default_payload_enabled, json, preflight_transaction,
    queue_pending_registry_change, record_write, registry_before, registry_change_should_queue,
    require_editor, storage_api_error, ApiError, AuditActor, CollectionGroup, CollectionGroupInput,
    Deserialize, Extension, HeaderMap, IntoResponse, Json, ListParams, Path, RegistryMutationError,
    RegistryMutationResult, Response, Serialize, State, StatusCode, TagRegistryState,
};

/// T19 S1-b（UX-34、docs/hub/banto-hub-t19-design.md §2）: a
/// `CollectionGroupPayload` missing `defaultWritable` (an old client, or a
/// create/update that never mentions it) keeps the same default as the
/// column itself (`migrations/0012_collection_groups_add_default_writable
/// .sql`'s `DEFAULT 1`, and `banto_tags::collection_group::
/// default_writable_true`) - UX-34's overall "既定 ON" policy, mirrored the
/// same way `default_plc_word_order` mirrors migration `0010`'s column
/// default.
fn default_group_writable() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionGroupPayload {
    pub name: String,
    pub plc_connection_id: i64,
    pub period_ms: i64,
    #[serde(default = "default_payload_enabled")]
    pub enabled: bool,
    /// T19 S1-b（UX-34）: このグループへ新規タグを登録するときの
    /// `writable` チェックボックスの既定値。省略時は `default_group_writable`
    /// （既定 ON、`banto_tags::collection_group::default_writable_true`と
    /// 同じ既定値）。
    #[serde(default = "default_group_writable")]
    pub default_writable: bool,
    /// 外部 DB 連携 S2（docs/hub/banto-hub-external-db-design.md §4.1・§4.2）:
    /// `protocol = "postgres"` の接続配下のグループが1周期ごとに実行する
    /// SELECT 文。`#[serde(default)]`（= `None`）なので、この列を知らない
    /// 既存クライアントの PLC グループ payload は無変更で通る
    /// （`defaultWritable`/`writable`/`tagKind` と同じ後方互換の扱い）。
    /// 必須/禁止の2方向の検証は `banto_tags` 側の `validate_query_sql`。
    #[serde(default)]
    pub query_sql: Option<String>,
}

impl From<CollectionGroupPayload> for CollectionGroupInput {
    fn from(payload: CollectionGroupPayload) -> Self {
        Self {
            name: payload.name,
            plc_connection_id: payload.plc_connection_id,
            period_ms: payload.period_ms,
            enabled: payload.enabled,
            // T19 S1-b: wired through - see `CollectionGroupPayload::
            // default_writable`'s doc comment.
            default_writable: payload.default_writable,
            // 外部 DB 連携 S2: 同上 - `postgres` 接続配下のグループでは必須、
            // それ以外では指定不可（`banto_tags` 側の `validate_query_sql`
            // が両方向を強制する）。
            query_sql: payload.query_sql,
        }
    }
}

pub(super) async fn collection_groups_list(
    State(state): State<TagRegistryState>,
) -> Result<Json<Vec<CollectionGroup>>, ApiError> {
    Ok(Json(
        state
            .collection_groups
            .list(ListParams::default())
            .await?
            .rows,
    ))
}

pub(super) async fn collection_groups_get(
    State(state): State<TagRegistryState>,
    Path(id): Path<i64>,
) -> Result<Json<CollectionGroup>, ApiError> {
    Ok(Json(state.collection_groups.get(id).await?))
}

/// `POST /api/collection-groups/{id}/describe` - S3
/// (docs/hub/banto-hub-external-db-design.md §4.6・§7 スライス表「S3: 列名候補の
/// 提示」): 保存済みグループの `query_sql` を対象に、`db_source::describe_group`
/// （5秒タイムアウトの `describe` 1回、実行はしない）を呼び、列名・
/// PostgreSQL型・v1 対応可否を返す。タグ登録 UI の「列を取得」ボタンが
/// 「結果列名」候補（`db` タグの `address`）を提示するために呼ぶ。
///
/// 認可は保存済み接続の接続テスト（[`plc_connections_test_saved`]）と
/// 同じ `require_editor` に揃える - こちらも DB へ接続してクエリ（読み取り
/// 専用の `describe`）を実行する操作である点は接続テストと同じ性質のため。
///
/// 対象グループが `protocol == "postgres"` の接続配下でない場合、または
/// （通常到達しない防御として）`query_sql` が `None` の場合は `400` で
/// 明示する - `plc_connections_test_saved` が非 postgres を `400` にする
/// のと同じ判断（`ok: false` の `200` ではなく、このエンドポイントが
/// そもそも対応しない入力であることを明確にする）。
///
/// レジストリへの書き込みは一切発生しない読み取り専用の疎通確認なので、
/// `record_write`/`commit_catalog_and_notify` は呼ばない -
/// `plc_connections_test_saved` と同じ判断。
pub(super) async fn collection_groups_describe(
    State(state): State<TagRegistryState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    require_editor(
        &state.auth,
        &state.audit,
        &headers,
        "collection_groups",
        "POST",
        "/api/collection-groups/{id}/describe",
    )
    .await?;

    let group = state.collection_groups.get(id).await?;
    // One read transaction for the row and its sealed rows (PR #777 review P2).
    let (conn, secret_rows) = state
        .plc_connections
        .get_with_secret_rows(group.plc_connection_id)
        .await?;
    crate::db_resources::check_other_use(&state.manager.pool(), std::iter::once(conn.id)).await?;
    if !conn.is_db_source() {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "message": "postgres接続配下のグループのみdescribeに対応しています。",
            })),
        )
            .into_response());
    }
    let Some(query_sql) = group.query_sql.as_deref() else {
        // 通常到達しない: postgres 配下のグループは `validate_query_sql`
        // （crates/banto-tags/src/collection_group.rs）が `query_sql` を
        // 必須にしている（§4.1）。念のための防御。
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "message": "このグループにはquerySqlが設定されていません。",
            })),
        )
            .into_response());
    };

    let outcome = crate::db_source::describe_group(&conn, &secret_rows, query_sql).await;
    Ok((StatusCode::OK, Json(outcome)).into_response())
}

pub(super) async fn collection_groups_create(
    State(state): State<TagRegistryState>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Json(input): Json<CollectionGroupPayload>,
) -> RegistryMutationResult<Response> {
    require_editor(
        &state.auth,
        &state.audit,
        &headers,
        "collection_groups",
        "POST",
        "/api/collection-groups",
    )
    .await?;
    if let Some(status) = registry_change_should_queue(&state.controller, &state.local_admin) {
        return queue_pending_registry_change(
            &state,
            &headers,
            "collection_groups.create",
            json!({ "input": input }),
            status,
        )
        .await;
    }
    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = state
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_api_error)?;
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err.into());
        }
    };
    let created = match state
        .collection_groups
        .create_tx(&mut tx, input.into())
        .await
    {
        Ok(created) => created,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(ApiError(err).into());
        }
    };
    // #341 レビュー対応: この snapshot は**保存前検証（preflight）専用**。
    // catalog へ反映するのは `CollectionController::commit_catalog_and_apply_live`
    // が transition ロックの下で読み直す最新の snapshot（同 fn の doc
    // comment「古い snapshot の窓」節）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err.into());
        }
    };
    tx.commit().await.map_err(storage_api_error)?;
    record_write(
        &state.audit,
        &actor,
        "create",
        "collection_groups",
        Some(&created.id.to_string()),
        Some(json!({ "name": created.name, "enabled": created.enabled })),
    )
    .await;
    commit_catalog_and_notify(&state.controller, &state.events, "collection_groups")
        .await
        .map_err(RegistryMutationError::LiveApplyFailed)?;
    Ok(Json(created).into_response())
}

pub(super) async fn collection_groups_update(
    State(state): State<TagRegistryState>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(input): Json<CollectionGroupPayload>,
) -> RegistryMutationResult<Response> {
    require_editor(
        &state.auth,
        &state.audit,
        &headers,
        "collection_groups",
        "PUT",
        "/api/collection-groups/{id}",
    )
    .await?;
    if let Some(status) = registry_change_should_queue(&state.controller, &state.local_admin) {
        return queue_pending_registry_change(
            &state,
            &headers,
            "collection_groups.update",
            json!({ "id": id, "input": input }),
            status,
        )
        .await;
    }
    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = state
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_api_error)?;
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err.into());
        }
    };
    let updated = match state
        .collection_groups
        .update_tx(&mut tx, id, input.into())
        .await
    {
        Ok(updated) => updated,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(ApiError(err).into());
        }
    };
    // #341 レビュー対応: この snapshot は**保存前検証（preflight）専用**。
    // catalog へ反映するのは `CollectionController::commit_catalog_and_apply_live`
    // が transition ロックの下で読み直す最新の snapshot（同 fn の doc
    // comment「古い snapshot の窓」節）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err.into());
        }
    };
    tx.commit().await.map_err(storage_api_error)?;
    record_write(
        &state.audit,
        &actor,
        "update",
        "collection_groups",
        Some(&id.to_string()),
        Some(json!({ "name": updated.name, "enabled": updated.enabled })),
    )
    .await;
    commit_catalog_and_notify(&state.controller, &state.events, "collection_groups")
        .await
        .map_err(RegistryMutationError::LiveApplyFailed)?;
    Ok(Json(updated).into_response())
}

pub(super) async fn collection_groups_delete(
    State(state): State<TagRegistryState>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> RegistryMutationResult<Response> {
    require_editor(
        &state.auth,
        &state.audit,
        &headers,
        "collection_groups",
        "DELETE",
        "/api/collection-groups/{id}",
    )
    .await?;
    if let Some(status) = registry_change_should_queue(&state.controller, &state.local_admin) {
        return queue_pending_registry_change(
            &state,
            &headers,
            "collection_groups.delete",
            json!({ "id": id }),
            status,
        )
        .await;
    }
    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = state
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_api_error)?;
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err.into());
        }
    };
    // T19 S2-b（UX-38）: `plc_connections_delete` と同じ理由・同じ形で
    // `cascade_delete_tx` を使う（属するタグごと1トランザクションで削除、
    // `banto_tags::collection_group::CollectionGroupService::cascade_delete_tx`
    // の doc comment参照）。
    let cascade = match state.collection_groups.cascade_delete_tx(&mut tx, id).await {
        Ok(cascade) => cascade,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(ApiError(err).into());
        }
    };
    // #341 レビュー対応: この snapshot は**保存前検証（preflight）専用**。
    // catalog へ反映するのは `CollectionController::commit_catalog_and_apply_live`
    // が transition ロックの下で読み直す最新の snapshot（同 fn の doc
    // comment「古い snapshot の窓」節）。
    let _preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err.into());
        }
    };
    tx.commit().await.map_err(storage_api_error)?;
    record_write(
        &state.audit,
        &actor,
        "delete",
        "collection_groups",
        Some(&id.to_string()),
        Some(json!({
            "cascade": { "deletedTags": cascade.deleted_tags },
        })),
    )
    .await;
    commit_catalog_and_notify(&state.controller, &state.events, "collection_groups")
        .await
        .map_err(RegistryMutationError::LiveApplyFailed)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// 公開設定の保存と、実際にその経路での絞り込みを開始したかは分けて返す。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PublicationResponse {
    #[serde(flatten)]
    publication: GroupPublication,
    activity: RouteActivity,
    filters_applied: Settings,
    write_filters_applied: [crate::hub::Route; 3],
}

fn publication_response(
    publication: GroupPublication,
    activity: RouteActivity,
) -> Json<PublicationResponse> {
    Json(PublicationResponse {
        publication,
        activity,
        filters_applied: Settings::FILTERS_APPLIED,
        write_filters_applied: [
            crate::hub::Route::Rest,
            crate::hub::Route::Grpc,
            crate::hub::Route::Mcp,
        ],
    })
}

pub(super) async fn publication_get(
    State(state): State<TagRegistryState>,
    Extension(sources): Extension<PublicationSources>,
    opcua: Option<Extension<Arc<crate::opcua::OpcUaPublisher>>>,
    Path(id): Path<i64>,
) -> Result<Json<PublicationResponse>, ApiError> {
    Ok(publication_response(
        state.manager.group_publication(id).await?,
        sources
            .snapshot(&state.manager.publication_activity, opcua)
            .await,
    ))
}

pub(super) async fn publication_put(
    State(state): State<TagRegistryState>,
    Extension(sources): Extension<PublicationSources>,
    opcua: Option<Extension<Arc<crate::opcua::OpcUaPublisher>>>,
    Path(id): Path<i64>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Json(settings): Json<Settings>,
) -> Result<Response, ApiError> {
    require_editor(
        &state.auth,
        &state.audit,
        &headers,
        "group_publication",
        "PUT",
        "/api/collection-groups/{id}/publication",
    )
    .await?;

    let expected = headers
        .get("x-banto-expected-publication")
        .map(|header| serde_json::from_slice(header.as_bytes()))
        .transpose()
        .map_err(|_| {
            ApiError(BantoError::BadRequest(
                "確認時の公開設定が正しくありません".into(),
            ))
        })?;
    let manager = state.manager.clone();
    // 収集の設定は変えない。保留の列や再起動を通さず、切断後も反映・通知まで終える。
    let detached = state.manager.detached().clone();
    let Some(task) = detached.spawn(async move {
        let (publication, changed) = state
            .manager
            .replace_group_publication(id, settings, expected, &actor)
            .await?;
        if changed {
            state.controller.refresh_status();
            let _ = state
                .events
                .send(banto_server::ServerEvent::ResourceChanged {
                    resource: "collection_groups".into(),
                });
        }
        Ok::<_, BantoError>(publication)
    }) else {
        return Ok(super::shutting_down_response());
    };
    let publication = task.await.map_err(|err| {
        ApiError(BantoError::Other(format!(
            "グループの公開設定の更新タスク: {err}"
        )))
    })??;
    Ok(publication_response(
        publication,
        sources.snapshot(&manager.publication_activity, opcua).await,
    )
    .into_response())
}
