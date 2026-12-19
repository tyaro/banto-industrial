//! LAN 専用窓の接続先。WebView 由来の入力からオリジンは作らない。
use super::LanError;
use std::{collections::BTreeSet, fmt};
use tauri::Url;

/// 許可する HTTPS オリジン 1 件と末端証明書 SHA-256、表示用のパス。
#[derive(Clone)]
pub struct LanConfig {
    origin: Url,
    start: String,
    paths: BTreeSet<String>,
    api_paths: BTreeSet<String>,
    pin: [u8; 32],
}

impl fmt::Debug for LanConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LanConfig")
            .field("path_count", &(self.paths.len() + self.api_paths.len()))
            .finish_non_exhaustive()
    }
}

impl LanConfig {
    /// 指紋は区切りなしの 16 進 64 桁。開始パスはクエリを含めてもよい。
    /// 開始パスのクエリを除いた部分を最初の許可パスとする。
    pub fn new(origin: &str, start_path: &str, fingerprint: &str) -> Result<Self, LanError> {
        let origin = parse_origin(origin)?;
        let target = resolve(&origin, start_path)?;
        if fingerprint.len() != 64 || !fingerprint.is_ascii() {
            return Err(LanError::InvalidPin);
        }
        let mut pin = [0; 32];
        let (pairs, _) = fingerprint.as_bytes().as_chunks::<2>();
        for (dest, pair) in pin.iter_mut().zip(pairs) {
            *dest = hex_pair(pair).ok_or(LanError::InvalidPin)?;
        }
        Ok(Self {
            origin,
            start: start_path.into(),
            paths: BTreeSet::from([target.path().to_owned()]),
            api_paths: BTreeSet::new(),
            pin,
        })
    }

    /// クエリを含まないパスを 1 件追加する。子パス・前方一致は許可しない。
    /// パスに使える文字は ASCII 英数字と / - . _ ~ に限る。
    pub fn allow_path(mut self, path: &str) -> Result<Self, LanError> {
        if resolve(&self.origin, path)?.query().is_some() || self.api_paths.contains(path) {
            return Err(LanError::InvalidPath);
        }
        self.paths.insert(path.into());
        Ok(self)
    }

    /// 読み取り API のパスを完全一致で許可する。窓はこの API の 4xx・5xx を
    /// 表示画面へ返す。クエリ付きの登録や開始画面・資産との兼用はできない。
    pub fn allow_api(mut self, path: &str) -> Result<Self, LanError> {
        if resolve(&self.origin, path)?.query().is_some() || self.paths.contains(path) {
            return Err(LanError::InvalidPath);
        }
        self.api_paths.insert(path.into());
        Ok(self)
    }

    pub(super) fn is_api(&self, path: &str) -> bool {
        self.api_paths
            .contains(path.split_once('?').map_or(path, |(p, _)| p))
    }

    /// 最初の表示用パス（設定したクエリを含む）。
    pub fn start_path(&self) -> &str {
        &self.start
    }

    pub(crate) fn target(&self, path_and_query: &str) -> Result<Url, LanError> {
        let url = resolve(&self.origin, path_and_query)?;
        if !self.paths.contains(url.path()) && !self.is_api(url.path()) {
            return Err(LanError::Denied);
        }
        Ok(url)
    }

    pub(crate) fn pin(&self) -> [u8; 32] {
        self.pin
    }
}

fn hex_pair(pair: &[u8]) -> Option<u8> {
    let [hi, lo] = *pair else { return None };
    Some((char::from(hi).to_digit(16)? * 16 + char::from(lo).to_digit(16)?) as u8)
}

fn parse_origin(raw: &str) -> Result<Url, LanError> {
    let (scheme, authority) = raw.split_once("://").ok_or(LanError::InvalidOrigin)?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    // URL 解析で捨てられる /./ や空の資格情報、余分なスラッシュもここで拒否。
    if !scheme.eq_ignore_ascii_case("https")
        || !authority
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-:[]".contains(&c))
        || authority.ends_with(':')
    {
        return Err(LanError::InvalidOrigin);
    }
    let origin = Url::parse(raw).map_err(|_| LanError::InvalidOrigin)?;
    let host = origin.host_str().ok_or(LanError::InvalidOrigin)?;
    if origin.port_or_known_default() == Some(0) {
        return Err(LanError::InvalidOrigin);
    }
    if !host.starts_with('[') {
        // URL が短縮・8 進・整数表記の IPv4 を別の表記へ変換する場合も拒否。
        let input_host = authority.split(':').next().unwrap_or_default();
        if !host.eq_ignore_ascii_case(input_host)
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
            })
        {
            return Err(LanError::InvalidOrigin);
        }
    }
    Ok(origin)
}

fn resolve(origin: &Url, input: &str) -> Result<Url, LanError> {
    let (path, query) = input
        .split_once('?')
        .map_or((input, None), |(p, q)| (p, Some(q)));
    // 経路判定はデコード回数や URL 解析時の正規化に依存させない。
    if !path.starts_with('/')
        || path.contains("//")
        || path.split('/').any(|segment| matches!(segment, "." | ".."))
        || !path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/-._~".contains(&c))
        || query.is_some_and(|q| !valid_query(q))
    {
        return Err(LanError::InvalidPath);
    }
    let target = origin.join(input).map_err(|_| LanError::InvalidPath)?;
    if target.origin() != origin.origin()
        || target.path() != path
        || target.query() != query
        || target.fragment().is_some()
    {
        return Err(LanError::InvalidPath);
    }
    Ok(target)
}

