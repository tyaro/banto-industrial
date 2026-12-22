//! ACK の口（P4c-1、設計 §6「P4c-1 で決めたこと」）。
//!
//! | 口 | 認証 | 中身 |
//! | --- | --- | --- |
//! | `POST /api/v1/alarms/ack` | `alarm.ack` を持つログインのセッションまたは SCADA の API キー | 下の本文 → 1 件ずつの結果 |
//!
//! ## 本文と結果
//!
//! ```json
//! { "requestId": "6f1c2a9e-3b7d-4c51-9a0e-2d8b5f4c7e13", "items": [ { "id": "alarm-1", "occurrence": "0193…", "recurrence": 0 } ] }
//! ```
//!
//! 項目の名前は snapshot の condition（[`crate::alarms::ConditionView`]）の `id`・
//! `occurrence`・`recurrence` と同じ。画面は見ている回をそのまま送る（「すべて ACK」も
//! 見ている回の列）。項目は 1〜[`MAX_ITEMS`] 件。空・上限超え・形の誤り（知らない欄を
//! 含む）は 400 で、どの項目も当てない。
//!
//! `requestId`（任意。セッションと SCADA のキーの両方）は送る側が要求に付ける ID で、items の
//! 全件に共通。1〜64 バイトの ASCII の印字できる文字（空白を除く）。外れたものと `null` は 400。
//! 確認のイベントの `request_id` に残すだけで、**冪等キーではない**: 同じ値で送っても判定は
//! (`id`, `occurrence`, `recurrence`) だけで行う。
//!
//! 利用側は、新しい要求ごとに、利用側の別・インスタンス・再起動をまたいで重ならない ID（UUID
//! など）を作る。連番は使わない。同じ要求を送り直すときだけ同じ ID を使う。サーバーは一意か
//! どうかを確かめない。
//!
//! 応答は 200 で、送った順に 1 件ずつの結果:
//!
//! ```json
//! { "results": [ { "id": "alarm-1", "occurrence": "0193…", "recurrence": 0, "result": "accepted",
//!   "acknowledgement": { "event_id": "0193…", "seq": 12, "wall_time_ms": 1797000000000,
//!     "kind": "acked", "actor": "op1", "actor_source": "session", "actor_scada_id": null,
//!     "actor_terminal": null, "request_id": "6f1c2a9e-3b7d-4c51-9a0e-2d8b5f4c7e13" } } ] }
//! ```
//!
//! `result` は [`AckResult`]: `accepted`（受理）・`other_occurrence`（別の回）・
//! `already_acknowledged`（確認済み）・`not_found`（無い）・`store_error`（履歴に書けない。
//! 状態は変わらない）・`engine_stopped`（Engine 停止中: 定義が未適用か判定の task が
//! 止まっている）・`hub_mismatch`（別の Hub を検出している間。下の「Hub の切断中」）・
//! `internal_error`（想定外。ふつうは起きない）。
//!
//! ## 確認した記録（#1620）
//!
//! `acknowledgement`（[`crate::store::Acknowledgement`] か `null`。欄は常にある）は、**送った回**
//! （Hub・`id`・`occurrence`・`recurrence` が同じ）を確認したイベント。応答を失って送り直した
//! 側が、`request_id` を見て自分の前の要求で受理されたのかを区別する。`accepted`・
//! `already_acknowledged` のほか、`other_occurrence`・`not_found`（送り直すまでに別の回に
//! なった・定義が外れた）でも引く。`store_error`・`engine_stopped`・`hub_mismatch`・
//! `internal_error` は `null`。確認のイベントが無い（`ackMode` が `none` など）ときと、読みに
//! 失敗したとき（`result` は変えず、標準エラーに記録する）も `null`。**`null` はその回が
//! 確認されていないことの証明ではない。**
//!
//! `request_id` の一致は本人性の証明ではない（SCADA のキーでは `actor`・`actor_terminal` も
//! 申告）。一致しない・`acknowledgement` が `null` のときは、自分の要求の結果は不明のまま扱う
//! （受理されたとも、されていないとも決めない）。
//!
//! ## 一括の ACK の約束（2026-12-09 オーナーのレビュー）
//!
//! 項目は 1 件ずつ別に確定する（1 件ごとに状態とイベントを同じトランザクションで書く。
//! 一括で 1 つのトランザクションにはしない）。応答を受け取れなかった（通信が切れた・時間
//! 切れ）ときは、一括の失敗と決めつけない: 途中まで、または全部が受理されているかもしれない。
//! 画面は最新の snapshot を取り直してから、**まだ確認していない同じ回**（`occurrence`・
//! `recurrence` が送ったときと同じで `acked` が偽の condition）だけを送り直す。既に受理された
//! 項目を送り直しても `already_acknowledged`、別の回になっていれば `other_occurrence` で、
//! 二重に確認したり新しい回を確認したりはしない。
//!
//! ## Hub の切断中
//!
//! 同じ Hub の通信断（Engine 単位の評価不能の `disconnected`・`receiveLost`）の間は受ける
//! （既に発報した同じ回の確認として。snapshot の「確認済み」（`acked`）と「今の値を評価
//! できない」（`unavailable`）は別の欄）。**別の Hub を検出している間**（`hubMismatch`）は
//! `hub_mismatch` で断る: 繋がっている先が設定の現場と違うと分かっている間は、画面と現場の
//! 対応が保証できないため。判定は判定の task が Engine の今の状態で行う
//! （[`crate::runtime::ProcessError::HubMismatch`]）。
//!
//! ## 押した人（#1527）
//!
//! セッションは認証済みの名前と発行元の証明の sub を記録する。端末名だけ申告可能。
//! SCADA の API キーでは確認済みのキーの id・ラベルを残し、本文の actor と terminal を
//! 必須にする。任意の actorId は SCADA の申告で、セッションの sub とは混ぜない。
//!
//! ## 判定の task との受け渡し
//!
//! 1 件ずつ判定の task の入力の口へ [`AlarmInput::Ack`] を入れ、保存を確定した後の結果を
//! 待つ（[`InputSender::request`]、oneshot）。保存できなければ `store_error` で、Engine は
//! 前の状態のまま。受理した ACK は保存を確定した後に snapshot を作り直し、P4b の配信
//! （`change`・`version`）にそのまま乗る。
//!
//! ## 切断と監査
//!
//! POST は banto の `BoundServer::serve` の `detach_writes` が応答の future から切り離す
//! ので、相手が途中で切っても受けた ACK とイベントは最後まで書く。ACK の記録は警報サーバーの
//! イベント（状態と同じトランザクション）が正本で、banto の `audit_log` には書かない
//! （権限の無い要求の `denied` は [`crate::auth::protect`] が残す）。設計 §6 の
//! 「監査: ACK・適用・引き継ぎは…警報サーバーのイベントとして残す」に合わせ、状態と別の
//! トランザクションの写しで食い違いを作らないため。

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use banto_alarm::AckOutcome;
use banto_core::ErrorBody;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::auth::{self, AckOperator, AlarmPermission, Auth};
use crate::runtime::{AckActor, AlarmInput, InputSender, ProcessError, RequestError};
use crate::store::{self, Acknowledgement};
use std::sync::Arc;

