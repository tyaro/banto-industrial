//! 保留中の変更（pending changes）の閲覧・取り消し・再キュー・適用 API
//! （`/api/pending-changes*`）と、その適用実行（`execute_pending_apply`）。
//!
//! `rest.rs` から中身を変えずに移したもの（docs/hub/driver/banto-hub-driver-refactor-plan.md §8.1、
//! P0-1 の手順 5）。I1 CRUD の共通層（キューへの振り分け・秘匿処理）は `rest/crud.rs`
//! にあり、認証・ガード・監査の補助は親の `rest.rs` にある。どちらも `use super::{...}`
//! で使う。外から使われるパス（`crate::rest::X`）は親の re-export で保つ。

use super::{
    broadcast, commit_catalog_and_notify, default_payload_enabled, get, group_change_base, json,
    middleware, new_unwritable_heartbeats_message, newly_writable, post, preflight_api_error,
    preflight_transaction, record_as, record_write, redact_pending_change_for_response,
    registry_before, reject_delete_if_referenced_by_sink_group, remove_tag_from_all_sink_groups,
    require_session, require_session_role, storage_api_error, write_confirmation_conflict,
    ApiError, Arc, AsyncMutex, AuditActor, AuditLogService, AuthGate, AuthState, BantoError,
    BatchTagDeleteOutcome, BatchTagOutcome, BatchTagUpdateOutcome, CollectionController,
    CollectionGroupPayload, CollectionGroupService, CollectorManager, Deserialize, Extension,
    FieldError, IntoResponse, Json, OperationKind, Path, PendingChange, PendingChangesService,
    PlcConnectionPayload, PlcConnectionResponse, PlcConnectionService, Query, RegistryBefore,
    RegistryQueue, RegistrySnapshot, Response, Role, Router, Serialize, ServerEvent,
    SessionRoleGuard, State, StatusCode, TagBatchUpdatePayload, TagInput, TagPayload, TagService,
    TagUpdateError, LIVE_APPLY_RECOVERY_HINT, OLD_QUEUED_CHANGE_MESSAGE, QUEUED_GROUP_FORM,
    QUEUED_TAG_FORM,
};

#[derive(Clone)]
struct PendingChangesAdminState {
    pending_changes: PendingChangesService,
    plc_connections: PlcConnectionService,
    collection_groups: CollectionGroupService,
    tags: TagService,
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    events: broadcast::Sender<ServerEvent>,
    apply_lock: Arc<AsyncMutex<()>>,
    audit: AuditLogService,
}

impl PendingChangesAdminState {
    fn registry_queue(&self) -> RegistryQueue<'_> {
        RegistryQueue {
            manager: &self.manager,
            plc_connections: &self.plc_connections,
            collection_groups: &self.collection_groups,
            tags: &self.tags,
            pending_changes: &self.pending_changes,
        }
    }
}

#[derive(Debug, Deserialize)]
struct PendingChangesQuery {
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct PendingChangeWithInput<T> {
    input: T,
}

#[derive(Debug, Deserialize)]
struct PendingChangeWithId {
    id: i64,
}

/// R2b-1e・R2b-6b（docs/hub/banto-hub-connection-settings-design.md §5.3、
/// docs/hub/driver/banto-hub-driver-ui-design.md §5）: `plc_connections.create` / `.update` のキューの
/// ペイロードの `input`。REST の入力の形（[`PlcConnectionPayload`]、`settings` の形）に、
/// 積む時点で封印した秘密値（`sealedSecrets`: キー → `crate::secrets::sealed_password_json`
/// の形、`PlcConnectionPayload::queue_form`）が加わる。`sealedSecrets` は**キューの中だけ**の
/// 欄で、REST・MCP の入力の型（[`PlcConnectionPayload`]）は受けない（外から封印した値を
/// 差し込ませない）。
///
/// R2b-6b より前の平らな形（`host`・`port`・`password`・`sealedPassword` …）は読めない
/// （`deny_unknown_fields`）。適用は失敗し、起動時の後処理が捨てる（Q10、
/// `crate::upgrade::discard_old_connection_queue`）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QueuedPlcConnectionPayload {
    name: String,
    protocol: String,
    #[serde(default = "default_payload_enabled")]
    enabled: bool,
    #[serde(default)]
    simulation: bool,
    #[serde(default)]
    settings: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    sealed_secrets: std::collections::BTreeMap<String, serde_json::Value>,
}

/// 封印した秘密値（キー → 封印した値）。
type SealedSecrets = std::collections::BTreeMap<String, crate::secrets::SealedSecret>;

impl QueuedPlcConnectionPayload {
    /// 入力と封印した値に分ける。封印した値の形が違えばそのキーの項目エラー
    /// （値は載せない）。
    fn into_parts(self) -> Result<(PlcConnectionPayload, SealedSecrets), PendingApplyError> {
        let mut sealed = std::collections::BTreeMap::new();
        for (key, value) in self.sealed_secrets {
            let parsed = crate::secrets::parse_sealed_password(&value).map_err(|err| {
                PendingApplyError::Api(ApiError(BantoError::Validation {
                    field_errors: vec![FieldError {
                        field: key.clone(),
                        message: format!("未適用キューの封印した秘密値を読めません: {err}"),
                    }],
                }))
            })?;
            sealed.insert(key, parsed);
        }
        Ok((
            PlcConnectionPayload {
                name: self.name,
                protocol: self.protocol,
                enabled: self.enabled,
                simulation: self.simulation,
                settings: self.settings,
            },
            sealed,
        ))
    }
}

