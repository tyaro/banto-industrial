//! 構成パッケージの書き出しが読む口（docs/simple-tag-setup-design.md §4.4）と、接続・グループ・
//! タグをまとめて取り込む口（§4.5。下の「取り込み」の節）。
//!
//! パッケージはタグの「以前の設定で読み取り専用」の印を運べない。設定と印の確認が別の時点だと、
//! 間に削除・移動されたタグが印なしで書き出されるので、1 つの読取り transaction で読む。
use super::plc_connections::responses_from_rows;
use super::{
    commit_catalog_and_notify, expected_write_permission, newly_writable, preflight_transaction,
    registry_before, require_editor, shutting_down_response, storage_api_error,
    write_confirmation_conflict, ApiError, AuditActor, CollectionGroupPayload, CollectionState,
    HeaderMap, IntoResponse, Json, PlcConnectionPayload, PlcConnectionResponse,
    RegistryMutationError, RegistryMutationResult, Response, State, StatusCode, TagPayload,
    TagRegistryState,
};
use crate::audit::{record_on_sqlite, AuditEntry};
use crate::controller::StoppedHold;
use crate::hub::group_write::NewlyWritable;
use crate::write_permission::{
    blocked_read_only_tags, tag_responses, BlockedReadOnlyTag, TagResponse,
};
use axum::Extension;
use banto_collect::RegistrySnapshot;
use banto_core::{BantoError, FieldError};
use banto_tags::{
    BatchTagOutcome, BatchTagUpdateOutcome, CollectionGroup, CollectionGroupInput, TagInput,
    PUSH_PROTOCOL, VIRTUAL_PROTOCOL,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::SqliteConnection;
use std::collections::{BTreeMap, HashMap};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConfigPackageRegistry {
    /// 3 つとも、一覧の口（`GET /api/plc-connections` など）と同じ形・同じ順。
    plc_connections: Vec<PlcConnectionResponse>,
    collection_groups: Vec<CollectionGroup>,
    tags: Vec<TagResponse>,
    /// 1 件でもあれば、画面は書き出さない。
    blocked_read_only_tags: Vec<BlockedReadOnlyTag>,
}

/// `GET /api/config-package/registry`。権限は一覧の口と同じ（ログイン中なら読める）。
pub(super) async fn config_package_registry(
    State(state): State<TagRegistryState>,
) -> Result<Json<ConfigPackageRegistry>, ApiError> {
    let snapshot = RegistrySnapshot::load(&state.manager.pool())
        .await
        .map_err(|err| BantoError::Storage(err.to_string()))?;
    // 印の判断は保存値。応答のタグを実効値にする前に求める。
    let blocked_read_only_tags = blocked_read_only_tags(state.manager.registry(), &snapshot);
    let tags = tag_responses(
        state.manager.registry(),
        &snapshot.connections,
        &snapshot.groups,
        snapshot.tags,
    );
    Ok(Json(ConfigPackageRegistry {
        plc_connections: responses_from_rows(
            &state.plc_connections,
            snapshot.connections,
            &snapshot.secrets,
        ),
        collection_groups: snapshot.groups,
        tags,
        blocked_read_only_tags,
    }))
}

// --- 取り込み（docs/simple-tag-setup-design.md §4.5） -----------------------
//
// 接続・グループ・タグを、まとめて 1 つの transaction で検査して保存する。全部を当てた後の構成を
// 検査するので、1 つでも誤りがあれば何も保存しない。パッケージに無いものは触らない。
//
// - 突き合わせは名前（接続、接続とグループ、接続とグループとタグ）。前後の空白は、保存と同じく除く。
// - 1 件ごとの検査と保存は、今の作成・更新の口と同じサービスの処理。registry を読むのは前後の
//   2 回だけ。
// - グループの更新は書込みの許可を、タグの更新は「以前の設定で読み取り専用」の印を変えない。

const RESOURCE: &str = "config_package";
/// 取り込みの本文の上限。全部を 1 通で受けるので、axum の既定（2 MiB）ではタグ約 6,000 点で足りない。
pub(super) const MAX_IMPORT_BYTES: usize = 16 * 1024 * 1024;
/// 1 回に渡すタグの行の数（IN 句の変数の数を抑える。`config_bundle::save` と同じ）。
const TAG_CHUNK: usize = 500;
const UNKNOWN_FIELD: &str = "知らない欄です";

/// 取り込みの本文。項目は 1 件ずつ読み、形の誤りも項目ごとに返す。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ImportRequest {
    dry_run: bool,
    plc_connections: Vec<Value>,
    collection_groups: Vec<Value>,
    tags: Vec<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
enum ItemKind {
    PlcConnection,
    CollectionGroup,
    Tag,
    /// 全部を当てた後の構成の誤り（生存信号など）。`index` と名前は無い。
    Configuration,
}

/// 1 つの項目の誤り。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemError {
    kind: ItemKind,
    /// 要求のその種類の配列の中の位置（0 から）。
    index: Option<usize>,
    /// 読めた名前だけ。
    plc_connection_name: Option<String>,
    collection_group_name: Option<String>,
    tag_name: Option<String>,
    field_errors: Vec<FieldError>,
}

