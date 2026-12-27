//! Validated HTTP endpoint and safe REST route construction.

use std::fmt;

use reqwest::Url;

use crate::error::{Error, ErrorKind, Result};

/// An HTTP origin plus an optional path prefix. Query strings, fragments, and
/// userinfo are rejected so routes and credentials cannot be confused.
pub struct Endpoint {
    base: Url,
}

impl Endpoint {
    pub fn new<S: AsRef<str>>(input: S) -> Result<Self> {
        let raw = input.as_ref();
        if ["http://", "https://"].iter().any(|prefix| {
            raw.strip_prefix(prefix)
                .is_some_and(|rest| rest.split(['/', '?', '#']).next().is_none_or(str::is_empty))
        }) {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }
        let mut base = Url::parse(raw).map_err(|_| Error::new(ErrorKind::InvalidEndpoint))?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || base.username() != ""
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.port() == Some(0)
        {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }

        let trailing_slashes = base.path().chars().rev().take_while(|&c| c == '/').count();
        {
            let mut segments = base
                .path_segments_mut()
                .map_err(|_| Error::new(ErrorKind::InvalidEndpoint))?;
            for _ in 0..trailing_slashes {
                segments.pop_if_empty();
            }
            segments.push("");
        }
        Ok(Self { base })
    }

    /// Build the two REST route URLs without performing I/O.
    pub fn rest_urls(&self) -> RestUrls {
        RestUrls {
            tags: append_path(&self.base, "tags"),
            values: append_path(&self.base, "values"),
        }
    }

    pub fn tags_url(&self) -> Url {
        self.rest_urls().tags
    }

    /// `GET /api/v1/status` (#1223). Not part of [`RestUrls`] so that struct
    /// keeps its two-route shape.
    pub fn status_url(&self) -> Url {
        append_path(&self.base, "status")
    }

    pub fn values_url(&self) -> Url {
        self.rest_urls().values
    }

    pub fn scheme(&self) -> &str {
        self.base.scheme()
    }

    pub fn host(&self) -> Option<&str> {
        self.base.host_str()
    }

    pub fn port(&self) -> Option<u16> {
        self.base.port()
    }

    pub(crate) fn stream_url(&self) -> Result<Url> {
        let mut url = append_path(&self.base, "stream");
        url.set_scheme(if self.base.scheme() == "https" {
            "wss"
        } else {
            "ws"
        })
        .map_err(|_| Error::new(ErrorKind::InvalidEndpoint))?;
        Ok(url)
    }

    /// `POST /api/v1/values/{tag}` (design §5.1/§6). `external_name` becomes
    /// exactly one additional path segment past [`values_url`](Self::values_url);
    /// `Url::path_segments_mut` percent-encodes it, so a name is never
    /// mistaken for an extra path level.
    pub(crate) fn value_url(&self, external_name: &str) -> Url {
        let mut url = append_path(&self.base, "values");
        url.path_segments_mut()
            .expect("HTTP URLs always support path segment mutation")
            .push(external_name);
        url
    }

    /// `POST /api/v1/values/sequence` (#1669).
    pub(crate) fn sequence_url(&self) -> Url {
        self.value_url("sequence")
    }

    /// `POST /api/v1/values/write-together` (#1668).
    pub(crate) fn write_together_url(&self) -> Url {
        self.value_url("write-together")
    }

    /// `POST /api/v1/values/read-now` (#1670).
    pub(crate) fn read_together_url(&self) -> Url {
        self.value_url("read-now")
    }

    /// `/api/v1/db-commands` followed by `rest`, one path segment each (#1692).
    pub(crate) fn db_commands_url(&self, rest: &[&str]) -> Url {
        let mut url = append_path(&self.base, "db-commands");
        url.path_segments_mut()
            .expect("HTTP URLs always support path segment mutation")
            .extend(rest);
        url
    }

    /// `/api/v1/datasets` followed by `rest`, one path segment each (#1692).
    pub(crate) fn datasets_url(&self, rest: &[&str]) -> Url {
        let mut url = append_path(&self.base, "datasets");
        url.path_segments_mut()
            .expect("HTTP URLs always support path segment mutation")
            .extend(rest);
        url
    }