#[derive(Debug, Deserialize)]
struct PendingChangeWithIdAndInput<T> {
    id: i64,
    input: T,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingBatchTagsPayload {
    #[serde(default)]
    dry_run: bool,
    tags: Vec<TagPayload>,
}

/// T18-3b: [`PendingBatchTagsPayload`] の一括更新版 - `tags.batch_update`
/// 経由でキューされた pending change を [`execute_pending_apply`] が
/// デコードする際の形。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingBatchTagsUpdatePayload {
    #[serde(default)]
    dry_run: bool,
    tags: Vec<TagBatchUpdatePayload>,
}

/// T19 S2-c1: [`PendingBatchTagsPayload`]の一括削除版 - `tags.batch_delete`
/// 経由でキューされた pending change を [`execute_pending_apply`] が
/// デコードする際の形。一括削除に dry run は無いので、更新/作成版と違い
/// `dry_run` フィールドを持たない([`BatchTagsDeleteRequest`]と同型)。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingBatchTagsDeletePayload {
    ids: Vec<i64>,
}

enum PendingApplyError {
    Api(ApiError),
    /// #341（2026-09-14 オーナー回答）: 適用（DB への書き込み）は成功した
    /// が、その内容を catalog / 走行中の収集へ反映できなかった
    /// （[`commit_catalog_and_notify`] の `Err`）。`Api`/`Conflict` と違い
    /// **pending change は `applied` へ遷移させる**（レジストリ行は既に
    /// コミット済みで、`failed` にして再適用させると二重適用になる） -
    /// [`pending_changes_apply`] がこの1件だけ特別扱いしている。
    LiveApplyFailed(String),
    /// TAG-P0-3 follow-up（2026-08-12）: この pending change の
    /// `base_fingerprint` が、適用直前に再取得した対象リソースの現在値と
    /// 一致しない（＝ enqueue 後に別経路で変更または削除された）場合の
    /// エラー。`compute_pending_base_fingerprint` の doc comment 参照。
    /// グローバルな `configured_revision` 比較ではなく per-resource 比較に
    /// しているのは、複数件の pending change を連続適用すると
    /// `commit_catalog_and_notify` が毎回グローバル revision を進めるため。
    Conflict {
        resource: &'static str,
    },
    /// 積んだときの確認の値（`expectedWritePermission`）が、適用の時の構成と合わない
    /// （docs/simple-tag-setup-design.md §4.5）。何も適用しない。
    Unconfirmed,
    /// 前の版の形のグループ・タグの変更（[`QUEUED_GROUP_FORM`]・[`QUEUED_TAG_FORM`]）。
    /// 何も適用しない。
    OldForm,
}

const UNCONFIRMED_MESSAGE: &str = "この変更で書けるようになるタグか、公開の設定が、未適用キュー登録後に変わりました。この提案を破棄し、最新の内容を確認してから再作成してください。";

impl From<ApiError> for PendingApplyError {
    fn from(value: ApiError) -> Self {
        Self::Api(value)
    }
}

impl From<BantoError> for PendingApplyError {
    fn from(value: BantoError) -> Self {
        Self::Api(ApiError(value))
    }
}

/// `resource`（テーブル名）を日本語の表示名に寄せてから conflict
/// メッセージを組み立てる。`reason()`（`failure_reason` 用）と
/// `IntoResponse`（HTTP レスポンス body 用）の両方から呼ぶことで、
/// メッセージ文言の重複定義を避ける。
fn pending_apply_conflict_message(resource: &str) -> String {
    let display_name = match resource {
        "plc_connections" => "PLC接続",
        "collection_groups" => "収集グループ",
        other => other,
    };
    format!(
        "適用対象の{display_name}が未適用キュー登録後に変更されています。この提案を破棄して再作成してください。"
    )
}

