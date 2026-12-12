//! 警報サーバーの API キー（P4a、設計 §6「P4a で決めたこと」）。
//!
//! キーの形式・ハッシュ・照合の順・表への SQL・拒否の応答は共有 crate
//! `banto-api-keys`（Hub・ChronoGazer と同じ物）が持つ。ここが決めるのは次の 2 つだけ:
//!
//! - 接頭辞 `al`（キーは `al_{prefix}_{secret}`）。
//! - スコープは読み取りと SCADA の ACK を独立に指定する。定義の適用はセッション専用。
//!
//! キーの発行・一覧・失効・削除は管理者のセッションだけ（`/api/api-keys*`、ChronoGazer と
//! 同じ形。[`api_keys_router`]）。

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use banto_admin_services::audit::AuditLogService;
use banto_admin_services::users::Role;
use banto_api_keys::ApiKeyScopes;
use banto_core::{BantoError, ErrorBody, FieldError};
use banto_server::routes::{record_write, require_role_at_least, AuditActor, RoleGuard};
use banto_server::{require_auth, ApiError, AuthState};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub use banto_api_keys::{ApiKeyDeleteOutcome, ApiKeySummary, IssuedApiKey};

/// キーの接頭辞（`al_…`）。
pub const KEY_PREFIX: &str = "al";

/// 一覧・履歴・status の詳細を読む（利用者の権限 [`crate::auth::PERM_READ`] と同じ名前）。
pub const SCOPE_READ: &str = "alarm.read";
/// SCADA が申告する操作者と端末で ACK する。読み取りを含まない。
pub const SCOPE_ACK: &str = "alarm.ack";

/// 警報サーバーの API キーのサービス。
pub type ApiKeysService = banto_api_keys::ApiKeysService<AlarmScopes>;

/// 警報サーバーがキーに決めること: 接頭辞 `al` とスコープの書式。
#[derive(Debug, Clone, Copy)]
pub struct AlarmScopes;

impl ApiKeyScopes for AlarmScopes {
    const KEY_PREFIX: &'static str = KEY_PREFIX;

    fn validate_scope(scope: &str) -> Result<(), String> {
        match scope {
            SCOPE_READ | SCOPE_ACK => Ok(()),
            other => Err(format!(
                "不明なスコープです: \"{other}\"（使えるのは \"{SCOPE_READ}\" と \"{SCOPE_ACK}\" です）"
            )),
        }
    }
}

/// 照合で得たスコープ（発行のときに検査済み。知らない文字列は無視して許す側に倒さない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyScopes {
    read: bool,
    ack: bool,
}

impl KeyScopes {
    pub fn from_strings(scopes: &[String]) -> Self {
        Self {
            read: scopes.iter().any(|scope| scope == SCOPE_READ),
            ack: scopes.iter().any(|scope| scope == SCOPE_ACK),
        }
    }

    pub fn can_ack(self) -> bool {
        self.ack
    }

    pub fn can_read(self) -> bool {
        self.read
    }
}

const AUDIT_RESOURCE: &str = "api_keys";

