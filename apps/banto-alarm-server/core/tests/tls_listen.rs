//! P7b-3 の受入（設計 §6「P7b で決めたこと」）: TLS の待ち受け（`tls_listen`）。
//!
//! - 指紋で固定したクライアントで、TLS の口の REST（`/api/v1/status`）・ログイン・
//!   `status/detail`・WebSocket の snapshot が通る。平文の口と同じ認証（片方で取ったトークンが
//!   もう片方でも効く）。TLS 1.2 と 1.3 のどちらでもつながり、ALPN は `http/1.1`。
//! - 違う指紋で固定したクライアントは handshake で断る（試験のクライアントの検証器が断る）。
//! - `tls_listen` があるのに身元が無い・期限切れ・まだ有効でないなら起動しない。30 日以内なら
//!   起動して、`status/detail` の `tls.expires_soon` が真・起動の行に警告。
//! - 止めると平文と TLS の両方の口が閉じる。
//!
//! どれも一時のフォルダとループバックのポート 0（LAN のアドレスへの bind は試さない）。

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use banto_alarm_server_core::alarms;
use banto_alarm_server_core::api::TlsStatus;
use banto_alarm_server_core::config::CliArgs;
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::first_admin::{run_create_admin, NewAdmin};
use banto_alarm_server_core::place::tls::{listen_identity, TlsLoadError};
use banto_alarm_server_core::place::{PlaceError, Protection};
use banto_alarm_server_core::tls_identity::{
    inspect_identity, CheckedIdentity, Fingerprint, Validity, CERT_FILE, KEY_FILE, TLS_DIR,
};
use banto_alarm_server_core::{start, start_with_tls, Config, RunningServer, StartError};
use futures_util::StreamExt;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme, SupportedProtocolVersion};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const ADMIN: NewAdmin<'static> = NewAdmin {
    username: "owner",
    password: "owner-password-1",
    display_name: "管理者",
};
const CSRF: (&str, &str) = ("X-Banto-Client", "banto");
/// 1 つの応答・通知を待つ上限（来るはずのものが来ないときに試験を止めるため）。
const WAIT: Duration = Duration::from_secs(10);
const DAY: i64 = 86_400;

fn now_unix() -> i64 {
    banto_alarm_server_core::place::tls::now_unix()
}

/// 期限を決めた自己署名の鍵と証明書の PEM（SAN は localhost と 127.0.0.1）。
fn pem_pair(not_before: i64, not_after: i64) -> (String, String) {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.subject_alt_names = vec![
        rcgen::SanType::DnsName("localhost".try_into().unwrap()),
        rcgen::SanType::IpAddress("127.0.0.1".parse().unwrap()),
    ];
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.not_before = time::OffsetDateTime::from_unix_timestamp(not_before).unwrap();
    params.not_after = time::OffsetDateTime::from_unix_timestamp(not_after).unwrap();
    let cert = params.self_signed(&key).unwrap();
    (cert.pem(), key.serialize_pem())
}

/// 期限を決めた確かめ済みの身元。
fn identity(not_before: i64, not_after: i64) -> CheckedIdentity {
    let (cert, key) = pem_pair(not_before, not_after);
    inspect_identity(cert.as_bytes(), key.as_bytes(), now_unix()).unwrap()
}

/// 1 年有効な身元。
fn valid_identity() -> CheckedIdentity {
    let now = now_unix();
    identity(now - DAY, now + 365 * DAY)
}

fn config(dir: &Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.tls_listen = Some("127.0.0.1:0".parse().unwrap());
    config.hub_id = Some("hub-a".into());
    config
}

async fn write_definitions(dir: &Path) {
    definitions::seed(
        dir,
        "hub-a",
        "project-a",
        7,
        &json!([{
            "id": "alarm-1", "name": "炉 1", "enabled": true, "severity": "medium",
            "source": { "kind": "bit", "tag": "T1", "activeWhen": true },
            "onDelayMs": 0, "ackMode": "manual", "message": "炉 1 異常",
        }]),
    )
    .await
    .unwrap();
}

