//! `/api/reports/*`（#1232 段 1a、帳票（日報・月報・年報）の定義。docs/chronogazer/report-design.md §3）。
//!
//! | Method | Path                          | Body                     | Response |
//! |--------|-------------------------------|--------------------------|----------|
//! | GET    | `/api/reports`                | -                        | `ReportSummary[]`（viewer 以上、名前順） |
//! | POST   | `/api/reports`                | `ReportPayload`          | `Report`（editor 以上） |
//! | GET    | `/api/reports/{id}`           | -                        | `Report`（viewer 以上） |
//! | PUT    | `/api/reports/{id}`           | `ReportPayload`          | `Report`（editor 以上。全項目置換。版の食い違いは `409`） |
//! | DELETE | `/api/reports/{id}`           | -                        | 204（editor 以上） |
//! | POST   | `/api/reports/{id}/duplicate` | `ReportDuplicatePayload` | `Report`（editor 以上。名前を変えて複製） |
//! | GET    | `/api/reports/{id}/daily?date=YYYY-MM-DD` | - | `DailyReportTable`（viewer 以上。段 2c-1、日報の計算） |
//! | GET    | `/api/reports/{id}/monthly?month=YYYY-MM` | - | `MonthlyReportTable`（viewer 以上。段 3b、月報の計算） |
//! | GET    | `/api/reports/{id}/yearly?year=YYYY` | - | `YearlyReportTable`（viewer 以上。段 3b、年報の計算。`year` は始まりの月がある年） |
//!
//! 作法は `rest::tag_integration` と同じ（読み取りはルーター全体の
//! [`require_session_or_api_key`]、書き込みは [`ReportOps`] で editor 以上 / `config`。
//! 拒否は `denied` で監査、成功した書き込みだけ監査する。`resource: "reports"`、
//! `origin: "rest"`）。検証は `crate::reports` の 1 か所で、Tauri の `reports_*` コマンドも
//! 同じサービス・同じ検証を通る。版の食い違いは `409 Conflict`（本文は `kind: "validation"`、
//! `field_errors` の `expectedRevision`）。MCP には出さない（設計書 §10 の 13）。
//!
//! 日報・月報・年報の計算が締めた日の元を読めずに断る 422 だけは、本文に
//! `code: "source_unreadable"` を足す（日付の誤りなどと文言を読まずに見分けるため。#1628）。

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use banto_core::{BantoError, ErrorBody};
use banto_server::{ApiError, AuthState};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{require_session_or_api_key, Actor, RevisionConflictRejection};
use crate::audit::AuditLogService;
use crate::collect::{CollectorService, ReportReadError};
use crate::ops::{require_configure, Via};
use crate::reports::compute::{
    parse_report_date, parse_report_month, parse_report_year, DailyReportTable, MonthlyReportTable,
    YearlyReportTable,
};
use crate::reports::{
    audit_detail, Report, ReportDuplicatePayload, ReportPayload, ReportService, ReportSummary,
    AUDIT_RESOURCE,
};

/// 書き込みの権限の確かめ・監査を持つ状態。
#[derive(Clone)]
pub(crate) struct ReportOps {
    pub(crate) reports: ReportService,
    pub(crate) audit: AuditLogService,
    /// 日報の計算（2 段目つきの読み出しと長い読み出しの絞りを持つ）。
    pub(crate) collect: CollectorService,
}

impl ReportOps {
    pub(crate) async fn create(
        &self,
        actor: &Actor,
        via: &Via<'_>,
        payload: &ReportPayload,
    ) -> Result<Report, BantoError> {
        require_configure(actor, &self.audit, via, AUDIT_RESOURCE).await?;
        let created = self.reports.create(payload).await?;
        actor
            .record(
                &self.audit,
                via.origin(),
                "create",
                AUDIT_RESOURCE,
                Some(&created.id.to_string()),
                Some(audit_detail(&created)),
            )
            .await;
        Ok(created)
    }

    pub(crate) async fn update(
        &self,
        actor: &Actor,
        via: &Via<'_>,
        id: i64,
        payload: &ReportPayload,
    ) -> Result<Report, BantoError> {
        require_configure(actor, &self.audit, via, AUDIT_RESOURCE).await?;
        let updated = self.reports.update(id, payload).await?;
        actor
            .record(
                &self.audit,
                via.origin(),
                "update",
                AUDIT_RESOURCE,
                Some(&id.to_string()),
                Some(audit_detail(&updated)),
            )
            .await;
        Ok(updated)
    }

