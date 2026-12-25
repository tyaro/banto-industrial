//! Write several tags with one PLC request, or nothing
//! (`POST /api/v1/values/write-together`, #1668;
//! docs/hub/write-together-design.md).
//!
//! Like a single write this is one request with no automatic retry. A 200
//! says how the whole set ended, so its body is checked strictly: anything that
//! does not fit the request or contradicts itself is
//! [`ErrorKind::WriteUncertain`](crate::ErrorKind::WriteUncertain), because
//! what was written is then unknown. The Hub's `detail` text is not kept (only
//! the codes); the end code of a `plc_error` is in the Hub's audit.

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::secret::SecretApiKey;
use crate::write::{
    hub_code, log_write_send_failure, read_limited_body, validate_write_name, write_failure,
    RequestedValue, WriteOptions, MAX_ERROR_BODY_BYTES,
};
use crate::write_sequence::uncertain;

/// Upper bound of a 200 body; comfortably holds the Hub's 64 entries, their
/// `detail` texts included.
const MAX_TOGETHER_BODY_BYTES: usize = 1024 * 1024;
/// Codes the Hub gives only after the send; a `rejected` carrying one
/// contradicts itself.
const SENT_CODES: [&str; 3] = ["plc_error", "verification_failed", "write_uncertain"];

/// How a write-together ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TogetherOutcome {
    /// Everything was written.
    Completed,
    /// No write request was sent.
    Rejected,
    /// The write request was sent but success cannot be claimed: the values
    /// may have been written, in part too.
    Uncertain,
}

/// One requested write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TogetherEntry {
    tag: String,
    code: Option<String>,
    audit_id: Option<i64>,
}

impl TogetherEntry {
    /// The `external_name` as requested.
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// The Hub's machine code (`[a-z0-9_]{1,64}`) when a reason is on this
    /// item.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The Hub's audit row id; absent when the set was refused before rows
    /// were made. Always present for `Completed` and `Uncertain`.
    pub fn audit_id(&self) -> Option<i64> {
        self.audit_id
    }
}

/// The Hub's answer to a write-together. Receiving one does not mean that
/// anything was written: see [`Self::is_completed`].
#[must_use]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TogetherReport {
    outcome: TogetherOutcome,
    code: Option<String>,
    writes: Vec<TogetherEntry>,
}

impl TogetherReport {
    pub fn outcome(&self) -> TogetherOutcome {
        self.outcome
    }

    /// Whether everything was written.
    pub fn is_completed(&self) -> bool {
        self.outcome == TogetherOutcome::Completed
    }

    /// The Hub's machine code for the set as a whole, if any (`plc_error`,
    /// `verification_failed`, `write_uncertain`, `not_one_request`, ...). A
    /// reason that concerns single items is on those items.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// One entry per requested write, in the requested order.
    pub fn writes(&self) -> &[TogetherEntry] {
        &self.writes
    }
}

#[derive(Deserialize)]
struct WireReport {
    outcome: String,
    error: Option<String>,
    writes: Vec<WireEntry>,
}

#[derive(Deserialize)]
struct WireEntry {
    tag: String,
    error: Option<String>,
    audit_id: Option<i64>,
}

fn validate(writes: &[(&str, RequestedValue)]) -> Result<()> {
    let refused = || Error::new(ErrorKind::InvalidTagSelection);
    if writes.is_empty() {
        return Err(refused());
    }
    for (index, (tag, _)) in writes.iter().enumerate() {
        validate_write_name(tag)?;
        if writes[..index].iter().any(|(earlier, _)| earlier == tag) {
            return Err(refused());
        }
    }
    Ok(())
}

fn request_body(writes: &[(&str, RequestedValue)], options: &WriteOptions) -> Value {
    let writes = writes
        .iter()
        .map(|(tag, value)| json!({ "tag": tag, "v": value.to_json() }))
        .collect();
    let mut body = Map::new();
    body.insert("writes".into(), Value::Array(writes));
    if let Some(id) = options.correlation_id() {
        body.insert("correlation_id".into(), json!(id));
    }
    if let Some(who) = options.on_behalf_of() {
        body.insert("on_behalf_of".into(), json!(who));
    }
    Value::Object(body)
}

