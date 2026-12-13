//! 共通認証 I3。Hub の API キーで購読する経路とは独立している。
//! 通信先は同じ PC のサービス用 TLS、または参加時に照合した別の PC の TLS。証明とセッションの検証は banto が行う。

use std::sync::Arc;
use std::time::Duration;

use banto_admin_services::audit::{AuditEntry, AuditLogService};
use banto_admin_services::settings::SettingsService;
use banto_core::BantoError;
use banto_identity::{Audience, KeyList};
use banto_identity_trust::remote::RemoteTrust;
use banto_server::identity::{
    IssuerMethod, IssuerReply, IssuerRequest, IssuerResponse, IssuerTransport, JoinerConfig,
    JoinerRole, UserManagement,
};
use banto_storage::Db;
use banto_tagclient::PinnedHubTls;
use reqwest::{Client, Method};
use serde_json::json;
use sqlx::SqlitePool;
use zeroize::Zeroizing;

use crate::auth::permission_catalog;

fn audience(aud: &str) -> Result<Audience, BantoError> {
    Audience::parse(aud)
        .ok()
        .filter(|a| a.kind() == "alarm")
        .ok_or_else(|| BantoError::BadRequest("警報サーバーのアプリ ID の形式が不正です".into()))
}

/// エラーに資格や入力値を載せない。秘密の形式は上流の app_secret_hash と同じ。
pub fn validate_credentials(aud: &str, secret: &str) -> Result<(), BantoError> {
    audience(aud)?;
    if !secret.strip_prefix("bis1_").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(BantoError::BadRequest("アプリ資格の形式が不正です".into()));
    }
    Ok(())
}

#[cfg(windows)]
fn load_trust() -> Result<(KeyList, Vec<u8>), BantoError> {
    let ops = banto_hub_tls_trust::win::WindowsTlsTrustOps;
    let keys = banto_identity_trust::load_public_keys(&ops)
        .map_err(|_| BantoError::Other("Hub の公開鍵一覧を確認できません".into()))?;
    let pin = banto_hub_tls_trust::load_pinned_hub_cert(&ops)
        .map_err(|_| BantoError::Other("Hub の TLS 証明書を確認できません".into()))?;
    Ok((keys, pin.cert_pem))
}

#[cfg(not(windows))]
fn load_trust() -> Result<(KeyList, Vec<u8>), BantoError> {
    Err(BantoError::Other(
        "同じ PC の Hub への参加は Windows 専用です".into(),
    ))
}

/// 通信先を引数で差し替えない。資格はログや Debug に出さない。
#[derive(Clone)]
pub struct HubIdentity {
    keys: KeyList,
    aud: Audience,
    transport: IssuerTransport,
    hub: Option<Arc<HubClient>>,
}

impl HubIdentity {
    /// 保護された公開鍵と TLS 証明書を読むだけで、起動時に Hub の応答を必要としない。
    pub fn new(aud: String, secret: String) -> Result<Self, BantoError> {
        Self::from_trust(aud, secret, None)
    }

    pub(crate) fn from_trust(
        aud: String,
        secret: String,
        remote: Option<&RemoteTrust>,
    ) -> Result<Self, BantoError> {
        let secret = Zeroizing::new(secret);
        validate_credentials(&aud, &secret)?;
        let (origin, keys, pem) = match remote {
            Some(trust) => trust
                .verified()
                .map_err(|_| BantoError::Other("参加時に固定した発行元を確認できません".into()))?,
            None => {
                let (keys, pem) = load_trust()?;
                (
                    format!(
                        "https://127.0.0.1:{}",
                        banto_hub_tls_trust::DEFAULT_TLS_PORT
                    ),
                    keys,
                    String::from_utf8(pem).map_err(|_| {
                        BantoError::Other("Hub の TLS 証明書を確認できません".into())
                    })?,
                )
            }
        };
        Ok(Self::from_client(
            keys,
            audience(&aud)?,
            HubClient::pinned(origin, pem, secret)?,
        ))
    }

    fn from_client(keys: KeyList, aud: Audience, client: HubClient) -> Self {
        let hub = Arc::new(client);
        let sender = hub.clone();
        let transport: IssuerTransport = Arc::new(move |req| {
            let sender = sender.clone();
            Box::pin(async move { sender.exchange(req).await })
        });
        Self {
            keys,
            aud,
            transport,
            hub: Some(hub),
        }
    }

