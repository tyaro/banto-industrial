//! REST と Tauri の共通認証の試験で、ネットワークの代わりに使う発行元。
use axum::{body::Body, http::Request};
use banto_admin_services::{
    audit::AuditLogService,
    permissions::PermissionCatalog,
    users::{Role, UsersService},
};
use banto_identity::{Audience, KeyList};
use banto_server::identity::IssuerTransport;
use banto_storage::Db;
use std::sync::Arc;
use tower::ServiceExt;

pub async fn open(
    dir: &std::path::Path,
    password: &str,
    catalog: PermissionCatalog,
) -> (KeyList, Audience, IssuerTransport, String) {
    use axum::body::to_bytes;
    use banto_admin_services::identity::{IssuerConfig, IssuerSecrets, MemoryIssuerKeyStore};

    use banto_server::identity::{IssuerMethod, IssuerReply, IssuerResponse, IssuerRole};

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

    role.users()
        .create_user("owner", password, "管理者", Role::Admin)
        .await
        .unwrap();
    role.users()
        .create_user("reader", password, "閲覧者", Role::Viewer)
        .await
        .unwrap();
    sqlx::query("INSERT INTO settings (key, value) VALUES ('commissioning.locked_down', 'true')")
        .execute(&pool)
        .await
        .unwrap();
    let aud = Audience::new("cg", "0123456789abcdef0123456789abcdef").unwrap();
    let issuer = role.issuer();
    let credential = issuer.register_app(&aud, "CG test").await.unwrap().value;
    let secret = credential.secret;
    issuer
        .deliver_permissions(secret.expose(), catalog.entries())
        .await
        .unwrap();
    let snapshot = issuer.key_snapshot().unwrap();
    let keys = KeyList::verify(&snapshot.key_list, &snapshot.iss, &issuer.current_key()).unwrap();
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
                request = request.header("authorization", format!("Bearer {}", secret.expose()));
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

    let sub: String = sqlx::query_scalar("SELECT account_uid FROM users WHERE username = 'owner'")
        .fetch_one(&pool)
        .await
        .unwrap();
    (keys, aud, transport, sub)
}
