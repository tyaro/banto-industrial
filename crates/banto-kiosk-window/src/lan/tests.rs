//! 開発機のループバックだけで TLS を確立し、サーバー側で HTTP の到達を観測する。
use super::{LanClient, LanConfig, LanError, LanResponse};
use rcgen::{CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore, ServerConfig};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/plain\r\nSet-Cookie: panel=private; Secure\r\nContent-Length: 2\r\n\r\nok";
const WAIT: Duration = Duration::from_secs(10);

type Ca = CertifiedIssuer<'static, KeyPair>;

fn ca() -> Ca {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Test CA");
    CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap()
}

struct Site {
    server: TlsAcceptor,
    pem: String,
    pin: String,
}

fn site(issuer: Option<&Ca>, key: &KeyPair, name: &str, serial: u64, expired: bool) -> Site {
    let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
    params.is_ca = IsCa::ExplicitNoCa;
    params.serial_number = Some(serial.into());
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    if expired {
        params.not_after = rcgen::date_time_ymd(2010, 1, 1);
    }
    let cert = match issuer {
        Some(ca) => params.signed_by(key, ca).unwrap(),
        None => params.self_signed(key).unwrap(),
    };
    let server = ServerConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    Site {
        server: TlsAcceptor::from(Arc::new(server)),
        pem: cert.pem(),
        pin: hex::encode(Sha256::digest(cert.der())),
    }
}

fn config(listener: &TcpListener, pinned: &Site) -> LanConfig {
    let origin = format!("https://{}", listener.local_addr().unwrap());
    LanConfig::new(&origin, "/panel", &pinned.pin)
        .unwrap()
        .allow_path("/api")
        .unwrap()
}

fn client(listener: &TcpListener, pinned: &Site, trusted: &Ca) -> LanClient {
    let mut roots = RootCertStore::empty();
    roots.add(trusted.der().clone()).unwrap();
    LanClient::with_roots(config(listener, pinned), roots).unwrap()
}

async fn exchange(
    listener: &TcpListener,
    site: &Site,
    client: &LanClient,
    path: &str,
    reply: &[u8],
) -> (Result<LanResponse, LanError>, String) {
    let serve = async {
        let (tcp, _) = listener.accept().await.unwrap();
        let Ok(mut tls) = site.server.accept(tcp).await else {
            return String::new();
        };
        let mut request = Vec::new();
        let mut buf = [0; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            match tls.read(&mut buf).await {
                Ok(0) | Err(_) => return String::from_utf8(request).unwrap(),
                Ok(n) => request.extend_from_slice(&buf[..n]),
            }
        }
        // 上限超過などでクライアントが送信途中に切断することもある。
        let _ = tls.write_all(reply).await;
        let _ = tls.shutdown().await;
        String::from_utf8(request).unwrap()
    };
    timeout(WAIT, async { tokio::join!(client.get(path), serve) })
        .await
        .expect("HTTPS の応答待ちが終わりません")
}

async fn assert_tls_denied(listener: &TcpListener, site: &Site, client: &LanClient, path: &str) {
    let (result, request) = exchange(listener, site, client, path, OK).await;
    assert!(request.is_empty(), "HTTP が到達しました: {request}");
    assert!(matches!(result, Err(LanError::Tls)), "{result:?}");
}

#[tokio::test]
async fn same_name_and_public_key_still_require_the_pinned_leaf_on_each_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = ca();
    let key = KeyPair::generate().unwrap();
    let a = site(Some(&issuer), &key, "127.0.0.1", 1, false);
    let b = site(Some(&issuer), &key, "127.0.0.1", 2, false);
    assert_ne!(a.pin, b.pin);
    let pinned = client(&listener, &a, &issuer);
    assert_tls_denied(&listener, &b, &pinned, "/panel").await;
    let (result, request) = exchange(&listener, &a, &pinned, "/panel", OK).await;
    assert!(request.starts_with("GET /panel HTTP/1.1\r\n"));
    let response = result.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type.as_deref(), Some("text/plain"));
    assert_eq!(response.body, b"ok");
    assert_tls_denied(&listener, &b, &pinned, "/api?line=1").await;
    assert_tls_denied(&listener, &b, &pinned, "/panel").await;
    // 証明書 B 自体も同じ CA で通常検証を通ることを確かめる。
    let updated = client(&listener, &b, &issuer);
    let (result, _) = exchange(&listener, &b, &updated, "/panel", OK).await;
    assert_eq!(result.unwrap().status, 200);
}

