//! 別の PC で動く発行元の明示的な固定。最初の接続は TLS の leaf を観測して
//! **必ず拒否**し、次の接続から完全一致・名前・期限・署名を確認する。
//! いずれもアプリ資格や利用者情報を渡さない。信頼の根は発行元の管理者が
//! 別経路で確認する iss・TLS と署名鍵の指紋、および参加側の保護された保管庫。

use super::{KeyList, PublicKeys};
use banto_tagclient::PinnedHubTls;
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio_rustls::{
    rustls::{
        self,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        pki_types::{CertificateDer, ServerName, UnixTime},
        DigitallySignedStruct, SignatureScheme,
    },
    TlsConnector,
};

const MAX_LEAF: usize = 16 * 1024;
const MAX_BODY: usize = 8 * 1024;
const INVALID_URL: &str =
    "発行元は https://ホスト名:ポート または https://IPv4:ポート で指定してください";
const INVALID_TLS: &str = "発行元の TLS 証明書・接続先の名前・有効期間を確認してください";
const INVALID_KEYS: &str = "発行元の署名済み公開鍵を確認できません";
const INVALID_RECORD: &str = "保存した発行元の情報を検証できません。指紋を照合し直してください";

/// URL パーサーの正規化で消えるパス・userinfo・区切りや IPv4 の省略形も先に拒否。
fn endpoint(origin: &str) -> Result<(&str, u16), String> {
    let (host, port) = origin
        .strip_prefix("https://")
        .and_then(|s| s.rsplit_once(':'))
        .ok_or(INVALID_URL)?;
    if host.len() > 253
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || port.len() > 5
        || port.starts_with('0')
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(INVALID_URL.into());
    }
    let port = port.parse::<u16>().map_err(|_| INVALID_URL)?;
    let url = Url::parse(origin).map_err(|_| INVALID_URL)?;
    if !url.host_str().is_some_and(|h| h.eq_ignore_ascii_case(host))
        || url.port_or_known_default() != Some(port)
    {
        return Err(INVALID_URL.into());
    }
    ServerName::try_from(host).map_err(|_| INVALID_URL)?;
    Ok((host, port))
}

fn fingerprint(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn matches_pin(pin: &str, value: &str) -> bool {
    pin.eq_ignore_ascii_case(value) || pin.eq_ignore_ascii_case(&value.replace(':', ""))
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RemoteTrust {
    origin: String,
    leaf: String,
    keys: PublicKeys,
    checksum: String,
}

impl std::fmt::Debug for RemoteTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteTrust").finish_non_exhaustive()
    }
}

impl RemoteTrust {
    /// 破損検出用。書き換えを防ぐのは資格と同じ保護された置き場。
    fn checksum(&self) -> Result<String, String> {
        let bytes = serde_json::to_vec(&(&self.origin, &self.leaf, &self.keys))
            .map_err(|_| INVALID_RECORD)?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    pub fn iss(&self) -> &str {
        &self.keys.iss
    }
    pub fn origin(&self) -> &str {
        &self.origin
    }
    pub fn tls_sha256(&self) -> String {
        STANDARD
            .decode(&self.leaf)
            .map(|der| fingerprint(&der))
            .unwrap_or_default()
    }
    pub fn key_sha256(&self) -> String {
        fingerprint(&self.keys.key.to_bytes())
    }

    /// 照合用。格納庫から復元したときは先に verified を通す。
    pub fn summary(&self) -> String {
        format!("発行元 URL: {}\n発行元 (iss): {}\nTLS 証明書の指紋 (SHA-256): {}\n公開鍵の指紋 (SHA-256): {}",self.origin(),self.iss(),self.tls_sha256(),self.key_sha256())
    }

    /// 起動時に外部通信をせず、格納庫の情報を再検証する。返す PEM は参加用の
    /// 通信すべてに PinnedHubTls で固定し、鍵の更新は上流の署名連鎖に任せる。
    pub fn verified(&self) -> Result<(String, KeyList, String), String> {
        let (host, _) = endpoint(&self.origin)?;
        if self.leaf.len() > MAX_LEAF.div_ceil(3) * 4
            || self.keys.key_list.len() > MAX_BODY
            || self.checksum()? != self.checksum
        {
            return Err(INVALID_RECORD.into());
        }
        let der = STANDARD.decode(&self.leaf).map_err(|_| INVALID_TLS)?;
        if der.len() > MAX_LEAF {
            return Err(INVALID_TLS.into());
        }
        let cert = CertificateDer::from(der);
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.clone()).map_err(|_| INVALID_TLS)?;
        let provider = Arc::new(banto_tls_provider::ring_provider());
        let verifier =
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|_| INVALID_TLS)?;
        let name = ServerName::try_from(host).map_err(|_| INVALID_URL)?;
        verifier
            .verify_server_cert(&cert, &[], &name, &[], UnixTime::now())
            .map_err(|_| INVALID_TLS)?;
        let list = self.keys.verify().map_err(|_| INVALID_KEYS)?;
        Ok((self.origin.clone(), list, pem(&self.leaf)))
    }
}