    /// `GET /api/v1/values/{external_name}/read-now` (#1670).
    pub(crate) fn read_now_url(&self, external_name: &str) -> Url {
        let mut url = self.value_url(external_name);
        url.path_segments_mut()
            .expect("HTTP URLs always support path segment mutation")
            .push("read-now");
        url
    }
}

fn append_path(base: &Url, leaf: &str) -> Url {
    let mut url = base.clone();
    let mut segments = url
        .path_segments_mut()
        .expect("HTTP URLs always support path segment mutation");
    segments.pop_if_empty().push("api").push("v1").push(leaf);
    drop(segments);
    url
}

/// The fixed REST routes derived from an [`Endpoint`].
pub struct RestUrls {
    tags: Url,
    values: Url,
}

impl RestUrls {
    pub fn tags(&self) -> &Url {
        &self.tags
    }

    pub fn values(&self) -> &Url {
        &self.values
    }
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("scheme", &self.scheme())
            .field("host", &self.host())
            .field("port", &self.port())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_base_prefix_and_builds_safe_routes() {
        let endpoint = Endpoint::new("http://example.test/base///").unwrap();
        assert_eq!(
            endpoint.tags_url().as_str(),
            "http://example.test/base/api/v1/tags"
        );
        assert_eq!(endpoint.values_url().path(), "/base/api/v1/values");
        let debug = format!("{endpoint:?}");
        assert!(!debug.contains("base"));
        assert!(debug.contains("example.test"));
    }

    #[test]
    fn preserves_percent_encoded_prefix_when_building_routes() {
        let endpoint = Endpoint::new("http://example.test/space%20name").unwrap();
        assert_eq!(
            endpoint.tags_url().as_str(),
            "http://example.test/space%20name/api/v1/tags"
        );
    }

    #[test]
    fn rejects_non_http_and_ambiguous_url_parts() {
        for input in [
            "ws://example.test",
            "http://name@example.test",
            "http://name:part@example.test",
            "http://example.test?query=1",
            "http://example.test#fragment",
            "http:///missing-host",
            "http://example.test:0",
        ] {
            let error = match Endpoint::new(input) {
                Ok(_) => panic!("invalid endpoint was accepted"),
                Err(error) => error,
            };
            assert_eq!(error.kind(), ErrorKind::InvalidEndpoint);
        }
    }

    #[test]
    fn builds_prefixed_websocket_route_without_query_or_fragment() {
        let endpoint = Endpoint::new("http://example.test/private-prefix///").unwrap();
        let url = endpoint.stream_url().unwrap();
        assert_eq!(
            url.as_str(),
            "ws://example.test/private-prefix/api/v1/stream"
        );
        assert!(url.query().is_none());
        assert!(url.fragment().is_none());
    }

    #[test]
    fn https_routes_use_the_same_origin_and_wss() {
        let endpoint = Endpoint::new("https://127.0.0.1:9443").unwrap();
        assert_eq!(endpoint.scheme(), "https");
        assert_eq!(endpoint.tags_url().scheme(), "https");
        assert_eq!(endpoint.stream_url().unwrap().scheme(), "wss");
    }

    #[test]
    fn builds_prefixed_write_route_as_one_extra_segment() {
        let endpoint = Endpoint::new("http://example.test/private-prefix///").unwrap();
        let url = endpoint.value_url("line1.fast.temp01");
        assert_eq!(
            url.as_str(),
            "http://example.test/private-prefix/api/v1/values/line1.fast.temp01"
        );
    }

    #[test]
    fn write_route_percent_encodes_a_name_instead_of_adding_a_path_level() {
        let endpoint = Endpoint::new("http://example.test").unwrap();
        let url = endpoint.value_url("line1/evil");
        assert_eq!(
            url.as_str(),
            "http://example.test/api/v1/values/line1%2Fevil"
        );
        assert_eq!(url.path_segments().unwrap().count(), 4);
    }
}
