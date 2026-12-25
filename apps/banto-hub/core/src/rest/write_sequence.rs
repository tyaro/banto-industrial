//! `POST /api/v1/values/sequence`(#1669、docs/hub/write-sequence-design.md): 要求の順に
//! 1 件ずつ書き、失敗したら止める。
//!
//! 関門・監査・送信は [`crate::write_path::sequence`] にある。ここが持つのは REST の前段
//! (セッション token の拒否・本文の形・キーのスコープ)と応答の形だけ。まとめ書きに欄を
//! 足さず口を分けたのは、古い Hub が知らない欄を無視して順番を守らずに書くのを避けるため。

use super::{
    forbidden_response, missing_write_scope_response, parse_requested_value,
    session_token_cannot_write_response, ApiKeyContext, Deserialize, Extension, IntoResponse, Json,
    Response, Serialize, State, StatusCode, ToSchema, WriteState,
};
use crate::api_keys::HubScopeChecks;
use crate::write_path::sequence::{
    execute_write_sequence, SequenceEntry, SequenceInvalid, SequenceReport, SequenceRequest,
};
use crate::write_path::{ExternalChannel, RequestedValue, WriteDeps, WriteMeta};

/// タグと値の組(`writes` の 1 件と `only_if`)。1 回の要求で書く口も使う。
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SequenceTagValue {
    /// 外部名 `{connection}.{group}.{tag}`。
    tag: String,
    /// 工学値。数値タグには数値、bit タグには真偽値、string タグには文字列。
    v: serde_json::Value,
}

/// `POST /api/v1/values/sequence` の request body。
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteSequenceRequest {
    /// 書く順。1〜16 件、同じ 1 つの PLC 接続のタグだけで、同じタグは 1 回だけ。
    // リテラルしか書けないため、`MAX_SEQUENCE_WRITES` と一致させること
    // (`the_sequence_schema_states_the_limit` が固定している)。
    #[schema(min_items = 1, max_items = 16)]
    writes: Vec<SequenceTagValue>,
    /// 書き始める直前に PLC から読み、値が同じときだけ書く。`writes` と同じ接続の、
    /// bit か、スケーリングの無い 16・32 bit の整数のタグ。
    #[serde(default)]
    only_if: Option<SequenceTagValue>,
    /// 単票の書込みと同じ。全部の監査の行に付く。
    #[serde(default)]
    correlation_id: Option<String>,
    /// 単票の書込みと同じ(自己申告)。全部の監査の行に付く。
    #[serde(default)]
    on_behalf_of: Option<String>,
}

/// 1 件の結果。
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct SequenceEntryResponse {
    tag: String,
    /// `ok` / `failed`(書けていないことが確か)/ `uncertain`(効いたかもしれない。読んで
    /// 確かめる。自動で再送しない)/ `not_sent`。
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// 監査の行の `id`。送る前の検査で断った件には無い。
    #[serde(skip_serializing_if = "Option::is_none")]
    audit_id: Option<i64>,
}

/// `POST /api/v1/values/sequence` の応答。
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct WriteSequenceResponse {
    /// `completed` / `stopped` / `condition_not_met` / `condition_unreadable` / `rejected`。
    outcome: &'static str,
    /// 全体の理由。1 件だけの理由は `writes[]` にある。
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// `condition_not_met` のときの、`only_if` のタグの今の値。
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<serde_json::Value>,
    /// 要求の順。
    writes: Vec<SequenceEntryResponse>,
}

impl From<SequenceEntry> for SequenceEntryResponse {
    fn from(entry: SequenceEntry) -> Self {
        Self {
            tag: entry.tag,
            state: entry.state.as_str(),
            error: entry.error,
            detail: entry.detail,
            audit_id: entry.audit_id,
        }
    }
}

impl From<SequenceReport> for WriteSequenceResponse {
    fn from(report: SequenceReport) -> Self {
        Self {
            outcome: report.outcome.as_str(),
            error: report.error,
            detail: report.detail,
            current: report
                .current
                .as_ref()
                .map(crate::read_path::plc_value_to_json),
            writes: report.writes.into_iter().map(Into::into).collect(),
        }
    }
}