fn pem(leaf: &str) -> String {
    format!("-----BEGIN CERTIFICATE-----\n{leaf}\n-----END CERTIFICATE-----\n")
}

/// クライアント認証を一切設定しない。証明書の取得後にもハンドシェイクを完了させない。
#[derive(Debug, Default)]
struct ObserveLeaf(OnceLock<Vec<u8>>);
impl ServerCertVerifier for ObserveLeaf {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if cert.len() <= MAX_LEAF {
            let _ = self.0.set(cert.as_ref().to_vec());
        }
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnknownIssuer,
        ))
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnknownIssuer,
        ))
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnknownIssuer,
        ))
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        banto_tls_provider::ring_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

async fn observe(host: &str, port: u16) -> Result<String, String> {
    let observer = Arc::new(ObserveLeaf::default());
    let config =
        rustls::ClientConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| INVALID_TLS)?
            .dangerous()
            .with_custom_certificate_verifier(observer.clone())
            .with_no_client_auth();
    let stream = tokio::net::TcpStream::connect((host, port))
        .await
        .map_err(|_| "発行元に接続できません")?;
    let name = ServerName::try_from(host.to_owned()).map_err(|_| INVALID_URL)?;
    if TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
        .is_ok()
    {
        return Err(INVALID_TLS.into());
    }
    observer
        .0
        .get()
        .map(|der| STANDARD.encode(der))
        .ok_or_else(|| INVALID_TLS.into())
}

async fn fetch(origin: &str) -> Result<RemoteTrust, String> {
    let (host, port) = endpoint(origin)?;
    let leaf = observe(host, port).await?;
    let pins = PinnedHubTls::from_pem(&[pem(&leaf)]).map_err(|_| INVALID_TLS)?;
    let client = pins
        .configure_reqwest(reqwest::Client::builder())
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| INVALID_TLS)?;
    let mut response = client
        .get(format!("{origin}/api/identity/bootstrap"))
        .send()
        .await
        .map_err(|_| INVALID_TLS)?;
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
    {
        return Err(INVALID_KEYS.into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| INVALID_KEYS)? {
        if chunk.len() > MAX_BODY - body.len() {
            return Err(INVALID_KEYS.into());
        }
        body.extend_from_slice(&chunk);
    }
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(INVALID_KEYS.into());
    }
    let keys: PublicKeys = serde_json::from_slice(&body).map_err(|_| INVALID_KEYS)?;
    keys.verify().map_err(|_| INVALID_KEYS)?;
    let mut trust = RemoteTrust {
        origin: origin.into(),
        leaf,
        keys,
        checksum: String::new(),
    };
    trust.checksum = trust.checksum()?;
    Ok(trust)
}

async fn discover(origin: &str) -> Result<RemoteTrust, String> {
    tokio::time::timeout(Duration::from_secs(10), fetch(origin))
        .await
        .map_err(|_| "発行元の確認がタイムアウトしました")?
}

/// 無資格の照会。表示用の文字列だけを返し、保存用の値は渡さない。
pub async fn probe(issuer: &str) -> Result<String, String> {
    Ok(discover(issuer).await?.summary())
}

/// 発行元で別途確認した全項目に一致した場合だけ固定する。probe の観測値は再利用しない。
pub async fn confirm(
    issuer: &str,
    iss: &str,
    tls_sha256: &str,
    key_sha256: &str,
) -> Result<RemoteTrust, String> {
    let trust = discover(issuer).await?;
    if trust.iss() != iss
        || !matches_pin(tls_sha256, &trust.tls_sha256())
        || !matches_pin(key_sha256, &trust.key_sha256())
    {
        return Err("発行元 ID または指紋が一致しません。Hub の管理者に確認してください".into());
    }
    Ok(trust)
}

#[cfg(test)]
mod tests;
