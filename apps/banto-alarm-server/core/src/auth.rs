//! 警報サーバーの共通認証（I3）。Hub の証明でセッションを作り、ユーザー管理は Hub で行う。
//! 警報サーバーは利用者の表を持たない。未参加でも機械用の API キーは自分の DB で照合する。
//!
//! ## 権限（banto#697 の利用者ごとの権限）
//!
//! | 権限 | 中身 | API キー |
//! | --- | --- | --- |
//! | [`PERM_READ`] `alarm.read` | 一覧・履歴・status の詳細を読む（P4b・P4c の読む口） | スコープ `alarm.read` で可 |
//! | [`PERM_ACK`] `alarm.ack` | ACK（P4c） | スコープ `alarm.ack` で可（SCADA の申告） |
//! | [`PERM_DEFINE`] `alarm.define` | 定義の適用（P5a、[`crate::apply`]） | 不可（P5a。適用は人の操作で、セッションのアカウントを残す） |
//!
//! 権限はロールとは別の軸で、ロールからは出ない（banto#697: 管理者も既定では持たない）。
//! Hub の管理者が利用者ごとに付ける。
//! ロールは banto の管理の口（監査・API キーは admin）にだけ使う（Hub と同じ）。
//!
//! ## 口の守り方
//!
//! 警報の口（`/api/v1/*` の status の詳細・P4b・P4c の口）は [`protect`] で包む。外から内へ:
//!
//! 1. [`api_key_gate`]: `Authorization: Bearer al_…` は API キーとして照合し、通れば
//!    [`Actor::ApiKey`] を載せる（通らなければ 401・500 で止め、セッションには落とさない）。
//!    ほかのアプリのキーの形（`bh_…`・`cg_…`）は 401。
//! 2. セッション: キーでなければ banto の `require_auth`（無い・無効なトークンは 401）。
//! 3. CSRF（`X-Banto-Client`）: セッションの要求だけに求める（キーはブラウザが勝手に付けない）。
//!    認証の内側に置き、認証の無い要求は印の有無に関わらず 401 にする。
//! 4. [`Actor::Session`] を載せる（`require_auth` が確かめたアカウント・権限・監査の主体）。
//! 5. 口ごとの権限（[`require_alarm_permission`]）: 足りなければ `denied` を監査に残して 403。
//!
//! ## ACK の押した人（#1527）
//!
//! セッションは証明の sub と名前を使う。SCADA のキーではキーの id とラベルを確かめ、
//! そのキーで申告された利用者・端末は別の欄で扱う。

use std::sync::Arc;

use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use banto_admin_services::audit::{AuditEntry, AuditLogService};
use banto_admin_services::permissions::{PermissionCatalog, PermissionKey};
use banto_admin_services::settings::SettingsService;
use banto_core::{BantoError, ErrorBody};
use banto_server::identity::{joiner_auth_status_router, JoinerRole};
use banto_server::routes::{
    audit_log_router, audit_logout_middleware, bearer_token, record_denied_as, AuditActor,
    LogoutAuditState,
};
use banto_server::{
    auth_routes, require_auth, require_banto_client_header, AuthMode, AuthState,
    AuthenticatedSession, GrantRegistry, SessionPermissions, SessionValidation,
};
use banto_storage::Db;
use serde_json::json;
use sqlx::SqlitePool;

use crate::api_keys::{self, ApiKeysService, KeyScopes, KEY_PREFIX};
use crate::identity::HubIdentity;

/// 一覧・履歴・status の詳細を読む。
pub const PERM_READ: &str = "alarm.read";
/// ACK（確認）。セッションと SCADA のキーのどちらも、読み取りとは別に許す。
pub const PERM_ACK: &str = "alarm.ack";
/// 定義の適用（P5。P4a では定義だけ）。
pub const PERM_DEFINE: &str = "alarm.define";