/// `BantoError` の `Display`（`thiserror` の `#[error(...)]`）は種別ごとの
/// 定型文だけで、`Validation` は常に `"validation failed"` としか出ない。
/// フィールド単位の理由（`field_errors`）が丸ごと落ちる。pending change の
/// 失敗理由としてはこれでは「何が」失敗したのか分からない（実機で再現した
/// 不具合の修正2、2026-08-31 オーナー報告: 収集稼働中に同じ名前で収集
/// グループを3回作成し、3回とも適用時に `pending change の適用に失敗
/// しました: validation failed` としか出ず、名前が重複していることに
/// 気づけなかった）。`Validation` のときだけ `field_errors` を
/// `"{field}: {message}"` の形へ展開する（該当する UI 入力欄の項目名と揃う。
/// `ConnectionDrawer.svelte`/`CollectionGroupDrawer.svelte` の
/// `applyFieldErrors` が読む `field`/`message` と同じペア）。それ以外の
/// 種別は従来どおり `Display` に委ねる。
fn banto_error_detail(err: &BantoError) -> String {
    match err {
        BantoError::Validation { field_errors } if !field_errors.is_empty() => field_errors
            .iter()
            .map(|fe| format!("{}: {}", fe.field, fe.message))
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

impl PendingApplyError {
    fn reason(&self) -> String {
        match self {
            Self::Api(err) => format!(
                "pending change の適用に失敗しました: {}",
                banto_error_detail(&err.0)
            ),
            Self::LiveApplyFailed(message) => {
                format!(
                    "変更は保存しましたが、実行構成への反映に失敗しました: {message}{LIVE_APPLY_RECOVERY_HINT}"
                )
            }
            Self::Conflict { resource } => pending_apply_conflict_message(resource),
            Self::Unconfirmed => UNCONFIRMED_MESSAGE.to_string(),
            Self::OldForm => OLD_QUEUED_CHANGE_MESSAGE.to_string(),
        }
    }
}

impl IntoResponse for PendingApplyError {
    fn into_response(self) -> Response {
        match self {
            Self::Api(err) => err.into_response(),
            Self::LiveApplyFailed(message) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "live_reconfigure_failed",
                    "message": format!(
                        "変更は保存しましたが、実行構成への反映に失敗しました: {message}{LIVE_APPLY_RECOVERY_HINT}"
                    ),
                })),
            )
                .into_response(),
            Self::Conflict { resource } => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "pending_apply_conflict",
                    "resource": resource,
                    "message": pending_apply_conflict_message(resource),
                })),
            )
                .into_response(),
            Self::Unconfirmed => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "pending_apply_unconfirmed",
                    "message": UNCONFIRMED_MESSAGE,
                })),
            )
                .into_response(),
            Self::OldForm => (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "pending_apply_old_form",
                    "message": OLD_QUEUED_CHANGE_MESSAGE,
                })),
            )
                .into_response(),
        }
    }
}

fn decode_pending_payload<T: serde::de::DeserializeOwned>(
    source: &str,
    payload: &serde_json::Value,
) -> Result<T, PendingApplyError> {
    serde_json::from_value(payload.clone()).map_err(|err| {
        PendingApplyError::Api(preflight_api_error(format!(
            "pending payload の形式が不正です(source={source}): {err}"
        )))
    })
}

/// Re-fetch `id` via `getter`'s result and compare its re-serialized form
/// against `expected` (the fingerprint captured when the pending change was
/// queued — see `compute_pending_base_fingerprint`). `Ok(())` if unchanged,
/// `Err(PendingApplyError::Conflict)` if the row changed OR is now gone
/// (`Err` from the getter — e.g. `NotFound` — also counts as staleness: the
/// row this pending change targets no longer exists in the state it was
/// queued against).
async fn check_fingerprint_unchanged<T: Serialize>(
    current: Result<T, BantoError>,
    expected: &str,
    resource: &'static str,
) -> Result<(), PendingApplyError> {
    let unchanged = match current {
        Ok(row) => serde_json::to_string(&row)
            .map(|s| s == expected)
            .unwrap_or(false),
        Err(_) => false,
    };
    if unchanged {
        Ok(())
    } else {
        Err(PendingApplyError::Conflict { resource })
    }
}

/// 収集グループの版の [`check_fingerprint_unchanged`]。文字列でなく JSON の値で比べ、書込みの
/// 許可は除く: 前の版で積んだ削除の fingerprint は、許可（`defaultWritable`）を含む行の JSON。
fn check_group_unchanged(
    current: Result<banto_tags::CollectionGroup, BantoError>,
    expected: &str,
) -> Result<(), PendingApplyError> {
    let unchanged = match (current, serde_json::from_str::<serde_json::Value>(expected)) {
        (Ok(row), Ok(mut expected)) => {
            if let Some(fields) = expected.as_object_mut() {
                fields.remove("writable");
                fields.remove("defaultWritable");
            }
            group_change_base(&row) == expected
        }
        _ => false,
    };
    if unchanged {
        Ok(())
    } else {
        Err(PendingApplyError::Conflict {
            resource: "collection_groups",
        })
    }
}

/// 読み解いた 1 件の変更。
enum QueuedChange {
    ConnectionCreate {
        input: Box<PlcConnectionPayload>,
        sealed: SealedSecrets,
    },
    ConnectionUpdate {
        id: i64,
        input: Box<PlcConnectionPayload>,
        sealed: SealedSecrets,
    },
    ConnectionDelete {
        id: i64,
    },
    GroupCreate {
        input: Box<CollectionGroupPayload>,
    },
    GroupUpdate {
        id: i64,
        input: Box<CollectionGroupPayload>,
    },
    GroupDelete {
        id: i64,
    },
    TagCreate {
        input: Box<TagPayload>,
    },
    TagUpdate {
        id: i64,
        input: Box<TagPayload>,
    },
    TagDelete {
        id: i64,
    },
    TagBatchCreate {
        tags: Vec<TagPayload>,
    },
    TagBatchUpdate {
        tags: Vec<TagBatchUpdatePayload>,
    },
    TagBatchDelete {
        ids: Vec<i64>,
    },
}

