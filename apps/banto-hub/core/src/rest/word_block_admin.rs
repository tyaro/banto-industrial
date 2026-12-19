//! ワード列の登録は REST への公開を兼ねる。管理者が停止中に直接変更し、
//! 保留キューには積まない。成功監査は定義の変更と同じ取引に含める。
use super::{
    get, middleware, require_session, require_session_role, shutting_down_response, Arc,
    AuditActor, AuditLogService, AuthGate, AuthState, CollectionController, CollectorManager,
    Extension, IntoResponse, Json, OperationKind, Path, Response, Role, Router, SessionRoleGuard,
    State, StatusCode,
};
use crate::word_blocks::{self, Error, WordBlock};
use axum::extract::rejection::JsonRejection;
use serde_json::json;

#[derive(Clone)]
struct Admin {
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
}

pub(super) fn router(
    manager: Arc<CollectorManager>,
    controller: Arc<CollectionController>,
    auth: AuthState,
    audit: AuditLogService,
) -> Router {
    Router::new()
        .route("/api/word-blocks", get(list).post(create))
        .route("/api/word-blocks/{name}", axum::routing::delete(remove))
        .with_state(Admin {
            manager,
            controller,
        })
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "word_blocks",
                audit,
            },
            require_session_role,
        ))
        .layer(middleware::from_fn_with_state(
            AuthGate {
                auth,
                operation: OperationKind::Normal,
            },
            require_session,
        ))
}

// ホストは組み込みドライバを先に登録する。DriverRegistry は同一 ID の
// 再登録を拒むため、WASM が組み込みの slmp を置き換えることはできない。
pub(crate) fn native_slmp(manager: &CollectorManager) -> bool {
    manager.registry().contains("slmp")
}

fn problem(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"message":message}))).into_response()
}

fn failure(error: Error) -> Response {
    match error {
        Error::Invalid(message) => problem(StatusCode::UNPROCESSABLE_ENTITY, &message),
        Error::Conflict => problem(StatusCode::CONFLICT, "ワード列の設定が競合しています"),
        Error::Storage => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ワード列の設定を処理できません",
        ),
    }
}

#[utoipa::path(get,path="/api/word-blocks",tag="word-block-admin",
    responses((status=200,body=[WordBlock],description="ワード列の定義一覧。管理者セッション・X-Banto-Client 必須")))]
async fn list(State(admin): State<Admin>) -> Response {
    match word_blocks::list(&admin.manager.pool()).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => failure(e),
    }
}

/// 登録により REST の即時読み書きに公開する。周期収集・生存信号と共用する
/// 接続の timing には deadlineMs、reserveMs、stepMs をミリ秒で指定する。
#[utoipa::path(post,path="/api/word-blocks",tag="word-block-admin",request_body=WordBlock,
    responses((status=201,body=WordBlock,description="収集停止中に管理者が登録した定義"),
        (status=409,description="停止中でないか定義の競合"),(status=422,description="定義の誤り")))]
async fn create(
    State(admin): State<Admin>,
    Extension(actor): Extension<AuditActor>,
    body: Result<Json<WordBlock>, JsonRejection>,
) -> Response {
    let Ok(Json(block)) = body else {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ワード列の定義を確認してください",
        );
    };
    if !native_slmp(&admin.manager) {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "SLMP ドライバが登録されていません",
        );
    }
    let pool = admin.manager.pool();
    change(admin, async move {
        let row = word_blocks::create(&pool, &actor, block).await?;
        Ok((StatusCode::CREATED, Json(row.block)).into_response())
    })
    .await
}

#[utoipa::path(delete,path="/api/word-blocks/{name}",tag="word-block-admin",params(("name"=String,Path)),
    responses((status=204,description="収集停止中に管理者が削除した定義"),
        (status=404,description="指定の外部名がない"),(status=409,description="停止中でないか定義の競合")))]
async fn remove(
    State(admin): State<Admin>,
    Extension(actor): Extension<AuditActor>,
    Path(name): Path<String>,
) -> Response {
    let pool = admin.manager.pool();
    change(admin, async move {
        Ok(if word_blocks::delete(&pool, &actor, &name).await? {
            StatusCode::NO_CONTENT.into_response()
        } else {
            problem(StatusCode::NOT_FOUND, "指定のワード列がありません")
        })
    })
    .await
}

async fn change(
    admin: Admin,
    work: impl std::future::Future<Output = Result<Response, Error>> + Send + 'static,
) -> Response {
    let controller = admin.controller;
    let Some(task) = admin.manager.detached().spawn(async move {
        let Some(_guard) = controller.try_hold_stopped() else {
            return problem(StatusCode::CONFLICT, "収集停止中に変更してください");
        };
        work.await.unwrap_or_else(failure)
    }) else {
        return shutting_down_response();
    };
    task.await.unwrap_or_else(|_| failure(Error::Storage))
}
