//! On-demand read of several tags with one request to the PLC
//! (`POST /api/v1/values/read-now`, #1670,
//! docs/crates/banto-tagclient-design.md §4.8).
//!
//! Like [`crate::read_now`], one call is one request with no automatic retry.
//! Check [`HubStatus::supports_read_together`] first.
//!
//! Values are returned only when the Hub read **every** tag with one request
//! to the PLC and one response. They are not promised to be from one PLC scan.
//! A single unreadable tag fails the whole call, and the error does not say
//! which tag it was.
//!
//! [`ReadTogetherValues::t`] is when the Hub built the response (Hub clock,
//! epoch milliseconds), not when the PLC sampled the values. The ordering
//! contract after a write is the one in the [`crate::read_now`] module doc.
//!
//! [`HubStatus::supports_read_together`]: crate::HubStatus::supports_read_together

use std::collections::HashSet;

use reqwest::{Response, StatusCode};
use serde_json::{json, Value};

use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::read_now::{classify_failure, failed, read_body, read_value, ReadValue};
use crate::write::validate_write_name;

/// The values the Hub read with one request to the PLC.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ReadTogetherValues {
    values: Vec<ReadValue>,
    t: i64,
}

impl ReadTogetherValues {
    /// Every requested value, in the order of the request (numbers are already
    /// scaled by the Hub).
    pub fn values(&self) -> &[ReadValue] {
        &self.values
    }

    /// Hub clock, epoch milliseconds, when the Hub built the response.
    pub fn t(&self) -> i64 {
        self.t
    }
}

/// The request body, or `InvalidTagSelection` for a selection that is not sent.
pub(crate) fn request_body(external_names: &[&str]) -> Result<String> {
    let mut seen = HashSet::new();
    for name in external_names {
        validate_write_name(name)?;
        if !seen.insert(*name) {
            return Err(Error::new(ErrorKind::InvalidTagSelection));
        }
    }
    if external_names.is_empty() {
        return Err(Error::new(ErrorKind::InvalidTagSelection));
    }
    Ok(json!({ "tags": external_names }).to_string())
}

/// Turn the response into all the values or a stable error. Neither the body
/// nor a value or tag name is ever logged.
pub(crate) async fn handle_response(
    endpoint: &Endpoint,
    external_names: &[&str],
    response: Response,
) -> Result<ReadTogetherValues> {
    let body = read_body(endpoint, response, classify).await?;
    parse_values(external_names, &body)
        .ok_or_else(|| failed(endpoint, StatusCode::OK, ErrorKind::ProtocolError))
}

/// The single-tag classification plus the codes only this route answers.
fn classify(status: StatusCode, code: Option<&str>) -> ErrorKind {
    match (status.as_u16(), code) {
        (422, Some("not_one_request" | "different_connections")) => ErrorKind::ReadNotOneRequest,
        (422, Some("invalid_read_tags")) => ErrorKind::InvalidTagSelection,
        (409, Some("read_target_changed")) => ErrorKind::ReadTargetChanged,
        (501, Some("read_together_unsupported")) => ErrorKind::ReadNotSupported,
        _ => classify_failure(status, code),
    }
}

