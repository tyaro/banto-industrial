//! 定義の適用の口（P5a、設計 §5・§6「P5a で決めたこと」）。
//!
//! | 口 | 認証 | 中身 |
//! | --- | --- | --- |
//! | `GET /api/v1/definitions/{hubId}` | `alarm.read`（API キーかログインのセッション） | 今の適用済みの版と定義の列。`ETag` は適用の世代から作る（下の「版の前提」） |
//! | `PUT /api/v1/definitions/{hubId}` | `alarm.define` を持つ**ログインのセッション**だけ（API キーは 403） | 定義の適用 |
//! | `POST /api/v1/definitions/{hubId}/takeover` | `PUT` と同じ | 別の Project への引き継ぎ（P5b。下の「別の Project への引き継ぎ」） |
//!
//! `{hubId}` は設定の `hub_id` と同じときだけ受け、違えば（`hub_id` が無いときも）404
//! （`unknown_hub`。この警報サーバーにその設備の定義の置き場が無い）。
//!
//! ## `PUT` の本文
//!
//! ```json
//! { "project_id": "0193…", "revision": 12, "hash": "<64 桁>", "definitions": [ … ] }
//! ```
//!
//! 包みの欄の名前は警報サーバーの API に合わせて snake_case、`definitions` の各要素は
//! temp-scada の Project の警報の定義そのまま（camelCase。[`crate::definitions`]）。知らない欄は
//! 400。本文は [`MAX_APPLY_BODY_BYTES`]（8 MiB）まで、`definitions` は
//! [`MAX_DEFINITIONS`](crate::definitions::MAX_DEFINITIONS) 件まで（超えれば 400）。
//! 当てた後の snapshot が配信の 1 通の上限
//! （[`MAX_STREAM_MESSAGE_BYTES`](crate::alarms::MAX_STREAM_MESSAGE_BYTES)）を超えうる
//! 定義も 400（`delivery_too_large`。見積もりと上限を `estimated_bytes`・`limit_bytes` に返す）。
//! `hash` は定義の列を正規化した SHA-256（[`crate::definitions`] の「版の hash」）で、
//! 警報サーバーが計算し直して違えば 400（`hash_mismatch`、計算した値を `computed` に返す）。
//!
//! ## 版の前提
//!
//! `If-Match: <今の ETag>`（`GET` の `ETag`）か、最初の適用なら
//! `If-None-Match: *` が要る。どちらも無ければ 428（`precondition_required`）、合わなければ 412
//! （`precondition_failed`、今の `ETag` を `current_etag` に返す）。`If-Match: *` は受けない
//! （400。今の版を確かめずに上書きできてしまうため）。
//!
//! `ETag` は**適用の世代**（`apply_generation`。写しが変わる適用のたびに 1 増え、`unchanged`
//! では変わらない）から作る: `"<適用の世代>-<hash の先頭 16 桁>"`。hash だけでは、同じ定義で
//! revision だけ進めた適用を挟んでも前の `ETag` が通り、前の版の内容に戻すと前の `ETag` が
//! また通るため（2026-12-09、PR #1490 のオーナーのレビュー）。内容の照合は本文の `hash`。
//! `GET`・`PUT` の本文の版にも `apply_generation` を出す。
//!
//! ## 結果
//!
//! - 200: 受理（`unchanged: false`）か、同じ版（同じ Project・revision・hash。何もしない、
//!   `unchanged: true`）。`ETag` は適用後の版。本文は版と、足した・始め直した・やめた・表示
//!   だけ変わった警報、回を終えた警報（`ended`）の id。
//! - 400: 形の誤り（`bad_request`）・hash の不一致（`hash_mismatch`）・検査の誤り
//!   （`invalid_definitions`。`problems` にどの警報〔`index`・`id`〕の何〔`field`・`code`〕が
//!   悪いかの列。1 つでもあれば何も当てない）。
//! - 409: 別の Project が適用済み（`other_project`。差し替えは下の引き継ぎの口）、同じ revision で
//!   別の定義（`revision_reused`）。
//! - 412・428: 上の「版の前提」。
//! - 503: 保存できない（`store_error`。何も変わらない）・判定の task が止まっている
//!   （`engine_stopped`）。
//!
//! ## 別の Project への引き継ぎ（P5b、設計 §6「P5b で決めたこと」）
//!
//! `POST /api/v1/definitions/{hubId}/takeover` の本文は `PUT` の本文に、引き継ぐ元の
//! `from_project_id`（今の適用の Project の id）を足したもの。`If-Match: <今の ETag>` だけを
//! 受ける（無ければ 428、合わなければ 412、`If-None-Match: *` は 400）。本文の形・hash の照合・
//! 定義の検査は `PUT` と同じ関数（`command`）。判定の task の中で、未適用なら 409
//! `not_applied`（最初は `PUT`）、`from_project_id` が今と違えば 409 `from_project_mismatch`
//! （`current_project_id`）、新しい `project_id` が今と同じなら 400 `same_project`（引き継ぎでは
//! ない）、その後に版の前提（412）を確かめる。同じ版の `unchanged` は無い（Project が変わる
//! ので必ず書く）。効果は [`crate::runtime`] の「別の Project への引き継ぎ」: 今の condition を
//! 全部 `projectReplaced` で終え（`ended` は発報中か未確認の回だけ）、新しい定義で全部を
//! 初期値待ちから始め、タグの集まりが同じでも購読の世代を進める。イベントは
//! `projectTakenOver`（`actor*`、`detail.previous` に前の Project の版）。結果の本文は `PUT` と
//! 同じ形（`removed` は前の Project の全警報、`added` は新しい Project の全警報）。
//!
//! ## API キーを断る理由
//!
//! 適用は人の操作で、誰が適用したかを残す（適用のイベント `definitionsApplied` の `actor`・
//! `actor_account_id`・`actor_account_uid`、適用済みの写しの `applied_by*`）。押した人は ACK と
//! 同じく発行元の証明の `sub` で記録する（[`DefineOperator`]、`actor_account_id` は NULL）。
//! 適用の記録の正本は警報
//! サーバーのイベント（写しと同じトランザクション）で、banto の `audit_log` には書かない
//! （権限の無い要求の `denied` は [`crate::auth::protect`] が残す）。

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::alarms;
use crate::auth::{self, AlarmPermission, Auth, DefineOperator};
use crate::definitions::{self, AppliedVersion, MAX_DEFINITIONS, MAX_ID_CHARS, MAX_SAFE_INTEGER};
use crate::runtime::{
    Applier, ApplyCommand, ApplyError, ApplyMode, ApplyOutcome, InputSender, Precondition,
    ProcessError,
};
use crate::store;

