//! 完成版の読み取りは帳票定義と同じ。手動の完成と作り直しは人の確認が必要なため、
//! API キーを拒否するルーターに置き、認証されたアカウントの editor 以上に限る。
use super::{require_session_or_api_key, Actor, RevisionConflictRejection};
use crate::{
    audit::AuditLogService,
    collect::CollectorService,
    free_trends::FreeTrendActor,
    reports::finals::actions::{
        self, CompleteRequest, FinalDetail, FinalFilter, FinalRow, FinalStatus, FinalTarget,
    },
    users::Role,
};
use axum::{
    extract::{Path, Query, State},
    http::header,
    middleware,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use banto_core::BantoError;
use banto_server::{
    require_auth,
    routes::{record_denied_as, record_write_as, AuditActor},
    ApiError, AuthState,
};
use serde_json::json;
use sqlx::SqlitePool;

pub const RESOURCE: &str = "report_finals";

/// 経路が検証したセッションを受け取る。名前・本文の値では権限も操作者も決めない。
pub async fn complete_as(
    collect: &CollectorService,
    audit: &AuditLogService,
    actor: &AuditActor,
    session: &FreeTrendActor,
    origin: &str,
    request: CompleteRequest,
) -> Result<FinalRow, BantoError> {
    let authorization = match session {
        FreeTrendActor::Subject { sub, role, .. }
            if role.at_least(Role::Editor) && !sub.is_empty() =>
        {
            Some((format!("subject:{sub}"), *role))
        }
        FreeTrendActor::Account { role, .. } if role.at_least(Role::Editor) => actor
            .uid
            .as_deref()
            .filter(|uid| !uid.is_empty())
            .map(|uid| (format!("account:{uid}"), *role)),
        _ => None,
    };
    let Some((uid, role)) = authorization else {
        record_denied_as(
            audit,
            actor,
            origin,
            RESOURCE,
            Some(json!({"reportId":request.report_id})),
        )
        .await;
        return Err(BantoError::Forbidden);
    };
    let reason = request.reason.trim().to_owned();
    let row = collect.report_complete(request, uid, role).await?;
    let action = if row.revision == 1 {
        "complete"
    } else {
        "rebuild"
    };
    record_write_as(
        audit,
        Some(actor),
        origin,
        action,
        RESOURCE,
        Some(&row.report_id.to_string()),
        Some(json!({
            "reportId":row.report_id, "kind":row.kind, "period":row.period, "revision":row.revision,
            "definitionRevision":row.definition_revision,"reason":reason,"missing":row.missing
        })),
    )
    .await;
    Ok(row)
}

#[utoipa::path(get,path="/api/report-finals",tag="reports",operation_id="reports_finals_list",
    summary="期間ごとの完成版の最新版と期限超過の一覧",
    params(("reportId"=Option<i64>,Query,description="帳票の ID"),("limit"=Option<i64>,Query,description="最大 100 件"),("offset"=Option<i64>,Query,description="先頭から飛ばす件数")),
    responses((status=200,description="版番号 0 は未完成",body=[FinalRow]),(status=401,description="認証が必要")))]
pub(super) async fn list(
    State((pool, _)): State<(SqlitePool, CollectorService)>,
    Query(filter): Query<FinalFilter>,
) -> Result<Json<Vec<FinalRow>>, ApiError> {
    Ok(Json(actions::list(&pool, filter).await?))
}

#[utoipa::path(get,path="/api/report-finals/{id}/{kind}/{period}/{revision}",tag="reports",operation_id="reports_final_get",
    summary="指定した完成版の保存時の定義と表",
    params(("id"=i64,Path),("kind"=String,Path,description="daily / monthly / yearly"),("period"=String,Path,description="YYYY-MM-DD / YYYY-MM / YYYY"),("revision"=i64,Path)),
    responses((status=200,description="完成版",body=FinalDetail),(status=404,description="該当の版なし")))]