#[derive(Clone, Copy, Default, Serialize)]
struct Count {
    created: usize,
    updated: usize,
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    plc_connections: Count,
    collection_groups: Count,
    tags: Count,
}

/// 取り込んだ項目の名前 → ID。画面が続き（DB 定義・sink）に使う。接続名とグループ名をタグごとに
/// 繰り返さない形にして、大きさを抑える。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedIds {
    plc_connections: BTreeMap<String, i64>,
    /// パッケージのグループと、パッケージのタグが入る今あるグループ。
    collection_groups: Vec<SavedGroup>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedGroup {
    plc_connection_name: String,
    name: String,
    id: i64,
    tags: BTreeMap<String, i64>,
}

/// `tags/batch` と同じく、項目や構成の誤りは 200 の `ok: false` で返す。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportResponse {
    ok: bool,
    dry_run: bool,
    /// `ok: false` なら全部 0。
    counts: Counts,
    errors: Vec<ItemError>,
    /// 保存したときだけ（dry run で作った行は残らない）。
    #[serde(skip_serializing_if = "Option::is_none")]
    ids: Option<SavedIds>,
    /// 成功した dry run だけ。
    #[serde(skip_serializing_if = "Option::is_none")]
    newly_writable: Option<NewlyWritable>,
}

/// `POST /api/config-package/registry`。権限は接続・グループ・タグの編集と同じ。
///
/// 保存（`dryRun: false`）には、dry run の `newlyWritable.confirmation` をヘッダ
/// `x-banto-expected-write-permission` で必ず付ける（無ければ 428、違えば 409）。ロックダウン済みなら
/// 収集の停止を確定まで保持し、保持できなければ反映待ちに積まずに 409 で断る（dry run は通す）。
pub(super) async fn config_package_import(
    State(state): State<TagRegistryState>,
    Extension(actor): Extension<AuditActor>,
    headers: HeaderMap,
    Json(body): Json<ImportRequest>,
) -> RegistryMutationResult<Response> {
    require_editor(
        &state.auth,
        &state.audit,
        &headers,
        RESOURCE,
        "POST",
        "/api/config-package/registry",
    )
    .await?;
    let expected = if body.dry_run {
        None
    } else {
        let Some(expected) = expected_write_permission(&headers) else {
            return Ok((
                StatusCode::PRECONDITION_REQUIRED,
                Json(json!({
                    "error": "confirmation_required",
                    "message": "構成パッケージを取り込む前に、書けるようになるタグを確認してください。",
                })),
            )
                .into_response());
        };
        Some(expected)
    };
    // 大きい取り込みの途中で相手が切断しても、確定した後の反映・通知まで終える。
    let detached = state.manager.detached().clone();
    let Some(task) = detached.spawn(async move {
        let stopped = if expected.is_some() && state.local_admin.is_locked_down() {
            let Some(hold) = state.controller.try_hold_stopped_with_waiters() else {
                return Ok(not_stopped(state.controller.status().state));
            };
            Some(hold)
        } else {
            None
        };
        Ok(
            match import(&state, &actor, body, expected, stopped).await? {
                Some(reply) => Json(reply).into_response(),
                None => not_stopped(state.controller.status().state),
            },
        )
    }) else {
        return Ok(shutting_down_response());
    };
    task.await.map_err(|err| {
        ApiError(BantoError::Other(format!(
            "構成パッケージの取り込みのタスク: {err}"
        )))
    })?
}