/// ACK の口のパス。
pub const ACK_PATH: &str = "/api/v1/alarms/ack";
/// 1 つの要求で受ける項目の上限（「すべて ACK」で画面の一覧をまとめて送れる程度）。
pub const MAX_ITEMS: usize = 1000;

/// ACK の口の状態。
#[derive(Clone)]
pub struct AckState {
    /// 判定の入力の口（`hub_id` が無ければ `None`）。`None` か定義が未適用なら、どの項目も
    /// `engine_stopped`。
    pub input: Option<InputSender>,
    /// 判定している Hub の id（`input` と同じく無ければ `None`）。
    pub hub_id: Option<String>,
    /// 確認のイベントを引く DB。
    pub pool: SqlitePool,
}

/// 本文。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AckRequest {
    pub items: Vec<AckItem>,
    #[serde(default, deserialize_with = "present_string")]
    actor: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    actor_id: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    terminal: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    request_id: Option<String>,
}

// serde の構造体が受け取れる位置指定の配列は使わせない。
// Value に一度集めると重複した欄を見落とすので、map を直接構造体に渡す。
struct AckBody(AckRequest);

impl<'de> Deserialize<'de> for AckBody {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = AckBody;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an ACK object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<AckBody, M::Error> {
                AckRequest::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(AckBody)
            }
        }
        d.deserialize_map(Object)
    }
}

