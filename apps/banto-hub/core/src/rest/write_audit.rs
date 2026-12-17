//! 書き込み監査の閲覧 API（`/api/write-audit/list`）。
//!
//! `rest.rs` から中身を変えずに移したもの（docs/hub/driver/banto-hub-driver-refactor-plan.md §8.1、
//! P0-1 の手順 2）。共通部品（認証・ガード・監査の補助）は親の `rest.rs` にあり、
//! `use super::{...}` で使う。外から使われるパス（`crate::rest::X`）は親の re-export で
//! 保つ。

use super::{
    get, json, middleware, post, record_write, require_session, require_session_role, ApiError,
    AuditActor, AuditLogService, AuthGate, AuthState, BantoError, Extension, FieldError, Json,
    ListParams, ListResult, OperationKind, Role, Router, SessionRoleGuard, SettingsService, State,
    WriteAuditEntry, WriteAuditService,
};
use crate::settings::{
    HubSettingsExt, WriteAuditRetention, MAX_WRITE_AUDIT_RETENTION_DAYS,
    MAX_WRITE_AUDIT_RETENTION_ROWS,
};

// --- 書き込み監査の閲覧 (T2-4、設計 §6-3): admin 限定、CSRF + bearer -------

#[derive(Clone)]
struct WriteAuditAdminState {
    write_audit: WriteAuditService,
}

async fn write_audit_list(
    State(state): State<WriteAuditAdminState>,
    Json(params): Json<ListParams>,
) -> Result<Json<ListResult<WriteAuditEntry>>, ApiError> {
    Ok(Json(state.write_audit.list(params).await?))
}

#[derive(Clone)]
struct WriteAuditConfigState {
    write_audit: WriteAuditService,
    settings: SettingsService,
    audit: AuditLogService,
}

/// `GET /api/write-audit/config`（#1546）: 書込み監査の保持。読むだけなので監査は残さない
/// （`GET /api/audit-log/config` と同じ）。
async fn write_audit_config_get(
    State(state): State<WriteAuditConfigState>,
) -> Result<Json<WriteAuditRetention>, ApiError> {
    Ok(Json(state.write_audit.retention().await?))
}

/// `PUT /api/write-audit/config`（#1546）: 書込み監査の保持を保存する。本文は
/// `{"retentionDays": 90, "retentionRows": 2000000}`。`null`・0 以下はその軸が無制限
/// （`PUT /api/audit-log/config` と同じ規約）。範囲外（日数が
/// [`MAX_WRITE_AUDIT_RETENTION_DAYS`]・行数が [`MAX_WRITE_AUDIT_RETENTION_ROWS`] を超える）は
/// 422（検証エラー）で断る（日付の計算が壊れて意図せず消える／消えない設定を保存させない）。
/// 成功は `settings_change`（resource は `settings`）として、書込み監査の設定であることと
/// 前後の値を `detail` に残す。
async fn write_audit_config_put(
    State(state): State<WriteAuditConfigState>,
    Extension(actor): Extension<AuditActor>,
    Json(body): Json<WriteAuditRetention>,
) -> Result<Json<WriteAuditRetention>, ApiError> {
    let mut errors = Vec::new();
    if body
        .retention_days
        .is_some_and(|d| d > MAX_WRITE_AUDIT_RETENTION_DAYS)
    {
        errors.push(FieldError {
            field: "retentionDays".to_string(),
            message: format!("{MAX_WRITE_AUDIT_RETENTION_DAYS} 日以下で指定してください"),
        });
    }
    if body
        .retention_rows
        .is_some_and(|r| r > MAX_WRITE_AUDIT_RETENTION_ROWS)
    {
        errors.push(FieldError {
            field: "retentionRows".to_string(),
            message: format!("{MAX_WRITE_AUDIT_RETENTION_ROWS} 行以下で指定してください"),
        });
    }
    if !errors.is_empty() {
        return Err(ApiError(BantoError::Validation {
            field_errors: errors,
        }));
    }
    // 0 以下は無制限（`None`）に正規化して保存する。
    let config = WriteAuditRetention {
        retention_days: body.retention_days.filter(|d| *d > 0),
        retention_rows: body.retention_rows.filter(|r| *r > 0),
    };
    let before = state.write_audit.retention().await?;
    state.settings.set_write_audit_retention(&config).await?;
    record_write(
        &state.audit,
        &actor,
        "settings_change",
        "settings",
        None,
        Some(json!({
            "setting": "write_audit_retention",
            "before": {
                "retentionDays": before.retention_days,
                "retentionRows": before.retention_rows,
            },
            "after": {
                "retentionDays": config.retention_days,
                "retentionRows": config.retention_rows,
            },
        })),
    )
    .await;
    Ok(Json(state.write_audit.retention().await?))
}

/// `/api/write-audit/list`（`crate::audit`の `audit_log_router` と同型:
/// admin 限定、ページング付き POST 1本）と `/api/write-audit/config`（#1546、保持の
/// 読み書き。権限の拒否は `audit_log_router` の設定と同じく resource `settings`）。
pub(super) fn write_audit_router(
    write_audit: WriteAuditService,
    settings: SettingsService,
    audit: AuditLogService,
    auth: AuthState,
) -> Router {
    let state = WriteAuditAdminState {
        write_audit: write_audit.clone(),
    };
    let list = Router::new()
        .route("/api/write-audit/list", post(write_audit_list))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "write_audit",
                audit: audit.clone(),
            },
            require_session_role,
        ));
    let config = Router::new()
        .route(
            "/api/write-audit/config",
            get(write_audit_config_get).put(write_audit_config_put),
        )
        .with_state(WriteAuditConfigState {
            write_audit,
            settings,
            audit: audit.clone(),
        })
        .layer(middleware::from_fn_with_state(
            SessionRoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: "settings",
                audit,
            },
            require_session_role,
        ));
    list.merge(config).layer(middleware::from_fn_with_state(
        AuthGate {
            auth,
            operation: OperationKind::Normal,
        },
        require_session,
    ))
}
