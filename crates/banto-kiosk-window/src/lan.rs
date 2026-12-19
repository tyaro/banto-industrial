//! LAN 表示用の読み取り専用 HTTPS クライアント（#1585）。
//! ループバック窓の接続先・probe には使用しない。

mod config;
#[cfg(windows)]
mod guard;
#[cfg(test)]
mod tests;
mod tls;
#[cfg(windows)]
mod window;

pub use config::LanConfig;
use reqwest::header::{ACCEPT_ENCODING, CONNECTION, CONTENT_ENCODING, CONTENT_TYPE};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use std::{fmt, sync::Arc, time::Duration};
#[cfg(windows)]
pub use window::init;

const MAX_BODY: usize = 8 * 1024 * 1024;

/// URL やクエリ、応答本文をログ・障害画面へ渡さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LanError {
    #[error("HTTPS の接続先が不正です")]
    InvalidOrigin,
    #[error("表示パスが不正です")]
    InvalidPath,
    #[error("証明書の指紋が不正です")]
    InvalidPin,
    #[error("許可されていない要求です")]
    Denied,
    #[error("TLS または証明書の確認に失敗しました")]
    Tls,
    #[error("画面の取得に失敗しました")]
    Transport,
    #[error("画面の転送は許可されていません")]
    Redirect,
    #[error("応答がサイズ制限を超えました")]
    TooLarge,
}

/// Location、Set-Cookie 等のサーバーヘッダーは中継しない。
pub struct LanResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl fmt::Debug for LanResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LanResponse")
            .field("status", &self.status)
            .field("bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// 設定と標準検証器のみを共有する。接続・Cookie・TLS セッションは共有しない。
#[derive(Clone)]
pub struct LanClient {
    config: LanConfig,
    verifier: Arc<dyn rustls::client::danger::ServerCertVerifier>,
}

impl fmt::Debug for LanClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LanClient").finish_non_exhaustive()
    }
}

impl LanClient {
    /// 最初のページに使用する検査済みのパスとクエリ。
    pub fn start_path(&self) -> &str {
        self.config.start_path()
    }

    /// 端末の信頼設定による通常の検証と末端証明書の指紋照合を行う。
    pub fn new(config: LanConfig) -> Result<Self, LanError> {
        let verifier =
            rustls_platform_verifier::Verifier::new(tls::provider()).map_err(|_| LanError::Tls)?;
        Ok(Self {
            config,
            verifier: Arc::new(verifier),
        })
    }

    /// 管理者が配布した公開証明書 1 枚だけを信頼する。端末の信頼設定とは混ぜない。
    /// 自己署名のサーバー証明書または私設 CA のどちらでも末端の指紋照合は必須。
    pub fn with_trusted_pem(config: LanConfig, pem: &[u8]) -> Result<Self, LanError> {
        // PEM リーダーは無関係なブロックを読み飛ばす。鍵の混入や複数枚を先に拒否。
        let data = pem.trim_ascii();
        let encoded = data
            .strip_prefix(b"-----BEGIN CERTIFICATE-----")
            .and_then(|s| s.strip_suffix(b"-----END CERTIFICATE-----"))
            .ok_or(LanError::Tls)?;
        if !encoded.iter().all(|b| {
            b.is_ascii_alphanumeric() || b.is_ascii_whitespace() || matches!(b, b'+' | b'/' | b'=')
        }) {
            return Err(LanError::Tls);
        }
        let cert = CertificateDer::from_pem_slice(data).map_err(|_| LanError::Tls)?;
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).map_err(|_| LanError::Tls)?;
        Self::with_roots(config, roots)
    }

    fn with_roots(config: LanConfig, roots: rustls::RootCertStore) -> Result<Self, LanError> {
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            tls::provider(),
        )
        .build()
        .map_err(|_| LanError::Tls)?;
        Ok(Self { config, verifier })
    }

    /// 許可したパスだけを、新しい接続で 1 回取得する。任意の要求ヘッダーは受け取らない。
    pub async fn get(&self, path_and_query: &str) -> Result<LanResponse, LanError> {
        let url = self.config.target(path_and_query)?;
        let (session, verification) = tls::session(self.config.pin(), self.verifier.clone())?;
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(session)
            .https_only(true)
            .http1_only()
            .pool_max_idle_per_host(0)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| LanError::Tls)?;
        let mut response = client
            .get(url)
            .header(ACCEPT_ENCODING, "identity")
            .header(CONNECTION, "close")
            .send()
            .await
            .map_err(|err| verification.classify(&err))?;
        let status = response.status();
        if status.is_redirection() {
            return Err(LanError::Redirect);
        }
        if status.is_informational()
            || response
                .headers()
                .get_all(CONTENT_ENCODING)
                .iter()
                .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err(LanError::Denied);
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_BODY as u64)
        {
            return Err(LanError::TooLarge);
        }
        let mut types = response.headers().get_all(CONTENT_TYPE).iter();
        let content_type = types
            .next()
            .map(|v| v.to_str().map(str::to_owned))
            .transpose()
            .map_err(|_| LanError::Denied)?;
        if types.next().is_some() {
            return Err(LanError::Denied);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| verification.classify(&err))?
        {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(LanError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(LanResponse {
            status: status.as_u16(),
            content_type,
            body,
        })
    }
}
