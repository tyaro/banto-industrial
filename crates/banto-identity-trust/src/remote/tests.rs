use super::*;
use banto_identity::SigningKey;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
use tokio_rustls::TlsAcceptor;

const ISS: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn only_explicit_https_origins() {
    for bad in [
        "",
        "http://hub:80",
        "https://hub",
        "https://hub:0",
        "https://hub:65536",
        "https://hub:0443",
        "https://user:pass@hub:443",
        "https://@hub:443",
        "https://hub:443/#x",
        "https://hub:443?",
        "https://hub:443/",
        "https://hub:443/a/..",
        "https://hub:443\\",
        "https://hub:443\n",
        "https://127.1:443",
        "https://127.0.0.01:443",
        "https://hub:443#",
        "https://%68ub:443",
        "https://hub:443/path:443",
    ] {
        assert!(endpoint(bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        endpoint("https://Hub-01.local:443").unwrap(),
        ("Hub-01.local", 443)
    );
    assert_eq!(
        endpoint("https://127.0.0.1:8727").unwrap(),
        ("127.0.0.1", 8727)
    );
}

fn fixture() -> (KeyList, String) {
    let signing = SigningKey::from_seed(&[22; 32]);
    let list = KeyList {
        iss: ISS.into(),
        current: signing.verifying_key(),
        next: None,
    };
    let body =
        crate::encode_public_keys(ISS, &list.current.to_hex(), &list.sign(&signing).unwrap())
            .unwrap();
    (list, String::from_utf8(body).unwrap())
}

struct Mock {
    url: String,
    pin: String,
    task: JoinHandle<()>,
}

async fn serve(name: &str, status: u16, body: String, n: usize) -> Mock {
    let key = rcgen::generate_simple_self_signed(vec![name.to_owned()]).unwrap();
    let pin = fingerprint(key.cert.der().as_ref());
    let server =
        rustls::ServerConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![key.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
            )
            .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let correct_name = name == "127.0.0.1";
    let task = tokio::spawn(async move {
        for _ in 0..n {
            // 最初の TLS は必ず失敗し、HTTP の要求は 2 接続目だけ。
            assert!(acceptor
                .accept(listener.accept().await.unwrap().0)
                .await
                .is_err());
            let tls = acceptor.accept(listener.accept().await.unwrap().0).await;
            if !correct_name {
                assert!(tls.is_err());
                continue;
            }
            let mut stream = tls.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 4096);
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /api/identity/bootstrap http/1.1\r\n"));
            assert!(!request.contains("authorization") && !request.contains("cookie"));
            let response=format!("HTTP/1.1 {status} Test\r\nConnection: close\r\nLocation: /redirect\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    Mock { url, pin, task }
}

#[tokio::test]
async fn live_probe_and_confirm_require_all_pins_and_validate_storage_offline() {
    let (list, body) = fixture();
    let mock = serve("127.0.0.1", 200, body, 5).await;
    let key = fingerprint(&list.current.to_bytes());
    let tls = &mock.pin;
    let url = &mock.url;
    let info = probe(url).await.unwrap();
    for expected in [ISS, key.as_str(), tls.as_str(), url.as_str()] {
        assert!(info.contains(expected));
    }
    assert!(!info.contains("bkl1."));
    assert!(confirm(url, &"0".repeat(32), tls, &key).await.is_err());
    assert!(confirm(url, ISS, &key, &key).await.is_err());
    assert!(confirm(url, ISS, tls, "").await.is_err());
    let trust = confirm(url, ISS, &tls.to_ascii_lowercase().replace(':', ""), &key)
        .await
        .unwrap();
    mock.task.await.unwrap();
    assert_eq!(trust.summary(), info);
    let saved = serde_json::to_vec(&trust).unwrap();
    let restored: RemoteTrust = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored, trust);
    let (origin, keys, cert) = restored.verified().unwrap();
    assert_eq!(&origin, url);
    assert_eq!(keys, list);
    PinnedHubTls::from_pem(&[cert]).unwrap();
    let mut bad = trust.clone();
    bad.origin = "https://example.com:443".into();
    assert!(bad.verified().is_err());
    bad.checksum = bad.checksum().unwrap();
    assert!(bad.verified().is_err());
    let mut bad = trust.clone();
    bad.leaf.push('x');
    assert!(bad.verified().is_err());
    let mut bad = trust;
    bad.keys.key_list.push('x');
    bad.checksum = bad.checksum().unwrap();
    assert!(bad.verified().is_err());
}

#[tokio::test]
async fn name_redirect_size_and_untrusted_json_are_checked() {
    let (_, body) = fixture();
    for (name, status, data) in [
        ("wrong.example", 200, body.clone()),
        ("127.0.0.1", 302, body.clone()),
        ("127.0.0.1", 200, format!("{body}{}", " ".repeat(MAX_BODY))),
        ("127.0.0.1", 200, body.replace(ISS, &"0".repeat(32))),
        (
            "127.0.0.1",
            200,
            body.replacen('{', r#"{"extra":"private","#, 1),
        ),
    ] {
        let mock = serve(name, status, data, 1).await;
        assert!(probe(&mock.url).await.is_err());
        mock.task.await.unwrap();
    }
}