/// `None` unless the 200 body holds exactly the requested tags, in order.
fn parse_values(external_names: &[&str], body: &[u8]) -> Option<ReadTogetherValues> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let t = parsed.get("t")?.as_i64()?;
    let items = parsed.get("values")?.as_array()?;
    if items.len() != external_names.len() {
        return None;
    }
    let values = items
        .iter()
        .zip(external_names)
        .map(|(item, name)| {
            (item.get("tag")?.as_str()? == *name).then_some(())?;
            read_value(item.get("v")?)
        })
        .collect::<Option<_>>()?;
    Some(ReadTogetherValues { values, t })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_now::tests::{client, server};
    use crate::read_now::MAX_READ_BODY_BYTES;

    const OK: &str = r#"{"t":7,"values":[{"tag":"a","v":1.5,"extra":1},{"tag":"b","v":true},{"tag":"c","v":"x"}],"extra":1}"#;

    async fn read(status: u16, body: &str) -> Result<ReadTogetherValues> {
        let (address, handle) = server(status, body.to_owned(), body.len());
        let result = client(&address).read_tags_now(&["a", "b", "c"]).await;
        handle.join().unwrap();
        result
    }

    #[tokio::test]
    async fn one_post_returns_every_value_in_order() {
        let (address, handle) = server(200, OK.to_owned(), OK.len());
        let read = client(&address)
            .read_tags_now(&["a", "b", "c"])
            .await
            .unwrap();
        assert_eq!(
            read.values(),
            [
                ReadValue::Num(1.5),
                ReadValue::Bool(true),
                ReadValue::Text("x".into())
            ]
        );
        assert_eq!(read.t(), 7);
        let request = handle.join().unwrap();
        assert!(request.starts_with("POST /prefix/api/v1/values/read-now HTTP/1.1"));
        assert!(request.ends_with("\r\n\r\n{\"tags\":[\"a\",\"b\",\"c\"]}"));
    }

    #[tokio::test]
    async fn a_200_of_another_shape_returns_no_value() {
        let a = r#"{"tag":"a","v":1}"#;
        let b = r#"{"tag":"b","v":2}"#;
        let c = r#"{"tag":"c","v":3}"#;
        let with = |items: &[&str]| format!(r#"{{"t":1,"values":[{}]}}"#, items.join(","));
        for body in [
            "not json".to_owned(),
            with(&[a, b]),
            with(&[a, b, c, c]),
            with(&[b, a, c]),
            with(&[a, b, r#"{"tag":"d","v":3}"#]),
            with(&[a, b, r#"{"v":3}"#]),
            with(&[a, b, r#"{"tag":"c"}"#]),
            with(&[a, b, r#"{"tag":"c","v":null}"#]),
            with(&[a, b, r#"{"tag":"c","v":[3]}"#]),
            format!(r#"{{"values":[{a},{b},{c}]}}"#),
            format!(r#"{{"t":"1","values":[{a},{b},{c}]}}"#),
            r#"{"t":1,"values":{}}"#.to_owned(),
        ] {
            let error = read(200, &body).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ProtocolError, "{body}");
        }
    }

    #[tokio::test]
    async fn failures_are_classified_by_status_and_code() {
        use ErrorKind::*;
        let cases = [
            (401, "", Unauthorized),
            (403, r#"{"error":"key_tripped"}"#, KeyTripped),
            (403, "", ReadForbidden),
            (404, r#"{"error":"not_found","tag":"a"}"#, ReadNotFound),
            (404, "", ProtocolError),
            (409, r#"{"error":"read_target_changed"}"#, ReadTargetChanged),
            (409, "", ProtocolError),
            (422, r#"{"error":"not_one_request"}"#, ReadNotOneRequest),
            (
                422,
                r#"{"error":"different_connections"}"#,
                ReadNotOneRequest,
            ),
            (422, r#"{"error":"invalid_read_tags"}"#, InvalidTagSelection),
            (422, r#"{"error":"not_plc_backed"}"#, ReadNotSupported),
            (422, r#"{"error":"invalid_address"}"#, ReadNotSupported),
            (422, "Failed to deserialize", ProtocolError),
            (
                501,
                r#"{"error":"read_together_unsupported"}"#,
                ReadNotSupported,
            ),
            (
                501,
                r#"{"error":"read_unsupported_protocol"}"#,
                ReadNotSupported,
            ),
            (502, r#"{"error":"read_failed"}"#, ReadFailed),
            (503, r#"{"error":"no_session"}"#, ReadUnavailable),
            (500, "", Transport),
            (302, "", InvalidEndpoint),
            (201, OK, ProtocolError),
        ];
        for (status, body, expected) in cases {
            let error = read(status, body).await.unwrap_err();
            assert_eq!(error.kind(), expected, "{status} {body}");
        }
    }

    #[tokio::test]
    async fn an_oversized_body_is_refused_and_a_cut_one_is_transport() {
        let body = " ".repeat(MAX_READ_BODY_BYTES) + OK;
        let error = read(200, &body).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ProtocolError);

        let (address, handle) = server(200, r#"{"t":1"#.to_owned(), 100);
        let error = client(&address).read_tags_now(&["a"]).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn unusable_selections_are_refused_before_sending() {
        // Nothing listens here: a send would be `Transport`.
        let client = client("http://127.0.0.1:1");
        let selections: [&[&str]; 5] = [&[], &[""], &["a", "  "], &["a,b"], &["a", "b", "a"]];
        for names in selections {
            let error = client.read_tags_now(names).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidTagSelection, "{names:?}");
        }
    }
}