// クエリはパスとは分離し、エスケープした UTF-8 や空白を許す。
fn valid_query(query: &str) -> bool {
    let mut bytes = query.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    while let Some((&byte, tail)) = bytes.split_first() {
        if byte == b'%' {
            let Some(value) = tail.get(..2).and_then(hex_pair) else {
                return false;
            };
            if matches!(value, b'\\' | b'%') {
                return false;
            }
            decoded.push(value);
            bytes = &tail[2..];
        } else if byte.is_ascii_graphic() && !matches!(byte, b'#' | b'\\') {
            decoded.push(byte);
            bytes = tail;
        } else {
            return false;
        }
    }
    std::str::from_utf8(&decoded).is_ok_and(|text| !text.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "aBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaBaB";

    #[test]
    fn origin_and_pin_are_explicit_and_debug_is_redacted() {
        let c = LanConfig::new("HTTPS://Panel.Example:443/", "/live?panel=private", PIN).unwrap();
        assert_eq!(c.pin(), [0xab; 32]);
        assert_eq!(
            c.target(c.start_path()).unwrap().as_str(),
            "https://panel.example/live?panel=private"
        );
        let debug = format!("{c:?}");
        for private in ["panel", "private", "live", "171", PIN] {
            assert!(!debug.contains(private));
        }
        for invalid in [
            "",
            &PIN[1..],
            &format!("{PIN}0"),
            &format!("+{}", &PIN[1..]),
            &"é".repeat(32),
        ] {
            assert!(matches!(
                LanConfig::new("https://panel", "/", invalid),
                Err(LanError::InvalidPin)
            ));
        }
    }

    #[test]
    fn rejects_ambiguous_origins_and_non_origin_components() {
        for raw in [
            "http://panel",
            "https:///panel",
            "https://",
            "https://panel:",
            "https://panel:0",
            "https://panel:65536",
            "https://@panel",
            "https://user:pass@panel",
            "https://*.example",
            "https://%2a.example",
            "https://panel/.",
            "https://panel/a/..",
            "https://panel//",
            "https://panel?",
            "https://panel/#",
            "https://panel\\",
            "https://pa\nnel",
            "https://127.1",
            "https://0177.0.0.1",
            "https://2130706433",
            "https://panel..example",
        ] {
            assert!(
                matches!(LanConfig::new(raw, "/", PIN), Err(LanError::InvalidOrigin)),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn allows_only_exact_paths_under_the_fixed_origin() {
        for host in ["192.0.2.9", "[2001:db8::1]", "panel.example"] {
            let origin = format!("https://{host}:9443");
            let c = LanConfig::new(&origin, "/", PIN)
                .unwrap()
                .allow_path("/assets/a-1.js")
                .unwrap();
            let path = "/assets/a-1.js?v=1&name=%E8%A1%A8%20A";
            assert_eq!(c.target(path).unwrap().as_str(), format!("{origin}{path}"));
            for other in [
                "/assets",
                "/assets/a-1.js/",
                "/assets/A-1.js",
                "/assets/a-1.js/extra",
            ] {
                assert!(matches!(c.target(other), Err(LanError::Denied)));
            }
            assert!(c.allow_path("/assets?").is_err());
        }
    }

    #[test]
    fn api_paths_are_exact_and_cannot_double_as_pages_or_assets() {
        let c = LanConfig::new("https://panel", "/live?line=1", PIN)
            .unwrap()
            .allow_path("/view.js")
            .unwrap()
            .allow_api("/data")
            .unwrap();
        for path in ["/data", "/data?line=2", "/data?value=/view.js"] {
            assert!(c.is_api(path));
            assert!(c.target(path).is_ok());
        }
        for path in ["/data/", "/Data", "/data/child"] {
            assert!(!c.is_api(path));
            assert!(matches!(c.target(path), Err(LanError::Denied)));
        }
        assert!(!c.is_api(c.start_path()));
        assert!(!c.is_api("/view.js?path=/data"));
        for path in ["/live", "/view.js", "/data?line=2", "/other?"] {
            assert!(matches!(
                c.clone().allow_api(path),
                Err(LanError::InvalidPath)
            ));
        }
        assert!(matches!(c.allow_path("/data"), Err(LanError::InvalidPath)));
    }

    #[test]
    fn same_checks_for_start_allowlist_and_request_before_and_after_resolution() {
        let origin = "https://panel";
        let c = LanConfig::new(origin, "/live", PIN).unwrap();
        for path in [
            "",
            "live",
            "//panel/live",
            "https://panel/live",
            "https://panel:444/live",
            "//other/live",
            "/\\other/live",
            "/a/../live",
            "/./live",
            "/a/%2E%2e/live",
            "/%2flive",
            "/%5clive",
            "/%252flive",
            "/li\nve",
            "/live#fragment",
            "/live?x#frag",
            "/live?x=\\",
            "/live?x=%",
            "/live?x=%0d%0a",
            "/live?x=%250d",
            "/live?x=%C0%AF",
            "/live?x=%C2%85",
            "/live?x=\0",
            "/live?x=%XX",
        ] {
            assert!(LanConfig::new(origin, path, PIN).is_err(), "{path:?}");
            assert!(c.clone().allow_path(path).is_err(), "{path:?}");
            assert!(c.clone().allow_api(path).is_err(), "{path:?}");
            assert!(c.target(path).is_err(), "{path:?}");
        }
    }
}
