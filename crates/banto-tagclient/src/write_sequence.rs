//! Ordered sequence write (`POST /api/v1/values/sequence`, #1669;
//! docs/hub/write-sequence-design.md): the Hub writes the items one by one in
//! the requested order and stops at the first one that is not confirmed.
//!
//! Like a single write this is one request with no automatic retry. A 200
//! carries the result per item, so its body is checked strictly: anything that
//! does not fit the request or contradicts itself is
//! [`ErrorKind::WriteUncertain`], because what was written is then unknown.

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::read_now::{read_value, ReadValue};
use crate::secret::SecretApiKey;
use crate::write::{
    hub_code, log_write_send_failure, read_limited_body, validate_write_name, write_failure,
    RequestedValue, WriteOptions, MAX_ERROR_BODY_BYTES,
};

/// Upper bound of a 200 body; comfortably holds the Hub's 16 entries.
const MAX_SEQUENCE_BODY_BYTES: usize = 256 * 1024;

/// The writes of one sequence, in the order they are to be carried out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WriteSequence {
    writes: Vec<(String, RequestedValue)>,
    only_if: Option<(String, RequestedValue)>,
}

impl WriteSequence {
    /// An empty sequence; add at least one write with [`Self::then`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a write of `value` to the tag with this `external_name`.
    #[must_use]
    pub fn then(mut self, tag: impl Into<String>, value: RequestedValue) -> Self {
        self.writes.push((tag.into(), value));
        self
    }

    /// Write only if the Hub, reading `tag` from the PLC right before the
    /// first write, finds `value`. A second call replaces the condition.
    #[must_use]
    pub fn only_if(mut self, tag: impl Into<String>, value: RequestedValue) -> Self {
        self.only_if = Some((tag.into(), value));
        self
    }

    fn validate(&self) -> Result<()> {
        let refused = || Error::new(ErrorKind::InvalidTagSelection);
        if self.writes.is_empty() {
            return Err(refused());
        }
        for (index, (tag, _)) in self.writes.iter().enumerate() {
            validate_write_name(tag)?;
            if self.writes[..index]
                .iter()
                .any(|(earlier, _)| earlier == tag)
            {
                return Err(refused());
            }
        }
        if let Some((tag, _)) = &self.only_if {
            validate_write_name(tag)?;
        }
        Ok(())
    }

    fn body(&self, options: &WriteOptions) -> Value {
        let pair =
            |(tag, value): &(String, RequestedValue)| json!({ "tag": tag, "v": value.to_json() });
        let mut body = Map::new();
        body.insert("writes".into(), self.writes.iter().map(pair).collect());
        if let Some(condition) = &self.only_if {
            body.insert("only_if".into(), pair(condition));
        }
        if let Some(id) = options.correlation_id() {
            body.insert("correlation_id".into(), json!(id));
        }
        if let Some(who) = options.on_behalf_of() {
            body.insert("on_behalf_of".into(), json!(who));
        }
        Value::Object(body)
    }
}

/// How a sequence ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SequenceOutcome {
    /// Every item was written.
    Completed,
    /// The Hub stopped part way; see the state of each item.
    Stopped,
    /// The `only_if` value differed. Nothing was written.
    ConditionNotMet,
    /// The `only_if` tag could not be read. Nothing was written.
    ConditionUnreadable,
    /// The Hub refused the sequence. Nothing was written.
    Rejected,
}

/// What happened to one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SequenceState {
    /// Written.
    Ok,
    /// Certainly not written.
    Failed,
    /// It may have taken effect, or may still do so later: a read showing the
    /// old value does not prove it was not written. See
    /// [`RestClient::write_sequence`](crate::RestClient::write_sequence).
    Uncertain,
    /// Never sent.
    NotSent,
}

/// The result of one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceEntry {
    tag: String,
    state: SequenceState,
    code: Option<String>,
    audit_id: Option<i64>,
}

impl SequenceEntry {
    /// The `external_name` as requested.
    pub fn tag(&self) -> &str {
        &self.tag
    }

    pub fn state(&self) -> SequenceState {
        self.state
    }

    /// The Hub's machine code for this item (`[a-z0-9_]{1,64}`), if any.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The Hub's audit row id; absent when the item was refused before a row
    /// was made.
    pub fn audit_id(&self) -> Option<i64> {
        self.audit_id
    }
}