fn decode_queued_change(
    source: &str,
    payload: &serde_json::Value,
) -> Result<QueuedChange, PendingApplyError> {
    Ok(match source {
        "plc_connections.create" => {
            let body: PendingChangeWithInput<QueuedPlcConnectionPayload> =
                decode_pending_payload(source, payload)?;
            let (input, sealed) = body.input.into_parts()?;
            QueuedChange::ConnectionCreate {
                input: Box::new(input),
                sealed,
            }
        }
        "plc_connections.update" => {
            let body: PendingChangeWithIdAndInput<QueuedPlcConnectionPayload> =
                decode_pending_payload(source, payload)?;
            let (input, sealed) = body.input.into_parts()?;
            QueuedChange::ConnectionUpdate {
                id: body.id,
                input: Box::new(input),
                sealed,
            }
        }
        "plc_connections.delete" => {
            let body: PendingChangeWithId = decode_pending_payload(source, payload)?;
            QueuedChange::ConnectionDelete { id: body.id }
        }
        "collection_groups.create" | "collection_groups.update"
            if payload.get("groupForm") != Some(&json!(QUEUED_GROUP_FORM)) =>
        {
            return Err(PendingApplyError::OldForm);
        }
        "tags.create" | "tags.update" | "tags.batch_create" | "tags.batch_update"
            if payload.get("tagForm") != Some(&json!(QUEUED_TAG_FORM)) =>
        {
            return Err(PendingApplyError::OldForm);
        }
        "collection_groups.create" => {
            let body: PendingChangeWithInput<Box<CollectionGroupPayload>> =
                decode_pending_payload(source, payload)?;
            QueuedChange::GroupCreate { input: body.input }
        }
        "collection_groups.update" => {
            let body: PendingChangeWithIdAndInput<Box<CollectionGroupPayload>> =
                decode_pending_payload(source, payload)?;
            QueuedChange::GroupUpdate {
                id: body.id,
                input: body.input,
            }
        }
        "collection_groups.delete" => {
            let body: PendingChangeWithId = decode_pending_payload(source, payload)?;
            QueuedChange::GroupDelete { id: body.id }
        }
        "tags.create" => {
            let body: PendingChangeWithInput<Box<TagPayload>> =
                decode_pending_payload(source, payload)?;
            QueuedChange::TagCreate { input: body.input }
        }
        "tags.update" => {
            let body: PendingChangeWithIdAndInput<Box<TagPayload>> =
                decode_pending_payload(source, payload)?;
            QueuedChange::TagUpdate {
                id: body.id,
                input: body.input,
            }
        }
        "tags.delete" => {
            let body: PendingChangeWithId = decode_pending_payload(source, payload)?;
            QueuedChange::TagDelete { id: body.id }
        }
        "tags.batch_create" => {
            let body: PendingBatchTagsPayload = decode_pending_payload(source, payload)?;
            if body.dry_run {
                return Err(PendingApplyError::Api(preflight_api_error(
                    "pending の tags.batch_create は dryRun=false のみ対応です".to_string(),
                )));
            }
            QueuedChange::TagBatchCreate { tags: body.tags }
        }
        "tags.batch_update" => {
            let body: PendingBatchTagsUpdatePayload = decode_pending_payload(source, payload)?;
            if body.dry_run {
                return Err(PendingApplyError::Api(preflight_api_error(
                    "pending の tags.batch_update は dryRun=false のみ対応です".to_string(),
                )));
            }
            QueuedChange::TagBatchUpdate { tags: body.tags }
        }
        "tags.batch_delete" => {
            let body: PendingBatchTagsDeletePayload = decode_pending_payload(source, payload)?;
            QueuedChange::TagBatchDelete { ids: body.ids }
        }
        other => {
            return Err(PendingApplyError::Api(preflight_api_error(format!(
                "未対応の pending source です: {other}"
            ))));
        }
    })
}

/// 積んだときの元の行（`compute_pending_base_fingerprint`）から変わっていないこと。
///
/// Plain pool reads (not part of the apply transaction) — same source as
/// `compute_pending_base_fingerprint` used at enqueue time. The `apply_lock` mutex in
/// `PendingChangesAdminState` already serializes concurrent apply calls against each
/// other, which is the concurrency case this guard closes (edits made *before* Apply was
/// clicked, not sub-request races during Apply itself).
///
/// S1: connections compare the same redacted DTO `compute_pending_base_fingerprint` used
/// (its own comment there) - never the raw `PlcConnection` (which would serialize the
/// plaintext password).
async fn check_base_unchanged(
    state: &PendingChangesAdminState,
    change: &QueuedChange,
    expected: &str,
) -> Result<(), PendingApplyError> {
    match change {
        QueuedChange::ConnectionUpdate { id, .. } | QueuedChange::ConnectionDelete { id } => {
            check_fingerprint_unchanged(
                state
                    .plc_connections
                    .get(*id)
                    .await
                    .map(PlcConnectionResponse::from),
                expected,
                "plc_connections",
            )
            .await
        }
        QueuedChange::GroupUpdate { id, .. } | QueuedChange::GroupDelete { id } => {
            check_group_unchanged(state.collection_groups.get(*id).await, expected)
        }
        _ => Ok(()),
    }
}

