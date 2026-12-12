//! 共通認証の発行元。鍵は PC に 1 組だけなので、別の DB の利用者で発行させない。
//! 発行元の Router は通常の Router と別に持ち、サービスの既定の TLS だけに足す。

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use banto_admin_services::identity::{IssuerConfig, IssuerKeyStore};
use banto_core::BantoError;
use banto_server::identity::{issuer_users, IssuerRole};
use banto_server::{require_banto_client_header, ApiError, AuthState};
use sqlx::SqlitePool;

use super::{HubHostKind, ProfileDirs, TlsPlan};
use crate::audit::AuditLogService;
use crate::db::Db;
use crate::hub_tls_prepare::load::DEFAULT_TLS_PORT;
use crate::local_admin::{is_loopback_bind, LocalAdminState};
use crate::profile_paths::DEFAULT_PROFILE_ID;
use crate::users::UsersService;

/// サービスが ACL を確かめて握った既定の profile の config の DB だけ。
/// この経路は Windows サービス本体が排他を持つため、runtime の profile_lock は空になる。
/// BANTO_HUB_ROOT・BANTO_DB の差し替えで、PC 共通の鍵を別の DB に結び付けない。
pub(super) fn issuer_eligible(
    host: HubHostKind,
    profile: &str,
    db_pinned: bool,
    dirs: Option<&ProfileDirs>,
    tls: Option<&TlsPlan>,
) -> Result<bool, BantoError> {
    if !service_tls(tls) {
        return Ok(false);
    }
    protected_service_profile(host, profile, db_pinned, dirs)
}

/// サービス用の固定保管庫を使える正規の DB とプロファイルか。発行元と LAN TLS の共通条件。
pub(super) fn protected_service_profile(
    host: HubHostKind,
    profile: &str,
    db_pinned: bool,
    dirs: Option<&ProfileDirs>,
) -> Result<bool, BantoError> {
    if host != HubHostKind::Service || profile != DEFAULT_PROFILE_ID || !db_pinned {
        return Ok(false);
    }
    let Some(dirs) = dirs.filter(|dirs| dirs.checked_access.is_some()) else {
        return Ok(false);
    };
    is_machine_profile(dirs)
}

#[cfg(windows)]
fn is_machine_profile(dirs: &ProfileDirs) -> Result<bool, BantoError> {
    use banto_hub_tls_trust::{win::WindowsTlsTrustOps, TlsTrustOps, PRODUCT_DIR};
    use banto_safe_root::guard::{paths_match, MachineEnvironment};

    let root = WindowsTlsTrustOps
        .machine_env()
        .program_data()
        .map_err(BantoError::Other)?;
    let expected = root
        .join(PRODUCT_DIR)
        .join("profiles")
        .join(DEFAULT_PROFILE_ID);
    Ok(paths_match(dirs.profile.final_path(), &expected)
        && paths_match(dirs.config.final_path(), &expected.join("config")))
}

#[cfg(not(windows))]
fn is_machine_profile(_: &ProfileDirs) -> Result<bool, BantoError> {
    Ok(false)
}

fn service_tls(plan: Option<&TlsPlan>) -> bool {
    matches!(plan, Some(TlsPlan::Default(tls)) if tls.port() == DEFAULT_TLS_PORT)
}

/// 平文とシェルに渡す元の Router は変えない。同じポートでも、利用者用・任意の TLS は除く。
pub(super) fn tls_router(plan: &TlsPlan, app: &Router, issuer: Option<Router>) -> Router {
    match issuer {
        Some(routes) if service_tls(Some(plan)) => app.clone().merge(routes),
        _ => app.clone(),
    }
}

pub(super) async fn has_apps(pool: &SqlitePool) -> Result<bool, BantoError> {
    // 資格の失効は登録の解除ではない。鍵の有無や起動経路にも依存させない。
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM identity_apps)")
        .fetch_one(pool)
        .await
        .map_err(|err| BantoError::Other(format!("参加のアプリを確認できません: {err}")))
}

