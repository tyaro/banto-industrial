//! 共通認証 I3。警報サーバーとは別の SQLite にテスト用 Hub を用意する。
//! 置き場と TLS 通信だけを差し替え、発行元の REST・署名・参加側の検証・
//! 権限付与は実際の banto を通す。発行元の利用者は警報 DB を復元しても戻らない。
#![allow(dead_code)]

use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use banto_admin_services::{
    audit::AuditLogService,
    identity::{IssuerConfig, IssuerSecrets, MemoryIssuerKeyStore},
    permissions::PermissionKey,
    users::{Role, UserIdentity, UsersService},
};
use banto_alarm_server_core::{
    auth, hub::HubLinkFactory, identity::HubIdentity, store, tls_identity::CheckedIdentity, Config,
    StartError,
};
use banto_identity::{Audience, KeyList};
use banto_server::identity::{
    IssuerMethod, IssuerReply, IssuerResponse, IssuerRole, IssuerTransport,
};
use banto_storage::Db;
use std::{ops::Deref, path::Path, sync::Arc};
use tower::ServiceExt;

pub const OWNER: &str = "owner";
pub const PASSWORD: &str = "owner-password-1";

pub struct Issuer {
    pub role: IssuerRole,
    pool: sqlx::SqlitePool,
}

impl Issuer {
    pub async fn prepare(dir: &Path) -> (Self, HubIdentity) {
        let pool = banto_storage::connect_sqlite(dir.join("test-issuer.db"))
            .await
            .unwrap();
        sqlx::migrate!("../../banto-hub/core/migrations-sqlite")
            .run(&pool)
            .await
            .unwrap();
        let db = Db::Sqlite(pool.clone());
        let role = IssuerRole::open(
            db.clone(),
            UsersService::new(db.clone()),
            Arc::new(MemoryIssuerKeyStore::with(IssuerSecrets::generate())),
            IssuerConfig::default(),
        )
        .unwrap();
        if !role.users().has_admin().await.unwrap() {
            role.users()
                .create_user(OWNER, PASSWORD, "管理者", Role::Admin)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO settings (key, value) VALUES ('commissioning.locked_down', 'true')",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let aud = Audience::new("alarm", "0123456789abcdef0123456789abcdef").unwrap();
        let issuer = role.issuer();
        let credential = if issuer.list_apps().await.unwrap().is_empty() {
            issuer.register_app(&aud, "alarm test").await
        } else {
            issuer.rotate_app_credential(&aud).await
        }
        .unwrap()
        .value;
        let secret = credential.secret;
        issuer
            .deliver_permissions(secret.expose(), auth::permission_catalog().entries())
            .await
            .unwrap();
        let snapshot = issuer.key_snapshot().unwrap();
        let keys =
            KeyList::verify(&snapshot.key_list, &snapshot.iss, &issuer.current_key()).unwrap();
        let router = role.app_router(AuditLogService::new(db));
        let transport: IssuerTransport = Arc::new(move |input| {
            let router = router.clone();
            let secret = secret.clone();
            Box::pin(async move {
                let method = match input.method {
                    IssuerMethod::Get => "GET",
                    IssuerMethod::Post => "POST",
                };
                let mut request = Request::builder()
                    .method(method)
                    .uri(input.path)
                    .header("content-type", "application/json");
                if input.credential {
                    request =
                        request.header("authorization", format!("Bearer {}", secret.expose()));
                }
                let response = router
                    .oneshot(request.body(Body::from(input.body)).unwrap())
                    .await
                    .unwrap();
                IssuerReply::Response(IssuerResponse {
                    status: response.status().as_u16(),
                    body: to_bytes(response.into_body(), 64 * 1024)
                        .await
                        .unwrap()
                        .to_vec(),
                    retry_after: None,
                })
            })
        });
        let identity = HubIdentity::with_transport(keys, aud, transport);
        let alarm = store::open(dir).await.unwrap();
        identity
            .require_login(&alarm, OWNER, PASSWORD)
            .await
            .unwrap();
        alarm.close().await;
        (Self { role, pool }, identity)
    }

    pub async fn create(&self, username: &str, permissions: &[&str]) -> UserIdentity {
        let user = self
            .role
            .users()
            .create_user(
                username,
                &format!("{username}-password-1"),
                username,
                Role::Viewer,
            )
            .await
            .unwrap();
        if !permissions.is_empty() {
            self.grant(user.id, permissions).await;
        }
        user
    }

    pub async fn grant(&self, id: i64, permissions: &[&str]) {
        let version: i64 = sqlx::query_scalar("SELECT version FROM users WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap();
        let keys: Vec<_> = permissions
            .iter()
            .map(|key| PermissionKey::parse(key).unwrap())
            .collect();
        self.role
            .issuer()
            .set_app_permissions(id, "alarm", &keys, version, OWNER)
            .await
            .unwrap();
    }

    pub async fn account(&self, username: &str) -> UserIdentity {
        self.role
            .users()
            .get_by_username(username)
            .await
            .unwrap()
            .unwrap()
    }
}

pub struct RunningServer {
    inner: banto_alarm_server_core::RunningServer,
    pub issuer: Issuer,
}

impl Deref for RunningServer {
    type Target = banto_alarm_server_core::RunningServer;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl RunningServer {
    pub async fn shutdown(self) -> std::io::Result<()> {
        let result = self.inner.shutdown().await;
        self.issuer.pool.close().await;
        result
    }
}

pub async fn start(config: Config) -> Result<RunningServer, StartError> {
    joined(config, None, None).await
}

pub async fn start_with_hub_links(
    config: Config,
    factory: HubLinkFactory,
) -> Result<RunningServer, StartError> {
    joined(config, Some(factory), None).await
}

pub async fn joined(
    config: Config,
    factory: Option<HubLinkFactory>,
    tls: Option<CheckedIdentity>,
) -> Result<RunningServer, StartError> {
    let (issuer, identity) = Issuer::prepare(&config.data_dir).await;
    let inner =
        banto_alarm_server_core::start_with_identity(config, factory, tls, Some(identity)).await?;
    Ok(RunningServer { inner, issuer })
}