/// 終了中の 503。共用の応答には `error` が無く、呼び手(`banto-tagclient`)が「何も
/// 送っていない」と判別できないので、この口は機械コードを付ける。
pub(super) fn shutting_down() -> Response {
    let body = serde_json::json!({ "error": "shutting_down", "detail": "Hub の終了中です" });
    (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
}

pub(super) fn invalid_response(invalid: SequenceInvalid) -> Response {
    let body = serde_json::json!({ "error": invalid.error, "detail": invalid.detail });
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

impl SequenceTagValue {
    pub(super) fn into_pair(self) -> (String, Option<RequestedValue>) {
        let value = parse_requested_value(&self.v);
        (self.tag, value)
    }
}

/// 1 件でも書込みのスコープが無ければ、まとめ書きと同じく全体を断る応答。足りない件は
/// 監査に残す。
pub(super) fn missing_scope_response<'a>(
    state: &WriteState,
    ctx: &ApiKeyContext,
    tags: impl Iterator<Item = &'a str>,
    meta: &WriteMeta,
) -> Option<Response> {
    let mut scope_missing = false;
    for tag in tags.filter(|tag| !ctx.has_write_scope(tag)) {
        scope_missing = true;
        crate::write_path::record_missing_write_scope(
            state.manager.as_ref(),
            &state.write_audit,
            ctx,
            ExternalChannel::Rest,
            tag,
            meta,
        );
    }
    scope_missing.then(missing_write_scope_response)
}

/// 切り離した書込みのタスクが panic した。
pub(super) fn aborted_response(err: tokio::task::JoinError) -> Response {
    eprintln!("banto-hub: 書込みの処理が異常終了しました: {err}");
    let body = serde_json::json!({
        "error": "internal",
        "detail": "書込みの処理が異常終了しました。書けたかどうかは監査と読取りで確かめてください",
    });
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
}

/// `POST /api/v1/values/sequence` - 要求の順に 1 件ずつ書き、失敗したら止める。
///
/// API キー専用。権限と事前の検査はまとめ書き(`/api/v1/values/batch`)と同じで、1 件でも
/// 通らなければ何も書かない。前の 1 件が成功と分かるまで次を送らず、失敗か結果不明なら
/// 残りを送らない。その間、同じ接続の収集とほかの書込みは入らない。途中で止まっても
/// 書いた分は戻さず、自動で再送もしない。途中で書込みの受付停止か Hub の終了が始まったら、
/// まだ送っていない件は送らない。Hub を通らない書込みは防げない。
#[utoipa::path(
    post,
    path = "/api/v1/values/sequence",
    request_body = WriteSequenceRequest,
    responses(
        (status = 200, description = "書けたかどうかは outcome と writes[].state を参照", body = WriteSequenceResponse),
        (status = 403, description = "missing_write_scope（旧方式で1件でもスコープ不足）/ session_token_cannot_write / only_if のタグを読む権限が無い"),
        (status = 422, description = "要求の形の誤り（件数・重複・知らない欄・only_if の型や値・correlation_id・on_behalf_of）。何も書かない"),
        (status = 503, description = "Hub の終了中（何も書かない）"),
    ),
    tag = "tag-space",
)]
pub(super) async fn v1_write_values_sequence(
    State(state): State<WriteState>,
    ctx: Option<Extension<ApiKeyContext>>,
    Json(body): Json<WriteSequenceRequest>,
) -> Response {
    let Some(Extension(ctx)) = ctx else {
        return session_token_cannot_write_response();
    };
    let meta = match WriteMeta::parse(body.correlation_id, body.on_behalf_of) {
        Ok(meta) => meta,
        Err(rejection) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(rejection.to_json())).into_response()
        }
    };
    let request = match SequenceRequest::new(
        body.writes
            .into_iter()
            .map(SequenceTagValue::into_pair)
            .collect(),
        body.only_if.map(SequenceTagValue::into_pair),
    ) {
        Ok(request) => request,
        Err(invalid) => return invalid_response(invalid),
    };

    if let Some(refused) = missing_scope_response(&state, &ctx, request.write_tags(), &meta) {
        return refused;
    }
    if request
        .condition_tag()
        .is_some_and(|tag| !ctx.can_read_value(tag))
    {
        return forbidden_response();
    }

    // 呼び手が切れてこの future が捨てられても、始めた書込みと監査の確定は最後まで行う。
    // 終了の待ちに数え、受付を閉じた後は 503（`crate::detached`）。
    let detached = state.manager.detached().clone();
    let Some(run) = detached.spawn(async move {
        let deps = WriteDeps {
            manager: state.manager.as_ref(),
            collection_controller: state.collection_controller.as_deref(),
            write_audit: &state.write_audit,
            write_control: state.write_control.as_ref(),
        };
        execute_write_sequence(&deps, &ctx, ExternalChannel::Rest, request, &meta).await
    }) else {
        return shutting_down();
    };
    match run.await {
        Ok(Ok(report)) => Json(WriteSequenceResponse::from(report)).into_response(),
        Ok(Err(invalid)) => invalid_response(invalid),
        Err(err) => aborted_response(err),
    }
}