pub(super) fn open(
    db: Db,
    users: UsersService,
    registered: bool,
    eligible: bool,
) -> Result<(UsersService, Option<IssuerRole>), BantoError> {
    let store = if eligible {
        crate::identity_store::open_if_prepared()?
    } else {
        None
    };
    if registered && eligible && store.is_none() {
        return Err(BantoError::Other(
            "参加のアプリがありますが、発行元の鍵がありません".into(),
        ));
    }
    open_role(db, users, store)
}

fn open_role(
    db: Db,
    users: UsersService,
    store: Option<Arc<dyn IssuerKeyStore>>,
) -> Result<(UsersService, Option<IssuerRole>), BantoError> {
    if let Some(store) = store {
        let role = IssuerRole::open(db, users, store, IssuerConfig::default())?;
        Ok((role.users().clone(), Some(role)))
    } else {
        // CLI と同じく準備前から新しい名前に適用する。既存の名前を起動時に変更しない。
        Ok((issuer_users(users), None))
    }
}

pub(super) fn check_startup(
    registered: bool,
    issuing: bool,
    locked_down: bool,
    bind: &str,
) -> Result<(), BantoError> {
    if registered && !locked_down {
        return Err(BantoError::Other(
            "参加のアプリがあるため、Hub のロックダウンが必要です".into(),
        ));
    }
    if (registered || issuing) && !is_loopback_bind(bind) {
        return Err(BantoError::Other(
            "共通認証の発行元では平文の待ち受けをループバックに限定してください".into(),
        ));
    }
    Ok(())
}

/// 上流の管理の口は admin の grant も受け付ける。Hub では実アカウントに限定する。
/// ロックダウン時に grant の失効より先にフラグが立つので、両方の確認が要る。
async fn require_account(
    State((local, auth)): State<(LocalAdminState, AuthState)>,
    req: Request,
    next: Next,
) -> Response {
    if !local.is_locked_down() {
        return ApiError(BantoError::Forbidden).into_response();
    }
    let Some(token) = banto_server::routes::bearer_token(req.headers()) else {
        return ApiError(BantoError::Unauthorized).into_response();
    };
    match auth.authenticate(token).await {
        Ok(Some(session)) if session.grant.is_none() && session.stamp.is_some() => {
            next.run(req).await
        }
        Ok(Some(_)) => ApiError(BantoError::Forbidden).into_response(),
        Ok(None) => ApiError(BantoError::Unauthorized).into_response(),
        Err(err) => ApiError(err).into_response(),
    }
}

