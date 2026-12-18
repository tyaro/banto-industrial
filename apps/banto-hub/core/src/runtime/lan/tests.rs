use super::*;
use crate::db::{init_db, Db};
use crate::runtime::{HubConfig, HubRuntime, HubStartError};
use crate::settings::SettingsService;
use crate::test_support::TempDir;
use crate::users::{Role, UsersService};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{rustls, TlsConnector};

#[tokio::test]
async fn explicit_configuration_only() {
    use HubHostKind::{Console, Service, Shell};
    let listen = Some(OsString::from("192.168.11.5:8727"));
    let cert = Some(OsString::from("test.crt"));
    let key = Some(OsString::from("test.key"));
    for host in [Console, Service, Shell] {
        assert!(Config::parse(host, None, None, None).unwrap().is_none());
    }
    for addr in [
        "localhost:8727",
        "[::1]:8727",
        "127.0.0.1:0",
        "127.0.0.1:8723",
        "",
    ] {
        assert!(Config::parse(Console, Some(addr.into()), cert.clone(), key.clone()).is_err());
    }
    assert!(Config::parse(Console, None, cert.clone(), key.clone()).is_err());
    assert!(Config::parse(Console, listen.clone(), None, key.clone()).is_err());
    assert!(Config::parse(Console, listen.clone(), cert.clone(), None).is_err());
    assert!(
        Config::parse(Console, listen.clone(), cert.clone(), key.clone())
            .unwrap()
            .is_some()
    );
    assert!(Config::parse(Service, listen.clone(), cert.clone(), key.clone()).is_err());
    assert!(Config::parse(Shell, listen.clone(), cert, key).is_err());
    let service = Config::parse(Service, listen, None, None).unwrap().unwrap();
    assert!(service.bind(Service, "other", false, None).await.is_err());
}

fn hub(dir: &Path) -> HubConfig {
    HubConfig {
        drivers: crate::test_support::test_drivers(),
        db_path: dir.join("registry.sqlite3").to_string_lossy().into_owned(),
        port_override: Some(0),
        bind_override: Some("127.0.0.1".into()),
        data_dir_override: Some(dir.join("data")),
        profile_id: "test-lan-tls".into(),
        host_kind: HubHostKind::Console,
        skip_profile_lock: true,
        default_tls: None,
    }
}

fn files(dir: &Path, at: i64) -> (Config, CheckedIdentity) {
    let made = lan_tls::generate_identity(at, &lan_tls::loopback_sans()).unwrap();
    let checked =
        lan_tls::validate_identity(made.cert_pem.as_bytes(), made.key_pem.as_bytes(), at).unwrap();
    let cert = dir.join("server.pem");
    let key = dir.join("server.key");
    std::fs::write(&cert, made.cert_pem.as_bytes()).unwrap();
    std::fs::write(&key, made.key_pem.as_bytes()).unwrap();
    // 競合しない空きポートを試験内でだけ使う。環境変数では 0 は不可。
    (
        Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            files: Some((cert, key)),
        },
        checked,
    )
}

#[tokio::test]
async fn invalid_identity_and_busy_port_fail_before_db() {
    let dir = TempDir::new("hub-lan-preflight");
    let path = dir.path();
    let too_large = path.join("oversized.key");
    std::fs::write(&too_large, vec![0; MAX_PEM_BYTES + 1]).unwrap();
    assert!(read_pem(&too_large, KEY).is_err());
    assert!(read_pem(path, KEY).is_err());
    let (expired, _) = files(path, now() - 12 * 366 * 86400);
    assert!(matches!(
        HubRuntime::start_configured(hub(path), None, Some(expired)).await,
        Err(HubStartError::Tls(_))
    ));
    let (mut busy, _) = files(path, now());
    let held = TcpListener::bind("127.0.0.1:0").await.unwrap();
    busy.listen.set_port(held.local_addr().unwrap().port());
    assert!(matches!(
        HubRuntime::start_configured(hub(path), None, Some(busy)).await,
        Err(HubStartError::Tls(_))
    ));
    assert!(!path.join("registry.sqlite3").exists());
}