/// 定義の口のパス。
pub const DEFINITIONS_PATH: &str = "/api/v1/definitions/{hub_id}";

/// 別の Project への引き継ぎの口のパス（P5b）。
pub const TAKEOVER_PATH: &str = "/api/v1/definitions/{hub_id}/takeover";

/// 定義の口の状態。
#[derive(Clone)]
pub struct DefinitionsState {
    /// 設定の `hub_id`（無ければどの `{hubId}` も 404）。
    pub hub_id: Option<String>,
    /// 判定の入力の口（`hub_id` があれば常にある）。
    pub input: Option<InputSender>,
    pub pool: SqlitePool,
}

/// `PUT` と引き継ぎの本文の上限（バイト）。axum の既定の 2 MB では、文言の長い定義が
/// [`MAX_DEFINITIONS`] 件に届く前に断られるため。超えた要求は 400 `bad_request`。
pub const MAX_APPLY_BODY_BYTES: usize = 8 * 1024 * 1024;

/// `PUT` の本文（モジュール doc）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyBody {
    pub project_id: String,
    pub revision: u64,
    pub hash: String,
    pub definitions: Vec<Value>,
}

/// 定義の口のルーター（`GET` は `alarm.read`、`PUT` と引き継ぎの `POST` は `alarm.define`）。
pub fn router(state: DefinitionsState, auth: &Auth) -> Router {
    let read = auth::protect(
        Router::new()
            .route(DEFINITIONS_PATH, get(get_definitions))
            .with_state(state.clone()),
        AlarmPermission::Read,
        auth,
    );
    let define = auth::protect(
        Router::new()
            .route(DEFINITIONS_PATH, put(put_definitions))
            .route(TAKEOVER_PATH, post(post_takeover))
            .layer(DefaultBodyLimit::max(MAX_APPLY_BODY_BYTES))
            .with_state(state),
        AlarmPermission::Define,
        auth,
    );
    read.merge(define)
}