/// 読み解いた変更を、渡された transaction の中で当てる。適用（[`execute_pending_apply`]）と
/// 積む前の検査（[`check_before_queue`]）の両方が使う。元の行の照合・commit・反映は呼び手が
/// 行う。返すのは変えたリソース名。
async fn apply_queued_change(
    services: &RegistryQueue<'_>,
    tx: &mut sqlx::SqliteConnection,
    change: QueuedChange,
) -> Result<&'static str, PendingApplyError> {
    Ok(match change {
        QueuedChange::ConnectionCreate { input, sealed } => {
            let secret_keys = services.plc_connections.secret_keys(&input.protocol);
            // R2b-1e: the password sealed at enqueue time is passed on sealed (never
            // opened back to plaintext here); an old row's plaintext is sealed now.
            services
                .plc_connections
                .create_settings_tx(
                    &mut *tx,
                    input
                        .into_input_with_sealed(&secret_keys, sealed)
                        .map_err(ApiError)
                        .map_err(PendingApplyError::Api)?,
                )
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "plc_connections"
        }
        QueuedChange::ConnectionUpdate { id, input, sealed } => {
            let secret_keys = services.plc_connections.secret_keys(&input.protocol);
            services
                .plc_connections
                .update_settings_tx(
                    &mut *tx,
                    id,
                    input
                        .into_input_with_sealed(&secret_keys, sealed)
                        .map_err(ApiError)
                        .map_err(PendingApplyError::Api)?,
                )
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "plc_connections"
        }
        QueuedChange::ConnectionDelete { id } => {
            // 外部 DB 連携 S4: `plc_connections_delete`（即時削除の REST
            // ハンドラ）と同じ理由 - `cascade_delete_tx`の前に sink group
            // からの参照を拒否する。
            reject_delete_if_referenced_by_sink_group(&mut *tx, id)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            // T19 S2-b（UX-38）: `plc_connections_delete`（即時削除の REST
            // ハンドラ）と同じく `cascade_delete_tx` を使う - 収集稼働中に
            // キューされ、後で（停止後に）適用される削除も同じ「子ごと削除」
            // 仕様に揃える。
            services
                .plc_connections
                .cascade_delete_tx(&mut *tx, id)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "plc_connections"
        }
        QueuedChange::GroupCreate { input } => {
            services
                .collection_groups
                .create_tx(&mut *tx, (*input).into())
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "collection_groups"
        }
        QueuedChange::GroupUpdate { id, input } => {
            services
                .collection_groups
                .update_tx(&mut *tx, id, (*input).into())
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "collection_groups"
        }
        QueuedChange::GroupDelete { id } => {
            // T19 S2-b（UX-38）: `plc_connections.delete`分岐と同じ理由で
            // `cascade_delete_tx` を使う。
            services
                .collection_groups
                .cascade_delete_tx(&mut *tx, id)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "collection_groups"
        }
        QueuedChange::TagCreate { input } => {
            services
                .tags
                .create_tx(&mut *tx, (*input).into())
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "tags"
        }
        QueuedChange::TagUpdate { id, input } => {
            services
                .tags
                .update_tx(&mut *tx, id, (*input).into())
                .await
                .map_err(|err| match err {
                    TagUpdateError::Banto(error) => PendingApplyError::Api(ApiError(error)),
                    TagUpdateError::RevisionConflict(_) => PendingApplyError::Api(ApiError(
                        BantoError::Validation {
                            field_errors: vec![FieldError {
                                field: "expectedRevision".to_string(),
                                message: "他のクライアントがこのタグを更新済みです。再読込してから再試行してください。"
                                    .to_string(),
                            }],
                        },
                    )),
                })?;
            "tags"
        }
        QueuedChange::TagDelete { id } => {
            services
                .tags
                .delete_tx(&mut *tx, id)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            // 外部 DB 連携 S4: `tags_delete`（即時削除の REST ハンドラ）と
            // 同じ理由でメンバーシップ行を能動的に消す。
            remove_tag_from_all_sink_groups(&mut *tx, id)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            "tags"
        }
        QueuedChange::TagBatchCreate { tags } => {
            let inputs: Vec<TagInput> = tags.into_iter().map(Into::into).collect();
            let outcome = services
                .tags
                .create_batch_tx(&mut *tx, &inputs)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            if let BatchTagOutcome::Invalid(errors) = outcome {
                let field_errors = errors
                    .into_iter()
                    .flat_map(|row| {
                        row.field_errors.into_iter().map(move |field| FieldError {
                            field: format!("tags[{}].{}", row.index, field.field),
                            message: field.message,
                        })
                    })
                    .collect();
                return Err(PendingApplyError::Api(ApiError(BantoError::Validation {
                    field_errors,
                })));
            }
            "tags"
        }
        QueuedChange::TagBatchUpdate { tags } => {
            let updates: Vec<(i64, TagInput)> = tags.into_iter().map(Into::into).collect();
            let outcome = services
                .tags
                .update_batch_tx(&mut *tx, &updates)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            if let BatchTagUpdateOutcome::Invalid(errors) = outcome {
                let field_errors = errors
                    .into_iter()
                    .flat_map(|row| {
                        row.field_errors.into_iter().map(move |field| FieldError {
                            field: format!("tags[{}].{}", row.index, field.field),
                            message: field.message,
                        })
                    })
                    .collect();
                return Err(PendingApplyError::Api(ApiError(BantoError::Validation {
                    field_errors,
                })));
            }
            "tags"
        }
        QueuedChange::TagBatchDelete { ids } => {
            // T19 S2-c1 (UX-37): tags.batch_update 分岐と同じ形 - 稼働中に
            // キューされ、後で（停止後に）適用される一括削除も、即時削除
            // （`tags_batch_delete`）と全く同じ `delete_batch_tx` を使う。
            // ここを他の delete 系分岐（`tags.delete`/`plc_connections.delete`/
            // `collection_groups.delete`）と揃えないと、「即時削除はできる
            // のに、稼働中に積んだ保留削除だけ適用時に失敗する」という
            // 非対称バグになる（S2-b で実際に踏みかけた罠 - 実装指示参照）。
            let outcome = services
                .tags
                .delete_batch_tx(&mut *tx, &ids)
                .await
                .map_err(ApiError)
                .map_err(PendingApplyError::Api)?;
            if let BatchTagDeleteOutcome::Invalid(errors) = outcome {
                // `tags.batch_update` 分岐（直上）と違い `.{field.field}` を
                // 付けない: あちらの pending payload は `{ "tags": [ {
                // "id":…, "name":… } ] }` というオブジェクトの配列なので
                // `tags[i].<field>` が実在する JSON パスになるが、こちらの
                // payload は `{ "ids": [1, 2, 3] }` というスカラの配列なの
                // で、`ids[i]` 自体が対象を指し、その下に `.id` は存在しな
                // い。実際 `delete_batch_tx` が返す行エラーの `field` は
                // 構造上つねに `"id"`（重複・不存在の2種のみ）なので、
                // `.{field.field}` を付けても情報は増えず実在しないパスに
                // なるだけ。
                let field_errors = errors
                    .into_iter()
                    .flat_map(|row| {
                        row.field_errors.into_iter().map(move |field| FieldError {
                            field: format!("ids[{}]", row.index),
                            message: field.message,
                        })
                    })
                    .collect();
                return Err(PendingApplyError::Api(ApiError(BantoError::Validation {
                    field_errors,
                })));
            }
            // 外部 DB 連携 S4: 即時削除（`tags_batch_delete`）と同じ理由。
            for id in &ids {
                remove_tag_from_all_sink_groups(&mut *tx, *id)
                    .await
                    .map_err(ApiError)
                    .map_err(PendingApplyError::Api)?;
            }
            "tags"
        }
    })
}