/// 拒否の監査の `resource`。
const ALARM_RESOURCE: &str = "alarms";
/// 失効・期限切れのキーの拒否の監査の `resource`（Hub・ChronoGazer と同じ）。
const API_KEYS_RESOURCE: &str = "api_keys";
/// API キーの主体の監査の `actor_role`・`actor_kind`（ChronoGazer と同じ綴り）。
const API_KEY_ACTOR_ROLE: &str = "api_key";
const API_KEY_ACTOR_KIND: &str = "apikey";
const ORIGIN_REST: &str = "rest";

/// 警報サーバーが登録する権限（モジュール doc の表）。登録の順が管理画面の並び。
pub fn permission_catalog() -> PermissionCatalog {
    PermissionCatalog::empty()
        .register(
            PERM_READ,
            "permissions.alarmRead.label",
            "permissions.alarmRead.description",
        )
        .and_then(|catalog| {
            catalog.register(
                PERM_ACK,
                "permissions.alarmAck.label",
                "permissions.alarmAck.description",
            )
        })
        .and_then(|catalog| {
            catalog.register(
                PERM_DEFINE,
                "permissions.alarmDefine.label",
                "permissions.alarmDefine.description",
            )
        })
        .expect("警報サーバーの権限の名前は正しい形で、重ならない")
}

/// 口が求める権限（[`require_alarm_permission`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlarmPermission {
    Read,
    Ack,
    Define,
}

impl AlarmPermission {
    pub fn key(self) -> &'static str {
        match self {
            Self::Read => PERM_READ,
            Self::Ack => PERM_ACK,
            Self::Define => PERM_DEFINE,
        }
    }

    fn parsed(self) -> PermissionKey {
        PermissionKey::parse(self.key()).expect("権限の名前は正しい形")
    }
}

/// 認証の部品一式（起動のときに DB の pool から作る）。`Clone` は安い。
#[derive(Clone)]
pub struct Auth {
    joiner: Option<JoinerRole>,
    pub audit: AuditLogService,
    pub settings: SettingsService,
    pub state: AuthState,
    pub api_keys: ApiKeysService,
}

impl Auth {
    /// 機械用のキーだけを使う起動。ローカルアカウント・匿名の管理者は作らない。
    pub async fn open(pool: &SqlitePool) -> Result<Self, BantoError> {
        Self::open_with_identity(pool, None).await
    }

    pub async fn open_with_identity(
        pool: &SqlitePool,
        identity: Option<HubIdentity>,
    ) -> Result<Self, BantoError> {
        let db = Db::Sqlite(pool.clone());
        let audit = AuditLogService::new(db.clone());
        let settings = SettingsService::new(db).without_local_accounts();
        // 参加前・資格を読み取れない起動でも、参加用 migration の必須の行を確かめる。
        let mode = settings.auth_config().await?;
        if !mode.disabled && settings.get("auth.disabled_role").await?.is_none() {
            return Err(BantoError::Other(
                "設定 auth.disabled_role がありません".into(),
            ));
        }
        let joiner = match identity {
            Some(identity) if !mode.disabled => {
                identity.publish_at_startup().await;
                Some(identity.joiner(audit.clone()))
            }
            _ => None,
        };
        let state = match &joiner {
            Some(role) => role.auth_state(),
            None => {
                // 初期値 auth.disabled=true でも grant は発行しない。
                let state = AuthState::new(
                    |_: String, _: String| Box::pin(async { None }),
                    SessionValidation::DisabledNoRevocation,
                );
                state.switch_auth_mode(AuthMode::NoLogin);
                state
            }
        };
        Ok(Self {
            joiner,
            audit,
            settings,
            state,
            api_keys: ApiKeysService::new(pool.clone()),
        })
    }
}

