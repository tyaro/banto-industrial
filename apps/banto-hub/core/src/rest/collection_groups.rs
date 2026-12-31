//! 収集グループの CRUD（`/api/collection-groups`）と `describe`（外部 DB 連携 S3）、および
//! 収集グループの作成・更新ペイロード（`CollectionGroupPayload`）。
//!
//! `rest.rs` から中身を変えずに移したもの（docs/hub/driver/banto-hub-driver-refactor-plan.md §8.1、
//! P0-1 の手順 4）。I1 CRUD の共通層は `rest/crud.rs` にあり、認証・ガード・監査の補助は
//! 親の `rest.rs` にある。どちらも `use super::{...}` で使う。外から使われるパス
//! （`crate::rest::X`）は親の re-export で保つ。

use crate::hub::group_write::{self, Change, GroupWritePermission, SwitchError};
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

/// 未適用キューに積むグループの作成・更新の、今の形の番号（`payload.groupForm`）。
///
/// これが無い行は、グループの `defaultWritable` が「新しいタグの初期値」だった版で積まれた
/// もの。同じ値の意味が違うので適用しない（docs/simple-tag-setup-design.md §4.4）。
/// 入力の欄の有無では見分けない（更新の新しい形には許可の欄が無い）。
pub(crate) const QUEUED_GROUP_FORM: i64 = 2;

/// 前の版の形の反映待ち（グループ・タグ）を適用しないときの案内。
pub(crate) const OLD_QUEUED_CHANGE_MESSAGE: &str =
    "この変更は前の版の形で保存されたため適用できません。取り消して、もう一度変更してください。";

const OLD_WRITABLE_KEY_MESSAGE: &str =
    "defaultWritable はなくなりました。グループの書込みの許可は、作成では writable で指定し、\
     作成した後は /api/collection-groups/{id}/write-permission で変えてください。";

const WRITABLE_ON_UPDATE_MESSAGE: &str =
    "グループの更新では書込みの許可を変えられません。writable を省いて送り、許可は \
     /api/collection-groups/{id}/write-permission で変えてください。";

/// REST・MCP のグループの作成・更新の本文。`writable`（書込みの許可）は作成でだけ指定できる。
/// 使う前に [`Self::for_create`] か [`Self::for_update`] を通す。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionGroupPayload {
    pub name: String,
    pub plc_connection_id: i64,
    pub period_ms: i64,
    #[serde(default = "default_payload_enabled")]
    pub enabled: bool,
    #[serde(
        default,
        deserialize_with = "given_bool",
        skip_serializing_if = "Option::is_none"
    )]
    pub writable: Option<bool>,
    /// 前の版の名前が（値によらず）あったか。黙って無視せずに断る。
    #[serde(
        default,
        rename = "defaultWritable",
        alias = "default_writable",
        deserialize_with = "given",
        skip_serializing
    )]
    old_writable: bool,
    /// 外部 DB 連携 S2（docs/hub/banto-hub-external-db-design.md §4.1・§4.2）:
    /// `protocol = "postgres"` の接続配下のグループが1周期ごとに実行する
    /// SELECT 文。`#[serde(default)]`（= `None`）なので、この列を知らない
    /// 既存クライアントの PLC グループ payload は無変更で通る。
    /// 必須/禁止の2方向の検証は `banto_tags` 側の `validate_query_sql`。
    #[serde(default)]
    pub query_sql: Option<String>,
}

/// 欄があれば（`null` は断って）`Some`。
fn given_bool<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(value).map(Some)
}

/// 欄があれば、値によらず真。
pub(super) fn given<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(value).map(|_| true)
}

impl CollectionGroupPayload {
    fn refuse(field: &str, message: &str) -> BantoError {
        BantoError::Validation {
            field_errors: vec![banto_core::FieldError {
                field: field.into(),
                message: message.into(),
            }],
        }
    }

    /// 作成の本文として確かめる。許可の省略は「許可する」。
    pub(crate) fn for_create(mut self) -> Result<Self, BantoError> {
        if self.old_writable {
            return Err(Self::refuse("defaultWritable", OLD_WRITABLE_KEY_MESSAGE));
        }
        self.writable.get_or_insert(true);
        Ok(self)
    }

    /// 更新の本文として確かめる。許可の欄があれば断る（省略すると今の値のまま）。
    pub(crate) fn for_update(self) -> Result<Self, BantoError> {
        if self.old_writable {
            return Err(Self::refuse("defaultWritable", OLD_WRITABLE_KEY_MESSAGE));
        }
        if self.writable.is_some() {
            return Err(Self::refuse("writable", WRITABLE_ON_UPDATE_MESSAGE));
        }
        Ok(self)
    }
}

impl From<CollectionGroupPayload> for CollectionGroupInput {
    fn from(payload: CollectionGroupPayload) -> Self {
        Self {
            name: payload.name,
            plc_connection_id: payload.plc_connection_id,
            period_ms: payload.period_ms,
            enabled: payload.enabled,
            // 更新では使われない（`CollectionGroupService::update_tx` は今の値を保つ）。
            writable: payload.writable.unwrap_or(true),
            // 外部 DB 連携 S2: `postgres` 接続配下のグループでは必須、
            // それ以外では指定不可（`banto_tags` 側の `validate_query_sql`
            // が両方向を強制する）。
            query_sql: payload.query_sql,
        }
    }
}

