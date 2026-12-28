//! DB 定義と専用キーの管理。タグ API の認証を使わず、管理者セッションだけを受ける。
//! 変更は監査を含めて Hub の終了待ちの対象とする。
use super::{
    get, middleware, post, require_session, require_session_role, shutting_down_response, Arc,
    AuditActor, AuditLogService, AuthGate, AuthState, CollectorManager, Extension, IntoResponse,
    Json, OperationKind, Path, Response, Role, Router, SessionRoleGuard, State, StatusCode,
};
use crate::db_resources as db;
use axum::extract::rejection::JsonRejection;
use axum::http::{header, HeaderMap, HeaderValue};
use serde_json::json;
use sha2::{Digest, Sha256};

pub(super) fn router(
    manager: Arc<CollectorManager>,
    auth: AuthState,
    audit: AuditLogService,
) -> Router {
    Router::new()
        .route("/api/db-resources", get(list).post(create))
        .route(
            "/api/db-resources/{id}",
            get(get_resource).put(update).delete(delete),
        )
        .route("/api/db-resources/{id}/validate", post(validate))
        .route("/api/db-resources/{id}/activate", post(activate))
        .route("/api/db-resources/{id}/disable", post(disable))
        .route("/api/db-keys", get(keys).post(issue))
        .route("/api/db-keys/{id}", axum::routing::delete(revoke))
        .route(
            "/api/db-command-acceptance",
            get(command_status).put(set_command_acceptance),
        )
        .route("/api/db-command-investigations", post(open_investigation))
        .route(
            "/api/db-command-investigations/{id}/close",
            post(close_investigation),
        )
        .layer(middleware::from_fn_with_state(
            manager.pool(),
            audit_rejection,
        ))
        .with_state(manager)
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "db_resources",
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
        .layer(middleware::map_response(
            |mut response: Response| async move {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                response
            },
        ))
}

// 権限不足は外側の require_session_role が記録する。ここでは権限確認後の
// 操作の失敗を記録し、本文、エラーの原文、パスの入力文字列は残さない。
async fn audit_rejection(
    State(pool): State<sqlx::SqlitePool>,
    Extension(actor): Extension<AuditActor>,
    route: axum::extract::MatchedPath,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let action = match (request.method().as_str(), route.as_str()) {
        ("POST", "/api/db-resources") => "create",
        ("PUT", "/api/db-resources/{id}") => "edit",
        ("DELETE", "/api/db-resources/{id}") => "delete",
        ("POST", "/api/db-resources/{id}/validate") => "validate",
        ("POST", "/api/db-resources/{id}/activate") => "activate",
        ("POST", "/api/db-resources/{id}/disable") => "disable",
        ("POST", "/api/db-keys") => "issue",
        ("DELETE", "/api/db-keys/{id}") => "revoke",
        ("PUT", "/api/db-command-acceptance") => "acceptance",
        ("POST", "/api/db-command-investigations") => "investigation_open",
        ("POST", "/api/db-command-investigations/{id}/close") => "investigation_close",
        _ => return next.run(request).await,
    };
    let id = request
        .uri()
        .path()
        .split('/')
        .nth(3)
        .and_then(|s| s.parse::<i64>().ok());
    let (resource, key) = if action == "revoke" {
        (None, id)
    } else if action == "investigation_close" {
        // 調査 ID は資源 ID とは別の番号。
        (None, None)
    } else {
        (id, None)
    };
    let expected = generation(request.headers()).ok();
    let response = next.run(request).await;
    let status = response.status();
    // 検証の不合格は検証結果の書込みと同じトランザクションで記録済み。
    if status.is_success() || (action == "validate" && status == StatusCode::UNPROCESSABLE_ENTITY) {
        return response;
    }
    if sqlx::query(
        "INSERT INTO hub_db_audit(actor,action,resource_id,key_id,previous_generation,result)
                    VALUES(?,?,?,?,?,?)",
    )
    .bind(actor.username)
    .bind(action)
    .bind(resource)
    .bind(key)
    .bind(expected)
    .bind(format!("http_{}", status.as_u16()))
    .execute(&pool)
    .await
    .is_err()
    {
        eprintln!("banto-hub: DB 管理操作の拒否を監査に記録できませんでした");
    }
    response
}

struct Failure(StatusCode, &'static str, String);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1,"message":self.2}))).into_response()
    }
}