fn error(status: StatusCode, kind: &str, message: impl Into<String>, extra: Value) -> Response {
    let mut body = json!({ "kind": kind, "message": message.into() });
    if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
        body.extend(extra);
    }
    (status, Json(body)).into_response()
}

fn bad_request(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, "bad_request", message, Value::Null)
}

fn unknown_hub(hub_id: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        "unknown_hub",
        format!("この警報サーバーは hub_id {hub_id} の定義を持ちません"),
        Value::Null,
    )
}

fn with_etag(mut response: Response, etag: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response
}

fn version_json(version: &AppliedVersion) -> Value {
    json!({
        "project_id": version.project_id,
        "revision": version.revision,
        "hash": version.hash,
        "applied_at_ms": version.applied_at_ms,
        "applied_by": version.applied_by,
        "apply_generation": version.generation,
    })
}

async fn get_definitions(
    State(state): State<DefinitionsState>,
    Path(hub_id): Path<String>,
) -> Response {
    if state.hub_id.as_deref() != Some(hub_id.as_str()) {
        return unknown_hub(&hub_id);
    }
    match definitions::load_applied(&state.pool, &hub_id).await {
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not_applied",
            "定義はまだ適用されていません（最初の適用は If-None-Match: *）",
            Value::Null,
        ),
        Ok(Some(record)) => {
            let history_id = match store::history_id(&state.pool).await {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("banto-alarm-server: 履歴の id を読めません: {err}");
                    return error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "store_error",
                        "適用済みの定義を読めません",
                        Value::Null,
                    );
                }
            };
            let mut body = version_json(&record.version);
            body["hub_id"] = Value::String(hub_id);
            body["definitions"] = Value::Array(record.document);
            with_etag(
                Json(body).into_response(),
                &record.version.etag(&history_id),
            )
        }
        Err(err) => {
            eprintln!("banto-alarm-server: 適用済みの定義を読めません: {err}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                "適用済みの定義を読めません",
                Value::Null,
            )
        }
    }
}

/// 版の前提のヘッダーを読む（モジュール doc「版の前提」）。
#[allow(clippy::result_large_err)] // 応答をそのまま返す（ほかの口と同じ形）
fn precondition(headers: &HeaderMap) -> Result<Precondition, Response> {
    let text = |value: &HeaderValue| value.to_str().map(str::trim).map(str::to_owned);
    match (
        headers.get(header::IF_MATCH),
        headers.get(header::IF_NONE_MATCH),
    ) {
        (None, None) => Err(error(
            StatusCode::PRECONDITION_REQUIRED,
            "precondition_required",
            "If-Match（今の ETag）か、最初の適用なら If-None-Match: * を付けてください",
            Value::Null,
        )),
        (Some(_), Some(_)) => Err(bad_request("If-Match と If-None-Match は一緒に送れません")),
        (None, Some(value)) => match text(value) {
            Ok(value) if value == "*" => Ok(Precondition::NoneApplied),
            _ => Err(bad_request("If-None-Match は * だけを受けます")),
        },
        (Some(value), None) => match text(value) {
            Ok(value) if value == "*" => Err(bad_request(
                "If-Match には今の ETag を送ってください（* は受けません）",
            )),
            Ok(value) if !value.is_empty() => Ok(Precondition::Matches(value)),
            _ => Err(bad_request("If-Match が読めません")),
        },
    }
}