/// 証明書の DER の SHA-256 だけで固定する検証器（SCADA の固定と同じ考え。名前・CA は見ない。
/// 署名の検証は rustls の `ring` の物）。
#[derive(Debug)]
struct Pinned {
    fingerprint: Fingerprint,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if intermediates.is_empty() && Fingerprint::of_der(end_entity) == self.fingerprint {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "証明書の指紋が固定と違います".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 指紋で固定して TLS でつなぐ（`versions` の版だけを出す。ALPN は http/1.1）。
async fn connect_tls(
    addr: SocketAddr,
    fingerprint: Fingerprint,
    versions: &[&'static SupportedProtocolVersion],
) -> std::io::Result<TlsStream<TcpStream>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(versions)
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned {
            fingerprint,
            provider,
        }))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tcp = TcpStream::connect(addr).await?;
    tokio::time::timeout(
        WAIT,
        TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from("localhost").unwrap(), tcp),
    )
    .await
    .expect("handshake が上限の時間内に終わらない")
}

const BOTH: &[&SupportedProtocolVersion] = &[&rustls::version::TLS13, &rustls::version::TLS12];

/// 1 本の HTTP/1.1 の要求（平文でも TLS でも）。`(状態の番号, 本文)` を返す。
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String) {
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    // TLS の終わり（close_notify の無い切断）で読み終えることもあるので、読めた分を使う。
    let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut raw))
        .await
        .expect("応答が上限の時間内に終わらない");
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").expect("ヘッダーと本文");
    let code = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("状態の番号");
    (code, body.to_owned())
}

/// TLS の口へ 1 本の要求。
async fn tls_request(
    server: &RunningServer,
    fingerprint: Fingerprint,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String) {
    let stream = connect_tls(server.tls_addr().unwrap(), fingerprint, BOTH)
        .await
        .unwrap();
    exchange(stream, method, path, headers, body).await
}

/// 平文の口へ 1 本の要求。
async fn plain_request(
    server: &RunningServer,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String) {
    let stream = TcpStream::connect(server.local_addr()).await.unwrap();
    exchange(stream, method, path, headers, body).await
}