/// 積む変更に確認の値（`expectedWritePermission`）があれば、当てた後の構成と合うか。無い変更
/// （確認の値を送らない利用者・MCP・前の版が積んだもの）は見ない。
async fn still_confirmed(
    tx: &mut sqlx::SqliteConnection,
    before: &RegistryBefore,
    after: &RegistrySnapshot,
    payload: &serde_json::Value,
) -> Result<bool, ApiError> {
    let Some(expected) = payload.get("expectedWritePermission") else {
        return Ok(true);
    };
    let now = newly_writable(tx, before, after).await?;
    Ok(expected.as_str() == Some(now.confirmation.as_str()))
}

/// 積む前の検査で断る理由。
enum QueueRefusal {
    /// 書けない生存信号が新しく生まれる。中身は理由の文。
    Heartbeat(String),
    /// 確認の値が今の構成と合わない。
    Unconfirmed,
}

/// 積む前の検査（docs/simple-tag-setup-design.md §4.5）: 書けない生存信号が新しく生まれる変更と、
/// 確認の値（[`still_confirmed`]）が合わない変更は、積まずに断る。
/// **保存済みの設定**に仮に当てて確かめ、どの戻り方でも rollback する。適用の時には
/// [`execute_pending_apply`] がもう一度確かめる（積んだ後に設定が変わりうる）。
///
/// ほかの理由（名前の重複・版の食い違い・項目の誤りなど）で当てられない変更は断らない: 先に
/// 積んだ変更（同じ名前のタグの削除など）を適用すれば通るものがあり、適用の時に理由が出る。
/// DB の読み書きそのものの失敗は返す。
pub(super) async fn check_before_queue(
    services: &RegistryQueue<'_>,
    source: &str,
    payload: &serde_json::Value,
) -> Result<(), ApiError> {
    // 削除（`*.delete`・`tags.batch_delete`）で新しく書けなくなるタグは無い。
    if source.ends_with("delete") {
        return Ok(());
    }
    let mut tx = services
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_api_error)?;
    let refused = refusal_if_applied(services, &mut tx, source, payload).await;
    let rolled_back = tx.rollback().await;
    let refused = refused?;
    // 戻せなかったら、断る理由があっても DB の失敗として返す。
    rolled_back.map_err(storage_api_error)?;
    let mut message = match refused {
        None => return Ok(()),
        Some(QueueRefusal::Unconfirmed) => return Err(write_confirmation_conflict()),
        Some(QueueRefusal::Heartbeat(message)) => message,
    };
    // 先に積んだ変更は検査に含めないので、それを適用すれば通ることがある。
    if services.pending_changes.has_pending().await? {
        message.push_str("反映待ちの変更が関わる場合は、先に適用してください。");
    }
    Err(preflight_api_error(message))
}