/// Send exactly one `POST /api/v1/values/write-together`.
pub(crate) async fn send_together(
    http: &Client,
    endpoint: &Endpoint,
    secret: &SecretApiKey,
    writes: &[(&str, RequestedValue)],
    options: &WriteOptions,
) -> Result<TogetherReport> {
    validate(writes)?;
    options.validate()?;
    let body = serde_json::to_vec(&request_body(writes, options)).map_err(|_| {
        tracing::warn!("banto-hub write request body failed to serialize");
        Error::new(ErrorKind::Transport)
    })?;
    let request = http
        .post(endpoint.write_together_url())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    let mut response = secret
        .apply_authorization(request)
        .send()
        .await
        .map_err(|error| log_write_send_failure(endpoint, &error))?;
    let status = response.status();
    // Any other 2xx is not the Hub's answer and says nothing about what was
    // written.
    if status == StatusCode::OK {
        read_limited_body(&mut response, MAX_TOGETHER_BODY_BYTES)
            .await
            .and_then(|body| parse_report(writes, &body))
            .ok_or_else(|| uncertain(endpoint, status))
    } else if status.is_success() {
        Err(uncertain(endpoint, status))
    } else {
        let body = read_limited_body(&mut response, MAX_ERROR_BODY_BYTES).await;
        Err(write_failure(
            endpoint,
            status,
            body.as_deref(),
            options.correlation_id(),
        ))
    }
}