/// ログイン・ログアウト・認証状態・監査ログ・API キー。利用者とパスワードは Hub で管理する。
pub fn admin_router(auth: &Auth) -> Router {
    let audited_auth_routes =
        auth_routes(auth.state.clone()).layer(middleware::from_fn_with_state(
            LogoutAuditState {
                auth: auth.state.clone(),
                audit: auth.audit.clone(),
            },
            audit_logout_middleware,
        ));
    let status = match &auth.joiner {
        Some(role) => joiner_auth_status_router(
            role,
            Arc::new(GrantRegistry::new()),
            Some(Arc::new(|| {
                [("identityEnabled".into(), json!(true))]
                    .into_iter()
                    .collect()
            })),
        ),
        None => Router::new().route(
            "/api/auth/status",
            axum::routing::get(|| async { Json(json!({"grants": {}, "identityEnabled": false})) }),
        ),
    };
    Router::new()
        .merge(audited_auth_routes)
        .merge(status)
        .merge(audit_log_router(
            auth.audit.clone(),
            auth.settings.clone(),
            auth.state.clone(),
        ))
        .merge(api_keys::api_keys_router(
            auth.api_keys.clone(),
            auth.audit.clone(),
            auth.state.clone(),
        ))
        .layer(middleware::from_fn(require_banto_client_header))
}

/// 警報の口の要求の主体（モジュール doc「口の守り方」）。
#[derive(Clone)]
pub enum Actor {
    /// ログインのセッション（banto の `require_auth` が確かめた物）。
    Session {
        /// 参加側にはローカルの利用者の行が無いので常に None。
        account_id: Option<i64>,
        /// 発行元の `sub`（banto の `Identity.account_id`。使い回さない識別子）。
        account_uid: Option<String>,
        /// 利用者名（`Identity.id`）。
        username: String,
        /// この要求の時点で持っている権限（登録した物だけ）。
        permissions: SessionPermissions,
        /// 監査の主体の写し（`require_auth` が認可の時点で載せた物）。
        audit: AuditActor,
    },
    /// API キー。`label` は監査に載せる `名前（prefix）`。
    ApiKey {
        id: i64,
        label: String,
        scopes: KeyScopes,
    },
}

impl std::fmt::Debug for Actor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session {
                account_id,
                username,
                ..
            } => f
                .debug_struct("Session")
                .field("account_id", account_id)
                .field("username", username)
                .finish_non_exhaustive(),
            Self::ApiKey { id, label, scopes } => f
                .debug_struct("ApiKey")
                .field("id", id)
                .field("label", label)
                .field("scopes", scopes)
                .finish(),
        }
    }
}

impl Actor {
    /// `permission` を持つか。API キーに定義の適用は許さない。
    pub fn allows(&self, permission: AlarmPermission) -> bool {
        match self {
            Self::Session { permissions, .. } => permissions.has(&permission.parsed()),
            Self::ApiKey { scopes, .. } => match permission {
                AlarmPermission::Read => scopes.can_read(),
                AlarmPermission::Ack => scopes.can_ack(),
                AlarmPermission::Define => false,
            },
        }
    }