/// 収集の停止を保持できなかったときの 409。何も変えていない。
fn not_stopped(state: CollectionState) -> Response {
    let (error, message) = if state == CollectionState::Stopped {
        (
            "collection_busy",
            "ほかの設定の変更か、収集の開始・停止の途中のため、構成パッケージを取り込めません。\
             少し待ってから、もう一度取り込んでください。",
        )
    } else {
        (
            "collection_running",
            "ロックダウン済みで収集中のため、構成パッケージを取り込めません。\
             収集を停止してから、もう一度取り込んでください。",
        )
    };
    let body = json!({ "error": error, "message": message });
    (StatusCode::CONFLICT, Json(body)).into_response()
}

/// `expected` は保存のときの確認の値。`None` なら dry run。`stopped` は commit まで持つ。
/// `None` が返るのは、停止を保持しない保存より先にロックダウンが確定したとき（何も変えていない）。
async fn import(
    state: &TagRegistryState,
    actor: &AuditActor,
    body: ImportRequest,
    expected: Option<String>,
    stopped: Option<StoppedHold<'_>>,
) -> RegistryMutationResult<Option<ImportResponse>> {
    // 読み取りを挟む書き込みなので BEGIN IMMEDIATE（checklist §5）。
    let mut tx = state
        .manager
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_api_error)?;
    // 入口の判定の後にロックダウンが確定しうる。プロセス内の値は DB より後に変わるので DB を読む。
    if expected.is_some() && stopped.is_none() {
        let flag: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(crate::local_admin::KEY_LOCKED_DOWN)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage_api_error)?;
        if flag.as_deref() == Some("true") {
            tx.rollback().await.map_err(storage_api_error)?;
            return Ok(None);
        }
    }
    let checked = async {
        let done = match apply(state, &mut tx, body).await? {
            Ok(done) => done,
            Err(errors) => return Ok(Err(errors)),
        };
        if let Some(expected) = &expected {
            if done.newly_writable.confirmation != *expected {
                return Err(write_confirmation_conflict());
            }
            let entry = AuditEntry::by(
                Some(actor),
                "rest",
                "import",
                RESOURCE,
                Some("-"),
                Some(json!({
                    "counts": done.counts,
                    "newlyWritable": done.newly_writable.audit_detail(),
                })),
                "ok",
            );
            record_on_sqlite(&mut tx, &entry).await?;
        }
        Ok::<_, ApiError>(Ok(done))
    }
    .await;
    let reply = |counts, errors: Vec<ItemError>| ImportResponse {
        ok: errors.is_empty(),
        dry_run: expected.is_none(),
        counts,
        errors,
        ids: None,
        newly_writable: None,
    };
    let done = match checked {
        Ok(Ok(done)) if expected.is_some() => done,
        refused_or_dry_run => {
            let rolled_back = tx.rollback().await;
            let outcome = refused_or_dry_run?;
            rolled_back.map_err(storage_api_error)?;
            return Ok(Some(match outcome {
                Err(errors) => reply(Counts::default(), errors),
                Ok(done) => ImportResponse {
                    newly_writable: Some(done.newly_writable),
                    ..reply(done.counts, Vec::new())
                },
            }));
        }
    };
    tx.commit().await.map_err(storage_api_error)?;
    // 反映は同じロックを取り直すので、先に放す。間に開始が入っても、開始は DB を読み直す。
    drop(stopped);
    commit_catalog_and_notify(&state.controller, &state.events, RESOURCE)
        .await
        .map_err(RegistryMutationError::LiveApplyFailed)?;
    Ok(Some(ImportResponse {
        ids: Some(done.ids),
        ..reply(done.counts, Vec::new())
    }))
}

struct Applied {
    counts: Counts,
    ids: SavedIds,
    newly_writable: NewlyWritable,
}

