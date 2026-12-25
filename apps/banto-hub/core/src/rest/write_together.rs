//! `POST /api/v1/values/write-together`(#1668、docs/hub/write-together-design.md): 複数の
//! タグを、PLC への 1 回の書込み要求で書けるときだけ書く。
//!
//! 関門・監査・送信は [`crate::write_path::together`] にある。REST の前段(セッション token の
//! 拒否・キーのスコープ・終了中の 503)は順番書き([`super::write_sequence`])と同じ関数を使う。
//! まとめ書き(`/api/v1/values/batch`)に欄を足さず口を分けたのは、古い Hub が知らない欄を
//! 無視して分けて書くのを避けるため。

use super::write_sequence::{
    aborted_response, invalid_response, missing_scope_response, shutting_down, SequenceTagValue,
};
use super::{
    session_token_cannot_write_response, ApiKeyContext, Deserialize, Extension, IntoResponse, Json,
    Response, Serialize, State, StatusCode, ToSchema, WriteState,
};
use crate::write_path::together::{
    execute_write_together, TogetherEntry, TogetherReport, TogetherRequest,
};
use crate::write_path::{ExternalChannel, WriteDeps, WriteMeta};

/// `POST /api/v1/values/write-together` の request body。
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteTogetherRequest {
    /// 1〜64 件、同じ 1 つの PLC 接続のタグだけで、同じタグは 1 回だけ。
    // リテラルしか書けないため、`MAX_WRITE_TOGETHER` と一致させること
    // (`the_together_schema_states_the_limit` が固定している)。
    #[schema(min_items = 1, max_items = 64)]
    writes: Vec<SequenceTagValue>,
    /// 単票の書込みと同じ。全部の監査の行に付く。
    #[serde(default)]
    correlation_id: Option<String>,
    /// 単票の書込みと同じ(自己申告)。全部の監査の行に付く。
    #[serde(default)]
    on_behalf_of: Option<String>,
}

/// `writes` の 1 件。結果は全件で 1 つ(`outcome`)なので、件ごとの状態は無い。
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct TogetherEntryResponse {
    tag: String,
    /// 断った理由がこの件に決まるときと、ほかの件のせいで書かなかったとき。
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// 監査の行の `id`。送る前の検査で断った件には無い。
    #[serde(skip_serializing_if = "Option::is_none")]
    audit_id: Option<i64>,
}

/// `POST /api/v1/values/write-together` の応答。
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct WriteTogetherResponse {
    /// `completed` / `rejected`(書込みの要求を送っていない)/ `uncertain`(送ったが、成功と
    /// 言えない。読んで確かめる。自動で再送しない)。
    outcome: &'static str,
    /// 全体の理由。件ごとの理由だけのときは無く、`writes[]` にある。
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    /// 要求の順。
    writes: Vec<TogetherEntryResponse>,
}

impl From<TogetherEntry> for TogetherEntryResponse {
    fn from(entry: TogetherEntry) -> Self {
        Self {
            tag: entry.tag,
            error: entry.error,
            detail: entry.detail,
            audit_id: entry.audit_id,
        }
    }
}

impl From<TogetherReport> for WriteTogetherResponse {
    fn from(report: TogetherReport) -> Self {
        Self {
            outcome: report.outcome.as_str(),
            error: report.error,
            detail: report.detail,
            writes: report.writes.into_iter().map(Into::into).collect(),
        }
    }
}

/// `POST /api/v1/values/write-together` - 複数のタグを PLC への 1 回の書込み要求で書く。
///
/// API キー専用。権限と事前の検査はまとめ書き(`/api/v1/values/batch`)と同じで、1 件でも
/// 通らないか、1 回の要求にまとまらなければ、何も書かない。結果は全件で 1 つで、書込みの要求を
/// 送った後に成功と言えなければ、PLC が異常を返したときも `uncertain`。自動で再送しない。
/// 接続ごとの対応は `GET /api/v1/tags` の `write_together` で分かる。ワードの中のビットを書くと、
/// 読んでから書くまでの間に PLC が同じワードへ加えた変更を消すことがある(ビットデバイスを
/// ワードの値と混ぜたときの、同じ 16 点も)。同じスキャンで反映されることは約束しない。
/// 模擬の接続は書く範囲の重なりと SLMP のランダム書込みの上限を調べないので、`completed` でも
/// 実機の接続で 1 回にまとまる保証にはならない。
#[utoipa::path(
    post,
    path = "/api/v1/values/write-together",
    request_body = WriteTogetherRequest,
    responses(
        (status = 200, description = "書けたかどうかは outcome を参照", body = WriteTogetherResponse),
        (status = 403, description = "missing_write_scope（旧方式で1件でもスコープ不足）/ session_token_cannot_write"),
        (status = 422, description = "要求の形の誤り（invalid_write_together（件数）・重複・知らない欄・correlation_id・on_behalf_of）。何も書かない"),
        (status = 503, description = "Hub の終了中（何も書かない）"),
    ),
    tag = "tag-space",
)]
pub(super) async fn v1_write_values_together(
    State(state): State<WriteState>,
    ctx: Option<Extension<ApiKeyContext>>,
    Json(body): Json<WriteTogetherRequest>,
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
    let writes = body.writes.into_iter().map(SequenceTagValue::into_pair);
    let request = match TogetherRequest::new(writes.collect()) {
        Ok(request) => request,
        Err(invalid) => return invalid_response(invalid),
    };
    if let Some(refused) = missing_scope_response(&state, &ctx, request.write_tags(), &meta) {
        return refused;
    }

    // 呼び手が切れても、始めた書込みと監査の確定は最後まで行う(順番書きと同じ)。
    let detached = state.manager.detached().clone();
    let Some(run) = detached.spawn(async move {
        let deps = WriteDeps {
            manager: state.manager.as_ref(),
            collection_controller: state.collection_controller.as_deref(),
            write_audit: &state.write_audit,
            write_control: state.write_control.as_ref(),
        };
        execute_write_together(&deps, &ctx, ExternalChannel::Rest, request, &meta).await
    }) else {
        return shutting_down();
    };
    match run.await {
        Ok(report) => Json(WriteTogetherResponse::from(report)).into_response(),
        Err(err) => aborted_response(err),
    }
}