    /// 結合試験用。通信とアプリ資格は呼び出し側が持ち、権限一覧は試験の準備で届ける。
    pub fn with_transport(keys: KeyList, aud: Audience, transport: IssuerTransport) -> Self {
        assert_eq!(aud.kind(), "alarm");
        Self {
            keys,
            aud,
            transport,
            hub: None,
        }
    }

    pub fn issuer_id(&self) -> &str {
        &self.keys.iss
    }

    pub(crate) fn joiner(&self, audit: AuditLogService) -> JoinerRole {
        let mut config = JoinerConfig::new(
            self.keys.clone(),
            self.aud.clone(),
            ["admin", "editor", "viewer"],
            permission_catalog(),
            audit,
        );
        config.user_management = Some(UserManagement::new("Banto Hub").expect("fixed name"));
        let transport = self.transport.clone();
        JoinerRole::open(config, move |request| transport(request))
    }

    /// 起動時の届け直しで Hub が止まっていても、判定と機械用の API は起動する。
    pub(crate) async fn publish_at_startup(&self) {
        if let Some(hub) = &self.hub {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(2), hub.publish()).await,
                Ok(Ok(()))
            ) {
                eprintln!("banto-alarm-server: Hub に権限の一覧を届けられませんでした");
            }
        }
    }

    /// CLI の参加時にだけ呼ぶ。権限の一覧を届け、運用の管理者が実際にログインできてから保存。
    pub async fn require_login(
        &self,
        pool: &SqlitePool,
        username: &str,
        password: &str,
    ) -> Result<(), BantoError> {
        if let Some(hub) = &self.hub {
            hub.publish().await?;
        }
        let db = Db::Sqlite(pool.clone());
        let settings = SettingsService::new(db.clone()).without_local_accounts();
        let mut config = settings.auth_config().await?;
        config.disabled = false;
        let audit = AuditLogService::new(db);
        // API キーと監査の管理は admin ロールだけを求め、alarm.* の付与は求めない。
        self.joiner(audit.clone())
            .admin_login_probe(vec![], "cli")
            .require_login(&settings, &config, None, None, username, password)
            .await?;
        audit
            .record(AuditEntry {
                actor_username: None,
                actor_role: None,
                actor_id: None,
                actor_uid: None,
                actor_kind: None,
                action: "settings_change",
                resource: "auth",
                entity_id: None,
                origin: "cli",
                result: "ok",
                detail: Some(json!({ "disabled": false })),
            })
            .await;
        Ok(())
    }
}

struct HubClient {
    client: Client,
    secret: Zeroizing<String>,
    origin: String,
}

impl HubClient {
    fn pinned(origin: String, pem: String, secret: Zeroizing<String>) -> Result<Self, BantoError> {
        let bad_tls = || BantoError::Other("Hub の TLS を準備できません".into());
        let pins = PinnedHubTls::from_pem(&[pem]).map_err(|_| bad_tls())?;
        let client = pins
            .configure_reqwest(Client::builder())
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| bad_tls())?;
        Ok(Self {
            client,
            secret,
            origin,
        })
    }

    async fn exchange(&self, req: IssuerRequest) -> IssuerReply {
        let method = match req.method {
            IssuerMethod::Get => Method::GET,
            IssuerMethod::Post => Method::POST,
        };
        self.send(method, &req.path, req.credential, req.body).await
    }

    async fn publish(&self) -> Result<(), BantoError> {
        let body = json!({ "permissions": permission_catalog().entries() });
        let reply = self
            .send(
                Method::PUT,
                "/api/identity/permissions",
                true,
                body.to_string().into_bytes(),
            )
            .await;
        if let IssuerReply::Response(response) = reply {
            if response.status == 200
                && serde_json::from_slice::<serde_json::Value>(&response.body)
                    .is_ok_and(|value| value["changed"].is_boolean())
            {
                return Ok(());
            }
        }
        Err(BantoError::Other(
            "Hub に警報の権限一覧を届けられません".into(),
        ))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        credential: bool,
        body: Vec<u8>,
    ) -> IssuerReply {
        if !path.starts_with('/') {
            return unverified();
        }
        let url = format!("{}{path}", self.origin);
        let mut request = self.client.request(method, url);
        if credential {
            request = request.bearer_auth(self.secret.as_str());
        }
        if !body.is_empty() {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let mut response = match request.send().await {
            Ok(response) => response,
            Err(error) => return transport_error(&error),
        };
        let mut reply = IssuerResponse {
            status: response.status().as_u16(),
            retry_after: response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse().ok())
                .map(Duration::from_secs),
            body: Vec::new(),
        };
        // 200 以外の本文は不要。途中の拒否を「届かない」に変えない。
        if reply.status == 200 {
            loop {
                match response.chunk().await {
                    Ok(None) => break,
                    Ok(Some(chunk)) if reply.body.len() + chunk.len() <= 1024 * 1024 => {
                        reply.body.extend_from_slice(&chunk)
                    }
                    _ => return unverified(),
                }
            }
        }
        IssuerReply::Response(reply)
    }
}