/// 全部を当てて検査する。commit も rollback もしない。誤りはできるだけまとめて返す。
async fn apply(
    state: &TagRegistryState,
    tx: &mut SqliteConnection,
    body: ImportRequest,
) -> Result<Result<Applied, Vec<ItemError>>, ApiError> {
    let before = registry_before(tx, state.manager.registry()).await?;
    let mut work = Import::new(state, &before.0);
    let connections = work.connections(tx, body.plc_connections).await?;
    let groups = work.groups(tx, body.collection_groups).await?;
    let tags = work.tags(tx, body.tags).await?;
    if work.errors.is_empty() {
        match preflight_transaction(tx, &before).await {
            Ok(after) => {
                return Ok(Ok(Applied {
                    counts: work.counts,
                    ids: work.ids(connections, groups, tags),
                    newly_writable: newly_writable(tx, &before, &after).await?,
                }))
            }
            Err(ApiError(err)) => {
                let errors = refused(err)?;
                work.fail(ItemKind::Configuration, None, &[], errors);
            }
        }
    }
    let mut errors = work.errors;
    errors.sort_by_key(|error| (error.kind, error.index));
    Ok(Err(errors))
}

/// 項目の誤りとして返せるもの。DB の失敗などはそのまま返す。
fn refused(err: BantoError) -> Result<Vec<FieldError>, ApiError> {
    match err {
        BantoError::Validation { field_errors } => Ok(field_errors),
        BantoError::BadRequest(message) | BantoError::Conflict { message, .. } => {
            Ok(vec![field_error("configuration", message)])
        }
        other => Err(ApiError(other)),
    }
}

fn field_error(field: impl Into<String>, message: impl Into<String>) -> FieldError {
    FieldError {
        field: field.into(),
        message: message.into(),
    }
}

/// 名前の組（接続、接続とグループ、接続とグループとタグ）。
type Key = Vec<String>;

/// 名前が読めた項目。`input` は名前の欄を除いた残り。
struct Item<T> {
    index: usize,
    key: Key,
    input: T,
}

/// 取り込みの途中の状態。
struct Import<'a> {
    state: &'a TagRegistryState,
    /// 接続・グループの名前 → ID。`None` はこのパッケージの項目に誤りがあるもの（子は検査できない
    /// ので飛ばし、親の誤りだけを返す）。
    known: HashMap<Key, Option<i64>>,
    /// 今あるタグの（グループの ID、名前）→ ID。
    old_tags: HashMap<(i64, &'a str), i64>,
    /// 今ある接続のうち、秘密の行を持つものの ID → `protocol`。
    secret_protocols: HashMap<i64, &'a str>,
    counts: Counts,
    errors: Vec<ItemError>,
}

impl<'a> Import<'a> {
    fn new(state: &'a TagRegistryState, before: &'a RegistrySnapshot) -> Self {
        let connections: HashMap<i64, &str> = before
            .connections
            .iter()
            .map(|c| (c.id, c.name.as_str()))
            .collect();
        let mut known: HashMap<Key, Option<i64>> = before
            .connections
            .iter()
            .map(|c| (vec![c.name.clone()], Some(c.id)))
            .collect();
        known.extend(before.groups.iter().filter_map(|g| {
            let connection = connections.get(&g.plc_connection_id)?;
            Some((vec![connection.to_string(), g.name.clone()], Some(g.id)))
        }));
        Self {
            state,
            known,
            old_tags: before
                .tags
                .iter()
                .map(|t| ((t.collection_group_id, t.name.as_str()), t.id))
                .collect(),
            secret_protocols: before
                .connections
                .iter()
                .filter(|c| before.secrets.iter().any(|row| row.connection_id == c.id))
                .map(|c| (c.id, c.protocol.as_str()))
                .collect(),
            counts: Counts::default(),
            errors: Vec::new(),
        }
    }

    fn fail(
        &mut self,
        kind: ItemKind,
        index: Option<usize>,
        key: &[String],
        field_errors: Vec<FieldError>,
    ) {
        let name = |at: usize| key.get(at).filter(|name| !name.is_empty()).cloned();
        self.errors.push(ItemError {
            kind,
            index,
            plc_connection_name: name(0),
            collection_group_name: name(1),
            tag_name: name(2),
            field_errors,
        });
    }