impl From<db::Error> for Failure {
    fn from(err: db::Error) -> Self {
        match err {
            db::Error::NotFound => Self(
                StatusCode::NOT_FOUND,
                "not_found",
                "指定された対象がありません".into(),
            ),
            db::Error::Precondition => Self(
                StatusCode::PRECONDITION_FAILED,
                "generation_changed",
                "変更されています。一覧を読み直してください".into(),
            ),
            db::Error::Invalid(message) => {
                Self(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message)
            }
            db::Error::Conflict => Self(
                StatusCode::CONFLICT,
                "conflict",
                "現在の状態では操作できません。定義と接続を確認してください".into(),
            ),
            db::Error::Storage => Self(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage",
                "管理情報を読み書きできませんでした".into(),
            ),
        }
    }
}

type Reply = Result<Response, Failure>;
type Body<T> = Result<Json<T>, JsonRejection>;

// serde のエラーには未知の入力値なども入る。送信された本文は引用しない。
fn input<T>(body: Body<T>) -> Result<T, Failure> {
    body.map(|Json(value)| value).map_err(|e| {
        Failure(
            e.status(),
            "invalid_body",
            "JSON の形式と項目を確認してください".into(),
        )
    })
}

// 一覧の ETag は編集に使わない。強い ETag 形式の世代を必ず一つだけ受ける。
fn generation(headers: &HeaderMap) -> Result<i64, Failure> {
    let mut values = headers.get_all(header::IF_MATCH).iter();
    let first = values.next().ok_or_else(|| {
        Failure(
            StatusCode::PRECONDITION_REQUIRED,
            "if_match_required",
            "If-Match が必要です".into(),
        )
    })?;
    first
        .to_str()
        .ok()
        .and_then(|s| s.strip_prefix('"')?.strip_suffix('"'))
        .and_then(|s| {
            s.parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && n.to_string() == s)
        })
        .filter(|_| values.next().is_none())
        .ok_or_else(|| {
            Failure(
                StatusCode::PRECONDITION_FAILED,
                "invalid_etag",
                "対象の更新世代を指定してください".into(),
            )
        })
}

fn resource(status: StatusCode, r: db::Resource) -> Response {
    (
        status,
        [(header::ETAG, format!("\"{}\"", r.generation))],
        Json(r),
    )
        .into_response()
}

async fn change(
    manager: &CollectorManager,
    work: impl std::future::Future<Output = Result<Response, db::Error>> + Send + 'static,
) -> Reply {
    let Some(task) = manager.detached().spawn(work) else {
        return Ok(shutting_down_response());
    };
    Ok(task.await.map_err(|_| db::Error::Storage)??)
}

/// 登録受付の停止と応答喪失の報告（#1710）。ロックを待つ間に接続が切れて handler が捨てられても、
/// 切り離したタスクが最後まで行う（捨てると停止が効かず、後で受付が自動で戻りうる）。終了の途中で
/// 断ると再起動で戻りうるので、受付を閉じた後も断らない。タスクの panic は保存の失敗と同じ応答に
/// する。停止は最初の DB の await の前にメモリで効いているので、受付は止まったままで、復帰の
/// 常駐の処理が保存し直す。
async fn stop_change(
    manager: &CollectorManager,
    work: impl std::future::Future<Output = Result<Response, db::Error>> + Send + 'static,
) -> Reply {
    let task = manager.detached().spawn_always(work);
    Ok(task.await.map_err(|_| db::Error::Storage)??)
}

#[utoipa::path(get,path="/api/db-resources",tag="db-admin",responses((status=200,body=[db::Resource],description="管理者セッション・X-Banto-Client 必須。更新には各行の generation を使用")))]
async fn list(State(manager): State<Arc<CollectorManager>>) -> Reply {
    let rows = db::list(&manager.pool()).await?;
    let bytes = serde_json::to_vec(&rows).map_err(|_| db::Error::Storage)?;
    let etag = format!("\"list-{}\"", hex::encode(Sha256::digest(&bytes)));
    Ok((
        [
            (header::ETAG, etag),
            (header::CONTENT_TYPE, "application/json".to_owned()),
        ],
        bytes,
    )
        .into_response())
}

#[utoipa::path(get,path="/api/db-resources/{id}",tag="db-admin",params(("id"=i64,Path)),responses((status=200,body=db::Resource,description="定義と更新世代の ETag")))]
async fn get_resource(State(manager): State<Arc<CollectorManager>>, Path(id): Path<i64>) -> Reply {
    Ok(resource(
        StatusCode::OK,
        db::get(&manager.pool(), id).await?,
    ))
}

#[utoipa::path(post,path="/api/db-resources",tag="db-admin",request_body=db::CreateResource,responses((status=201,body=db::Resource,description="下書きを登録")))]
async fn create(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    body: Body<db::CreateResource>,
) -> Reply {
    let input = input(body)?;
    let pool = manager.pool();
    change(&manager, async move {
        Ok(resource(
            StatusCode::CREATED,
            db::create(&pool, &actor.username, input).await?,
        ))
    })
    .await
}