pub(super) async fn detail(
    State((pool, _)): State<(SqlitePool, CollectorService)>,
    Path((report_id, kind, period, revision)): Path<(i64, String, String, i64)>,
) -> Result<Json<FinalDetail>, ApiError> {
    Ok(Json(
        actions::get(
            &pool,
            FinalTarget {
                report_id,
                kind,
                period,
            },
            revision,
        )
        .await?,
    ))
}

#[derive(utoipa::ToSchema)]
#[schema(value_type = String, format = Binary)]
pub(super) struct ExcelFile(Vec<u8>);

impl IntoResponse for ExcelFile {
    fn into_response(self) -> axum::response::Response {
        let headers = [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            ),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"report.xlsx\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ];
        (headers, self.0).into_response()
    }
}

#[utoipa::path(get,path="/api/report-finals/{id}/{kind}/{period}/{revision}/xlsx",tag="reports",operation_id="reports_final_xlsx",
    summary="指定した完成版の保存時の表から Excel を取得する",
    params(("id"=i64,Path),("kind"=String,Path,description="daily / monthly / yearly"),("period"=String,Path,description="YYYY-MM-DD / YYYY-MM / YYYY"),("revision"=i64,Path)),
    responses((status=200,description="完成版の Excel",body=inline(ExcelFile),content_type="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
        (status=401,description="認証が必要"),(status=404,description="該当の版なし"),(status=422,description="種類・期間・版が不正")))]
pub(super) async fn xlsx(
    State((pool, _)): State<(SqlitePool, CollectorService)>,
    Path((report_id, kind, period, revision)): Path<(i64, String, String, i64)>,
) -> Result<ExcelFile, ApiError> {
    let target = FinalTarget {
        report_id,
        kind,
        period,
    };
    let bytes = crate::reports::finals::xlsx::download(&pool, target, revision).await?;
    Ok(ExcelFile(bytes))
}

#[utoipa::path(get,path="/api/report-finals/{id}/{kind}/{period}/status",tag="reports",operation_id="reports_final_status",
    summary="指定期間の完成可否と理由を確認する（保存なし）",
    params(("id"=i64,Path),("kind"=String,Path,description="daily / monthly / yearly"),("period"=String,Path,description="YYYY-MM-DD / YYYY-MM / YYYY")),
    responses((status=200,description="完成可否",body=FinalStatus),(status=404,description="該当の定義なし")))]
pub(super) async fn status(
    State((_, collect)): State<(SqlitePool, CollectorService)>,
    Path((report_id, kind, period)): Path<(i64, String, String)>,
) -> Result<Json<FinalStatus>, ApiError> {
    Ok(Json(
        collect
            .report_final_status(FinalTarget {
                report_id,
                kind,
                period,
            })
            .await?,
    ))
}

async fn complete(
    State((collect, audit)): State<(CollectorService, AuditLogService)>,
    actor: Actor,
    Json(request): Json<CompleteRequest>,
) -> Result<Json<FinalRow>, RevisionConflictRejection> {
    Ok(Json(
        complete_as(
            &collect,
            &audit,
            &actor.audit_actor(),
            &actor.free_trend_actor(),
            "rest",
            request,
        )
        .await?,
    ))
}

pub(super) fn reads(pool: SqlitePool, collect: CollectorService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/report-finals", get(list))
        .route(
            "/api/report-finals/{id}/{kind}/{period}/status",
            get(status),
        )
        .route(
            "/api/report-finals/{id}/{kind}/{period}/{revision}",
            get(detail),
        )
        .route(
            "/api/report-finals/{id}/{kind}/{period}/{revision}/xlsx",
            get(xlsx),
        )
        .with_state((pool, collect))
        .layer(middleware::from_fn_with_state(
            auth,
            require_session_or_api_key,
        ))
}

pub(super) fn writes(collect: CollectorService, audit: AuditLogService, auth: AuthState) -> Router {
    Router::new()
        .route("/api/report-finals", post(complete))
        .with_state((collect, audit))
        .layer(middleware::from_fn_with_state(auth, require_auth))
}