    /// 項目を読む。`names` は名前の欄（接続から順）で、最後が自分の `name`。形の誤りと、同じ名前の
    /// 重複をまとめて残し、誤りの無いものを返す。
    fn read<T>(
        &mut self,
        kind: ItemKind,
        names: &[&str],
        values: Vec<Value>,
        decode: impl Fn(Map<String, Value>) -> Result<T, Vec<FieldError>>,
    ) -> Vec<Item<T>> {
        let mut read = Vec::with_capacity(values.len());
        let mut seen: HashMap<Key, usize> = HashMap::new();
        for (index, value) in values.into_iter().enumerate() {
            let Value::Object(mut fields) = value else {
                let error = field_error("", "オブジェクトで指定してください");
                self.fail(kind, Some(index), &[], vec![error]);
                continue;
            };
            let mut errors = Vec::new();
            let mut key = Key::new();
            for &field in names {
                match fields.get(field).and_then(Value::as_str).map(str::trim) {
                    Some(name) if !name.is_empty() => key.push(name.to_string()),
                    _ => {
                        errors.push(field_error(field, "名前を指定してください"));
                        key.push(String::new());
                    }
                }
                // 自分の名前は本文の欄。親の名前は本文に無い。
                if field != "name" {
                    fields.remove(field);
                }
            }
            let input = if errors.is_empty() {
                *seen.entry(key.clone()).or_default() += 1;
                decode(fields).map_err(|found| errors.extend(found)).ok()
            } else {
                None
            };
            read.push((index, key, input, errors));
        }
        let mut items = Vec::with_capacity(read.len());
        for (index, key, input, mut errors) in read {
            if seen.get(&key).is_some_and(|count| *count > 1) {
                errors.push(field_error(
                    "name",
                    "パッケージの中で同じ名前が重複しています",
                ));
            }
            match input {
                Some(input) if errors.is_empty() => items.push(Item { index, key, input }),
                _ => {
                    self.fail(kind, Some(index), &key, errors);
                    self.known.insert(key, None);
                }
            }
        }
        items
    }

    async fn connections(
        &mut self,
        tx: &mut SqliteConnection,
        values: Vec<Value>,
    ) -> Result<Vec<Key>, ApiError> {
        let kind = ItemKind::PlcConnection;
        let mut items = self.read(kind, &["name"], values, decode::<PlcConnectionPayload>);
        // ブリッジは、このパッケージで作る接続も読むので後にする（ほかの並びは変えない）。
        items.sort_by_key(|item| bridge_connection(&item.input).is_some());
        let mut saved = Vec::with_capacity(items.len());
        for Item { index, key, input } in items {
            let id = match self.connection(tx, &key, input).await? {
                Ok(id) => id,
                Err(errors) => {
                    if !errors.is_empty() {
                        self.fail(kind, Some(index), &key, errors);
                    }
                    self.known.insert(key, None);
                    continue;
                }
            };
            self.known.insert(key.clone(), Some(id));
            saved.push(key);
        }
        Ok(saved)
    }