/// [`check_before_queue`] の transaction の中身。断る理由を返す。
async fn refusal_if_applied(
    services: &RegistryQueue<'_>,
    tx: &mut sqlx::SqliteConnection,
    source: &str,
    payload: &serde_json::Value,
) -> Result<Option<QueueRefusal>, ApiError> {
    let storage = |err: banto_collect::CollectError| ApiError(BantoError::Storage(err.to_string()));
    let before = RegistryBefore(
        RegistrySnapshot::load_connection(tx)
            .await
            .map_err(storage)?,
        services.manager.registry().clone(),
    );
    let applied = match decode_queued_change(source, payload) {
        Ok(change) => apply_queued_change(services, tx, change).await,
        Err(err) => Err(err),
    };
    match applied {
        Ok(_) => {}
        Err(PendingApplyError::Api(ApiError(err @ BantoError::Storage(_)))) => {
            return Err(ApiError(err));
        }
        Err(_) => return Ok(None),
    }
    let after = RegistrySnapshot::load_connection(tx)
        .await
        .map_err(storage)?;
    if let Some(message) = new_unwritable_heartbeats_message(&before, &after) {
        return Ok(Some(QueueRefusal::Heartbeat(message)));
    }
    let confirmed = still_confirmed(tx, &before, &after, payload).await?;
    Ok((!confirmed).then_some(QueueRefusal::Unconfirmed))
}

/// #341（2026-09-14 オーナー回答「明示適用も無停止」）: かつてここには
/// `CollectionState::Stopped` 要求（収集中は 409 `collection_edit_locked`）が
/// あったが撤去した。ロックダウン済みで求められるワンクッションは
/// 「pending queue + 人による明示適用」そのものであり、適用のために収集を
/// 止める技術的な理由は T7（`Collector::apply_config` による接続単位の
/// 部分再構成、二重接続窓の解消）以降もう無い - 反映は他の全 mutation と
/// 同じく [`commit_catalog_and_notify`] に任せる（走行中なら
/// [`CollectionController::commit_catalog_and_apply_live`] が無停止で
/// 実行構成まで更新する）。per-resource フィンガープリントガード・
/// キャンセル・requeue の導線はそのまま維持している。
async fn execute_pending_apply(
    state: &PendingChangesAdminState,
    pending: &PendingChange,
) -> Result<(), PendingApplyError> {
    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5 / sink/service.rs の doc）。
    let mut tx = state
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_api_error)
        .map_err(PendingApplyError::Api)?;
    // #635: 書き込みの前の registry。書き込みで新しく生まれた外部名の重なりだけを断る。
    let registry_before = match registry_before(&mut tx, state.manager.registry()).await {
        Ok(before) => before,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(PendingApplyError::Api(err));
        }
    };

    let change = decode_queued_change(&pending.source, &pending.payload)?;
    if let Some(expected) = &pending.base_fingerprint {
        check_base_unchanged(state, &change, expected).await?;
    }
    let resource = apply_queued_change(&state.registry_queue(), &mut tx, change).await?;

    // #341 レビュー対応: この snapshot は**保存前検証（preflight）専用**。
    // catalog へ反映するのは `CollectionController::commit_catalog_and_apply_live`
    // が transition ロックの下で読み直す最新の snapshot（同 fn の doc
    // comment「古い snapshot の窓」節）。
    let preflighted = match preflight_transaction(&mut tx, &registry_before).await {
        Ok(snapshot) => snapshot,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(PendingApplyError::Api(err));
        }
    };
    // 積んだ後に、書けるようになるタグ・公開の設定が変わりうる。
    let refused =
        match still_confirmed(&mut tx, &registry_before, &preflighted, &pending.payload).await {
            Ok(true) => None,
            Ok(false) => Some(PendingApplyError::Unconfirmed),
            Err(err) => Some(PendingApplyError::Api(err)),
        };
    if let Some(err) = refused {
        let _ = tx.rollback().await;
        return Err(err);
    }

    if let Err(err) = tx.commit().await {
        return Err(PendingApplyError::Api(storage_api_error(err)));
    }

    commit_catalog_and_notify(&state.controller, &state.events, resource)
        .await
        .map_err(PendingApplyError::LiveApplyFailed)?;

    Ok(())
}

async fn pending_changes_list(
    State(state): State<PendingChangesAdminState>,
    Query(query): Query<PendingChangesQuery>,
) -> Result<Json<Vec<PendingChange>>, ApiError> {
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    Ok(Json(
        state
            .pending_changes
            .list(limit)
            .await?
            .into_iter()
            .map(redact_pending_change_for_response)
            .collect(),
    ))
}

async fn pending_changes_get(
    State(state): State<PendingChangesAdminState>,
    Path(id): Path<i64>,
) -> Result<Json<PendingChange>, ApiError> {
    Ok(Json(redact_pending_change_for_response(
        state.pending_changes.get(id).await?,
    )))
}