/// The Hub's answer to a sequence. Receiving one does not mean that anything
/// was written: see [`Self::is_completed`].
#[must_use]
#[derive(Clone, Debug, PartialEq)]
pub struct SequenceReport {
    outcome: SequenceOutcome,
    code: Option<String>,
    current: Option<ReadValue>,
    writes: Vec<SequenceEntry>,
}

impl SequenceReport {
    pub fn outcome(&self) -> SequenceOutcome {
        self.outcome
    }

    /// Whether every item was written.
    pub fn is_completed(&self) -> bool {
        self.outcome == SequenceOutcome::Completed
    }

    /// The Hub's machine code for the sequence as a whole, if any. A reason
    /// that concerns a single item is on that item.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// For [`SequenceOutcome::ConditionNotMet`], the value the `only_if` tag
    /// had, when the Hub returned it.
    pub fn current(&self) -> Option<&ReadValue> {
        self.current.as_ref()
    }

    /// One entry per requested write, in the requested order.
    pub fn writes(&self) -> &[SequenceEntry] {
        &self.writes
    }
}

#[derive(Deserialize)]
struct WireReport {
    outcome: String,
    error: Option<String>,
    current: Option<Value>,
    writes: Vec<WireEntry>,
}

#[derive(Deserialize)]
struct WireEntry {
    tag: String,
    state: String,
    error: Option<String>,
    audit_id: Option<i64>,
}