    /// 1 つの接続を保存する。誤りが空の `Err` は、ブリッジの読む接続に誤りがあるので飛ばしたもの。
    async fn connection(
        &mut self,
        tx: &mut SqliteConnection,
        key: &Key,
        mut input: PlcConnectionPayload,
    ) -> Result<Result<i64, Vec<FieldError>>, ApiError> {
        if input.protocol == VIRTUAL_PROTOCOL {
            let error = field_error("protocol", "仮想の接続は取り込めません");
            return Ok(Err(vec![error]));
        }
        let old = self.known.get(key).copied().flatten();
        // 種類が変わると、保存済みの秘密の行が消える。
        if old
            .and_then(|id| self.secret_protocols.get(&id))
            .is_some_and(|protocol| *protocol != input.protocol)
        {
            let error = field_error(
                "protocol",
                "接続の種類が変わると保存済みのパスワードなどが消えるため、取り込めません。\
                 先にその接続の設定で種類を変えてください",
            );
            return Ok(Err(vec![error]));
        }
        // 値によらず断る: 省略は「保存済みを保つ」、`null` と空は「消す」なので、欄があると今ある
        // 秘密を変えうる。
        let service = &self.state.plc_connections;
        let secret_keys = service.secret_keys(&input.protocol);
        let secrets: Vec<FieldError> = secret_keys
            .iter()
            .filter(|key| input.settings.contains_key(*key))
            .map(|key| {
                field_error(
                    format!("settings.{key}"),
                    "構成パッケージに秘密の値は入れられません。欄を外してください",
                )
            })
            .collect();
        if !secrets.is_empty() {
            return Ok(Err(secrets));
        }
        if let Some(name) = bridge_connection(&input) {
            let bridge = input.settings["bridge"].as_object();
            if bridge.is_some_and(|bridge| bridge.contains_key("db_connection_id")) {
                let error = field_error("settings.bridge.db_connection_id", UNKNOWN_FIELD);
                return Ok(Err(vec![error]));
            }
            let id = name
                .as_str()
                .and_then(|name| self.known.get(&vec![name.trim().to_string()]));
            let Some(id) = id else {
                let error = field_error(BRIDGE_FIELD, "ブリッジが読む接続が見つかりません");
                return Ok(Err(vec![error]));
            };
            let Some(id) = *id else {
                return Ok(Err(Vec::new()));
            };
            resolve_bridge(&mut input, id);
        }
        let result = match (input.into_input(&secret_keys), old) {
            (Err(err), _) => Err(err),
            (Ok(input), Some(id)) => service.update_settings_tx(tx, id, input).await,
            (Ok(input), None) => service.create_settings_tx(tx, input).await,
        };
        let row = match result {
            Ok(row) => row,
            Err(err) => return refused(err).map(Err),
        };
        self.counts.plc_connections.add(old.is_some());
        Ok(Ok(row.id))
    }

    async fn groups(
        &mut self,
        tx: &mut SqliteConnection,
        values: Vec<Value>,
    ) -> Result<Vec<Key>, ApiError> {
        let kind = ItemKind::CollectionGroup;
        let names = ["plcConnectionName", "name"];
        // ドライバの規則で番地も項目ごとに見る、Hub の本番と同じサービス。
        let service = self.state.manager.collection_groups();
        let mut saved = Vec::new();
        for Item { index, key, input } in self.read(kind, &names, values, decode_group) {
            let Some(parent) = self.parent(kind, index, &key) else {
                continue;
            };
            let mut input = CollectionGroupInput::from(input);
            input.plc_connection_id = parent;
            let old = self.known.get(&key).copied().flatten();
            let result = match old {
                // 書込みの許可は変わらない（`update_tx`）。
                Some(id) => service.update_tx(tx, id, input).await,
                None => service.create_tx(tx, input).await,
            };
            match result {
                Ok(row) => {
                    self.counts.collection_groups.add(old.is_some());
                    self.known.insert(key.clone(), Some(row.id));
                    saved.push(key);
                }
                Err(err) => {
                    self.fail(kind, Some(index), &key, refused(err)?);
                    self.known.insert(key, None);
                }
            }
        }
        Ok(saved)
    }

    /// 親（グループの接続、タグのグループ）の ID。無ければ誤りを残す。親に誤りがあるものは、
    /// 子の誤りを足さずに飛ばす。
    fn parent(&mut self, kind: ItemKind, index: usize, key: &Key) -> Option<i64> {
        let parent = &key[..key.len() - 1];
        // グループの誤りは、その接続の誤りのせいで飛ばしたときは残っていない。
        let failed = (1..=parent.len()).any(|n| self.known.get(&parent[..n]) == Some(&None));
        let id = self.known.get(parent).copied().flatten();
        let id = if failed { None } else { id };
        if id.is_none() {
            if !failed {
                let error = match kind {
                    ItemKind::Tag => {
                        field_error("collectionGroupName", "この接続のグループが見つかりません")
                    }
                    _ => field_error("plcConnectionName", "接続が見つかりません"),
                };
                self.fail(kind, Some(index), key, vec![error]);
            }
            self.known.insert(key.clone(), None);
        }
        id
    }