#[derive(Clone)]
struct ApiKeysAdminState {
    api_keys: ApiKeysService,
    audit: AuditLogService,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateApiKeyRequest {
    name: String,
    scopes: Vec<String>,
    /// 任意の期限（epoch ミリ秒）。省略・`null` は無期限。
    #[serde(default)]
    expires_at: Option<i64>,
}

#[derive(Debug, Serialize)]
struct IssuedApiKeyResponse {
    id: i64,
    name: String,
    prefix: String,
    scopes: Vec<String>,
    /// 平文のキー全体。この応答限り。
    key: String,
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// 期限は今より後に限る（Hub・ChronoGazer と同じ文言）。
fn validate_expires_at(expires_at: Option<i64>, now_ms: i64) -> Result<(), BantoError> {
    match expires_at {
        Some(expires_at) if expires_at <= now_ms => Err(BantoError::Validation {
            field_errors: vec![FieldError {
                field: "expiresAt".to_string(),
                message: "有効期限は現在時刻より後の日時を指定してください".to_string(),
            }],
        }),
        _ => Ok(()),
    }
}

async fn api_keys_list(
    State(state): State<ApiKeysAdminState>,
) -> Result<Json<Vec<ApiKeySummary>>, ApiError> {
    Ok(Json(state.api_keys.list().await?))
}

async fn api_keys_create(
    State(state): State<ApiKeysAdminState>,
    axum::Extension(actor): axum::Extension<AuditActor>,
    Json(body): Json<CreateApiKeyRequest>,
) -> Result<Response, ApiError> {
    validate_expires_at(body.expires_at, now_ms())?;
    let issued = state
        .api_keys
        .issue(&body.name, body.scopes, body.expires_at)
        .await?;
    record_write(
        &state.audit,
        &actor,
        "create",
        AUDIT_RESOURCE,
        Some(&issued.id.to_string()),
        Some(json!({
            "name": issued.name,
            "prefix": issued.prefix,
            "scopes": issued.scopes,
            "expiresAt": body.expires_at,
        })),
    )
    .await;
    let response = IssuedApiKeyResponse {
        id: issued.id,
        name: issued.name,
        prefix: issued.prefix,
        scopes: issued.scopes,
        key: issued.key,
    };
    Ok((StatusCode::CREATED, Json(response)).into_response())
}

async fn api_keys_revoke(
    State(state): State<ApiKeysAdminState>,
    axum::Extension(actor): axum::Extension<AuditActor>,
    Path(id): Path<i64>,
) -> Result<Json<ApiKeySummary>, ApiError> {
    let summary = state.api_keys.revoke(id).await?;
    record_write(
        &state.audit,
        &actor,
        "revoke",
        AUDIT_RESOURCE,
        Some(&id.to_string()),
        Some(json!({ "name": summary.name, "prefix": summary.prefix })),
    )
    .await;
    Ok(Json(summary))
}

async fn api_keys_delete(
    State(state): State<ApiKeysAdminState>,
    axum::Extension(actor): axum::Extension<AuditActor>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let outcome = state.api_keys.delete(id).await?;
    if let ApiKeyDeleteOutcome::Deleted(summary) = &outcome {
        record_write(
            &state.audit,
            &actor,
            "delete",
            AUDIT_RESOURCE,
            Some(&id.to_string()),
            Some(json!({ "name": summary.name, "prefix": summary.prefix })),
        )
        .await;
    }
    Ok(match outcome {
        ApiKeyDeleteOutcome::Deleted(_) => StatusCode::NO_CONTENT.into_response(),
        ApiKeyDeleteOutcome::StillActive => (
            StatusCode::CONFLICT,
            Json(ErrorBody::Other {
                message: "有効な API キーは削除できません。先に失効させてください".to_string(),
            }),
        )
            .into_response(),
    })
}

/// `/api/api-keys*`（管理者のセッションだけ。キーで来た要求は banto の `require_auth` が
/// セッションとして照合して 401 で断る）。
pub(crate) fn api_keys_router(
    api_keys: ApiKeysService,
    audit: AuditLogService,
    auth: AuthState,
) -> Router {
    let state = ApiKeysAdminState {
        api_keys,
        audit: audit.clone(),
    };
    Router::new()
        .route("/api/api-keys", get(api_keys_list).post(api_keys_create))
        .route("/api/api-keys/{id}", axum::routing::delete(api_keys_delete))
        .route("/api/api-keys/{id}/revoke", post(api_keys_revoke))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            RoleGuard {
                auth: auth.clone(),
                min: Role::Admin,
                resource: AUDIT_RESOURCE,
                audit,
            },
            require_role_at_least,
        ))
        .layer(middleware::from_fn_with_state(auth, require_auth))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_and_ack_are_independent() {
        assert!(AlarmScopes::validate_scope("alarm.read").is_ok());
        assert!(AlarmScopes::validate_scope("alarm.ack").is_ok());
        assert!(AlarmScopes::validate_scope("alarm.define").is_err());
        assert!(KeyScopes::from_strings(&["alarm.ack".into()]).can_ack());
        assert!(!KeyScopes::from_strings(&["alarm.read".into()]).can_ack());
        assert!(AlarmScopes::validate_scope("read").is_err());
        assert!(KeyScopes::from_strings(&["alarm.read".into()]).can_read());
        assert!(!KeyScopes::from_strings(&["alarm.ack".into()]).can_read());
    }

    #[test]
    fn expires_at_must_be_in_the_future() {
        assert!(validate_expires_at(None, 1_000).is_ok());
        assert!(validate_expires_at(Some(1_001), 1_000).is_ok());
        assert!(validate_expires_at(Some(1_000), 1_000).is_err());
    }
}