async fn put_definitions(
    State(state): State<DefinitionsState>,
    Path(hub_id): Path<String>,
    operator: DefineOperator,
    headers: HeaderMap,
    body: Result<Json<ApplyBody>, JsonRejection>,
) -> Response {
    if state.hub_id.as_deref() != Some(hub_id.as_str()) {
        return unknown_hub(&hub_id);
    }
    let precondition = match precondition(&headers) {
        Ok(precondition) => precondition,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    let command = match command(body, precondition, operator, ApplyMode::Apply) {
        Ok(command) => command,
        Err(response) => return response,
    };
    run(&state, command).await
}

/// `POST …/takeover` の本文（モジュール doc「別の Project への引き継ぎ」）: `PUT` の本文と、
/// 引き継ぐ元の `from_project_id`。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakeoverBody {
    pub from_project_id: String,
    pub project_id: String,
    pub revision: u64,
    pub hash: String,
    pub definitions: Vec<Value>,
}

async fn post_takeover(
    State(state): State<DefinitionsState>,
    Path(hub_id): Path<String>,
    operator: DefineOperator,
    headers: HeaderMap,
    body: Result<Json<TakeoverBody>, JsonRejection>,
) -> Response {
    if state.hub_id.as_deref() != Some(hub_id.as_str()) {
        return unknown_hub(&hub_id);
    }
    let precondition = match precondition(&headers) {
        Ok(Precondition::NoneApplied) => {
            return bad_request(
                "引き継ぎは If-Match（今の ETag）だけを受けます（最初の適用は PUT で）",
            )
        }
        Ok(precondition) => precondition,
        Err(response) => return response,
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    if body.from_project_id.is_empty() || body.from_project_id.chars().count() > MAX_ID_CHARS {
        return bad_request(format!(
            "from_project_id は 1〜{MAX_ID_CHARS} 文字にしてください"
        ));
    }
    let mode = ApplyMode::Takeover {
        from_project_id: body.from_project_id,
    };
    let body = ApplyBody {
        project_id: body.project_id,
        revision: body.revision,
        hash: body.hash,
        definitions: body.definitions,
    };
    let command = match command(body, precondition, operator, mode) {
        Ok(command) => command,
        Err(response) => return response,
    };
    run(&state, command).await
}

/// 本文の形・hash の照合・定義の検査（`PUT` と引き継ぎで共通）。
#[allow(clippy::result_large_err)] // 応答をそのまま返す（ほかの口と同じ形）
fn command(
    body: ApplyBody,
    precondition: Precondition,
    operator: DefineOperator,
    mode: ApplyMode,
) -> Result<ApplyCommand, Response> {
    if body.project_id.is_empty() || body.project_id.chars().count() > MAX_ID_CHARS {
        return Err(bad_request(format!(
            "project_id は 1〜{MAX_ID_CHARS} 文字にしてください"
        )));
    }
    if body.revision > MAX_SAFE_INTEGER {
        return Err(bad_request(format!(
            "revision は 0〜{MAX_SAFE_INTEGER} にしてください"
        )));
    }
    if !definitions::is_hash(&body.hash) {
        return Err(bad_request(
            "hash は小文字の 16 進 64 桁（SHA-256）にしてください",
        ));
    }
    if body.definitions.len() > MAX_DEFINITIONS {
        return Err(bad_request(format!(
            "definitions は {MAX_DEFINITIONS} 件までです"
        )));
    }
    let canonical = definitions::canonical_json(&Value::Array(body.definitions.clone()))
        .map_err(|err| bad_request(err.to_string()))?;
    let computed = definitions::definitions_hash(&body.definitions)
        .map_err(|err| bad_request(err.to_string()))?;
    if computed != body.hash {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "hash_mismatch",
            "hash が定義の列から計算し直した値と違います",
            json!({ "computed": computed }),
        ));
    }
    let parsed = definitions::parse_definitions(&body.definitions).map_err(|problems| {
        error(
            StatusCode::BAD_REQUEST,
            "invalid_definitions",
            "定義に誤りがあります（どれも適用していません）",
            json!({ "problems": problems }),
        )
    })?;
    let estimated = alarms::worst_snapshot_bytes(&parsed);
    if estimated > alarms::MAX_STREAM_MESSAGE_BYTES {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "delivery_too_large",
            "一覧の大きさが配信の上限を超えるので適用していません。名前・文言・分類キーを短くするか、件数を減らしてください",
            json!({
                "estimated_bytes": estimated,
                "limit_bytes": alarms::MAX_STREAM_MESSAGE_BYTES,
            }),
        ));
    }
    Ok(ApplyCommand {
        project_id: body.project_id,
        revision: body.revision,
        hash: body.hash,
        body: canonical,
        definitions: parsed,
        precondition,
        applier: Applier {
            username: operator.username,
            account_id: operator.account_id,
            account_uid: operator.account_uid,
        },
        mode,
    })
}