#[utoipa::path(put,path="/api/db-resources/{id}",tag="db-admin",request_body=db::EditResource,
    params(("id"=i64,Path),("If-Match"=String,Header,description="二重引用符で囲った対象の更新世代")),
    responses((status=200,body=db::Resource,description="下書きを更新"),(status=412,description="更新世代の不一致"),(status=428,description="If-Match なし")))]
async fn update(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    body: Body<db::EditResource>,
) -> Reply {
    let generation = generation(&headers)?;
    let input = input(body)?;
    let pool = manager.pool();
    change(&manager, async move {
        Ok(resource(
            StatusCode::OK,
            db::update(&pool, &actor.username, id, generation, input).await?,
        ))
    })
    .await
}

#[utoipa::path(post,path="/api/db-resources/{id}/validate",tag="db-admin",
    params(("id"=i64,Path),("If-Match"=String,Header,description="二重引用符で囲った対象の更新世代")),
    responses((status=200,body=db::Resource,description="下書きの接続・列・制約を検証"),(status=412,description="更新世代の不一致"),(status=428,description="If-Match なし")))]
async fn validate(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Reply {
    let generation = generation(&headers)?;

    let pool = manager.pool();
    let connections = manager.plc_connections();
    change(&manager, async move {
        Ok(resource(
            StatusCode::OK,
            db::validate(&pool, &connections, &actor.username, id, generation).await?,
        ))
    })
    .await
}

#[utoipa::path(post,path="/api/db-resources/{id}/activate",tag="db-admin",
    params(("id"=i64,Path),("If-Match"=String,Header,description="二重引用符で囲った対象の更新世代")),
    responses((status=200,body=db::Resource,description="検証した版を有効化"),(status=412,description="更新世代の不一致"),(status=428,description="If-Match なし")))]
async fn activate(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Reply {
    let generation = generation(&headers)?;

    let pool = manager.pool();
    change(&manager, async move {
        Ok(resource(
            StatusCode::OK,
            db::activate(&pool, &actor.username, id, generation).await?,
        ))
    })
    .await
}

#[utoipa::path(post,path="/api/db-resources/{id}/disable",tag="db-admin",
    params(("id"=i64,Path),("If-Match"=String,Header,description="二重引用符で囲った対象の更新世代")),
    responses((status=200,body=db::Resource,description="無効化"),(status=412,description="更新世代の不一致"),(status=428,description="If-Match なし")))]
async fn disable(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Reply {
    let generation = generation(&headers)?;

    let pool = manager.pool();
    change(&manager, async move {
        Ok(resource(
            StatusCode::OK,
            db::disable(&pool, &actor.username, id, generation).await?,
        ))
    })
    .await
}

#[utoipa::path(delete,path="/api/db-resources/{id}",tag="db-admin",
    params(("id"=i64,Path),("If-Match"=String,Header,description="二重引用符で囲った対象の更新世代")),
    responses((status=204,description="削除"),(status=412,description="更新世代の不一致"),(status=428,description="If-Match なし")))]
