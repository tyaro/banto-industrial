//! 警報サーバーの履歴 1 ページを取得する。再試行・停止・鍵の保管はホストが担う。
//! エラーや Debug に接続先・鍵・応答を出さない。

use std::{net::IpAddr, time::Duration};

use reqwest::{Client, StatusCode, Url};

use crate::events::{AlarmCursor, AlarmPageResult, EventStore, EventStoreError};

const MAX_BODY: usize = 8 * 1024 * 1024;
const INVALID_ORIGIN: &str =
    "警報サーバーの HTTPS 接続先を指定してください（HTTP はループバック IP のみ）";
const INVALID_CERT: &str = "HTTPS 用の証明書を PEM 形式で 1 枚指定してください";

fn endpoint(origin: &str) -> Option<Url> {
    // URL パーサーが相対パス、空のユーザー名、短縮 IPv4 などを正規化する前に検査する。
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains(['/', '\\', '@', '%', '?', '#'])
        || authority
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let mut url = Url::parse(origin).ok()?;
    if !url.has_host() || url.port() == Some(0) {
        return None;
    }
    if url.scheme() == "http" {
        let ip = if let Some(rest) = authority.strip_prefix('[') {
            rest.split_once(']')?.0.parse::<IpAddr>().ok()?
        } else {
            authority.split(':').next()?.parse::<IpAddr>().ok()?
        };
        if !ip.is_loopback() {
            return None;
        }
    }
    url.set_path("/api/v1/alarms/events");
    Some(url)
}

/// 接続先と信頼する証明書を固定して再利用する。鍵は保持しない。
pub struct AlarmClient {
    client: Client,
    endpoint: Url,
}

/// 認証エラー・通信失敗・応答サイズ超過を区別し、いずれもカーソルは変更しない。
#[derive(Debug, PartialEq, Eq)]
pub enum FetchError {
    Auth,
    Unavailable,
    TooLarge,
}

/// 通信を終えたページ。取得に使ったカーソルと一緒に確定する。
pub struct Page {
    cursor: AlarmCursor,
    body: Vec<u8>,
}

impl Page {
    /// 停止時にも確定処理は最後まで待つ。
    pub async fn commit(self, store: &EventStore) -> Result<AlarmPageResult, EventStoreError> {
        store.commit_alarm_page(&self.cursor, &self.body).await
    }
}

impl AlarmClient {
    /// PEM を省略するとシステムの信頼設定を使う。指定時はその証明書だけを信頼する。
    pub fn new(origin: &str, pem: &str) -> Result<Self, &'static str> {
        let endpoint = endpoint(origin).ok_or(INVALID_ORIGIN)?;
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        if !pem.is_empty() {
            let cert = pem.trim();
            if endpoint.scheme() != "https"
                || !cert.starts_with("-----BEGIN CERTIFICATE-----")
                || !cert.ends_with("-----END CERTIFICATE-----")
                || cert.matches("-----BEGIN").count() != 1
                || cert.matches("-----END").count() != 1
            {
                return Err(INVALID_CERT);
            }
            let certs =
                reqwest::Certificate::from_pem_bundle(cert.as_bytes()).map_err(|_| INVALID_CERT)?;
            if certs.len() != 1 {
                return Err(INVALID_CERT);
            }
            builder = builder.tls_certs_only(certs);
        }
        let client = builder.build().map_err(|_| INVALID_CERT)?;
        Ok(Self { client, endpoint })
    }

    /// 通信中はいつでもキャンセルできる。本文は長さの申告が無くても上限を守る。
    pub async fn fetch(&self, cursor: AlarmCursor, key: &str) -> Result<Page, FetchError> {
        use FetchError::{Auth, TooLarge, Unavailable};
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Auth);
        }
        let mut url = self.endpoint.clone();
        if let Some(after) = cursor.after() {
            url.query_pairs_mut().append_pair("after", &after);
        }
        url.query_pairs_mut().append_pair("limit", "100");
        let mut response = self
            .client
            .get(url)
            .header("X-Banto-Client", "banto")
            .bearer_auth(key)
            .send()
            .await
            .map_err(|_| Unavailable)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Auth),
            _ => return Err(Unavailable),
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_BODY as u64)
        {
            return Err(TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Unavailable)? {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Page { cursor, body })
    }
}

#[cfg(test)]
mod tests;