/// 判定の task に当てて応答を作る（`PUT` と引き継ぎで共通）。
async fn run(state: &DefinitionsState, command: ApplyCommand) -> Response {
    let Some(input) = &state.input else {
        return engine_stopped();
    };
    match input.apply_definitions(command).await {
        Ok(outcome) => match store::history_id(&state.pool).await {
            Ok(history_id) => applied(&outcome, &history_id),
            Err(err) => {
                eprintln!("banto-alarm-server: 適用の後に履歴の id を読めません: {err}");
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "store_error",
                    "適用しましたが応答の ETag を作れません（GET で取り直してください）",
                    Value::Null,
                )
            }
        },
        Err(ApplyError::OtherProject { current_project_id }) => error(
            StatusCode::CONFLICT,
            "other_project",
            "別の Project が適用されています（差し替えは引き継ぎの操作で）",
            json!({ "current_project_id": current_project_id }),
        ),
        Err(ApplyError::RevisionReused) => error(
            StatusCode::CONFLICT,
            "revision_reused",
            "同じ revision で別の定義が適用されています",
            Value::Null,
        ),
        Err(ApplyError::NotApplied) => error(
            StatusCode::CONFLICT,
            "not_applied",
            "定義はまだ適用されていないので引き継ぐものがありません（最初の適用は PUT で）",
            Value::Null,
        ),
        Err(ApplyError::FromProjectMismatch { current_project_id }) => error(
            StatusCode::CONFLICT,
            "from_project_mismatch",
            "引き継ぐ元の Project が今の適用と違います",
            json!({ "current_project_id": current_project_id }),
        ),
        Err(ApplyError::SameProject) => error(
            StatusCode::BAD_REQUEST,
            "same_project",
            "引き継ぐ先の Project が今と同じです（同じ Project の版を進めるのは PUT で）",
            Value::Null,
        ),
        Err(ApplyError::PreconditionFailed { current_etag }) => error(
            StatusCode::PRECONDITION_FAILED,
            "precondition_failed",
            "版の前提が今の版と合いません（取り直してください）",
            json!({ "current_etag": current_etag }),
        ),
        Err(ApplyError::Process(ProcessError::Store(err))) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "store_error",
            format!("保存できないので適用していません: {err}"),
            Value::Null,
        ),
        Err(ApplyError::Closed) => engine_stopped(),
        Err(err) => {
            eprintln!("banto-alarm-server: 定義を適用できません（想定外）: {err}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "定義を適用できません",
                Value::Null,
            )
        }
    }
}

fn engine_stopped() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "engine_stopped",
        "判定の task が止まっています",
        Value::Null,
    )
}

fn applied(outcome: &ApplyOutcome, history_id: &str) -> Response {
    let body = json!({
        "unchanged": outcome.unchanged,
        "applied": version_json(&outcome.version),
        "added": outcome.added,
        "changed": outcome.changed,
        "removed": outcome.removed,
        "display_changed": outcome.display_changed,
        "ended": outcome.ended,
    });
    with_etag(
        Json(body).into_response(),
        &outcome.version.etag(history_id),
    )
}