    async fn tags(
        &mut self,
        tx: &mut SqliteConnection,
        values: Vec<Value>,
    ) -> Result<Vec<(Key, i64)>, ApiError> {
        let kind = ItemKind::Tag;
        let names = ["plcConnectionName", "collectionGroupName", "name"];
        let mut updates = Vec::new();
        let mut creates = Vec::new();
        for Item { index, key, input } in self.read(kind, &names, values, decode_tag) {
            let Some(group) = self.parent(kind, index, &key) else {
                continue;
            };
            // 印は変えない（`TagInput::from`: 作成は印なし、更新は保存済みの値を保つ）。
            let mut input = TagInput::from(input);
            input.collection_group_id = group;
            match self.old_tags.get(&(group, key[2].as_str())) {
                Some(&id) => updates.push(((index, key), (id, input))),
                None => creates.push(((index, key), input)),
            }
        }
        // 上限いっぱいのグループでの入れ替えは、無効にするほうから当てる。
        updates.sort_by_key(|(_, (_, input))| input.enabled);
        let service = self.state.manager.tags();
        let mut saved = Vec::with_capacity(updates.len() + creates.len());

        let (items, updates): (Vec<_>, Vec<_>) = updates.into_iter().unzip();
        for (items, rows) in items.chunks(TAG_CHUNK).zip(updates.chunks(TAG_CHUNK)) {
            match service.update_batch_tx(tx, rows).await {
                Ok(BatchTagUpdateOutcome::Valid { .. }) => {
                    self.counts.tags.updated += rows.len();
                    let ids = rows.iter().map(|(id, _)| *id);
                    saved.extend(items.iter().map(|(_, key)| key.clone()).zip(ids));
                }
                Ok(BatchTagUpdateOutcome::Invalid(errors)) => {
                    let errors = errors.into_iter().map(|e| (e.index, e.field_errors));
                    self.fail_rows(items, errors);
                }
                Err(err) => self.fail(ItemKind::Configuration, None, &[], refused(err)?),
            }
        }
        let (items, creates): (Vec<_>, Vec<_>) = creates.into_iter().unzip();
        for (items, rows) in items.chunks(TAG_CHUNK).zip(creates.chunks(TAG_CHUNK)) {
            match service.create_batch_tx(tx, rows).await {
                Ok(BatchTagOutcome::Valid { tags, .. }) => {
                    self.counts.tags.created += rows.len();
                    let ids = tags.into_iter().flatten().map(|tag| tag.id);
                    saved.extend(items.iter().map(|(_, key)| key.clone()).zip(ids));
                }
                Ok(BatchTagOutcome::Invalid(errors)) => {
                    let errors = errors.into_iter().map(|e| (e.index, e.field_errors));
                    self.fail_rows(items, errors);
                }
                Err(err) => self.fail(ItemKind::Configuration, None, &[], refused(err)?),
            }
        }
        Ok(saved)
    }

    fn fail_rows(
        &mut self,
        items: &[(usize, Key)],
        errors: impl Iterator<Item = (usize, Vec<FieldError>)>,
    ) {
        for (row, field_errors) in errors {
            let (index, key) = &items[row];
            self.fail(ItemKind::Tag, Some(*index), key, field_errors);
        }
    }

    fn ids(&self, connections: Vec<Key>, groups: Vec<Key>, tags: Vec<(Key, i64)>) -> SavedIds {
        let id = |key: &[String]| self.known.get(key).copied().flatten();
        let mut by_group: BTreeMap<Key, BTreeMap<String, i64>> = groups
            .into_iter()
            .map(|key| (key, BTreeMap::new()))
            .collect();
        for (mut key, tag_id) in tags {
            let name = key.pop().expect("a tag key has three names");
            by_group.entry(key).or_default().insert(name, tag_id);
        }
        SavedIds {
            plc_connections: connections
                .into_iter()
                .filter_map(|mut key| Some((id(&key)?, key.pop()?)))
                .map(|(id, name)| (name, id))
                .collect(),
            collection_groups: by_group
                .into_iter()
                .filter_map(|(mut key, tags)| {
                    let id = id(&key)?;
                    let name = key.pop()?;
                    let plc_connection_name = key.pop()?;
                    Some(SavedGroup {
                        plc_connection_name,
                        name,
                        id,
                        tags,
                    })
                })
                .collect(),
        }
    }
}