    /// 監査の主体。
    pub fn audit_actor(&self) -> AuditActor {
        match self {
            Self::Session { audit, .. } => audit.clone(),
            Self::ApiKey { label, .. } => AuditActor {
                username: label.clone(),
                id: None,
                uid: None,
                role: API_KEY_ACTOR_ROLE.to_string(),
                kind: API_KEY_ACTOR_KIND.to_string(),
            },
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Actor {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Actor>()
            .cloned()
            .ok_or_else(banto_api_keys::unauthorized_response)
    }
}

/// 認証の層が確認した ACK の主体。SCADA の利用者名はここでは受け取らない。
#[derive(Debug, Clone)]
pub enum AckOperator {
    Session {
        account_uid: String,
        username: String,
    },
    Scada {
        key_id: i64,
        key_label: String,
    },
}

impl<S: Send + Sync> FromRequestParts<S> for AckOperator {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Actor>() {
            Some(
                actor @ Actor::Session {
                    account_id: None,
                    account_uid: Some(account_uid),
                    username,
                    ..
                },
            ) if !account_uid.is_empty() && actor.allows(AlarmPermission::Ack) => {
                Ok(Self::Session {
                    account_uid: account_uid.clone(),
                    username: username.clone(),
                })
            }
            Some(actor @ Actor::ApiKey { id, label, .. }) if actor.allows(AlarmPermission::Ack) => {
                Ok(Self::Scada {
                    key_id: *id,
                    key_label: label.clone(),
                })
            }
            Some(_) => Err(forbidden_response()),
            None => Err(banto_api_keys::unauthorized_response()),
        }
    }
}

/// 定義を適用する人（P5a、設計 §6「P5a で決めたこと」）。定義の適用の口が引数に取る。
/// `alarm.define` を持つ**ログインのセッション**からだけ作れる。
/// API キーは 403（適用は人の操作で、誰が適用したかをセッションのアカウントで残すため）。
#[derive(Debug, Clone)]
pub struct DefineOperator {
    /// ローカルの利用者の行は無いので None。
    pub account_id: Option<i64>,
    /// 適用した人の使い回さないアカウントの識別子（発行元の `sub`）。
    pub account_uid: String,
    /// 適用した人の利用者名（セッションの物）。
    pub username: String,
}

impl<S: Send + Sync> FromRequestParts<S> for DefineOperator {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Actor>() {
            Some(
                actor @ Actor::Session {
                    account_id: None,
                    account_uid: Some(account_uid),
                    username,
                    ..
                },
            ) if actor.allows(AlarmPermission::Define) => Ok(Self {
                account_id: None,
                account_uid: account_uid.clone(),
                username: username.clone(),
            }),
            Some(_) => Err(forbidden_response()),
            None => Err(banto_api_keys::unauthorized_response()),
        }
    }
}

fn forbidden_response() -> Response {
    (StatusCode::FORBIDDEN, Json(ErrorBody::Forbidden)).into_response()
}

/// `Bearer` の値の道。
#[derive(Debug, PartialEq, Eq)]
enum BearerKind {
    /// `al_…`: この app のキー。
    OwnKey,
    /// ほかのアプリのキーの形（小文字の接頭辞と `_`）。
    ForeignKey,
    /// それ以外（セッションのトークン。banto のトークンは `_` を含まない）。
    Other,
}

fn classify_bearer(token: &str) -> BearerKind {
    if token
        .strip_prefix(KEY_PREFIX)
        .is_some_and(|rest| rest.starts_with('_'))
    {
        return BearerKind::OwnKey;
    }
    match token.split_once('_') {
        Some((head, _))
            if !head.is_empty()
                && head.len() <= 8
                && head.bytes().all(|b| b.is_ascii_lowercase()) =>
        {
            BearerKind::ForeignKey
        }
        _ => BearerKind::Other,
    }
}

/// 外側の層: `al_…` を照合して [`Actor::ApiKey`] を載せる（モジュール doc の 1）。
async fn api_key_gate(State(auth): State<Auth>, mut req: Request, next: Next) -> Response {
    // 主体を載せるのはこの層と [`attach_session_actor`] だけ。
    req.extensions_mut().remove::<Actor>();
    let Some(token) = bearer_token(req.headers()).map(str::to_owned) else {
        return next.run(req).await;
    };
    match classify_bearer(&token) {
        BearerKind::Other => next.run(req).await,
        BearerKind::ForeignKey => banto_api_keys::unauthorized_response(),
        BearerKind::OwnKey => {
            let method = req.method().as_str().to_string();
            let path = req.uri().path().to_string();
            match verify_key(&auth, &token, &method, &path).await {
                Ok(actor) => {
                    req.extensions_mut().insert(actor);
                    next.run(req).await
                }
                Err(response) => response,
            }
        }
    }
}

