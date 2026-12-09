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
//! 止まっている）・`hub_mismatch`（別の Hub を検出している間。下の「Hub の切断中」）・
//! `internal_error`（想定外。ふつうは起きない）。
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
//! ## 押した人（A8）
//!
//! [`AckOperator`]（`require_auth` が確かめたログインのセッションのアカウント）からだけ
//! 取る。本文・ヘッダーの利用者名は使わない。イベント（`events` の ACK の行）には、表示用の
//! 利用者名（banto の `users.username`。`actor`）、この DB の中のアカウントの id（`users.id`。
//! `actor_account_id`）、使い回さないアカウントの識別子（`users.account_uid`。
//! `actor_account_uid`）が残る。**長期の集約で操作者を同定する鍵は `actor_account_uid`**
//! （#1439 P4c-2、2026-12-09 オーナーのレビュー）。`users.id` は `AUTOINCREMENT` でも、古い
//! バックアップに戻すと採番が戻り、復元の後に作った別人と番号が重なりうる。履歴の id
//! （`history.history_id`）も復元で新しくなるので、応答の今の履歴の id を、復元の前に記録した
//! ACK の操作者の発行元としては扱わない。列の前に書いた行は NULL＝不明で、別人と結び付けない。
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
    /// 判定の入力の口（`hub_id` が無ければ `None`）。`None` か定義が未適用なら、どの項目も
    /// `engine_stopped`。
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
    HubMismatch,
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
            account_id: Some(operator.account_id),
            account_uid: Some(operator.account_uid.clone()),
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