impl Count {
    fn add(&mut self, existed: bool) {
        if existed {
            self.updated += 1;
        } else {
            self.created += 1;
        }
    }
}

const BRIDGE_FIELD: &str = "settings.bridge.dbConnectionName";

/// push 接続のブリッジが読む接続の名前（パッケージの形。文字列とは限らない）。ブリッジが無ければ
/// `None`。
fn bridge_connection(input: &PlcConnectionPayload) -> Option<Value> {
    if input.protocol != PUSH_PROTOCOL {
        return None;
    }
    let bridge = input.settings.get("bridge")?.as_object()?;
    Some(
        bridge
            .get("dbConnectionName")
            .cloned()
            .unwrap_or(Value::Null),
    )
}

/// ブリッジの読む接続を、名前から保存する形の ID に替える。
fn resolve_bridge(input: &mut PlcConnectionPayload, id: i64) {
    if let Some(Value::Object(bridge)) = input.settings.get_mut("bridge") {
        bridge.remove("dbConnectionName");
        bridge.insert("db_connection_id".into(), json!(id));
    }
}

/// 今の作成・更新の口と同じ型で読む。型が持たない欄は、黙って捨てずに断る。
fn decode<T: DeserializeOwned + Serialize>(
    fields: Map<String, Value>,
) -> Result<T, Vec<FieldError>> {
    let sent: Vec<String> = fields.keys().cloned().collect();
    let value: T = serde_path_to_error::deserialize(Value::Object(fields))
        .map_err(|err| vec![shape_error(&err)])?;
    let known = json!(value);
    let unknown: Vec<FieldError> = sent
        .into_iter()
        .filter(|field| known.get(field).is_none())
        .map(|field| field_error(field, UNKNOWN_FIELD))
        .collect();
    if unknown.is_empty() {
        Ok(value)
    } else {
        Err(unknown)
    }
}

/// 形の誤り。serde の文は送られた値を含みうるので、そのまま返さない。
fn shape_error(err: &serde_path_to_error::Error<serde_json::Error>) -> FieldError {
    let text = err.inner().to_string();
    let named = |prefix: &str| Some(text.strip_prefix(prefix)?.split('`').next()?.to_string());
    if let Some(field) = named("missing field `") {
        field_error(field, "指定してください")
    } else if let Some(field) = named("unknown field `") {
        field_error(field, UNKNOWN_FIELD)
    } else {
        field_error(err.path().to_string(), "値の形が正しくありません")
    }
}

/// ID は名前から決めるので受けない。型の必須の欄は仮の値で埋める（後で本当の ID にする）。
fn without_ids(
    mut fields: Map<String, Value>,
    parent: &str,
    refused: &[&str],
) -> Result<Map<String, Value>, Vec<FieldError>> {
    let sent: Vec<FieldError> = std::iter::once(&parent)
        .chain(refused)
        .filter(|field| fields.contains_key(**field))
        .map(|field| field_error(*field, UNKNOWN_FIELD))
        .collect();
    if !sent.is_empty() {
        return Err(sent);
    }
    fields.insert(parent.to_string(), json!(0));
    Ok(fields)
}

/// `writable` は必ず要る: 省略を「許可する」と読むと、欄の抜けたパッケージで書けるグループができる。
fn decode_group(fields: Map<String, Value>) -> Result<CollectionGroupPayload, Vec<FieldError>> {
    let has_permission = fields.contains_key("writable");
    let input: CollectionGroupPayload = decode(without_ids(fields, "plcConnectionId", &[])?)?;
    if !has_permission {
        return Err(vec![field_error("writable", "指定してください")]);
    }
    Ok(input)
}

fn decode_tag(fields: Map<String, Value>) -> Result<TagPayload, Vec<FieldError>> {
    let fields = without_ids(fields, "collectionGroupId", &["expectedRevision"])?;
    // `writable` としきい値は、今の口と同じ案内を先に返す。
    if let Ok(input) = TagPayload::deserialize(&Value::Object(fields.clone())) {
        let errors = input.unaccepted_field_errors();
        if !errors.is_empty() {
            return Err(errors);
        }
    }
    decode(fields)
}
