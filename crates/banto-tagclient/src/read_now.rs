//! On-demand read of one tag (`GET /api/v1/values/{tag}/read-now`, #1670):
//! the Hub reads the device now instead of answering from its collection
//! cache (docs/crates/banto-tagclient-design.md §4.6).
//!
//! Like the write path, this is one request with no automatic retry, and it
//! never goes through `worker.rs`'s reconnect machinery. Several tags in one
//! request are [`crate::read_together`]; word-block range reads are not offered.
//!
//! ## Ordering after a write
//!
//! A read-now issued **after** [`RestClient::write_tag`] returned `Ok`
//! returns a value read from the PLC later than that write, when the written
//! tag and the read tag are on the same connection of the same Hub. This
//! holds because the Hub's broker runs one task per PLC connection that takes
//! jobs in arrival order, one at a time, waiting for each response; read-now
//! does not use the collection cache; and an OPC UA connection in subscribe
//! mode still answers it with a direct Read (`maxAge` 0).
//!
//! Nothing beyond that is promised:
//!
//! 1. The value read need not equal the value written (the PLC program or
//!    another writer may have changed it in between).
//! 2. The PLC program need not have reacted to the write yet: a status bit
//!    read right after a command bit is still old until the next scan. Waiting
//!    and reading again is the caller's job.
//! 3. Nothing is promised after [`ErrorKind::WriteUncertain`]: a delayed
//!    write may take effect after the read-now.
//! 4. Nothing is promised for a read-now sent concurrently with a write, or
//!    for a write made over another connection or another Hub.
//! 5. Nothing is promised when the Hub's settings changed in between: a name
//!    then may mean another connection or address, so the read-now may look
//!    at another place than the write did.
//!
//! [`ReadNowValue::t`] is when the Hub finished the read and built the
//! response (Hub clock, epoch milliseconds), not when the PLC sampled the
//! value; it does not mean the same as the `t` of a subscribed value. Each
//! call reads one tag, so two read-nows are not one instant.
//!
//! [`RestClient::write_tag`]: crate::RestClient::write_tag

use reqwest::{Response, StatusCode};
use serde_json::Value;

use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::write::{read_limited_body, MAX_ERROR_BODY_BYTES};

/// Upper bound of a 200 body (string tags are carried here).
pub(crate) const MAX_READ_BODY_BYTES: usize = 1024 * 1024;

/// A value the Hub read from the device for one read-now call.
///
/// [`Self::t`] is the Hub's clock when it finished the read and built the
/// response, not the PLC's sampling time. See the module doc for what the
/// value does and does not guarantee after a write.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ReadNowValue {
    value: ReadValue,
    t: i64,
}

impl ReadNowValue {
    /// The value that was read (numbers are already scaled by the Hub).
    pub fn value(&self) -> &ReadValue {
        &self.value
    }

    /// Hub clock, epoch milliseconds, when the Hub built the response.
    pub fn t(&self) -> i64 {
        self.t
    }
}

/// The type of a read-now value.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ReadValue {
    Num(f64),
    Bool(bool),
    Text(String),
}

/// Turn the response to a read-now of `external_name` into a value or a
/// stable error. Neither the body nor the value is ever logged.
pub(crate) async fn handle_response(
    endpoint: &Endpoint,
    external_name: &str,
    response: Response,
) -> Result<ReadNowValue> {
    let body = read_body(endpoint, response, classify_failure).await?;
    parse_value(external_name, &body)
        .ok_or_else(|| failed(endpoint, StatusCode::OK, ErrorKind::ProtocolError))
}

/// The body of a 200, or the failure as `classify` names it. Shared with
/// [`crate::read_together`].
pub(crate) async fn read_body(
    endpoint: &Endpoint,
    mut response: Response,
    classify: fn(StatusCode, Option<&str>) -> ErrorKind,
) -> Result<Vec<u8>> {
    let status = response.status();
    if status != StatusCode::OK {
        let code = if status.is_client_error() || status.is_server_error() {
            read_limited_body(&mut response, MAX_ERROR_BODY_BYTES)
                .await
                .and_then(|body| failure_code(status, &body))
        } else {
            None
        };
        let kind = classify(status, code.as_deref());
        return Err(failed(endpoint, status, kind));
    }
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > MAX_READ_BODY_BYTES {
                    return Err(failed(endpoint, status, ErrorKind::ProtocolError));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            // Cut off or timed out in the middle of the body.
            Err(_) => return Err(failed(endpoint, status, ErrorKind::Transport)),
        }
    }
}