// 欄の省略は None、明示した null は型の誤り。
fn present_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn valid_label(value: &str) -> bool {
    (1..=64).contains(&value.chars().count())
        && value.trim() == value
        && !value.chars().any(|c| {
            c.is_control()
                || matches!(c,
                    '\u{2028}' | '\u{2029}' | '\u{061c}' | '\u{200e}' | '\u{200f}'
                    | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

// actorId と requestId の形。
fn valid_ascii_id(value: &str) -> bool {
    (1..=64).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_graphic())
}

/// 確かめた主体と申告を合わせる。全項目を処理する前に 1 回だけ検査する。
impl AckActor {
    fn checked(operator: AckOperator, request: &AckRequest) -> Result<Self, &'static str> {
        let terminal = request.terminal.as_deref();
        if terminal.is_some_and(|v| !valid_label(v)) {
            return Err("terminal が正しくありません");
        }
        match operator {
            AckOperator::Session {
                account_uid,
                username,
            } => {
                if request.actor.is_some() || request.actor_id.is_some() {
                    return Err("セッションでは actor・actorId は指定できません");
                }
                Ok(Self::Session {
                    user: username,
                    account_id: None,
                    account_uid,
                    terminal: request.terminal.clone(),
                })
            }
            AckOperator::Scada { key_id, key_label } => {
                let actor = request
                    .actor
                    .as_deref()
                    .filter(|v| valid_label(v))
                    .ok_or("actor が無いか正しくありません")?;
                let terminal = terminal.ok_or("terminal が必要です")?;
                if request
                    .actor_id
                    .as_deref()
                    .is_some_and(|v| !valid_ascii_id(v))
                {
                    return Err("actorId が正しくありません");
                }
                Ok(Self::Scada {
                    user: actor.to_owned(),
                    scada_id: request.actor_id.clone(),
                    terminal: terminal.to_owned(),
                    key_id,
                    key_label,
                })
            }
        }
    }
}

/// 見ている回の 1 件。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AckItem {
    /// 警報の id。
    pub id: String,
    /// 見ている回。
    pub occurrence: String,
    /// 見ている回の再発報の数。
    pub recurrence: u32,
}

/// 1 件の結果（モジュール doc「本文と結果」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AckResult {
    Accepted,
    OtherOccurrence,
    AlreadyAcknowledged,
    NotFound,
    StoreError,
    EngineStopped,
    HubMismatch,
    InternalError,
}

/// 1 件の結果と、どの項目か。
#[derive(Debug, Clone, Serialize)]
pub struct AckItemResult {
    #[serde(flatten)]
    pub item: AckItem,
    pub result: AckResult,
    /// 送った回を確認したイベント（モジュール doc「確認した記録」）。
    pub acknowledgement: Option<Acknowledgement>,
}

/// 応答。
#[derive(Debug, Clone, Serialize)]
pub struct AckResponse {
    pub results: Vec<AckItemResult>,
}

/// ACK の口のルーター（`alarm.ack` で守る）。
pub fn router(state: AckState, auth: &Auth) -> Router {
    auth::protect(
        Router::new().route(ACK_PATH, post(ack)).with_state(state),
        AlarmPermission::Ack,
        auth,
    )
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorBody::BadRequest {
            message: message.into(),
        }),
    )
        .into_response()
}

