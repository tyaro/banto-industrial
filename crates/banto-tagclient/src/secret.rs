//! Opaque API-key input validation. The value never has a public formatter or
//! accessor and is zeroized when dropped.

use reqwest::RequestBuilder;
use tokio_tungstenite::tungstenite::http::{header::AUTHORIZATION, HeaderValue, Request};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{Error, ErrorKind};

pub type SecretError = Error;

/// A validated API key owned by the REST transport.
///
/// There is intentionally no `Clone`, `Debug`, `Display`, `Serialize`,
/// `Deserialize`, `as_str`, or `to_string` implementation. The REST transport
/// applies it directly to an Authorization header without returning the raw
/// value to callers.
pub struct SecretApiKey {
    value: String,
}

impl SecretApiKey {
    /// Validate a bearer-header-safe, non-empty ASCII value.
    pub fn new(value: String) -> Result<Self, Error> {
        if value.is_empty() || !value.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Err(Error::new(ErrorKind::InvalidSecret));
        }
        Ok(Self { value })
    }

    pub(crate) fn apply_authorization(&self, request: RequestBuilder) -> RequestBuilder {
        request.bearer_auth(&self.value)
    }

    pub(crate) fn apply_stream_authorization(
        &self,
        mut request: Request<()>,
    ) -> Result<Request<()>, Error> {
        let mut bearer = Zeroizing::new(String::with_capacity(7 + self.value.len()));
        bearer.push_str("Bearer ");
        bearer.push_str(&self.value);
        let value =
            HeaderValue::from_str(&bearer).map_err(|_| Error::new(ErrorKind::InvalidSecret))?;
        let mut value = value;
        value.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, value);
        Ok(request)
    }
}

impl Drop for SecretApiKey {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

/// A validated banto-hub **database** key (`bdb_` followed by 64 characters),
/// the only credential the DB Command routes accept (#1692). A separate type
/// from [`SecretApiKey`] so that a tag key is never sent to those routes and a
/// database key never to the tag routes. Zeroized when dropped; `Debug` is
/// redacted and there is no accessor.
pub struct DbApiKey {
    value: Zeroizing<String>,
}

/// The Hub's fixed key shape: `bdb_` and 32 random bytes in hexadecimal.
const DB_KEY_PREFIX: &str = "bdb_";
const DB_KEY_LEN: usize = 68;

impl DbApiKey {
    /// Accepts only the shape the Hub issues; anything else is
    /// [`ErrorKind::InvalidSecret`].
    pub fn new(value: String) -> Result<Self, Error> {
        let value = Zeroizing::new(value);
        if value.len() != DB_KEY_LEN
            || !value.starts_with(DB_KEY_PREFIX)
            || !value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return Err(Error::new(ErrorKind::InvalidSecret));
        }
        Ok(Self { value })
    }

    /// The `Authorization` value, marked sensitive.
    pub(crate) fn authorization(&self) -> Result<HeaderValue, Error> {
        let mut bearer = Zeroizing::new(String::with_capacity(7 + self.value.len()));
        bearer.push_str("Bearer ");
        bearer.push_str(&self.value);
        let mut value =
            HeaderValue::from_str(&bearer).map_err(|_| Error::new(ErrorKind::InvalidSecret))?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl std::fmt::Debug for DbApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DbApiKey(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_key_accepts_only_the_hub_shape_and_never_shows_itself() {
        let secret = format!("bdb_{}", "5e".repeat(32));
        let key = DbApiKey::new(secret.clone()).unwrap();
        assert_eq!(format!("{key:?}"), "DbApiKey(<redacted>)");
        let header = key.authorization().unwrap();
        assert!(header.is_sensitive());
        assert_eq!(header.to_str().unwrap(), format!("Bearer {secret}"));
        for bad in [
            String::new(),
            secret[..67].to_owned(),
            format!("{secret}0"),
            secret.replace("bdb_", "bh__"),
            format!("{}\n", &secret[..67]),
            format!("{} ", &secret[..67]),
        ] {
            let error = DbApiKey::new(bad).unwrap_err();
            assert_eq!(error.to_string(), "invalid_secret");
        }
    }

    fn test_secret() -> String {
        ["part", "-", "one", ".", "two"].concat()
    }

    #[test]
    fn accepts_visible_header_value() {
        assert!(SecretApiKey::new(test_secret()).is_ok());
    }

    #[test]
    fn rejects_empty_control_space_and_non_ascii_values() {
        for value in [
            String::new(),
            "a\nvalue".into(),
            "a\tvalue".into(),
            "a value".into(),
            "é".into(),
        ] {
            let error = match SecretApiKey::new(value) {
                Ok(_) => panic!("invalid secret was accepted"),
                Err(error) => error,
            };
            assert_eq!(error.kind(), ErrorKind::InvalidSecret);
            assert!(!error.to_string().contains("part"));
        }
    }

    #[test]
    fn secret_has_no_sensitive_error_surface() {
        let invalid = ["bad", "\r\n", "value"].concat();
        let error = match SecretApiKey::new(invalid) {
            Ok(_) => panic!("invalid secret was accepted"),
            Err(error) => error,
        };
        assert_eq!(error.to_string(), "invalid_secret");
    }

    #[test]
    fn stream_authorization_header_is_sensitive() {
        let request = Request::builder()
            .uri("ws://example.test/api/v1/stream")
            .body(())
            .unwrap();
        let request = SecretApiKey::new(test_secret())
            .unwrap()
            .apply_stream_authorization(request)
            .unwrap();
        assert!(request.headers().get(AUTHORIZATION).unwrap().is_sensitive());
        assert!(!format!("{:?}", request.headers()).contains(&test_secret()));
        assert!(
            !format!("{:?}", request.headers().get(AUTHORIZATION).unwrap())
                .contains(&test_secret())
        );
    }
}