pub(crate) fn failed(endpoint: &Endpoint, status: StatusCode, kind: ErrorKind) -> Error {
    tracing::warn!(
        host = ?endpoint.host(),
        port = ?endpoint.port(),
        status = u64::from(status.as_u16()),
        error_kind = kind.as_str(),
        "banto-hub read-now request failed"
    );
    Error::new(kind)
}

/// The Hub's machine code of a failure body: `error`, or for a 404 also
/// `kind` (the Hub answers an unknown tag with the common `BantoError` shape,
/// `{"kind":"not_found",...}`).
fn failure_code(status: StatusCode, body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let mut code = value.get("error").and_then(Value::as_str);
    if status == StatusCode::NOT_FOUND {
        code = code.or_else(|| value.get("kind").and_then(Value::as_str));
    }
    code.map(str::to_owned)
}

pub(crate) fn classify_failure(status: StatusCode, code: Option<&str>) -> ErrorKind {
    match (status.as_u16(), code) {
        (401, _) => ErrorKind::Unauthorized,
        (403, Some("key_tripped")) => ErrorKind::KeyTripped,
        (403, _) => ErrorKind::ReadForbidden,
        // Without the Hub's code, a 404 is a missing route (an older Hub) or
        // a proxy, not a missing tag.
        (404, Some("not_found")) => ErrorKind::ReadNotFound,
        (422, Some("not_plc_backed" | "invalid_address" | "invalid_word_range"))
        | (501, Some("read_unsupported_protocol")) => ErrorKind::ReadNotSupported,
        (422 | 501, _) => ErrorKind::ProtocolError,
        (503, Some("no_session")) => ErrorKind::ReadUnavailable,
        (502, Some("read_failed")) => ErrorKind::ReadFailed,
        (429, _) => ErrorKind::Transport,
        _ if status.is_server_error() => ErrorKind::Transport,
        _ if status.is_redirection() => ErrorKind::InvalidEndpoint,
        _ => ErrorKind::ProtocolError,
    }
}

/// A number, boolean, or string as the Hub sends values; `None` otherwise.
pub(crate) fn read_value(value: &Value) -> Option<ReadValue> {
    Some(match value {
        Value::Number(number) => ReadValue::Num(number.as_f64()?),
        Value::Bool(flag) => ReadValue::Bool(*flag),
        Value::String(text) => ReadValue::Text(text.clone()),
        _ => return None,
    })
}