async fn pending_changes_cancel(
    State(state): State<PendingChangesAdminState>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
) -> Result<Json<PendingChange>, ApiError> {
    let pending = state.pending_changes.cancel_pending(id).await?;
    record_write(
        &state.audit,
        &actor,
        "cancel",
        "pending_changes",
        Some(&id.to_string()),
        None,
    )
    .await;
    Ok(Json(redact_pending_change_for_response(pending)))
}

async fn pending_changes_requeue(
    State(state): State<PendingChangesAdminState>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
) -> Result<Json<PendingChange>, ApiError> {
    let pending = state.pending_changes.requeue_pending(id).await?;
    record_write(
        &state.audit,
        &actor,
        "requeue",
        "pending_changes",
        Some(&id.to_string()),
        None,
    )
    .await;
    Ok(Json(redact_pending_change_for_response(pending)))
}

async fn pending_changes_apply(
    State(state): State<PendingChangesAdminState>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
) -> Response {
    let _guard = state.apply_lock.lock().await;
    let applying = match state.pending_changes.start_applying(id).await {
        Ok(applying) => applying,
        Err(err) => return ApiError(err).into_response(),
    };

    if let Err(err) = execute_pending_apply(&state, &applying).await {
        let failure_reason = err.reason();
        // #341: 実行構成への反映だけが失敗した場合、レジストリ行は既に
        // コミット済みなので `failed`（= requeue して再適用しうる）へは
        // 落とさず `applied` にする - 二重適用を作らないため。反映失敗
        // 自体は 500 で伝え、詳細は `/api/v1/status` の
        // `last_config_error` にも残る。
        if let PendingApplyError::LiveApplyFailed(message) = &err {
            let applied = match state.pending_changes.mark_applied(id).await {
                Ok(applied) => Some(redact_pending_change_for_response(applied)),
                Err(mark_err) => {
                    eprintln!(
                        "banto-hub: pending_change={id} の applied 遷移に失敗しました: {mark_err}"
                    );
                    None
                }
            };
            // #341 レビュー対応（2026-09-14）: 成功時の `record_write`
            // （`result: "ok"`）と対になる失敗の監査行。DB へは適用済み
            // （行は `applied`）で実行構成への反映だけが失敗した、という
            // 事実がここだけからしか追えないため、必ず残す
            // （#340 の `record_write_control_failure` と同じ型）。
            record_as(
                &state.audit,
                Some(&actor),
                "rest",
                "apply",
                "pending_changes",
                Some(&id.to_string()),
                Some(json!({
                    "source": applying.source,
                    "failureReason": failure_reason,
                    "note": "DB への適用は成功したが、実行構成への反映に失敗した",
                })),
                "failed",
            )
            .await;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "live_reconfigure_failed",
                    "message": format!(
                        "変更は保存しましたが、実行構成への反映に失敗しました: {message}{LIVE_APPLY_RECOVERY_HINT}"
                    ),
                    "failureReason": failure_reason,
                    "pending": applied,
                })),
            )
                .into_response();
        }
        if let Err(mark_err) = state.pending_changes.mark_failed(id, &failure_reason).await {
            eprintln!("banto-hub: pending_change={id} の failed 遷移に失敗しました: {mark_err}");
        }

        return match err {
            PendingApplyError::Api(err) => err.into_response(),
            // TAG-P0-3 follow-up（2026-08-12）: `IntoResponse` 実装がそのまま
            // 409 + conflict body を返す。`failure_reason` は既に
            // `mark_failed` で DB へ記録済みなので、`GET
            // /api/pending-changes/{id}` から後追いで確認できる。
            err @ (PendingApplyError::Conflict { .. }
            | PendingApplyError::Unconfirmed
            | PendingApplyError::OldForm) => err.into_response(),
            // #341: 上の分岐で早期 return 済み。
            PendingApplyError::LiveApplyFailed(_) => unreachable!(),
        };
    }

    let applied = match state.pending_changes.mark_applied(id).await {
        Ok(applied) => applied,
        Err(err) => return ApiError(err).into_response(),
    };
    record_write(
        &state.audit,
        &actor,
        "apply",
        "pending_changes",
        Some(&id.to_string()),
        Some(json!({ "source": applying.source })),
    )
    .await;
    Json(redact_pending_change_for_response(applied)).into_response()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pending_changes_router(
    pending_changes: PendingChangesService,
    plc_connections: PlcConnectionService,
    collection_groups: CollectionGroupService,
    tags: TagService,
    audit: AuditLogService,
    auth: AuthState,
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    events: broadcast::Sender<ServerEvent>,
) -> Router {
    let state = PendingChangesAdminState {
        pending_changes,
        plc_connections,
        collection_groups,
        tags,
        manager,
        controller,
        events,
        apply_lock: Arc::new(AsyncMutex::new(())),
        audit: audit.clone(),
    };
    Router::new()
        .route("/api/pending-changes", get(pending_changes_list))
        .route("/api/pending-changes/{id}", get(pending_changes_get))
        .route(
            "/api/pending-changes/{id}/apply",
            post(pending_changes_apply),
        )
        .route(
            "/api/pending-changes/{id}/cancel",
            post(pending_changes_cancel),
        )
        .route(
            "/api/pending-changes/{id}/requeue",
            post(pending_changes_requeue),
        )
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "pending_changes",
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