fn unverified() -> IssuerReply {
    IssuerReply::Response(IssuerResponse {
        status: 495,
        body: Vec::new(),
        retry_after: None,
    })
}

/// TLS の不一致も reqwest では is_connect() になり得る。到達不能と確定できる場合だけ
/// 既存の証明の猶予を認め、それ以外は上流の「確かめられない」にする（ADR-0042 §6）。
fn transport_error(error: &reqwest::Error) -> IssuerReply {
    use std::error::Error;
    use std::io::ErrorKind;
    if error.is_timeout() {
        return IssuerReply::Unreachable;
    }
    let mut cause = error.source();
    while let Some(err) = cause {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            if matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::TimedOut
            ) {
                return IssuerReply::Unreachable;
            }
        }
        cause = err.source();
    }
    unverified()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Auth;
    use crate::tls_identity::{generate_identity, inspect_identity, loopback_sans};
    use crate::tls_listen::TlsListener;
    use axum::serve::Listener;
    use banto_admin_services::identity::{IssuerSecrets, MemoryIssuerKeyStore};
    use banto_admin_services::users::{Role, UsersService};
    use banto_server::identity::IssuerRole;
    use banto_server::AuthMode;
    use tower::ServiceExt;

    async fn auth_status(auth: &Auth) -> serde_json::Value {
        let response = crate::auth::admin_router(auth)
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/auth/status")
                    .header("X-Banto-Client", "banto")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn offline_start_has_no_anonymous_admin_and_requires_both_settings() {
        for key in ["auth.disabled", "auth.disabled_role"] {
            let pool = banto_storage::connect_sqlite_memory().await.unwrap();
            crate::store::migrator().run(&pool).await.unwrap();
            let auth = Auth::open(&pool).await.unwrap();
            assert_eq!(auth.state.auth_mode(), AuthMode::NoLogin);
            assert!(auth.state.login("admin", "admin").await.is_none());
            assert_eq!(
                auth_status(&auth).await,
                json!({"grants": {}, "identityEnabled": false})
            );
            sqlx::query("DELETE FROM settings WHERE key = ?")
                .bind(key)
                .execute(&pool)
                .await
                .unwrap();
            assert!(Auth::open(&pool).await.is_err());
        }
    }

    #[tokio::test]
    async fn pinned_hub_accepts_catalog_and_login_and_wrong_pin_is_not_an_outage() {
        let db = Db::Sqlite(banto_hub_core::db::init_db_memory().await.unwrap());
        let role = IssuerRole::open(
            db.clone(),
            UsersService::new(db.clone()),
            Arc::new(MemoryIssuerKeyStore::with(IssuerSecrets::generate())),
            Default::default(),
        )
        .unwrap();
        let password = "test-password-123";
        role.users()
            .create_user("boss", password, "Boss", Role::Admin)
            .await
            .unwrap();
        SettingsService::new(db.clone())
            .set("commissioning.locked_down", "true")
            .await
            .unwrap();
        let aud = audience("alarm:0011223344556677").unwrap();
        let issuer = role.issuer();
        let credential = issuer.register_app(&aud, "Alarm").await.unwrap().value;
        let secret = credential.secret.expose();
        validate_credentials(&aud.to_string(), secret).unwrap();
        assert!(validate_credentials("hub:0011223344556677", secret).is_err());
        assert!(validate_credentials(&aud.to_string(), &secret[..68]).is_err());
        let keys = KeyList::verify(
            &issuer.key_list().unwrap(),
            &issuer.issuer_id(),
            &issuer.current_key(),
        )
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let tls = generate_identity(now, &loopback_sans()).unwrap();
        let checked =
            inspect_identity(tls.cert_pem.as_bytes(), tls.key_pem.as_bytes(), now).unwrap();
        let listener = TlsListener::bind("127.0.0.1:0".parse().unwrap(), &checked)
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let snapshot = issuer.key_snapshot().unwrap();
        let public = banto_identity_trust::encode_public_keys(
            &snapshot.iss,
            &snapshot.key,
            &snapshot.key_list,
        )
        .unwrap();
        let routes = role
            .app_router(AuditLogService::new(db))
            .route(
                "/api/identity/bootstrap",
                axum::routing::get(move || async move { public }),
            )
            .route(
                "/redirect",
                axum::routing::get(|| async {
                    axum::response::Redirect::temporary("/api/identity/keys")
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let origin = format!("https://127.0.0.1:{port}");
        let client = |pem: String| {
            HubClient::pinned(origin.clone(), pem, Zeroizing::new(secret.to_owned())).unwrap()
        };
        let wrong = client(generate_identity(now, &loopback_sans()).unwrap().cert_pem);
        assert!(matches!(
            wrong
                .send(Method::GET, "/api/identity/keys", true, vec![])
                .await,
            IssuerReply::Response(IssuerResponse { status: 495, .. })
        ));
        let trusted = client(tls.cert_pem);
        assert!(matches!(
            trusted.send(Method::GET, "/redirect", false, vec![]).await,
            IssuerReply::Response(IssuerResponse { status: 307, .. })
        ));
        // 指紋は照会の結果から取らず、発行元の鍵と証明書から計算する。
        use banto_identity_trust::remote;
        use sha2::{Digest, Sha256};
        let tls_pin = checked.fingerprint.plain_hex();
        let key_pin = hex::encode(Sha256::digest(keys.current.to_bytes()));
        assert!(
            remote::confirm(&origin, &snapshot.iss, &tls_pin, &"0".repeat(64))
                .await
                .is_err()
        );
        let trust = remote::confirm(&origin, &snapshot.iss, &tls_pin, &key_pin)
            .await
            .unwrap();
        assert_eq!(trust.summary(), remote::probe(&origin).await.unwrap());
        let identity =
            HubIdentity::from_trust(aud.to_string(), secret.to_string(), Some(&trust)).unwrap();
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        crate::store::migrator().run(&pool).await.unwrap();
        let offline = Auth::open_with_identity(&pool, Some(identity.clone()))
            .await
            .unwrap();
        assert_eq!(offline.state.auth_mode(), AuthMode::NoLogin);
        assert!(issuer.app_permissions(&aud).await.unwrap().is_empty());
        let mut wrong_audience = identity.clone();
        wrong_audience.aud = audience("alarm:ffffffffffffffff").unwrap();
        assert!(wrong_audience
            .require_login(&pool, "boss", password)
            .await
            .is_err());
        assert!(offline.settings.auth_config().await.unwrap().disabled);
        identity
            .require_login(&pool, "boss", password)
            .await
            .unwrap();
        assert_eq!(
            issuer.app_permissions(&aud).await.unwrap(),
            permission_catalog().entries()
        );
        let auth = Auth::open_with_identity(&pool, Some(identity))
            .await
            .unwrap();
        assert_eq!(
            auth_status(&auth).await,
            json!({
                "grants": {}, "identityEnabled": true, "userManagement": {"name": "Banto Hub"}
            })
        );
        let token = auth.state.login("boss", password).await.unwrap();
        let session = auth.state.authenticate(&token).await.unwrap().unwrap();
        assert_eq!(session.identity.id, "boss");
        assert!(session.identity.account_id.is_some());
        assert!(session.stamp.is_none());
        server.abort();
        let _ = server.await;
        crate::join::assert_remote_storage(&pool, trust, aud.to_string(), secret.to_string()).await;
    }
}