/// `None` when the 200 body is not the read-now shape for `external_name`.
fn parse_value(external_name: &str, body: &[u8]) -> Option<ReadNowValue> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    if parsed.get("tag")?.as_str()? != external_name || parsed.get("q")?.as_str()? != "good" {
        return None;
    }
    let value = read_value(parsed.get("v")?)?;
    let t = parsed.get("t")?.as_i64()?;
    Some(ReadNowValue { value, t })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;
    use crate::{RestClient, SecretApiKey};

    /// Answer exactly one request; returns the base URL and the request.
    pub(crate) fn server(
        status: u16,
        body: String,
        content_length: usize,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !is_whole(&request) {
                let count = stream.read(&mut buffer).unwrap();
                assert!(count > 0, "the request was cut off");
                request.extend_from_slice(&buffer[..count]);
            }
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n{body}",
            );
            // The client may hang up early (oversized body).
            let _ = stream.write_all(response.as_bytes());
            String::from_utf8(request).unwrap()
        });
        (address, handle)
    }

    /// The head, and as much body as its `content-length` says.
    fn is_whole(request: &[u8]) -> bool {
        let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            return false;
        };
        let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |value| value.trim().parse().unwrap());
        request.len() >= end + 4 + length
    }

    pub(crate) fn client(address: &str) -> RestClient {
        RestClient::new(
            Endpoint::new(format!("{address}/prefix")).unwrap(),
            SecretApiKey::new("test-opaque".to_owned()).unwrap(),
        )
        .unwrap()
    }

    async fn read(status: u16, body: &str, name: &str) -> Result<ReadNowValue> {
        let (address, handle) = server(status, body.to_owned(), body.len());
        let result = client(&address).read_tag_now(name).await;
        handle.join().unwrap();
        result
    }

    #[tokio::test]
    async fn number_bool_and_text_values_are_returned() {
        for (v, expected) in [
            ("12.5", ReadValue::Num(12.5)),
            ("true", ReadValue::Bool(true)),
            (r#""テスト""#, ReadValue::Text("テスト".into())),
        ] {
            let body = format!(r#"{{"tag":"a.b.c","v":{v},"q":"good","t":7,"extra":1}}"#);
            let read = read(200, &body, "a.b.c").await.unwrap();
            assert_eq!(read.value(), &expected);
            assert_eq!(read.t(), 7);
        }
    }

    #[tokio::test]
    async fn the_name_is_one_encoded_path_segment() {
        let body = r#"{"tag":"room A/line.t","v":1,"q":"good","t":2}"#;
        let (address, handle) = server(200, body.to_owned(), body.len());
        client(&address)
            .read_tag_now("room A/line.t")
            .await
            .unwrap();
        assert!(handle
            .join()
            .unwrap()
            .starts_with("GET /prefix/api/v1/values/room%20A%2Fline.t/read-now HTTP/1.1"));
    }

    #[tokio::test]
    async fn failures_are_classified_by_status_and_code() {
        use ErrorKind::*;
        let cases = [
            (401, r#"{"kind":"unauthorized"}"#, Unauthorized),
            (401, "", Unauthorized),
            (403, r#"{"error":"key_tripped"}"#, KeyTripped),
            (403, r#"{"error":"forbidden"}"#, ReadForbidden),
            (403, "", ReadForbidden),
            (
                404,
                r#"{"kind":"not_found","resource":"tags","id":"a"}"#,
                ReadNotFound,
            ),
            (404, r#"{"error":"not_found"}"#, ReadNotFound),
            (404, "", ProtocolError),
            (404, "<html></html>", ProtocolError),
            (422, r#"{"error":"not_plc_backed"}"#, ReadNotSupported),
            (422, r#"{"error":"invalid_address"}"#, ReadNotSupported),
            (422, r#"{"error":"invalid_word_range"}"#, ReadNotSupported),
            (422, r#"{"error":"other"}"#, ProtocolError),
            (422, "", ProtocolError),
            (
                501,
                r#"{"error":"read_unsupported_protocol"}"#,
                ReadNotSupported,
            ),
            (501, "", ProtocolError),
            (503, r#"{"error":"no_session"}"#, ReadUnavailable),
            (503, r#"{"error":"word_block_busy"}"#, Transport),
            (503, "", Transport),
            (502, r#"{"error":"read_failed","detail":"x"}"#, ReadFailed),
            (502, "", Transport),
            (429, "", Transport),
            (504, "", Transport),
            (500, r#"{"error":"internal"}"#, Transport),
            (599, "", Transport),
            (302, "", InvalidEndpoint),
            (400, "", ProtocolError),
            (409, r#"{"error":"word_block_changed"}"#, ProtocolError),
            (204, "", ProtocolError),
        ];
        for (status, body, expected) in cases {
            let error = read(status, body, "a").await.unwrap_err();
            assert_eq!(error.kind(), expected, "{status} {body}");
            assert!(error.write_detail().is_none());
        }
    }

    #[tokio::test]
    async fn a_200_of_another_shape_is_a_protocol_error() {
        for body in [
            "not json",
            r#"{"tag":"other","v":1,"q":"good","t":1}"#,
            r#"{"v":1,"q":"good","t":1}"#,
            r#"{"tag":"a","v":null,"q":"good","t":1}"#,
            r#"{"tag":"a","v":[1],"q":"good","t":1}"#,
            r#"{"tag":"a","v":1,"q":"bad","t":1}"#,
            r#"{"tag":"a","v":1,"t":1}"#,
            r#"{"tag":"a","v":1,"q":"good"}"#,
            r#"{"tag":"a","words":[1,2]}"#,
        ] {
            let error = read(200, body, "a").await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ProtocolError, "{body}");
        }
    }

    #[tokio::test]
    async fn an_oversized_body_is_refused_and_a_cut_one_is_transport() {
        let body = format!(
            r#"{{"tag":"a","v":"{}","q":"good","t":1}}"#,
            "x".repeat(MAX_READ_BODY_BYTES)
        );
        let error = read(200, &body, "a").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ProtocolError);

        let (address, handle) = server(200, r#"{"tag":"a""#.to_owned(), 100);
        let error = client(&address).read_tag_now("a").await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn unusable_names_are_refused_before_sending() {
        // Nothing listens here: a send would be `Transport`.
        let client = client("http://127.0.0.1:1");
        for name in ["", "  ", "a,b"] {
            let error = client.read_tag_now(name).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidTagSelection, "{name:?}");
        }
    }
}
