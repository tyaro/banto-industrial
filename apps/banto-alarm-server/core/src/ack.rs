//! ACK の口（P4c-1、設計 §6「P4c-1 で決めたこと」）。
//!
//! | 口 | 認証 | 中身 |
//! | --- | --- | --- |
//! | `POST /api/v1/alarms/ack` | `alarm.ack` を持つ**ログインのセッション**だけ（API キーは 403） | 下の本文 → 1 件ずつの結果 |
//!
//! ## 本文と結果
//!
//! ```json
//! { "items": [ { "id": "alarm-1", "occurrence": "0193…", "recurrence": 0 } ] }
//! ```
//!
//! 項目の名前は snapshot の condition（[`crate::alarms::ConditionView`]）の `id`・
//! `occurrence`・`recurrence` と同じ。画面は見ている回をそのまま送る（「すべて ACK」も
//! 見ている回の列）。項目は 1〜[`MAX_ITEMS`] 件。空・上限超え・形の誤り（知らない欄を
//! 含む。押した人の名前を本文で渡す形を受けないため）は 400 で、どの項目も当てない。
//!
//! 応答は 200 で、送った順に 1 件ずつの結果:
//!
//! ```json
//! { "results": [ { "id": "alarm-1", "occurrence": "0193…", "recurrence": 0, "result": "accepted" } ] }
//! ```
//!
//! `result` は [`AckResult`]: `accepted`（受理）・`other_occurrence`（別の回）・
//! `already_acknowledged`（確認済み）・`not_found`（無い）・`store_error`（履歴に書けない。
//! 状態は変わらない）・`engine_stopped`（Engine 停止中: 定義が未適用か判定の task が
//! 止まっている）・`internal_error`（想定外。ふつうは起きない）。
//!
//! ## 押した人（A8）
//!
//! [`AckOperator`]（`require_auth` が確かめたログインのセッションのアカウント）からだけ
//! 取る。本文・ヘッダーの利用者名は使わない。イベント（`events` の ACK の行の `actor`）には
//! そのアカウントの利用者名（banto の `users.username`。変えられない）が残る。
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

use crate::auth::{self, AckOperator, AlarmPermission, Auth};
use crate::runtime::{AlarmInput, InputSender, ProcessError, RequestError};

/// ACK の口のパス。
pub const ACK_PATH: &str = "/api/v1/alarms/ack";
/// 1 つの要求で受ける項目の上限（「すべて ACK」で画面の一覧をまとめて送れる程度）。
pub const MAX_ITEMS: usize = 1000;

/// ACK の口の状態。
#[derive(Clone)]
pub struct AckState {
    /// 判定の入力の口（定義が無ければ `None` で、どの項目も `engine_stopped`）。
    pub input: Option<InputSender>,
}

/// 本文。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AckRequest {
    pub items: Vec<AckItem>,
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
    InternalError,
}

/// 1 件の結果と、どの項目か。
#[derive(Debug, Clone, Serialize)]
pub struct AckItemResult {
    #[serde(flatten)]
    pub item: AckItem,
    pub result: AckResult,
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
    body: Result<Json<AckRequest>, JsonRejection>,
) -> Response {
    let request = match body {
        Ok(Json(request)) => request,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    if request.items.is_empty() {
        return bad_request("items が空です");
    }
    if request.items.len() > MAX_ITEMS {
        return bad_request(format!("items は {MAX_ITEMS} 件までです"));
    }
    let mut results = Vec::with_capacity(request.items.len());
    for item in request.items {
        let result = match &state.input {
            Some(input) => ack_one(input, &item, &operator).await,
            None => AckResult::EngineStopped,
        };
        results.push(AckItemResult { item, result });
    }
    Json(AckResponse { results }).into_response()
}

async fn ack_one(input: &InputSender, item: &AckItem, operator: &AckOperator) -> AckResult {
    let answer = input
        .request(AlarmInput::Ack {
            condition: item.id.clone(),
            occurrence: item.occurrence.clone(),
            recurrence: item.recurrence,
            user: operator.username.clone(),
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
        Err(RequestError::Closed) => AckResult::EngineStopped,
        Ok(None) | Err(RequestError::Process(ProcessError::Step(_))) => {
            eprintln!(
                "banto-alarm-server: ACK を判定できません（想定外）: {:?} {answer:?}",
                item.id
            );
            AckResult::InternalError
        }
    }
}