/// `None` unless the body is a consistent answer to `requested`.
fn parse_report(requested: &[(&str, RequestedValue)], body: &[u8]) -> Option<TogetherReport> {
    let wire: WireReport = serde_json::from_slice(body).ok()?;
    let outcome = match wire.outcome.as_str() {
        "completed" => TogetherOutcome::Completed,
        "rejected" => TogetherOutcome::Rejected,
        "uncertain" => TogetherOutcome::Uncertain,
        _ => return None,
    };
    if wire.writes.len() != requested.len()
        || wire
            .writes
            .iter()
            .zip(requested)
            .any(|(entry, (tag, _))| entry.tag != *tag)
    {
        return None;
    }
    // Judged on what the Hub sent: an `error` that is not a usable code is
    // still an error.
    let any_entry_error = wire.writes.iter().any(|entry| entry.error.is_some());
    // The Hub makes every audit row before it sends.
    let all_audited = wire.writes.iter().all(|entry| entry.audit_id.is_some());
    let consistent = match outcome {
        TogetherOutcome::Completed => wire.error.is_none() && !any_entry_error && all_audited,
        TogetherOutcome::Uncertain => wire.error.is_some() && all_audited,
        TogetherOutcome::Rejected => {
            (wire.error.is_some() || any_entry_error)
                && !std::iter::once(&wire.error)
                    .chain(wire.writes.iter().map(|entry| &entry.error))
                    .flatten()
                    .any(|code| SENT_CODES.contains(&code.as_str()))
        }
    };
    if !consistent {
        return None;
    }
    Some(TogetherReport {
        outcome,
        code: wire.error.as_deref().and_then(hub_code),
        writes: wire
            .writes
            .into_iter()
            .map(|entry| TogetherEntry {
                tag: entry.tag,
                code: entry.error.as_deref().and_then(hub_code),
                audit_id: entry.audit_id,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::types::CatalogTag;
    use crate::{HubStatus, RestClient};

    fn client(address: &str) -> RestClient {
        RestClient::with_request_timeout(
            Endpoint::new(address).unwrap(),
            SecretApiKey::new("test-opaque".into()).unwrap(),
            Duration::from_millis(500),
        )
        .unwrap()
    }

    /// Answer one request. `length` is the declared body length; `None` sends
    /// nothing and holds the connection. The task returns the request and
    /// whether a second connection followed.
    async fn server(
        status: u16,
        body: String,
        length: Option<usize>,
    ) -> (String, JoinHandle<(String, bool)>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let count = stream.read(&mut buffer).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&request);
                let Some((head, sent)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let expected = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
                    .unwrap_or(0);
                if sent.len() >= expected {
                    break;
                }
            }
            if let Some(length) = length {
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                );
                // The client may hang up early (oversized body).
                let _ = stream.write_all(response.as_bytes()).await;
                drop(stream);
            } else {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let extra = tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_ok();
            (String::from_utf8(request).unwrap(), extra)
        });
        (address, task)
    }

    fn writes() -> [(&'static str, RequestedValue); 2] {
        [
            ("c.g.mv", RequestedValue::Num(42.5)),
            ("c.g.trk", RequestedValue::Bool(true)),
        ]
    }

    async fn answer(status: u16, body: &str) -> Result<TogetherReport> {
        let (address, task) = server(status, body.to_owned(), Some(body.len())).await;
        let result = client(&address)
            .write_together(&writes(), WriteOptions::default())
            .await;
        assert!(!task.await.unwrap().1, "exactly one request");
        result
    }

    /// A 200 body for [`writes`], every entry with an audit row.
    fn report(outcome: &str, error: Option<&str>) -> Value {
        let mut body = json!({
            "outcome": outcome,
            "writes": [
                { "tag": "c.g.mv", "audit_id": 7 },
                { "tag": "c.g.trk", "audit_id": 8 },
            ],
        });
        if let Some(error) = error {
            body["error"] = json!(error);
        }
        body
    }

    #[tokio::test]
    async fn the_request_keeps_the_order_and_omits_what_was_not_set() {
        let ok = report("completed", None).to_string();
        let sent = json!([{ "tag": "c.g.mv", "v": 42.5 }, { "tag": "c.g.trk", "v": true }]);
        let full = (
            WriteOptions::default()
                .with_correlation_id("job-1")
                .with_on_behalf_of("op"),
            json!({ "writes": sent, "correlation_id": "job-1", "on_behalf_of": "op" }),
        );
        let bare = (WriteOptions::default(), json!({ "writes": sent }));
        for (options, expected) in [full, bare] {
            let (address, task) = server(200, ok.clone(), Some(ok.len())).await;
            let report = client(&address)
                .write_together(&writes(), options)
                .await
                .unwrap();
            assert!(report.is_completed());
            let (request, extra) = task.await.unwrap();
            assert!(!extra);
            assert!(request.starts_with("POST /api/v1/values/write-together HTTP/1.1"));
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            assert_eq!(serde_json::from_str::<Value>(body).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn every_outcome_is_read() {
        use TogetherOutcome as O;
        let done = answer(200, &report("completed", None).to_string())
            .await
            .unwrap();
        assert_eq!((done.outcome(), done.code()), (O::Completed, None));
        let read: Vec<_> = done
            .writes()
            .iter()
            .map(|w| (w.tag(), w.code(), w.audit_id()))
            .collect();
        assert_eq!(
            read,
            [("c.g.mv", None, Some(7)), ("c.g.trk", None, Some(8))]
        );

        for code in ["plc_error", "verification_failed", "write_uncertain"] {
            let mut body = report("uncertain", Some(code));
            body["detail"] = json!("free text");
            let report = answer(200, &body.to_string()).await.unwrap();
            assert_eq!(
                (report.outcome(), report.code()),
                (O::Uncertain, Some(code))
            );
            assert!(!report.is_completed());
        }

        // Refused as a whole, before any audit row.
        let body = r#"{"outcome":"rejected","error":"not_one_request","extra":1,
            "writes":[{"tag":"c.g.mv"},{"tag":"c.g.trk"}]}"#;
        let report = answer(200, body).await.unwrap();
        assert_eq!(
            (report.outcome(), report.code()),
            (O::Rejected, Some("not_one_request"))
        );
        assert_eq!(report.writes()[0].audit_id(), None);

        // Refused per item; an `error` that is not a code still counts.
        for (error, code) in [("not_writable", Some("not_writable")), ("Free text", None)] {
            let body = json!({ "outcome": "rejected", "writes": [
                { "tag": "c.g.mv", "error": error, "detail": "free" },
                { "tag": "c.g.trk" },
            ]});
            let report = answer(200, &body.to_string()).await.unwrap();
            assert_eq!((report.outcome(), report.code()), (O::Rejected, None));
            assert_eq!(report.writes()[0].code(), code);
        }
        let body = self::report("rejected", Some("some_new_reason")).to_string();
        let report = answer(200, &body).await.unwrap();
        assert_eq!(
            (report.outcome(), report.code()),
            (O::Rejected, Some("some_new_reason"))
        );
        let body = self::report("uncertain", Some("Free text")).to_string();
        let report = answer(200, &body).await.unwrap();
        assert_eq!((report.outcome(), report.code()), (O::Uncertain, None));
    }

    #[tokio::test]
    async fn a_200_that_does_not_add_up_is_write_uncertain() {
        let good = report("completed", None).to_string();
        let mut bodies = vec![
            report("completed", Some("plc_error")).to_string(),
            report("completed", Some("Free text")).to_string(),
            report("uncertain", None).to_string(),
            report("rejected", None).to_string(),
            report("done", None).to_string(),
            report("stopped", None).to_string(),
            good.replace("c.g.trk", "c.g.other"),
            // The same tags in another order.
            good.replace("c.g.mv", "tmp")
                .replace("c.g.trk", "c.g.mv")
                .replace("tmp", "c.g.trk"),
            r#"{"outcome":"completed","writes":[{"tag":"c.g.mv","audit_id":7}]}"#.into(),
            r#"{"outcome":"completed"}"#.into(),
            // A single write's receipt.
            r#"{"audit_id":7}"#.into(),
            good[..good.len() - 1].into(),
            "OK".into(),
            String::new(),
            format!("{good}{}", " ".repeat(MAX_TOGETHER_BODY_BYTES)),
        ];
        for (outcome, error) in [("completed", None), ("uncertain", Some("plc_error"))] {
            let mut body = report(outcome, error);
            body["writes"][1]
                .as_object_mut()
                .unwrap()
                .remove("audit_id");
            bodies.push(body.to_string());
        }
        let mut entry_error = report("completed", None);
        entry_error["writes"][0]["error"] = json!("write_failed");
        bodies.push(entry_error.to_string());
        // Codes of a sent request on a set that claims nothing was sent.
        for code in ["plc_error", "verification_failed", "write_uncertain"] {
            bodies.push(report("rejected", Some(code)).to_string());
            for overall in [None, Some("write_failed")] {
                let mut body = report("rejected", overall);
                body["writes"][1]["error"] = json!(code);
                bodies.push(body.to_string());
            }
        }
        for body in bodies {
            let head: String = body.chars().take(200).collect();
            let error = answer(200, &body).await.expect_err(&head);
            assert_eq!(error.kind(), ErrorKind::WriteUncertain, "{head}");
        }
    }

    #[tokio::test]
    async fn failures_are_classified_like_a_sequence_write() {
        use ErrorKind::*;
        let cases = [
            (201, "", WriteUncertain),
            (204, "", WriteUncertain),
            (403, r#"{"error":"missing_write_scope"}"#, WriteForbidden),
            (
                403,
                r#"{"error":"session_token_cannot_write"}"#,
                WriteForbidden,
            ),
            (422, r#"{"error":"invalid_write_together"}"#, WriteRejected),
            (422, r#"{"error":"duplicate_tag_in_batch"}"#, WriteRejected),
            // A Hub without the route: its single write route refuses the body.
            (422, "Failed to deserialize the JSON body", WriteRejected),
            (503, r#"{"error":"shutting_down"}"#, WriteUnavailable),
            (503, "", WriteUncertain),
            (500, r#"{"error":"internal"}"#, WriteUncertain),
        ];
        for (status, body, expected) in cases {
            let error = answer(status, body).await.unwrap_err();
            assert_eq!(error.kind(), expected, "{status} {body}");
        }
    }

    #[tokio::test]
    async fn a_cut_or_late_answer_is_uncertain_and_no_connection_is_transport() {
        for length in [Some(100), None] {
            let (address, task) = server(200, "{".into(), length).await;
            let error = client(&address)
                .write_together(&writes(), WriteOptions::default())
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::WriteUncertain, "{length:?}");
            assert!(!task.await.unwrap().1, "no retry");
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        // Without a time limit: Windows takes seconds to refuse a connection,
        // and a timeout is not told apart from one after sending.
        let secret = SecretApiKey::new("test-opaque".into()).unwrap();
        let error = RestClient::new(Endpoint::new(address).unwrap(), secret)
            .unwrap()
            .write_together(&writes(), WriteOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);
    }

    #[tokio::test]
    async fn unusable_sets_are_refused_before_connecting() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let client = client(&format!("http://{}", listener.local_addr().unwrap()));
        let value = || RequestedValue::Bool(true);
        let refused: [&[(&str, RequestedValue)]; 4] = [
            &[],
            &[("a", value()), ("a", value())],
            &[(" ", value())],
            &[("a", value()), ("a,b", value())],
        ];
        for writes in refused {
            let error = client
                .write_together(writes, WriteOptions::default())
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidTagSelection, "{writes:?}");
        }
        let options = WriteOptions::default().with_correlation_id("no spaces");
        let error = client.write_together(&writes(), options).await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidWriteOptions);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), listener.accept())
                .await
                .is_err()
        );
    }

    #[test]
    fn an_older_hub_has_neither_the_capability_nor_the_tag_flag() {
        let status = |capabilities: &str| -> HubStatus {
            serde_json::from_str(&format!(
                r#"{{"version":"x","capabilities":[{capabilities}]}}"#
            ))
            .unwrap()
        };
        assert!(status(r#""write_together_v1""#).supports_write_together());
        assert!(!status(r#""write_sequence_v1""#).supports_write_together());

        let mut tag = json!({
            "external_name": "c.g.mv", "tag_key": "k",
            "ids": [1, 1, 1],
            "connection": "c", "group": "g", "name": "mv", "address": "D0",
            "data_type": "u16", "unit": null, "decimals": 0, "period_ms": 100,
            "enabled": true, "writable": true, "tag_kind": "plc", "expression": null,
            "retain": false, "simulation": false, "configured_simulation": false,
            "effective_simulation": false, "value_source": "real",
        });
        let old: CatalogTag = serde_json::from_value(tag.clone()).unwrap();
        assert!(!old.write_together);
        tag["write_together"] = json!(true);
        let new: CatalogTag = serde_json::from_value(tag).unwrap();
        assert!(new.write_together);
    }
}