/// 未適用キューに積む作成・更新の本文（[`QUEUED_GROUP_FORM`]）。`id` は更新だけ。
pub(crate) fn queued_group_change(
    id: Option<i64>,
    input: &CollectionGroupPayload,
) -> serde_json::Value {
    let mut payload = json!({ "groupForm": QUEUED_GROUP_FORM, "input": input });
    if let Some(id) = id {
        payload["id"] = json!(id);
    }
    payload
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
    let input = input.for_create().map_err(ApiError)?;
    if let Some(status) = registry_change_should_queue(&state.controller, &state.local_admin) {
        return queue_pending_registry_change(
            &state,
            &headers,
            "collection_groups.create",
            queued_group_change(None, &input),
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
    let input = input.for_update().map_err(ApiError)?;
    if let Some(status) = registry_change_should_queue(&state.controller, &state.local_admin) {
        return queue_pending_registry_change(
            &state,
            &headers,
            "collection_groups.update",
            queued_group_change(Some(id), &input),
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

/// `GET /api/collection-groups/{id}/write-permission`: グループの書込みの許可と、切り替えると
/// 可否が変わるタグ・書込みに使える公開中の経路（docs/simple-tag-setup-design.md §4.2）。
pub(super) async fn write_permission_get(
    State(state): State<TagRegistryState>,
    Path(id): Path<i64>,
) -> Result<Json<GroupWritePermission>, ApiError> {
    Ok(Json(state.manager.group_write_permission(id).await?))
}

/// `PUT /api/collection-groups/{id}/write-permission`（本文 `{"writable": bool}`）。公開の設定と
/// 同じく、反映待ちを通さず、収集を止めず、ロックダウンの後も使える。
///
/// `x-banto-expected-write-permission` に GET の `confirmation` を必ず付ける（無ければ 428、
/// 違えば 409）。書けるタグが増える操作なので、確認を省けるようにはしない。
pub(super) async fn write_permission_put(
    State(state): State<TagRegistryState>,
    Path(id): Path<i64>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Json(request): Json<group_write::Request>,
) -> Result<Response, ApiError> {
    let route = ("PUT", "/api/collection-groups/{id}/write-permission");
    let change = Change::Permission(request);
    change_write_permission(state, id, actor, &headers, route, change).await
}

/// `POST /api/collection-groups/{id}/write-permission/clear-read-only`（本文
/// `{"tagIds": [...]}`）。GET の `readOnlyTags` の印を外す（docs/simple-tag-setup-design.md
/// §4.4）。確認のヘッダ・効き方・応答は [`write_permission_put`] と同じ。
pub(super) async fn clear_read_only_post(
    State(state): State<TagRegistryState>,
    Path(id): Path<i64>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Json(request): Json<group_write::ClearRequest>,
) -> Result<Response, ApiError> {
    let route = (
        "POST",
        "/api/collection-groups/{id}/write-permission/clear-read-only",
    );
    let change = Change::ClearReadOnly(request);
    change_write_permission(state, id, actor, &headers, route, change).await
}

async fn change_write_permission(
    state: TagRegistryState,
    id: i64,
    actor: AuditActor,
    headers: &HeaderMap,
    (method, path): (&str, &str),
    change: Change,
) -> Result<Response, ApiError> {
    require_editor(
        &state.auth,
        &state.audit,
        headers,
        "group_write_permission",
        method,
        path,
    )
    .await?;
    let Some(expected) = headers.get("x-banto-expected-write-permission") else {
        return Ok((
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({
                "error": "confirmation_required",
                "message": "書込みの許可を変える前に、今の内容を確認してください。",
            })),
        )
            .into_response());
    };
    // 読めない値はどの確認とも合わないので 409 になる。
    let expected = expected.to_str().unwrap_or_default().to_string();
    // 印を外すと、タグの行も変わる。
    let changed: &'static [&'static str] = match &change {
        Change::Permission(_) => &["collection_groups"],
        Change::ClearReadOnly(_) => &["collection_groups", "tags"],
    };
    let detached = state.manager.detached().clone();
    let Some(task) = detached.spawn(async move {
        let result = state
            .manager
            .change_group_write(id, change, &expected, &actor)
            .await;
        // 止めたままの失敗でも、書けるタグは変わっている。
        if !matches!(result, Ok((_, false)) | Err(SwitchError::Banto(_))) {
            state.controller.refresh_status();
            for resource in changed {
                let _ = state
                    .events
                    .send(banto_server::ServerEvent::ResourceChanged {
                        resource: (*resource).into(),
                    });
            }
        }
        if matches!(result, Err(SwitchError::NotApplied)) {
            super::record_as(
                &state.audit,
                Some(&actor),
                "rest",
                "update",
                "group_write_permission",
                Some(&id.to_string()),
                Some(json!({ "note": "確定できなかったため、このグループの書込みを止めた" })),
                "failed",
            )
            .await;
        }
        result
    }) else {
        return Ok(super::shutting_down_response());
    };
    let result = task.await.map_err(|err| {
        ApiError(BantoError::Other(format!(
            "グループの書込みの許可の更新タスク: {err}"
        )))
    })?;
    match result {
        Ok((permission, _)) => Ok(Json(permission).into_response()),
        Err(SwitchError::Banto(err)) => Err(ApiError(err)),
        Err(SwitchError::NotApplied) => Ok((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "write_permission_not_applied",
                "message": "書込みの許可を反映できませんでした。このグループへの書込みを止めています。\
                            今の内容を読み直して、もう一度許可を設定してください。",
            })),
        )
            .into_response()),
    }
}