/// Send exactly one `POST /api/v1/values/sequence`.
pub(crate) async fn send_sequence(
    http: &Client,
    endpoint: &Endpoint,
    secret: &SecretApiKey,
    sequence: &WriteSequence,
    options: &WriteOptions,
) -> Result<SequenceReport> {
    sequence.validate()?;
    options.validate()?;
    let body = serde_json::to_vec(&sequence.body(options)).map_err(|_| {
        tracing::warn!("banto-hub write request body failed to serialize");
        Error::new(ErrorKind::Transport)
    })?;
    let request = http
        .post(endpoint.sequence_url())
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
        read_limited_body(&mut response, MAX_SEQUENCE_BODY_BYTES)
            .await
            .and_then(|body| parse_report(sequence, &body))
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

pub(crate) fn uncertain(endpoint: &Endpoint, status: StatusCode) -> Error {
    tracing::warn!(
        host = ?endpoint.host(),
        port = ?endpoint.port(),
        status = u64::from(status.as_u16()),
        "banto-hub multi-tag write response was not usable"
    );
    Error::new(ErrorKind::WriteUncertain)
}

/// `None` unless the body is a consistent answer to `sequence`.
fn parse_report(sequence: &WriteSequence, body: &[u8]) -> Option<SequenceReport> {
    let wire: WireReport = serde_json::from_slice(body).ok()?;
    let outcome = match wire.outcome.as_str() {
        "completed" => SequenceOutcome::Completed,
        "stopped" => SequenceOutcome::Stopped,
        "condition_not_met" => SequenceOutcome::ConditionNotMet,
        "condition_unreadable" => SequenceOutcome::ConditionUnreadable,
        "rejected" => SequenceOutcome::Rejected,
        _ => return None,
    };
    if wire.writes.len() != sequence.writes.len() {
        return None;
    }
    let mut writes = Vec::with_capacity(wire.writes.len());
    for (entry, (tag, _)) in wire.writes.into_iter().zip(&sequence.writes) {
        if entry.tag != *tag {
            return None;
        }
        let state = match entry.state.as_str() {
            "ok" => SequenceState::Ok,
            "failed" => SequenceState::Failed,
            "uncertain" => SequenceState::Uncertain,
            "not_sent" => SequenceState::NotSent,
            _ => return None,
        };
        writes.push(SequenceEntry {
            tag: entry.tag,
            state,
            code: entry.error.as_deref().and_then(hub_code),
            audit_id: entry.audit_id,
        });
    }
    if !consistent(outcome, &writes) {
        return None;
    }
    // A condition outcome needs a condition, and `current` goes only with one
    // that differed. It may be missing: the tag can be unpublished meanwhile.
    use SequenceOutcome::{ConditionNotMet, ConditionUnreadable};
    let current = match (outcome, &sequence.only_if, wire.current) {
        (ConditionNotMet | ConditionUnreadable, None, _) => return None,
        (ConditionNotMet, Some((_, wanted)), Some(found)) => Some(differing(wanted, &found)?),
        (_, _, Some(_)) => return None,
        _ => None,
    };
    Some(SequenceReport {
        outcome,
        code: wire.error.as_deref().and_then(hub_code),
        current,
        writes,
    })
}

/// `found` as a value, if it is of the condition's kind and not equal to it.
/// Only bits and unscaled integers can be conditions, so `f64` compares them
/// exactly.
fn differing(wanted: &RequestedValue, found: &Value) -> Option<ReadValue> {
    let found = read_value(found)?;
    let differs = match (wanted, &found) {
        (RequestedValue::Bool(wanted), ReadValue::Bool(found)) => wanted != found,
        (RequestedValue::Num(wanted), ReadValue::Num(found)) => wanted != found,
        _ => false,
    };
    differs.then_some(found)
}

/// Whether the item states can go with the outcome.
fn consistent(outcome: SequenceOutcome, writes: &[SequenceEntry]) -> bool {
    let all = |state| writes.iter().all(|entry| entry.state == state);
    match outcome {
        SequenceOutcome::Completed => all(SequenceState::Ok),
        SequenceOutcome::ConditionNotMet
        | SequenceOutcome::ConditionUnreadable
        | SequenceOutcome::Rejected => all(SequenceState::NotSent),
        // Written ones, at most one failed or uncertain, then unsent ones.
        SequenceOutcome::Stopped => {
            let mut rest = writes
                .iter()
                .map(|entry| entry.state)
                .skip_while(|state| *state == SequenceState::Ok)
                .peekable();
            rest.next_if(|state| matches!(state, SequenceState::Failed | SequenceState::Uncertain));
            rest.all(|state| state == SequenceState::NotSent)
                && !all(SequenceState::Ok)
                && !all(SequenceState::NotSent)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    use super::*;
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

    fn sequence() -> WriteSequence {
        WriteSequence::new()
            .then("c.g.a", RequestedValue::Num(3.0))
            .then("c.g.b", RequestedValue::Text("x".into()))
            .then("c.g.go", RequestedValue::Bool(true))
    }

    /// [`sequence`] on condition that `c.g.go` is `value`.
    fn conditional(value: RequestedValue) -> WriteSequence {
        sequence().only_if("c.g.go", value)
    }

    async fn answer(status: u16, body: &str) -> Result<SequenceReport> {
        answer_to(&sequence(), status, body).await
    }

    async fn answer_to(
        sequence: &WriteSequence,
        status: u16,
        body: &str,
    ) -> Result<SequenceReport> {
        let (address, task) = server(status, body.to_owned(), Some(body.len())).await;
        let result = client(&address)
            .write_sequence(sequence, WriteOptions::default())
            .await;
        assert!(!task.await.unwrap().1, "exactly one request");
        result
    }

    /// A 200 body for [`sequence`] with these states.
    fn report(outcome: &str, states: [&str; 3]) -> String {
        let writes: Vec<Value> = ["c.g.a", "c.g.b", "c.g.go"]
            .iter()
            .zip(states)
            .map(|(tag, state)| json!({ "tag": tag, "state": state }))
            .collect();
        json!({ "outcome": outcome, "writes": writes }).to_string()
    }

    #[tokio::test]
    async fn the_request_keeps_the_order_and_omits_what_was_not_set() {
        let ok = report("completed", ["ok"; 3]);
        let writes = json!([
            { "tag": "c.g.a", "v": 3.0 },
            { "tag": "c.g.b", "v": "x" },
            { "tag": "c.g.go", "v": true },
        ]);
        let full = (
            sequence().only_if("c.g.go", RequestedValue::Bool(false)),
            WriteOptions::default()
                .with_correlation_id("job-1")
                .with_on_behalf_of("op"),
            json!({
                "writes": writes,
                "only_if": { "tag": "c.g.go", "v": false },
                "correlation_id": "job-1",
                "on_behalf_of": "op",
            }),
        );
        let bare = (
            sequence(),
            WriteOptions::default(),
            json!({ "writes": writes }),
        );
        for (sequence, options, expected) in [full, bare] {
            let (address, task) = server(200, ok.clone(), Some(ok.len())).await;
            let report = client(&address)
                .write_sequence(&sequence, options)
                .await
                .unwrap();
            assert!(report.is_completed());
            let (request, extra) = task.await.unwrap();
            assert!(!extra);
            assert!(request.starts_with("POST /api/v1/values/sequence HTTP/1.1"));
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            assert_eq!(serde_json::from_str::<Value>(body).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn every_outcome_is_read() {
        use SequenceOutcome as O;
        use SequenceState as S;
        let cases = [
            ("completed", ["ok"; 3], O::Completed, [S::Ok; 3]),
            (
                "stopped",
                ["ok", "failed", "not_sent"],
                O::Stopped,
                [S::Ok, S::Failed, S::NotSent],
            ),
            (
                "stopped",
                ["uncertain", "not_sent", "not_sent"],
                O::Stopped,
                [S::Uncertain, S::NotSent, S::NotSent],
            ),
            (
                "stopped",
                ["ok", "ok", "uncertain"],
                O::Stopped,
                [S::Ok, S::Ok, S::Uncertain],
            ),
            (
                "stopped",
                ["ok", "not_sent", "not_sent"],
                O::Stopped,
                [S::Ok, S::NotSent, S::NotSent],
            ),
            ("rejected", ["not_sent"; 3], O::Rejected, [S::NotSent; 3]),
        ];
        for (outcome, states, expected, entries) in cases {
            let report = answer(200, &report(outcome, states)).await.unwrap();
            assert_eq!(report.outcome(), expected);
            assert_eq!(report.is_completed(), expected == O::Completed);
            let read: Vec<S> = report.writes().iter().map(SequenceEntry::state).collect();
            assert_eq!(read, entries, "{outcome}");
            assert_eq!(report.writes()[2].tag(), "c.g.go");
        }

        let condition = conditional(RequestedValue::Bool(false));
        for (outcome, expected) in [
            ("condition_not_met", O::ConditionNotMet),
            ("condition_unreadable", O::ConditionUnreadable),
        ] {
            // `current` absent, then null.
            let absent = report(outcome, ["not_sent"; 3]);
            let null = absent.replacen('{', r#"{"current":null,"#, 1);
            for body in [absent, null] {
                let report = answer_to(&condition, 200, &body).await.unwrap();
                assert_eq!(report.outcome(), expected, "{body}");
                assert_eq!(report.current(), None, "{body}");
            }
        }

        let number =
            report("condition_not_met", ["not_sent"; 3]).replacen('{', r#"{"current":2,"#, 1);
        let report = answer_to(&conditional(RequestedValue::Num(1.0)), 200, &number)
            .await
            .unwrap();
        assert_eq!(report.current(), Some(&ReadValue::Num(2.0)));

        let body = r#"{"outcome":"condition_not_met","error":"condition_not_met","detail":"free",
            "current":true,"extra":1,"writes":[
            {"tag":"c.g.a","state":"not_sent","error":"batch_aborted","audit_id":7},
            {"tag":"c.g.b","state":"not_sent","error":"Free text"},
            {"tag":"c.g.go","state":"not_sent"}]}"#;
        let report = answer_to(&condition, 200, body).await.unwrap();
        assert_eq!(report.code(), Some("condition_not_met"));
        assert_eq!(report.current(), Some(&ReadValue::Bool(true)));
        assert_eq!(report.writes()[0].code(), Some("batch_aborted"));
        assert_eq!(report.writes()[0].audit_id(), Some(7));
        assert_eq!(report.writes()[1].code(), None);
    }

    #[tokio::test]
    async fn a_200_that_does_not_add_up_is_write_uncertain() {
        let mut bodies: Vec<String> = [
            ("completed", ["ok", "ok", "not_sent"]),
            ("condition_not_met", ["ok", "not_sent", "not_sent"]),
            ("condition_unreadable", ["failed", "not_sent", "not_sent"]),
            ("rejected", ["ok"; 3]),
            ("stopped", ["ok"; 3]),
            ("stopped", ["not_sent"; 3]),
            ("stopped", ["failed", "failed", "not_sent"]),
            ("stopped", ["failed", "ok", "not_sent"]),
            ("stopped", ["ok", "not_sent", "ok"]),
            ("done", ["ok"; 3]),
            ("completed", ["ok", "ok", "written"]),
        ]
        .into_iter()
        .map(|(outcome, states)| report(outcome, states))
        .collect();
        let good = report("completed", ["ok"; 3]);
        bodies.extend([
            good.replace("c.g.b", "c.g.other"),
            // The same tags in another order.
            good.replace("c.g.a", "tmp")
                .replace("c.g.b", "c.g.a")
                .replace("tmp", "c.g.b"),
            r#"{"outcome":"completed","writes":[{"tag":"c.g.a","state":"ok"}]}"#.into(),
            r#"{"outcome":"completed"}"#.into(),
            good[..good.len() - 1].into(),
            String::new(),
            format!("{good}{}", " ".repeat(MAX_SEQUENCE_BODY_BYTES)),
        ]);
        let with_current = |outcome, states, current: &str| {
            let head = format!(r#"{{"current":{current},"#);
            report(outcome, states).replacen('{', &head, 1)
        };
        let bit = conditional(RequestedValue::Bool(false));
        let number = conditional(RequestedValue::Num(1.0));
        let mut cases: Vec<(WriteSequence, String)> =
            bodies.into_iter().map(|body| (bit.clone(), body)).collect();
        // A condition outcome for a request without one.
        for outcome in ["condition_not_met", "condition_unreadable"] {
            cases.push((sequence(), report(outcome, ["not_sent"; 3])));
        }
        // `current` with another outcome.
        for (outcome, state) in [
            ("completed", "ok"),
            ("condition_unreadable", "not_sent"),
            ("rejected", "not_sent"),
        ] {
            cases.push((bit.clone(), with_current(outcome, [state; 3], "true")));
        }
        // Of another kind than the condition, or equal to it.
        for (condition, current) in [
            (&bit, "false"),
            (&bit, "1"),
            (&bit, r#""true""#),
            (&bit, "{}"),
            (&number, "1"),
            (&number, "true"),
            (&number, r#""2""#),
        ] {
            let body = with_current("condition_not_met", ["not_sent"; 3], current);
            cases.push((condition.clone(), body));
        }
        for (sequence, body) in cases {
            let head: String = body.chars().take(200).collect();
            let error = answer_to(&sequence, 200, &body).await.expect_err(&head);
            assert_eq!(error.kind(), ErrorKind::WriteUncertain, "{head}");
        }
    }

    #[tokio::test]
    async fn failures_are_classified_like_a_single_write() {
        use ErrorKind::*;
        let cases = [
            (201, "", WriteUncertain),
            (204, "", WriteUncertain),
            (403, r#"{"error":"missing_write_scope"}"#, WriteForbidden),
            (422, r#"{"error":"invalid_sequence"}"#, WriteRejected),
            (422, "plain text", WriteRejected),
            (503, r#"{"error":"shutting_down"}"#, WriteUnavailable),
            (503, r#"{"error":"writes_disabled"}"#, WriteUnavailable),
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
                .write_sequence(&sequence(), WriteOptions::default())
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
            .write_sequence(&sequence(), WriteOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);
    }

    #[tokio::test]
    async fn unusable_sequences_are_refused_before_connecting() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let client = client(&format!("http://{}", listener.local_addr().unwrap()));
        let value = || RequestedValue::Bool(true);
        let refused = [
            WriteSequence::new(),
            WriteSequence::new().only_if("a", value()),
            sequence().then("c.g.a", value()),
            WriteSequence::new().then(" ", value()),
            WriteSequence::new().then("a,b", value()),
            sequence().only_if("", value()),
        ];
        for sequence in refused {
            let error = client
                .write_sequence(&sequence, WriteOptions::default())
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidTagSelection, "{sequence:?}");
        }
        let options = WriteOptions::default().with_correlation_id("no spaces");
        let error = client
            .write_sequence(&sequence(), options)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidWriteOptions);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), listener.accept())
                .await
                .is_err()
        );
    }

    #[test]
    fn the_capability_tells_whether_the_hub_has_the_route() {
        let status = |capabilities: &str| -> HubStatus {
            serde_json::from_str(&format!(
                r#"{{"version":"x","capabilities":[{capabilities}]}}"#
            ))
            .unwrap()
        };
        assert!(status(r#""write_sequence_v1""#).supports_write_sequence());
        assert!(!status(r#""write_contract_v1""#).supports_write_sequence());
    }
}
