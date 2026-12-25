//! `POST /api/v1/values/read-now`(#1670 の 3、docs/hub/read-now-together-design.md): 複数の
//! タグを、PLC への 1 回の要求と応答で読めたときだけ返す。
//!
//! 本体は [`crate::read_path::together`]。ここが持つのは、本文の形・キーの権限・応答の形だけ。
//! POST だが読取りなので、認証は `GET .../read-now` と同じ扱いにする
//! (`tag_space::require_tag_space_auth` が [`READ_TOGETHER_PATH`] を書込みの口から外す)。

use axum::extract::rejection::JsonRejection;

use super::tag_space::read_now_status;
use super::{
    forbidden_response, ApiKeyContext, Deserialize, Extension, IntoResponse, Json, Response,
    Serialize, State, StatusCode, TagSpaceState, ToSchema,
};
use crate::api_keys::HubScopeChecks;
use crate::read_path::together::{
    check_tags, execute_read_together, ReadGeneration, TogetherReason, TogetherRejection,
};
use crate::read_path::{plc_value_to_json, ReadNowRejection, ReadNowValue};

pub(super) const READ_TOGETHER_PATH: &str = "/api/v1/values/read-now";

/// `POST /api/v1/values/read-now` の request body。
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadTogetherRequest {
    /// 外部名 `{connection}.{group}.{tag}`。1〜64 件、重複なし、同じ 1 つの PLC 接続の
    /// タグだけ。
    // リテラルしか書けないため、`MAX_READ_TOGETHER_TAGS` と一致させること
    // (`the_schema_states_the_limit` が固定している)。
    #[schema(min_items = 1, max_items = 64)]
    tags: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub(super) struct ReadTogetherValue {
    tag: String,
    /// 単票の `GET .../read-now` の `v` と同じ(数値は工学値)。
    v: serde_json::Value,
}

/// `POST /api/v1/values/read-now` の応答。
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct ReadTogetherResponse {
    /// Hub が読み終えて応答を作った時刻(ミリ秒 epoch)。PLC が値を採った時刻ではない。
    t: i64,
    /// 要求の順で、必ず全件。
    values: Vec<ReadTogetherValue>,
}

impl From<ReadNowValue> for ReadTogetherValue {
    fn from(value: ReadNowValue) -> Self {
        Self {
            v: plc_value_to_json(&value.value),
            tag: value.tag,
        }
    }
}

impl IntoResponse for TogetherRejection {
    fn into_response(self) -> Response {
        let status = match &self.reason {
            TogetherReason::InvalidTags(_)
            | TogetherReason::DifferentConnections
            | TogetherReason::NotOneRequest => StatusCode::UNPROCESSABLE_ENTITY,
            TogetherReason::Read(rejection) => read_now_status(rejection),
            TogetherReason::Unsupported => StatusCode::NOT_IMPLEMENTED,
            TogetherReason::TargetChanged => StatusCode::CONFLICT,
        };
        let mut body = serde_json::json!({ "error": self.rest_error_code() });
        if let Some(detail) = self.detail() {
            body["detail"] = detail.into();
        }
        if let Some(tag) = self.tag {
            body["tag"] = tag.into();
        }
        (status, Json(body)).into_response()
    }
}

/// `POST /api/v1/values/read-now` - 複数のタグを、PLC への 1 回の要求と応答で読めたときだけ返す。
///
/// 1 回にまとまらないとき、1 件でも読めないタグがあるときは、何も読まずに断る。一部だけ
/// 読めた場合も値は返さない。約束するのは 1 回の要求と応答で読んだことまでで、PLC の同じ
/// スキャンの値であることは約束しない。権限と公開の扱いは `GET /api/v1/values/{tag}/read-now`
/// と同じ。失敗の本文は `error`・`detail` と、原因が 1 件に決まるときは `tag`。
#[utoipa::path(
    post,
    path = "/api/v1/values/read-now",
    request_body = ReadTogetherRequest,
    responses(
        (status = 200, description = "全部のタグの値", body = ReadTogetherResponse),
        (status = 403, description = "読取りの権限が無い"),
        (status = 404, description = "not_found（無い、または公開していないタグ）"),
        (status = 409, description = "read_target_changed（適用していない設定の変更があり何も読んでいない、または読む間に設定か運転が変わった）"),
        (status = 422, description = "invalid_read_tags（件数・重複・知らない欄）/ not_plc_backed / invalid_address / different_connections / not_one_request（1 回の要求にまとまらない。何も読んでいない）"),
        (status = 501, description = "read_unsupported_protocol / read_together_unsupported（接続のドライバが対応していない）"),
        (status = 502, description = "read_failed（PLC から読めない）"),
        (status = 503, description = "no_session（収集のセッションが無い）"),
    ),
    tag = "tag-space",
)]
pub(super) async fn v1_values_read_together(
    State(state): State<TagSpaceState>,
    ctx: Option<Extension<ApiKeyContext>>,
    body: Result<Json<ReadTogetherRequest>, JsonRejection>,
) -> Response {
    let tags = match body {
        Ok(Json(body)) => body.tags,
        // JSON としては読めたが、欄が違う。
        Err(JsonRejection::JsonDataError(err)) => {
            return TogetherRejection::from(TogetherReason::InvalidTags(err.body_text()))
                .into_response()
        }
        Err(other) => return other.into_response(),
    };
    if let Err(reason) = check_tags(&tags) {
        return TogetherRejection::from(reason).into_response();
    }
    let generation = ReadGeneration::capture(&state.manager, &state.controller);
    let view = state.manager.rest_catalog(ctx.is_some());
    for tag in &tags {
        if view.get(tag).is_none() {
            return TogetherRejection::at(tag, ReadNowRejection::NotFound).into_response();
        }
        if ctx.as_ref().is_some_and(|ctx| !ctx.can_read_value(tag)) {
            return forbidden_response();
        }
    }
    let read = execute_read_together(
        &state.manager,
        &state.controller,
        &tags,
        view.as_map(),
        generation,
    )
    .await;
    match read {
        Ok(values) => Json(ReadTogetherResponse {
            t: state.manager.clock().now_ms(),
            values: values.into_iter().map(Into::into).collect(),
        })
        .into_response(),
        Err(rejection) => rejection.into_response(),
    }
}