#[tokio::test]
async fn access_checks_and_failed_start_drop_the_socket() {
    let dir = TempDir::new("hub-lan-access");
    let (config, _) = files(dir.path(), now());
    let mut pending = config
        .bind(HubHostKind::Console, "test", false, None)
        .await
        .unwrap();
    let addr = pending.bound.local_addr();
    assert!(pending.authorize("0.0.0.0").is_err());
    assert!(pending.authorize("localhost").is_err());
    pending.authorize("127.0.0.1").unwrap();
    pending.checked.not_after_unix = now() - 1;
    assert!(pending.authorize("127.0.0.1").is_err());
    drop(pending);
    let (mut config, _) = files(dir.path(), now());
    config.listen.set_port(addr.port());
    let mut invalid_plain = hub(dir.path());
    invalid_plain.bind_override = Some("localhost".into());
    let result = HubRuntime::start_configured(invalid_plain, None, Some(config)).await;
    assert!(matches!(result,Err(HubStartError::Tls(message)) if message.contains("loopback IP")));
    TcpListener::bind(addr).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_admin_can_start_lan_tls_with_loopback_plain_listener() {
    let dir = TempDir::new("hub-lan-local-admin");
    let (config, _) = files(dir.path(), now());
    let running = HubRuntime::start_configured(hub(dir.path()), None, Some(config))
        .await
        .unwrap();
    assert!(running.local_addr().ip().is_loopback());
    assert!(running.lan_tls_local_addr().unwrap().ip().is_loopback());
    running.shutdown().await;
}

async fn request(
    connector: &TlsConnector,
    addr: SocketAddr,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, serde_json::Value) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut tls = connector
        .connect("localhost".try_into().unwrap(), tcp)
        .await
        .unwrap();
    let method = if body.is_some() { "POST" } else { "GET" };
    let auth = token
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default();
    let body = body.unwrap_or_default();
    let raw=format!("{method} {path} HTTP/1.0\r\nHost: {addr}\r\nX-Banto-Client: banto\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
    tls.write_all(raw.as_bytes()).await.unwrap();
    tls.flush().await.unwrap();
    let mut response = Vec::new();
    if let Err(err) = tokio::time::timeout(Duration::from_secs(10), tls.read_to_end(&mut response))
        .await
        .unwrap()
    {
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }
    let raw = std::str::from_utf8(&response).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or_default())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lan_login_and_status_use_the_hub_router() {
    let dir = TempDir::new("hub-lan-login");
    let config = hub(dir.path());
    let pool = init_db(&config.db_path).await.unwrap();
    let db = Db::Sqlite(pool.clone());
    UsersService::new(db.clone())
        .create_user("testadmin", "password123", "管理者", Role::Admin)
        .await
        .unwrap();
    SettingsService::new(db)
        .set(crate::local_admin::KEY_LOCKED_DOWN, "true")
        .await
        .unwrap();
    pool.close().await;
    let (lan, checked) = files(dir.path(), now());
    let running = HubRuntime::start_configured(config, None, Some(lan))
        .await
        .unwrap();
    let addr = running.lan_tls_local_addr().unwrap();
    assert_ne!(addr, running.local_addr());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(checked.cert_der).unwrap();
    let client =
        rustls::ClientConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let tls = TlsConnector::from(Arc::new(client));
    assert_eq!(request(&tls, addr, "/api/status", None, None).await.0, 401);
    let (status, login) = request(
        &tls,
        addr,
        "/api/auth/login",
        None,
        Some(r#"{"username":"testadmin","password":"password123"}"#),
    )
    .await;
    assert_eq!(status, 200);
    let token = login["token"].as_str().unwrap();
    let (status, result) = request(&tls, addr, "/api/status", Some(token), None).await;
    assert_eq!(status, 200);
    assert_eq!(
        result["lanTls"],
        serde_json::json!({"listen":addr.to_string(),"fingerprint":checked.fingerprint.colon_hex(),"notAfterMs":checked.not_after_unix*1000,"expiresSoon":false})
    );
    assert!(matches!(
        request(&tls, addr, "/api/identity/login", Some(token), Some("{}"))
            .await
            .0,
        404 | 405
    ));
    assert!(running.shutdown_and_report().await.db_closed);
    assert!(TcpStream::connect(addr).await.is_err());
}