#[tokio::test]
async fn matching_pin_does_not_replace_name_validity_or_chain_checks() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trusted = ca();
    let other = ca();
    let key = KeyPair::generate().unwrap();
    for server in [
        site(Some(&trusted), &key, "other.invalid", 1, false),
        site(Some(&trusted), &key, "127.0.0.1", 2, true),
        site(Some(&other), &key, "127.0.0.1", 3, false),
    ] {
        let pinned = client(&listener, &server, &trusted);
        assert_tls_denied(&listener, &server, &pinned, "/panel").await;
    }
}

#[tokio::test]
async fn self_signed_server_accepts_only_the_distributed_public_certificate() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let key = KeyPair::generate().unwrap();
    let server = site(None, &key, "127.0.0.1", 1, false);
    let from_pem =
        |pem: &str| LanClient::with_trusted_pem(config(&listener, &server), pem.as_bytes());
    for invalid in [
        key.serialize_pem(),
        format!("{}{}", server.pem, key.serialize_pem()),
        server.pem.repeat(2),
        format!("unexpected\n{}", server.pem),
    ] {
        assert!(matches!(from_pem(&invalid), Err(LanError::Tls)));
    }
    let pinned = from_pem(&server.pem).unwrap();
    let (result, _) = exchange(&listener, &server, &pinned, "/panel", OK).await;
    assert_eq!(result.unwrap().body, b"ok");
}

#[tokio::test]
async fn only_allowed_paths_connect_and_redirects_and_cookies_are_not_followed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = ca();
    let server = site(
        Some(&issuer),
        &KeyPair::generate().unwrap(),
        "127.0.0.1",
        1,
        false,
    );
    let pinned = client(&listener, &server, &issuer);
    let result = timeout(WAIT, pinned.get("/api/private")).await.unwrap();
    assert!(matches!(result, Err(LanError::Denied)), "{result:?}");
    assert!(timeout(Duration::from_millis(100), listener.accept())
        .await
        .is_err());
    for status in [301, 302, 303, 304, 307, 308] {
        let reply = format!("HTTP/1.1 {status} Redirect\r\nLocation: https://{}/panel\r\nSet-Cookie: injected=sensitive; Secure\r\nConnection: close\r\nContent-Length: 0\r\n\r\n", target.local_addr().unwrap());
        let (result, _) = exchange(&listener, &server, &pinned, "/panel", reply.as_bytes()).await;
        assert!(
            matches!(result, Err(LanError::Redirect)),
            "{status}: {result:?}"
        );
    }
    assert!(timeout(Duration::from_millis(100), target.accept())
        .await
        .is_err());
    for path in ["/panel", "/api?line=1"] {
        let (result, request) = exchange(&listener, &server, &pinned, path, OK).await;
        assert_eq!(result.unwrap().status, 200);
        assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
        let lower = request.to_ascii_lowercase();
        for header in ["cookie", "authorization", "referer"] {
            assert!(!lower.contains(&format!("\r\n{header}:")));
        }
    }
}

#[tokio::test]
async fn enforces_eight_mib_even_without_content_length() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = ca();
    let server = site(
        Some(&issuer),
        &KeyPair::generate().unwrap(),
        "127.0.0.1",
        1,
        false,
    );
    let pinned = client(&listener, &server, &issuer);
    const LIMIT: usize = 8 * 1024 * 1024;
    let mut reply =
        format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {LIMIT}\r\n\r\n")
            .into_bytes();
    reply.resize(reply.len() + LIMIT, b'a');
    let (result, _) = exchange(&listener, &server, &pinned, "/panel", &reply).await;
    assert_eq!(result.unwrap().body.len(), LIMIT);
    let mut oversized = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        LIMIT + 1
    )
    .into_bytes();
    oversized.resize(oversized.len() + LIMIT + 1, b'a');
    oversized.extend_from_slice(b"\r\n0\r\n\r\n");
    let (result, _) = exchange(&listener, &server, &pinned, "/panel", &oversized).await;
    assert!(matches!(result, Err(LanError::TooLarge)), "{result:?}");
}