#[allow(clippy::result_large_err)]
async fn verify_key(auth: &Auth, token: &str, method: &str, path: &str) -> Result<Actor, Response> {
    let now_ms = api_keys::now_ms();
    match banto_api_keys::api_key_verdict(auth.api_keys.check(token, now_ms).await) {
        Ok(ctx) => {
            if let Err(err) = auth
                .api_keys
                .touch_last_used(ctx.id, now_ms, ctx.last_used_at_ms)
                .await
            {
                eprintln!("banto-alarm-server: API キーの最終使用の更新に失敗しました: {err}");
            }
            Ok(Actor::ApiKey {
                id: ctx.id,
                label: ctx.actor_label(),
                scopes: KeyScopes::from_strings(&ctx.scopes),
            })
        }
        Err((rejection, denied)) => {
            if let Some(denied) = denied {
                auth.audit
                    .record(AuditEntry {
                        actor_username: None,
                        actor_role: None,
                        actor_id: None,
                        actor_uid: None,
                        actor_kind: None,
                        action: "denied",
                        resource: API_KEYS_RESOURCE,
                        entity_id: Some(&denied.id.to_string()),
                        detail: Some(json!({
                            "reason": denied.reason,
                            "name": denied.name,
                            "method": method,
                            "path": path,
                        })),
                        origin: ORIGIN_REST,
                        result: "denied",
                    })
                    .await;
            }
            if let banto_api_keys::ApiKeyRejection::Unavailable(err) = &rejection {
                eprintln!("banto-alarm-server: API キーを照合できませんでした: {err}");
            }
            Err(banto_api_keys::api_key_rejection_response(rejection))
        }
    }
}

fn request_is_api_key(req: &Request) -> bool {
    matches!(req.extensions().get::<Actor>(), Some(Actor::ApiKey { .. }))
}

/// CSRF の確認。キーで通った要求には求めない（モジュール doc の 3）。
async fn require_csrf_unless_api_key(req: Request, next: Next) -> Response {
    if request_is_api_key(&req) {
        return next.run(req).await;
    }
    require_banto_client_header(req, next).await
}

/// キーで通った要求はそのまま、それ以外は banto の `require_auth`（モジュール doc の 2）。
async fn require_session_or_api_key(
    State(auth): State<AuthState>,
    req: Request,
    next: Next,
) -> Response {
    if request_is_api_key(&req) {
        return next.run(req).await;
    }
    require_auth(State(auth), req, next).await
}

/// `require_auth` が確かめたセッションを [`Actor::Session`] にする（モジュール doc の 4）。
/// どちらの主体も無いのは層の組み方の誤りなので 401（開く側に倒さない）。
async fn attach_session_actor(mut req: Request, next: Next) -> Response {
    if request_is_api_key(&req) {
        return next.run(req).await;
    }
    let session = req.extensions().get::<AuthenticatedSession>().cloned();
    let permissions = req.extensions().get::<SessionPermissions>().cloned();
    let audit = req.extensions().get::<AuditActor>().cloned();
    let (Some(session), Some(permissions), Some(audit)) = (session, permissions, audit) else {
        return banto_api_keys::unauthorized_response();
    };
    req.extensions_mut().insert(Actor::Session {
        account_id: None,
        account_uid: session.identity.account_id.clone(),
        username: session.identity.id.clone(),
        permissions,
        audit,
    });
    next.run(req).await
}

/// 要求の `Authorization: Bearer …` の値（API キーかセッションのトークン）。
pub fn request_token(headers: &axum::http::HeaderMap) -> Option<String> {
    bearer_token(headers).map(str::to_owned)
}

/// 開いたままの口（WebSocket の配信、P4b）の確かめ直し: `token` が今も有効で `permission`
/// を持つか。API キーは失効・期限切れ・スコープ、セッションはログアウト・期限切れ・権限の
/// 取り外しで `false`。DB を読めないときも `false`（開く側に倒さない）。監査は残さない
/// （開いた時点の要求で残っている）。
pub async fn still_allowed(auth: &Auth, token: &str, permission: AlarmPermission) -> bool {
    match classify_bearer(token) {
        BearerKind::OwnKey => {
            match banto_api_keys::api_key_verdict(
                auth.api_keys.check(token, api_keys::now_ms()).await,
            ) {
                Ok(ctx) => {
                    permission == AlarmPermission::Read
                        && KeyScopes::from_strings(&ctx.scopes).can_read()
                }
                Err(_) => false,
            }
        }
        BearerKind::ForeignKey => false,
        BearerKind::Other => matches!(
            auth.state.authenticate_with_permissions(token).await,
            Ok(Some((_, permissions))) if permissions.has(&permission.parsed())
        ),
    }
}