    pub(crate) async fn delete(
        &self,
        actor: &Actor,
        via: &Via<'_>,
        id: i64,
    ) -> Result<(), BantoError> {
        require_configure(actor, &self.audit, via, AUDIT_RESOURCE).await?;
        let name = self.reports.delete(id).await?;
        actor
            .record(
                &self.audit,
                via.origin(),
                "delete",
                AUDIT_RESOURCE,
                Some(&id.to_string()),
                Some(json!({ "name": name })),
            )
            .await;
        Ok(())
    }

    pub(crate) async fn duplicate(
        &self,
        actor: &Actor,
        via: &Via<'_>,
        id: i64,
        name: &str,
    ) -> Result<Report, BantoError> {
        require_configure(actor, &self.audit, via, AUDIT_RESOURCE).await?;
        let copy = self.reports.duplicate(id, name).await?;
        let mut detail = audit_detail(&copy);
        detail["copiedFrom"] = json!(id);
        actor
            .record(
                &self.audit,
                via.origin(),
                "create",
                AUDIT_RESOURCE,
                Some(&copy.id.to_string()),
                Some(detail),
            )
            .await;
        Ok(copy)
    }
}

#[utoipa::path(
    get,
    path = "/api/reports",
    tag = "reports",
    operation_id = "reports_list",
    summary = "帳票の一覧",
    description = "帳票（日報・月報・年報）の定義の一覧（名前順）。読み取り（`read` キーで足りる）。",
    responses(
        (status = 200, description = "帳票の一覧", body = Vec<ReportSummary>),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn list(
    State(state): State<ReportOps>,
) -> Result<Json<Vec<ReportSummary>>, ApiError> {
    Ok(Json(state.reports.list().await?))
}

#[utoipa::path(
    get,
    path = "/api/reports/{id}",
    tag = "reports",
    operation_id = "reports_get",
    summary = "帳票の取得",
    description = "帳票 1 件の定義（ページ・項目つき）。読み取り（`read` キーで足りる）。",
    params(("id" = i64, Path, description = "対象の id")),
    responses(
        (status = 200, description = "帳票の定義", body = Report),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
        (status = 404, description = "指定の id が無い"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn get_one(
    State(state): State<ReportOps>,
    Path(id): Path<i64>,
) -> Result<Json<Report>, ApiError> {
    Ok(Json(state.reports.get(id).await?))
}

#[utoipa::path(
    post,
    path = "/api/reports",
    tag = "reports",
    operation_id = "reports_create",
    summary = "帳票の作成",
    description = "帳票の定義を作る。書き込み（`config` キーが要る）。成功した書き込みは監査ログに残る。",
    request_body = ReportPayload,
    responses(
        (status = 200, description = "作った帳票", body = Report),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "`read` キー（`config` スコープが無い）、または editor 未満のロール"),
        (status = 422, description = "入力の検証エラー（`field_errors` に項目ごとの理由）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn create(
    State(state): State<ReportOps>,
    actor: Actor,
    Json(payload): Json<ReportPayload>,
) -> Result<Json<Report>, ApiError> {
    let created = state
        .create(
            &actor,
            &Via::Rest {
                method: "POST",
                path: "/api/reports",
            },
            &payload,
        )
        .await?;
    Ok(Json(created))
}

#[utoipa::path(
    put,
    path = "/api/reports/{id}",
    tag = "reports",
    operation_id = "reports_update",
    summary = "帳票の更新",
    description = "帳票の定義を更新する（ページ・項目を含め全項目を送る。版 `expectedRevision` は必須で、無い更新は 409 で断る）。書き込み（`config` キーが要る）。成功した書き込みは監査ログに残る。",
    params(("id" = i64, Path, description = "対象の id")),
    request_body = ReportPayload,
    responses(
        (status = 200, description = "更新後の帳票", body = Report),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "`read` キー（`config` スコープが無い）、または editor 未満のロール"),
        (status = 404, description = "指定の id が無い"),
        (status = 422, description = "入力の検証エラー（`field_errors` に項目ごとの理由）"),
        (status = 409, description = "`expectedRevision` が古い、または無い（更新では必須。他で先に更新された。本文は `kind: validation`、`field_errors` の `expectedRevision`）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn update(
    State(state): State<ReportOps>,
    actor: Actor,
    Path(id): Path<i64>,
    Json(payload): Json<ReportPayload>,
) -> Result<Json<Report>, RevisionConflictRejection> {
    let updated = state
        .update(
            &actor,
            &Via::Rest {
                method: "PUT",
                path: "/api/reports/{id}",
            },
            id,
            &payload,
        )
        .await?;
    Ok(Json(updated))
}

#[utoipa::path(
    delete,
    path = "/api/reports/{id}",
    tag = "reports",
    operation_id = "reports_delete",
    summary = "帳票の削除",
    description = "帳票の定義を削除する（ページ・項目も消える）。書き込み（`config` キーが要る）。成功した書き込みは監査ログに残る。",
    params(("id" = i64, Path, description = "対象の id")),
    responses(
        (status = 204, description = "削除した"),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "`read` キー（`config` スコープが無い）、または editor 未満のロール"),
        (status = 404, description = "指定の id が無い"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn delete(
    State(state): State<ReportOps>,
    actor: Actor,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .delete(
            &actor,
            &Via::Rest {
                method: "DELETE",
                path: "/api/reports/{id}",
            },
            id,
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/api/reports/{id}/duplicate",
    tag = "reports",
    operation_id = "reports_duplicate",
    summary = "帳票の写し",
    description = "帳票の定義を、名前を変えて複製する。書き込み（`config` キーが要る）。成功した書き込みは監査ログに残る。",
    params(("id" = i64, Path, description = "写しの元の id")),
    request_body = ReportDuplicatePayload,
    responses(
        (status = 200, description = "作った写し", body = Report),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "`read` キー（`config` スコープが無い）、または editor 未満のロール"),
        (status = 404, description = "指定の id が無い"),
        (status = 422, description = "名前の検証エラー（空・重複）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn duplicate(
    State(state): State<ReportOps>,
    actor: Actor,
    Path(id): Path<i64>,
    Json(payload): Json<ReportDuplicatePayload>,
) -> Result<Json<Report>, ApiError> {
    let copy = state
        .duplicate(
            &actor,
            &Via::Rest {
                method: "POST",
                path: "/api/reports/{id}/duplicate",
            },
            id,
            &payload.name,
        )
        .await?;
    Ok(Json(copy))
}

/// 締めた日の元を読めない 422 の本文の `code`。
const SOURCE_UNREADABLE_CODE: &str = "source_unreadable";

/// 日報・月報・年報の読み出しの失敗。読めない元だけ、422 の本文の一番上に `code` を足す。
pub(super) enum ReportReadRejection {
    Api(ApiError),
    SourceUnreadable(BantoError),
}

impl From<BantoError> for ReportReadRejection {
    fn from(err: BantoError) -> Self {
        Self::Api(ApiError(err))
    }
}

impl From<ReportReadError> for ReportReadRejection {
    fn from(err: ReportReadError) -> Self {
        match err {
            ReportReadError::SourceUnreadable(err) => Self::SourceUnreadable(err),
            ReportReadError::Other(err) => err.into(),
        }
    }
}

impl IntoResponse for ReportReadRejection {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Body {
            #[serde(flatten)]
            error: ErrorBody,
            code: &'static str,
        }
        match self {
            Self::Api(err) => err.into_response(),
            Self::SourceUnreadable(err) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(Body {
                    error: ErrorBody::from(&err),
                    code: SOURCE_UNREADABLE_CODE,
                }),
            )
                .into_response(),
        }
    }
}

/// `GET /api/reports/{id}/daily` のクエリ。
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
pub(super) struct DailyQuery {
    /// 対象の日（ローカルの日付、`YYYY-MM-DD`）。必須。省略は形の誤りと同じ `date` の 422
    /// （抽出器の 400 でなく、ハンドラで同じ検証を通すため `Option` で受ける）。
    #[param(required = true, nullable = false)]
    date: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/reports/{id}/daily",
    tag = "reports",
    operation_id = "reports_daily",
    summary = "日報の計算",
    description = "日報の帳票 `id` の `date`（ローカルの日付）の表を、2 段目の 1 時間の集計から計算して返す（締めた日は 2 段目、当日は生の値から）。読み取り（`read` キーで足りる）。1 時間ごとの行・項目ごとの末尾の行・注記を返し、記録の無い行・一部欠けた行は印を付ける。2 段目の元が読めないときは 422。",
    params(("id" = i64, Path, description = "日報の帳票の id"), DailyQuery),
    responses(
        (status = 200, description = "日報の表", body = DailyReportTable),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
        (status = 404, description = "指定の id が無い"),
        (status = 422, description = "日報の帳票でない・日付の誤り・UTC からのずれに秒の端数がある日・2 段目の元が読めない（`field_errors` に理由。元が読めないときだけ本文に `code: \"source_unreadable\"` が付く）"),
        (status = 500, description = "レジストリ・データファイルを読み出せない・時間切れ（理由はサーバーのログ）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn daily(
    State(state): State<ReportOps>,
    Path(id): Path<i64>,
    Query(query): Query<DailyQuery>,
) -> Result<Json<DailyReportTable>, ReportReadRejection> {
    let date = parse_report_date(query.date.as_deref().unwrap_or(""))?;
    Ok(Json(state.collect.report_daily(id, date).await?))
}

/// `GET /api/reports/{id}/monthly` のクエリ。
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
pub(super) struct MonthlyQuery {
    /// 対象の年月（ローカル、`YYYY-MM`）。必須。省略は形の誤りと同じ `month` の 422。
    #[param(required = true, nullable = false)]
    month: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/reports/{id}/monthly",
    tag = "reports",
    operation_id = "reports_monthly",
    summary = "月報の計算",
    description = "月報の帳票 `id` の `month`（ローカルの年月）の表を、2 段目の 1 時間の集計から計算して返す（各日 1 行。締めた日は 2 段目、当日は生の値から）。読み取り（`read` キーで足りる）。記録の無い欄・一部欠けた欄は印を付ける。2 段目の元が読めないときは 422（記録が無いのは 200 で `noRecord`）。",
    params(("id" = i64, Path, description = "月報の帳票の id"), MonthlyQuery),
    responses(
        (status = 200, description = "月報の表", body = MonthlyReportTable),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
        (status = 404, description = "指定の id が無い"),
        (status = 422, description = "月報の帳票でない・年月の誤り・UTC からのずれに秒の端数がある月・2 段目の元が読めない（`field_errors` に理由。元が読めないときだけ本文に `code: \"source_unreadable\"` が付く）"),
        (status = 500, description = "レジストリ・データファイルを読み出せない・時間切れ（理由はサーバーのログ）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn monthly(
    State(state): State<ReportOps>,
    Path(id): Path<i64>,
    Query(query): Query<MonthlyQuery>,
) -> Result<Json<MonthlyReportTable>, ReportReadRejection> {
    let (year, month) = parse_report_month(query.month.as_deref().unwrap_or(""))?;
    Ok(Json(state.collect.report_monthly(id, year, month).await?))
}

/// `GET /api/reports/{id}/yearly` のクエリ。
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
#[into_params(parameter_in = Query)]
pub(super) struct YearlyQuery {
    /// 対象の年度（始まりの月がある年、`YYYY`）。必須。省略は形の誤りと同じ `year` の 422。
    #[param(required = true, nullable = false)]
    year: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/reports/{id}/yearly",
    tag = "reports",
    operation_id = "reports_yearly",
    summary = "年報の計算",
    description = "年報の帳票 `id` の `year` 年度（始まりの月がある年）の表を、2 段目の 1 時間の集計から計算して返す（始まりの月から 12 か月、各月 1 行）。読み取り（`read` キーで足りる）。記録の無い欄・一部欠けた欄は印を付ける。2 段目の元が読めないときは 422（記録が無いのは 200 で `noRecord`）。",
    params(("id" = i64, Path, description = "年報の帳票の id"), YearlyQuery),
    responses(
        (status = 200, description = "年報の表", body = YearlyReportTable),
        (status = 401, description = "API キーが無い・誤り・失効・期限切れ、またはログインのセッションが無い"),
        (status = 403, description = "ロールが足りない"),
        (status = 404, description = "指定の id が無い"),
        (status = 422, description = "年報の帳票でない・年度の誤り・UTC からのずれに秒の端数がある月・2 段目の元が読めない（`field_errors` に理由。元が読めないときだけ本文に `code: \"source_unreadable\"` が付く）"),
        (status = 500, description = "レジストリ・データファイルを読み出せない・時間切れ（理由はサーバーのログ）"),
    ),
    security(("api_key" = [])),
)]
pub(super) async fn yearly(
    State(state): State<ReportOps>,
    Path(id): Path<i64>,
    Query(query): Query<YearlyQuery>,
) -> Result<Json<YearlyReportTable>, ReportReadRejection> {
    let year = parse_report_year(query.year.as_deref().unwrap_or(""))?;
    Ok(Json(state.collect.report_yearly(id, year).await?))
}

/// `/api/reports/*` のルーター（モジュール doc の表）。
pub(super) fn reports_router(
    reports: ReportService,
    collect: CollectorService,
    audit: AuditLogService,
    auth: AuthState,
) -> Router {
    let state = ReportOps {
        reports,
        audit,
        collect,
    };
    Router::new()
        .route("/api/reports", get(list).post(create))
        .route("/api/reports/{id}", get(get_one).put(update).delete(delete))
        .route("/api/reports/{id}/duplicate", post(duplicate))
        .route("/api/reports/{id}/daily", get(daily))
        .route("/api/reports/{id}/monthly", get(monthly))
        .route("/api/reports/{id}/yearly", get(yearly))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            auth,
            require_session_or_api_key,
        ))
}

#[cfg(test)]
mod tests;