async fn delete(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Reply {
    let generation = generation(&headers)?;

    let pool = manager.pool();
    change(&manager, async move {
        db::delete(&pool, &actor.username, id, generation).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

#[utoipa::path(get,path="/api/db-keys",tag="db-admin",responses((status=200,body=[db::Key],description="DB 専用キーの一覧。管理者セッション・X-Banto-Client 必須")))]
async fn keys(State(manager): State<Arc<CollectorManager>>) -> Reply {
    Ok(Json(db::list_keys(&manager.pool()).await?).into_response())
}

#[utoipa::path(post,path="/api/db-keys",tag="db-admin",request_body=db::IssueKey,responses((status=201,body=db::IssuedKey,description="DB 専用キーを発行。秘密値を返すのはこの応答だけ")))]
async fn issue(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    body: Body<db::IssueKey>,
) -> Reply {
    let input = input(body)?;
    let pool = manager.pool();
    change(&manager, async move {
        Ok((
            StatusCode::CREATED,
            Json(db::issue(&pool, &actor.username, input).await?),
        )
            .into_response())
    })
    .await
}

#[utoipa::path(delete,path="/api/db-keys/{id}",tag="db-admin",params(("id"=i64,Path)),responses((status=204,description="DB 専用キーを失効")))]
async fn revoke(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
) -> Reply {
    let pool = manager.pool();
    change(&manager, async move {
        db::revoke(&pool, &actor.username, id).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandStatus {
    enabled: bool,
    /// Hub の再起動の後と、監査の障害が直った後に、受付を自動で戻す（#1710）。
    /// 人の確認が要る停止で外れる。
    auto_resume: bool,
    /// 停止を設定 DB に保存できていない（Hub が保存し直す）。このまま Hub を再起動すると
    /// 受付が戻ることがある。
    stop_unsaved: bool,
    /// 監査の障害が直り、処理中の登録が終わると、Hub が受付を自動で戻す予定（#1710）。
    /// 起動時の監査の失敗の後は false で、管理者の再開が要る。
    resumes_after_recovery: bool,
    in_flight: i64,
    pending: i64,
    unresolved: i64,
    audit_failed: bool,
    /// 今回の起動後に発生した最後の DB 登録監査障害（UTC）。復旧後も保持する。
    last_audit_failure_at: Option<String>,
    slots: Vec<crate::db_resources::postgres::SlotStatus>,
    investigations: Vec<DbCommandInvestigation>,
    recent: Vec<DbCommandAudit>,
    unknown_replies: Vec<DbCommandUnknownReplies>,
    retention: Vec<DbAuditRetention>,
}

/// 定義ごとの、`unknownReply` の付いた登録の件数。監査の保持期間の中だけを数える。
#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandUnknownReplies {
    resource_id: i64,
    count: i64,
    /// 最後の 1 件を受け付けた日時（UTC）。
    last_at: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandInvestigation {
    id: i64,
    result: String,
    /// 重複のときの中身の区分（match / mismatch / unverified）。
    content: Option<String>,
    source_id: Option<String>,
    request_id: Option<i64>,
    correlation_id: String,
    opened_at: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbCommandAudit {
    id: i64,
    at: String,
    correlation_id: String,
    result: String,
    reason: Option<String>,
    /// 重複のときの中身の区分（match / mismatch / unverified）。
    content: Option<String>,
    resource_id: i64,
    contract_version: String,
    /// `resend: automatic` の定義で、応答が結果不明だったか、処理中に Hub が止まった（#1710）。
    /// `result` は後で分かった事実なので、success などのこともある。manual の定義では常に false。
    unknown_reply: bool,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
struct DbAuditRetention {
    category: String,
    count: i64,
    oldest_at: Option<String>,
}

/// DB 登録の受付状態と照合待ちの案件を確認する。管理者セッションと X-Banto-Client が必要。
#[utoipa::path(get,path="/api/db-command-acceptance",tag="db-admin",
    responses((status=200,body=DbCommandStatus,description="受付状態・調査・直近の結果・監査保持状況")))]
async fn command_status(State(manager): State<Arc<CollectorManager>>) -> Reply {
    Ok(Json(db::command_status(&manager).await?).into_response())
}

/// PLC 書き込みとは独立に DB 登録を停止・再開する。
#[utoipa::path(put,path="/api/db-command-acceptance",tag="db-admin",request_body=db::AcceptanceInput,
    responses((status=200,body=DbCommandStatus,description="変更後の状態"),(status=409,description="調査中、監査未確定など")))]
async fn set_command_acceptance(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    body: Body<db::AcceptanceInput>,
) -> Reply {
    let input = input(body)?;
    let resume = input.enabled;
    let service = manager.clone();
    let work = async move {
        Ok(
            Json(db::set_command_acceptance(&service, &actor.username, input).await?)
                .into_response(),
        )
    };
    if resume {
        change(&manager, work).await
    } else {
        stop_change(&manager, work).await
    }
}

/// SCADA 側だけで結果不明となった案件の調査を開始する。再送はしない。
#[utoipa::path(post,path="/api/db-command-investigations",tag="db-admin",request_body=db::InvestigationInput,
    responses((status=200,body=DbCommandStatus,description="調査を反映した受付状態"),(status=409,description="開始条件が未成立")))]
async fn open_investigation(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    body: Body<db::InvestigationInput>,
) -> Reply {
    let input = input(body)?;
    let service = manager.clone();
    stop_change(&manager, async move {
        Ok(Json(db::open_investigation(&service, &actor.username, input).await?).into_response())
    })
    .await
}

/// 取引終了確認後に照合結果を記録し調査を終了する。元の応答は変更しない。
#[utoipa::path(post,path="/api/db-command-investigations/{id}/close",tag="db-admin",request_body=db::ResolutionInput,
    params(("id"=i64,Path)),responses((status=200,body=DbCommandStatus,description="調査終了後の状態"),
        (status=409,description="終了条件が未成立"),(status=422,description="照合結果・根拠が不正")))]
async fn close_investigation(
    State(manager): State<Arc<CollectorManager>>,
    Extension(actor): Extension<AuditActor>,
    Path(id): Path<i64>,
    body: Body<db::ResolutionInput>,
) -> Reply {
    let input = input(body)?;
    let service = manager.clone();
    change(&manager, async move {
        Ok(
            Json(db::close_investigation(&service, &actor.username, id, input).await?)
                .into_response(),
        )
    })
    .await
}