pub(super) fn routes(
    role: IssuerRole,
    audit: AuditLogService,
    auth: AuthState,
    local: LocalAdminState,
) -> Router {
    // 管理者のセッションには Hub の CSRF 保護を適用する。参加アプリはアプリ資格で照合し、
    // セッションやブラウザー用のヘッダーを使わない。公開鍵の読み取りは上流どおり公開。
    let admin = role
        .admin_router(audit.clone(), auth.clone())
        .layer(middleware::from_fn_with_state(
            (local, auth),
            require_account,
        ))
        .layer(middleware::from_fn(require_banto_client_header));
    role.app_router(audit).merge(admin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::StatusCode;
    use banto_admin_services::identity::{IssuerSecrets, MemoryIssuerKeyStore};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use crate::local_admin::{local_admin_grant_kind, LocalAdminService};
    use crate::settings::SettingsService;
    use crate::users::Role;

    #[tokio::test]
    async fn only_the_service_default_tls_port_can_serve_identity() {
        use crate::hub_tls_prepare::{generate_identity, load::DefaultHubTls};
        use crate::tls_listener::TlsConfig;
        let now = 1_790_000_000;
        let pem = generate_identity(now).unwrap();
        let tls = DefaultHubTls::from_checked_pem(
            DEFAULT_TLS_PORT,
            pem.cert_pem.as_bytes().to_vec(),
            pem.key_pem.as_bytes().to_vec(),
            "hub-cert.pem".into(),
            now,
        )
        .unwrap();
        let path = "/api/identity/keys";
        let plain = Router::new();
        let issuer = Router::new().route(path, axum::routing::get(|| async { StatusCode::OK }));
        let router = |plan| tls_router(&plan, &plain, Some(issuer.clone()));
        let explicit = TlsPlan::Explicit(TlsConfig::in_memory(
            DEFAULT_TLS_PORT,
            vec![],
            Default::default(),
        ));
        let wrong_port = TlsPlan::Default(tls.clone().with_port(0));
        let default = TlsPlan::Default(tls.clone());
        assert_eq!(
            call(&router(default), path, "", false, None).await.status(),
            StatusCode::OK
        );
        for other in [&plain, &router(explicit), &router(wrong_port)] {
            assert_eq!(
                call(other, path, "", false, None).await.status(),
                StatusCode::NOT_FOUND
            );
        }
        #[cfg(windows)]
        assert_eq!(
            call(&router(TlsPlan::Desktop(tls)), path, "", false, None)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn registration_protects_plain_bind_and_lockdown_even_without_tls() {
        assert!(check_startup(false, false, true, "0.0.0.0").is_ok());
        assert!(check_startup(false, true, true, "0.0.0.0").is_err());
        assert!(check_startup(true, false, true, "0.0.0.0").is_err());
        assert!(check_startup(true, false, false, "127.0.0.1").is_err());
        assert!(check_startup(true, false, true, "127.0.0.1").is_ok());
    }

    async fn call(
        app: &Router,
        path: &str,
        token: &str,
        csrf: bool,
        body: Option<Value>,
    ) -> Response {
        let mut request = axum::http::Request::builder()
            .uri(path)
            .header("Authorization", format!("Bearer {token}"));
        if csrf {
            request = request.header("X-Banto-Client", "banto");
        }
        let method = if path == "/api/identity/permissions" {
            "PUT"
        } else {
            "POST"
        };
        let request = match body {
            Some(value) => request
                .method(method)
                .header("Content-Type", "application/json")
                .body(Body::from(value.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        app.clone().oneshot(request).await.unwrap()
    }

    async fn json_body(reply: Response) -> Value {
        assert_eq!(reply.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(reply.into_body(), 16384).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn before_preparation_existing_names_can_still_log_in_but_new_names_are_checked() {
        let db = Db::Sqlite(crate::db::init_db_memory().await.unwrap());
        let previous = UsersService::new(db.clone());
        let long = "x".repeat(300);
        let password = "example password 99";
        previous
            .create_user("legacy", password, &long, Role::Viewer)
            .await
            .unwrap();
        let (users, role) = open(db.clone(), previous, false, false).unwrap();
        assert!(role.is_none());
        assert!(matches!(
            users
                .create_user("other", password, &long, Role::Viewer)
                .await,
            Err(BantoError::Validation { .. })
        ));
        let auth = crate::rest::user_auth_state(users, AuditLogService::new(db));
        assert!(auth.login("legacy", password).await.is_some());
    }

    #[tokio::test]
    async fn only_locked_account_admin_can_register_and_app_uses_its_own_credentials() {
        const APPS: &str = "/api/identity/apps";
        const PASSWORD: &str = "example password 77";
        let pool = crate::db::init_db_memory().await.unwrap();
        let db = Db::Sqlite(pool.clone());
        let users = UsersService::new(db.clone());
        assert!(!has_apps(&pool).await.unwrap());
        assert!(open_role(
            db.clone(),
            users.clone(),
            Some(Arc::new(MemoryIssuerKeyStore::empty()))
        )
        .is_err());
        let store = Arc::new(MemoryIssuerKeyStore::with(IssuerSecrets::generate()));
        let (users, role) = open_role(db.clone(), users, Some(store.clone())).unwrap();
        assert!(users
            .create_user("invalid", PASSWORD, "invalid\nname", Role::Admin)
            .await
            .is_err());
        users
            .create_user("owner", PASSWORD, "Owner", Role::Admin)
            .await
            .unwrap();
        users
            .create_user("worker", PASSWORD, "Worker", Role::Editor)
            .await
            .unwrap();
        let audit = AuditLogService::new(db.clone());
        let auth = crate::rest::user_auth_state(users.clone(), audit.clone());
        let local = LocalAdminService::load(SettingsService::new(db.clone()), users, auth.clone())
            .await
            .unwrap();
        let admin = auth.login("owner", PASSWORD).await.unwrap();
        let editor = auth.login("worker", PASSWORD).await.unwrap();
        let app = routes(role.unwrap(), audit, auth.clone(), local.state());
        let register = || Some(json!({"aud":"alarm:00112233aabbccdd","label":"Alarm"}));
        assert_eq!(
            call(&app, APPS, &admin, true, register()).await.status(),
            StatusCode::FORBIDDEN
        );
        local.lock_down().await.unwrap();
        // フラグの反映と失効の間に残っている grant を再現する。
        let grant = auth
            .issue_grant_token(
                &local.grant_spec(),
                auth.grant_generation(&local_admin_grant_kind()),
            )
            .unwrap();
        for (token, csrf) in [(&grant, true), (&editor, true), (&admin, false)] {
            assert_eq!(
                call(&app, APPS, token, csrf, register()).await.status(),
                StatusCode::FORBIDDEN
            );
        }
        assert!(!has_apps(&pool).await.unwrap());
        let registered = json_body(call(&app, APPS, &admin, true, register()).await).await;
        assert!(has_apps(&pool).await.unwrap());
        let secret = registered["secret"].as_str().unwrap();
        let permissions = json!({"permissions":[{
            "key":"alarm.ack", "labelKey":"alarm.label", "descriptionKey":"alarm.desc"
        }]});
        let delivered = json_body(
            call(
                &app,
                "/api/identity/permissions",
                secret,
                false,
                Some(permissions),
            )
            .await,
        )
        .await;
        assert_eq!(delivered["changed"], true);
        let login = || {
            Some(json!({
                "username": "owner", "password": PASSWORD,
                "nonce": "000102030405060708090a0b0c0d0e0f", "clientIp": "127.0.0.1"
            }))
        };
        let path = "/api/identity/login";
        assert_eq!(
            call(&app, path, &admin, false, login()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let issued = json_body(call(&app, path, secret, false, login()).await).await;
        assert_eq!(issued["result"], "issued");
        // 同じ DB と鍵で開き直す。TLS の無い起動でも登録のある DB の名前の条件は保つ。
        drop(app);
        let (users, inactive) =
            open(db.clone(), UsersService::new(db.clone()), true, false).unwrap();
        assert!(inactive.is_none());
        assert!(users
            .create_user("bad", PASSWORD, "invalid\nname", Role::Viewer)
            .await
            .is_err());
        let (users, role) =
            open_role(db.clone(), UsersService::new(db.clone()), Some(store)).unwrap();
        let audit = AuditLogService::new(db.clone());
        let auth = crate::rest::user_auth_state(users.clone(), audit.clone());
        let local = LocalAdminService::load(SettingsService::new(db), users, auth.clone())
            .await
            .unwrap();
        check_startup(
            has_apps(&pool).await.unwrap(),
            true,
            local.is_locked_down(),
            "127.0.0.1",
        )
        .unwrap();
        let app = routes(role.unwrap(), audit, auth, local.state());
        let review = json!({
            "nonce":"f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff", "assertion":issued["assertion"]
        });
        let renewed =
            json_body(call(&app, "/api/identity/review", secret, false, Some(review)).await).await;
        assert_eq!(renewed["result"], "renewed");
    }
}