fn token_of(body: &str, field: &str) -> String {
    serde_json::from_str::<Value>(body).unwrap()[field]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tls_port_serves_rest_login_detail_and_the_stream_to_a_pinned_client() {
    let dir = tempfile::tempdir().unwrap();
    run_create_admin(dir.path(), ADMIN).await.unwrap();
    write_definitions(dir.path()).await;
    let identity = valid_identity();
    let pin = identity.fingerprint;
    let server = start_with_tls(config(dir.path()), Some(identity.clone()))
        .await
        .unwrap();
    let tls_addr = server.tls_addr().expect("TLS で待ち受けている");
    assert_ne!(tls_addr, server.local_addr());

    // 無認証の status は TLS でも同じ最小限（tls の欄は出さない）。
    let (code, body) = tls_request(&server, pin, "GET", "/api/v1/status", &[], None).await;
    assert_eq!(code, 200, "{body}");
    let status: Value = serde_json::from_str(&body).unwrap();
    assert!(status.get("tls").is_none(), "{status}");
    assert!(status["version"].is_string(), "{status}");

    // TLS の口でログインし、管理の口（CSRF の印つき）で alarm.read の API キーを発行する。
    let login = json!({ "username": "owner", "password": "owner-password-1" });
    let (code, body) = tls_request(
        &server,
        pin,
        "POST",
        "/api/auth/login",
        &[CSRF],
        Some(&login),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let admin = token_of(&body, "token");
    let bearer = format!("Bearer {admin}");
    // CSRF の印が無ければ TLS でも断る（緩まない）。
    let (code, _) = tls_request(
        &server,
        pin,
        "POST",
        "/api/api-keys",
        &[("Authorization", &bearer)],
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 403);
    let (code, body) = tls_request(
        &server,
        pin,
        "POST",
        "/api/api-keys",
        &[CSRF, ("Authorization", &bearer)],
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let key = token_of(&body, "key");
    let key_bearer = format!("Bearer {key}");

    // 詳細は TLS でも認証が要り、tls の欄に指紋・期限が出る。
    let (code, _) = tls_request(&server, pin, "GET", "/api/v1/status/detail", &[], None).await;
    assert_eq!(code, 401);
    let (code, body) = tls_request(
        &server,
        pin,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let detail: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(detail["tls"]["listen"], tls_addr.to_string(), "{detail}");
    assert_eq!(
        detail["tls"]["fingerprint"],
        identity.fingerprint.colon_hex()
    );
    assert_eq!(
        detail["tls"]["not_after_ms"],
        identity.not_after_unix * 1000
    );
    assert_eq!(detail["tls"]["expires_soon"], false);
    assert_eq!(detail["tls"]["expired"], false);
    // 同じ認証: TLS で発行したキーは平文の口でも、平文で取ったセッションは TLS の口でも効く。
    let (code, body) = plain_request(
        &server,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let (code, body) =
        plain_request(&server, "POST", "/api/auth/login", &[CSRF], Some(&login)).await;
    assert_eq!(code, 200, "{body}");
    let plain_admin = format!("Bearer {}", token_of(&body, "token"));
    let (code, body) = tls_request(
        &server,
        pin,
        "GET",
        "/api/auth/status",
        &[CSRF, ("Authorization", &plain_admin)],
        None,
    )
    .await;
    assert_eq!(code, 200, "{body}");

    // WebSocket（wss）: TLS 越しに upgrade して最初に snapshot を受ける。
    let stream = connect_tls(tls_addr, pin, BOTH).await.unwrap();
    assert_eq!(
        stream.get_ref().1.alpn_protocol(),
        Some(&b"http/1.1"[..]),
        "ALPN は http/1.1"
    );
    let mut request = format!("wss://localhost:{}{}", tls_addr.port(), alarms::STREAM_PATH)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", key_bearer.parse().unwrap());
    let (mut client, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    let first = loop {
        match tokio::time::timeout(WAIT, client.next())
            .await
            .expect("snapshot が上限の時間内に来ない")
        {
            Some(Ok(WsMessage::Text(text))) => break serde_json::from_str::<Value>(&text).unwrap(),
            Some(Ok(_)) => continue,
            other => panic!("snapshot の前に閉じた: {other:?}"),
        }
    };
    assert_eq!(first["type"], "snapshot", "{first}");
    assert_eq!(first["conditions"][0]["id"], "alarm-1", "{first}");
    drop(client);

    // TLS 1.2 だけ・1.3 だけのクライアントもつながる。
    for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
        let stream = connect_tls(tls_addr, pin, &[version]).await.unwrap();
        assert_eq!(
            stream.get_ref().1.protocol_version(),
            Some(version.version),
            "{version:?}"
        );
        let (code, _) = exchange(stream, "GET", "/api/v1/status", &[], None).await;
        assert_eq!(code, 200);
    }

    // 違う指紋で固定したクライアントは handshake で断る。
    let other = valid_identity().fingerprint;
    assert_ne!(other, pin);
    let err = connect_tls(tls_addr, other, BOTH).await.unwrap_err();
    assert!(err.to_string().contains("指紋"), "{err}");

    // 止めると平文と TLS の両方の口が閉じる。
    let plain_addr = server.local_addr();
    server.shutdown().await.unwrap();
    for addr in [plain_addr, tls_addr] {
        let connected = tokio::time::timeout(WAIT, TcpStream::connect(addr)).await;
        assert!(
            !matches!(connected, Ok(Ok(_))),
            "{addr} は止めた後もつながる"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_usable_identity_the_tls_listen_does_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let now = now_unix();

    // 身元を渡さない（読まずに start した）なら起動しない。
    let err = start(config(dir.path())).await.unwrap_err();
    assert!(matches!(err, StartError::TlsIdentityMissing), "{err}");

    // 期限切れ・まだ有効でない身元では起動しない（理由と作り直しの案内）。
    let expired = identity(now - 400 * DAY, now - DAY);
    assert_eq!(expired.validity, Validity::Expired);
    let err = start_with_tls(config(dir.path()), Some(expired))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StartError::TlsOutOfValidity { expired: true, .. }),
        "{err}"
    );
    assert!(err.to_string().contains("prepare-tls --replace"), "{err}");
    let early = identity(now + DAY, now + 400 * DAY);
    let err = start_with_tls(config(dir.path()), Some(early))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StartError::TlsOutOfValidity { expired: false, .. }),
        "{err}"
    );
    // 断った起動は排他を残さない（次は起動できる）。
    let server = start_with_tls(config(dir.path()), Some(valid_identity()))
        .await
        .unwrap();
    server.shutdown().await.unwrap();

    // 置き場から読む口（`listen_identity`）: tls_listen が無ければ読まない、置き場に無ければ
    // TlsMissing、期限切れなら OutOfValidity（案内の行に prepare-tls --replace）。
    let cli = CliArgs {
        config: None,
        data_dir: Some(dir.path().to_path_buf()),
    };
    let mut plain = config(dir.path());
    plain.tls_listen = None;
    assert!(listen_identity(&cli, &plain, Protection::Skipped, now)
        .unwrap()
        .is_none());
    let err = listen_identity(&cli, &config(dir.path()), Protection::Skipped, now).unwrap_err();
    assert!(
        matches!(err, TlsLoadError::Place(PlaceError::TlsMissing { .. })),
        "{err}"
    );
    let tls_dir = dir.path().join(TLS_DIR);
    std::fs::create_dir_all(&tls_dir).unwrap();
    let (cert, key) = pem_pair(now - 400 * DAY, now - DAY);
    std::fs::write(tls_dir.join(CERT_FILE), cert).unwrap();
    std::fs::write(tls_dir.join(KEY_FILE), key).unwrap();
    let err = listen_identity(&cli, &config(dir.path()), Protection::Skipped, now).unwrap_err();
    assert!(
        matches!(
            err,
            TlsLoadError::OutOfValidity {
                validity: Validity::Expired,
                ..
            }
        ),
        "{err}"
    );
    assert!(
        err.lines()
            .iter()
            .any(|line| line.contains("prepare-tls --replace")),
        "{:?}",
        err.lines()
    );
    // 有効な物に置き直せば読める。
    let (cert, key) = pem_pair(now - DAY, now + 365 * DAY);
    std::fs::write(tls_dir.join(CERT_FILE), cert).unwrap();
    std::fs::write(tls_dir.join(KEY_FILE), key).unwrap();
    let loaded = listen_identity(&cli, &config(dir.path()), Protection::Skipped, now)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.identity.validity, Validity::Valid);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_that_expires_within_30_days_starts_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    run_create_admin(dir.path(), ADMIN).await.unwrap();
    let now = now_unix();
    let soon = identity(now - 300 * DAY, now + 10 * DAY);
    assert!(matches!(soon.validity, Validity::ExpiresSoon { .. }));
    let pin = soon.fingerprint;
    let server = start_with_tls(config(dir.path()), Some(soon))
        .await
        .unwrap();
    let tls: &TlsStatus = server.status().tls.as_ref().unwrap();
    assert!(tls.expires_soon && !tls.expired, "{tls:?}");
    let lines = server.started_lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("警告") && line.contains("prepare-tls --replace")),
        "{lines:?}"
    );

    // status/detail（alarm.read の API キー）の tls.expires_soon が真。
    let login = json!({ "username": "owner", "password": "owner-password-1" });
    let (code, body) = tls_request(
        &server,
        pin,
        "POST",
        "/api/auth/login",
        &[CSRF],
        Some(&login),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let bearer = format!("Bearer {}", token_of(&body, "token"));
    let (code, body) = tls_request(
        &server,
        pin,
        "POST",
        "/api/api-keys",
        &[CSRF, ("Authorization", &bearer)],
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let key_bearer = format!("Bearer {}", token_of(&body, "key"));
    let (code, body) = tls_request(
        &server,
        pin,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let detail: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(detail["tls"]["expires_soon"], true, "{detail}");
    assert_eq!(detail["tls"]["expired"], false, "{detail}");
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_tls_listen_there_is_no_tls_port_and_no_tls_status() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.tls_listen = None;
    // 身元を渡しても tls_listen が無ければ使わない。
    let server = start_with_tls(config, Some(valid_identity()))
        .await
        .unwrap();
    assert_eq!(server.tls_addr(), None);
    assert!(server.status().tls.is_none());
    assert_eq!(server.started_lines().len(), 1);
    server.shutdown().await.unwrap();
}

/// 管理者の PEM（設定の `[tls]`）では、期限の案内に `prepare-tls --replace` を出さず、発行元の手順で
/// 置き直すことを案内する。置き場の自己署名（上の試験）は `prepare-tls --replace` を案内する。
#[tokio::test(flavor = "multi_thread")]
async fn admin_pem_expiry_guidance_does_not_point_at_prepare_tls() {
    let dir = tempfile::tempdir().unwrap();
    let pem_dir = tempfile::tempdir().unwrap();
    let now = now_unix();
    let cli = CliArgs {
        config: None,
        data_dir: Some(dir.path().to_path_buf()),
    };
    let mut cfg = config(dir.path());
    cfg.tls = Some(banto_alarm_server_core::config::TlsFilesConfig {
        cert: pem_dir.path().join("admin.crt"),
        key: pem_dir.path().join("admin.key"),
    });
    let check = |lines: &[String]| {
        assert!(
            lines.iter().all(|l| !l.contains("prepare-tls --replace")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("発行元") && l.contains("[tls]") && l.contains("再起動")),
            "{lines:?}"
        );
    };

    // 起動を断る（読む口）。
    let (cert, key) = pem_pair(now - 400 * DAY, now - DAY);
    std::fs::write(pem_dir.path().join("admin.crt"), cert).unwrap();
    std::fs::write(pem_dir.path().join("admin.key"), key).unwrap();
    let err = listen_identity(&cli, &cfg, Protection::Skipped, now).unwrap_err();
    assert!(matches!(err, TlsLoadError::OutOfValidity { .. }), "{err}");
    check(&err.lines());

    // 起動を断る（start の直前の確かめ直し）。
    let loaded = {
        let (cert, key) = pem_pair(now - 400 * DAY, now - DAY);
        let mut identity = inspect_identity(cert.as_bytes(), key.as_bytes(), now).unwrap();
        identity.origin = banto_alarm_server_core::tls_identity::TlsOrigin::AdminPem;
        identity
    };
    let err = start_with_tls(config(dir.path()), Some(loaded))
        .await
        .unwrap_err();
    check(&[err.to_string()]);

    // 起動の時の警告（30 日以内）。
    let (cert, key) = pem_pair(now - 300 * DAY, now + 10 * DAY);
    std::fs::write(pem_dir.path().join("admin.crt"), cert).unwrap();
    std::fs::write(pem_dir.path().join("admin.key"), key).unwrap();
    let loaded = listen_identity(&cli, &cfg, Protection::Skipped, now)
        .unwrap()
        .unwrap();
    let server = start_with_tls(config(dir.path()), Some(loaded.identity))
        .await
        .unwrap();
    let lines = server.started_lines();
    check(&lines);
    server.shutdown().await.unwrap();
}
