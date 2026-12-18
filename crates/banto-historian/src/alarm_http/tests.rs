use super::*;
use banto_tstore::{DataPlace, ManualClock};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{rustls, TlsAcceptor};

#[test]
fn origins_are_strict_and_plaintext_is_local_only() {
    for url in [
        "https://alarm.local:443/",
        "http://127.0.0.1:8723",
        "http://[::1]/",
    ] {
        assert!(endpoint(url).is_some(), "{url}");
    }
    for url in [
        "http://localhost",
        "http://10.0.0.1",
        "http://127.1",
        "http://2130706433",
        "https://@host",
        "https://user:pass@host",
        "https://host/..",
        "https://host//",
        "https://host?",
        "https://host/#fragment",
        "https://host\\evil",
        "https://host:0",
        "https://host:",
        "https://ho\nst",
        "https://%68ost",
        "ftp://localhost",
    ] {
        assert!(endpoint(url).is_none(), "{url}");
    }
    for pem in [
        " ",
        "junk",
        "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----",
    ] {
        assert!(AlarmClient::new("https://host", pem).is_err());
    }
}

// 警報サーバーの generate_identity と同じく CA ではない自己署名証明書。
fn identity() -> (String, TlsAcceptor) {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let cert = params.self_signed(&key).unwrap();
    let server =
        rustls::ServerConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
    (cert.pem(), TlsAcceptor::from(Arc::new(server)))
}

async fn cursor() -> AlarmCursor {
    let dir = tempfile::tempdir().unwrap();
    let store = EventStore::open(
        &DataPlace::Path(dir.path().into()),
        Arc::new(ManualClock::new(1_797_552_000_000, 0)),
        "test",
    )
    .await
    .unwrap();
    store.register_producer("alarm", "alarm").await.unwrap();
    let cursor = store.alarm_cursor("alarm").await.unwrap();
    store.close().await.unwrap();
    cursor
}

#[tokio::test]
async fn only_configured_certificate_is_trusted() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let (pem, tls) = identity();
    let (other, _) = identity();
    assert!(AlarmClient::new(&origin, &format!("{pem}{other}")).is_err());
    assert!(AlarmClient::new("http://127.0.0.1", &pem).is_err());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        assert!(tls.accept(stream).await.is_err());
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = tls.accept(stream).await.unwrap();
        let mut buf = [0; 1024];
        assert!(stream.read(&mut buf).await.unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .await
            .unwrap();
    });
    let wrong = AlarmClient::new(&origin, &other).unwrap();
    assert!(matches!(
        wrong.fetch(cursor().await, "test").await,
        Err(FetchError::Unavailable)
    ));
    let client = AlarmClient::new(&origin, &pem).unwrap();
    assert_eq!(
        client.fetch(cursor().await, "test").await.unwrap().body,
        b"{}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn no_redirect_or_oversized_body_and_auth_is_distinct() {
    for (status, expected) in [
        ("401 Unauthorized", FetchError::Auth),
        ("403 Forbidden", FetchError::Auth),
        ("302 Found\r\nLocation: /other", FetchError::Unavailable),
        ("200 OK\r\nContent-Length: 8388609", FetchError::Unavailable),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            AlarmClient::new(&format!("http://{}", listener.local_addr().unwrap()), "").unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0; 1024];
            let mut len = 0;
            while !buf[..len].windows(4).any(|end| end == b"\r\n\r\n") {
                let n = stream.read(&mut buf[len..]).await.unwrap();
                assert!(n > 0);
                len += n;
            }
            stream
                .write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n").as_bytes())
                .await
                .unwrap();
            stream.shutdown().await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(200), listener.accept())
                    .await
                    .is_err()
            );
        });
        assert_eq!(
            client.fetch(cursor().await, "test").await.err(),
            Some(expected)
        );
        server.await.unwrap();
    }
}