async fn ack(
    State(state): State<AckState>,
    operator: AckOperator,
    body: Result<Json<AckBody>, JsonRejection>,
) -> Response {
    let request = match body {
        Ok(Json(AckBody(request))) => request,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    if request.items.is_empty() {
        return bad_request("items が空です");
    }
    if request.items.len() > MAX_ITEMS {
        return bad_request(format!("items は {MAX_ITEMS} 件までです"));
    }
    if request
        .request_id
        .as_deref()
        .is_some_and(|v| !valid_ascii_id(v))
    {
        return bad_request("requestId が正しくありません");
    }
    let actor = match AckActor::checked(operator, &request) {
        Ok(actor) => Arc::new(actor),
        Err(message) => return bad_request(message),
    };
    let request_id: Option<Arc<str>> = request.request_id.map(Into::into);
    let mut results = Vec::with_capacity(request.items.len());
    for item in request.items {
        let result = match &state.input {
            Some(input) => ack_one(input, &item, actor.clone(), request_id.clone()).await,
            None => AckResult::EngineStopped,
        };
        let acknowledgement = acknowledgement(&state, &item, result).await;
        results.push(AckItemResult {
            item,
            result,
            acknowledgement,
        });
    }
    Json(AckResponse { results }).into_response()
}

/// 判定が済んだ結果だけ、送った回の確認のイベントを引く。読めなくても受理は確定済みなので
/// `result` は変えない。
async fn acknowledgement(
    state: &AckState,
    item: &AckItem,
    result: AckResult,
) -> Option<Acknowledgement> {
    match result {
        AckResult::Accepted
        | AckResult::AlreadyAcknowledged
        | AckResult::OtherOccurrence
        | AckResult::NotFound => {}
        AckResult::StoreError
        | AckResult::EngineStopped
        | AckResult::HubMismatch
        | AckResult::InternalError => return None,
    }
    let read = store::read_acknowledgement(
        &state.pool,
        state.hub_id.as_deref()?,
        &item.id,
        &item.occurrence,
        item.recurrence,
    )
    .await;
    read.unwrap_or_else(|err| {
        eprintln!(
            "banto-alarm-server: ACK の記録を読めません: {:?}: {err}",
            item.id
        );
        None
    })
}

async fn ack_one(
    input: &InputSender,
    item: &AckItem,
    actor: Arc<AckActor>,
    request_id: Option<Arc<str>>,
) -> AckResult {
    let answer = input
        .request(AlarmInput::Ack {
            condition: item.id.clone(),
            occurrence: item.occurrence.clone(),
            recurrence: item.recurrence,
            actor,
            request_id,
        })
        .await;
    match answer {
        Ok(Some(outcome)) => match outcome {
            AckOutcome::Accepted => AckResult::Accepted,
            AckOutcome::OtherOccurrence => AckResult::OtherOccurrence,
            AckOutcome::AlreadyAcked => AckResult::AlreadyAcknowledged,
            AckOutcome::NotFound => AckResult::NotFound,
        },
        Err(RequestError::Process(ProcessError::Store(_))) => AckResult::StoreError,
        Err(RequestError::Process(ProcessError::HubMismatch)) => AckResult::HubMismatch,
        Err(RequestError::Closed | RequestError::Process(ProcessError::NotApplied)) => {
            AckResult::EngineStopped
        }
        Ok(None) | Err(RequestError::Process(ProcessError::Step(_))) => {
            eprintln!(
                "banto-alarm-server: ACK を判定できません（想定外）: {:?} {answer:?}",
                item.id
            );
            AckResult::InternalError
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ack_body_requires_an_object_with_unique_named_fields() {
        for body in [
            r#"[[], "operator", "id", "terminal"]"#,
            r#"{"items": [], "items":[]}"#,
            r#"{"items": [], "actor":"A", "actor":"B"}"#,
            r#"{"items": [], "terminal":"desk", "terminal":"panel"}"#,
            r#"{"items": [], "actorId":"one", "actorId":"two"}"#,
            r#"{"items": [], "actorId":null}"#,
            r#"{"items": [], "requestId":"one", "requestId":"two"}"#,
            r#"{"items": [], "requestId":null}"#,
        ] {
            assert!(serde_json::from_str::<AckBody>(body).is_err(), "{body}");
        }
    }

    #[test]
    fn scada_labels_count_scalars_and_refuse_control_characters() {
        for c in ('\0'..='\u{001f}')
            .chain('\u{7f}'..='\u{9f}')
            .chain(['\u{061c}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}'])
            .chain('\u{202a}'..='\u{202e}')
            .chain('\u{2066}'..='\u{2069}')
        {
            assert!(!valid_label(&format!("A{c}B")), "{c:?}");
        }
        assert!(!valid_label("　A"));
        assert!(!valid_label("A　"));
        assert!(valid_label(&"𠮷".repeat(64)));
        assert!(!valid_label(&"𠮷".repeat(65)));
        assert!(valid_label("運転員 01"));
    }
}