/// [`require_alarm_permission`] の state。
#[derive(Clone)]
pub struct AlarmGuard {
    pub permission: AlarmPermission,
    pub audit: AuditLogService,
}

/// 口ごとの権限（モジュール doc の 5）。[`protect`] の内側に `route_layer` で掛ける。
/// 足りなければ `denied`（`detail` は `{method, path, permission}`）を残して 403。
pub async fn require_alarm_permission(
    State(guard): State<AlarmGuard>,
    req: Request,
    next: Next,
) -> Response {
    let Some(actor) = req.extensions().get::<Actor>().cloned() else {
        return banto_api_keys::unauthorized_response();
    };
    if actor.allows(guard.permission) {
        return next.run(req).await;
    }
    let detail = json!({
        "method": req.method().as_str(),
        "path": req.uri().path(),
        "permission": guard.permission.key(),
    });
    record_denied_as(
        &guard.audit,
        &actor.audit_actor(),
        ORIGIN_REST,
        ALARM_RESOURCE,
        Some(detail),
    )
    .await;
    forbidden_response()
}

/// 警報の口のルーター `routes` に、`permission` の検査と認証の層を掛ける（モジュール doc
/// 「口の守り方」）。P4b・P4c の口はこれで包んで [`crate::api::router`] に足す。
pub fn protect(routes: Router, permission: AlarmPermission, auth: &Auth) -> Router {
    routes
        .route_layer(middleware::from_fn_with_state(
            AlarmGuard {
                permission,
                audit: auth.audit.clone(),
            },
            require_alarm_permission,
        ))
        .layer(middleware::from_fn(attach_session_actor))
        .layer(middleware::from_fn(require_csrf_unless_api_key))
        .layer(middleware::from_fn_with_state(
            auth.state.clone(),
            require_session_or_api_key,
        ))
        .layer(middleware::from_fn_with_state(auth.clone(), api_key_gate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_registers_the_three_permissions() {
        let catalog = permission_catalog();
        let keys: Vec<_> = catalog
            .entries()
            .iter()
            .map(|entry| entry.key.as_str().to_string())
            .collect();
        assert_eq!(keys, ["alarm.read", "alarm.ack", "alarm.define"]);
    }

    #[test]
    fn bearer_values_are_classified() {
        assert_eq!(classify_bearer("al_abcdefgh_secret"), BearerKind::OwnKey);
        assert_eq!(
            classify_bearer("bh_abcdefgh_secret"),
            BearerKind::ForeignKey
        );
        assert_eq!(
            classify_bearer("cg_abcdefgh_secret"),
            BearerKind::ForeignKey
        );
        assert_eq!(
            classify_bearer("0b4c6e7a-1f2d-4c3b-9a8e-123456789abc"),
            BearerKind::Other
        );
    }

    #[test]
    fn key_scopes_never_grant_define() {
        let key = Actor::ApiKey {
            id: 1,
            label: "scada（abc）".into(),
            scopes: KeyScopes::from_strings(&["alarm.read".into()]),
        };
        assert!(key.allows(AlarmPermission::Read));
        assert!(!key.allows(AlarmPermission::Ack));
        assert!(!key.allows(AlarmPermission::Define));
        let scada = Actor::ApiKey {
            id: 2,
            label: "panel".into(),
            scopes: KeyScopes::from_strings(&["alarm.ack".into(), "alarm.read".into()]),
        };
        assert!(scada.allows(AlarmPermission::Ack));
        assert!(scada.allows(AlarmPermission::Read));
        assert!(!scada.allows(AlarmPermission::Define));
    }
}
