use super::*;
use crate::pinned_tls::tests::TestCertificate;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;

/// Built at run time; not a real key.
pub(crate) fn test_key() -> String {
    format!("bdb_{}", "5e".repeat(32))
}

pub(crate) fn key() -> DbApiKey {
    DbApiKey::new(test_key()).unwrap()
}

/// The request of the design document's example (§7.1).
fn sample() -> DbCommandRequest {
    DbCommandRequest {
        contract_version: "v-c9".into(),
        correlation_id: "run-52".into(),
        record_name: "line1".into(),
        batch_id: DbBatchId::string("00042").unwrap(),
        triggered_at: "2026-12-19T01:00:00Z".into(),
        values: vec![("weight".into(), DbValue::Decimal("11.25".into()))],
    }
}

pub(crate) fn client(url: &str) -> DbClient {
    DbClient::new(Endpoint::new(url).unwrap(), key()).unwrap()
}

/// Shorter than the public API allows, for the tests only.
pub(crate) fn quick(mut client: DbClient, connect: u64, response: u64) -> DbClient {
    client.timeouts = DbTimeouts {
        connect: Duration::from_millis(connect),
        response: Duration::from_millis(response),
    };
    client
}

pub(crate) fn reply(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

const SUCCESS: &str = r#"{"contractVersion":"v-c9","correlationId":"run-52","outcome":"success"}"#;

fn not_sent(reason: DbNotSentReason) -> DbExecuteOutcome {
    DbExecuteOutcome::NotSent { reason }
}

fn unknown(reason: DbUnknownReason) -> DbExecuteOutcome {
    DbExecuteOutcome::Unknown { reason, code: None }
}

/// What the server does once a complete request arrived.
#[derive(Clone)]
pub(crate) enum Then {
    Reply(String),
    /// Send this, then close.
    ReplyAndClose(String),
    Silence,
}

/// Counts every connection and keeps every byte received.
#[derive(Clone, Default)]
pub(crate) struct Seen {
    connections: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl Seen {
    pub(crate) fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
    pub(crate) fn text(&self) -> String {
        String::from_utf8(self.bytes.lock().unwrap().clone()).unwrap()
    }
    pub(crate) fn requests(&self) -> usize {
        self.text().matches(" HTTP/1.1\r\n").count()
    }
    pub(crate) async fn wait_closed(&self) {
        timeout(Duration::from_secs(5), async {
            while self.closed.load(Ordering::SeqCst) == 0 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the client did not close the connection");
    }
}

fn complete(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let length = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length: ")
                .map(|n| n.parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    body.len() >= length
}

async fn answer<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, then: Then, seen: Seen) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut answered = false;
    while let Ok(count @ 1..) = stream.read(&mut chunk).await {
        request.extend_from_slice(&chunk[..count]);
        seen.bytes
            .lock()
            .unwrap()
            .extend_from_slice(&chunk[..count]);
        if !answered && complete(&request) {
            answered = true;
            match &then {
                Then::Reply(text) => stream.write_all(text.as_bytes()).await.unwrap(),
                Then::ReplyAndClose(text) => {
                    stream.write_all(text.as_bytes()).await.unwrap();
                    let _ = stream.shutdown().await;
                    break;
                }
                Then::Silence => {}
            }
        }
    }
    seen.closed.fetch_add(1, Ordering::SeqCst);
}

pub(crate) async fn serve(then: Then) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            log.connections.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(answer(stream, then.clone(), log.clone()));
        }
    });
    (url, seen)
}

async fn run(client: &DbClient) -> DbExecuteOutcome {
    client
        .execute("save_batch", &sample(), || ready(true))
        .await
}

// ---- the request ----

#[test]
fn body_matches_the_contract_example() {
    assert_eq!(
        encode(&sample()).unwrap(),
        concat!(
            r#"{"contractVersion":"v-c9","correlationId":"run-52","recordName":"line1","#,
            r#""batchId":"00042","triggeredAt":"2026-12-19T01:00:00Z","values":{"weight":"11.25"}}"#
        )
    );
}

#[test]
fn every_value_type_has_the_contract_form() {
    let json = |value: DbValue| serde_json::to_string(&WireValue(&value)).unwrap();
    for (value, expected) in [
        (DbValue::Null, "null"),
        (DbValue::Bool(true), "true"),
        (DbValue::Int16(i16::MIN), "-32768"),
        (DbValue::Int32(i32::MAX), "2147483647"),
        (DbValue::Int64(i64::MIN), r#""-9223372036854775808""#),
        (DbValue::Int64(0), r#""0""#),
        (DbValue::Decimal("-0.50".into()), r#""-0.50""#),
        (DbValue::Float32(0.1), "0.1"),
        (DbValue::Float64(0.1), "0.1"),
        (DbValue::String("a\"\u{3042}".into()), "\"a\\\"\u{3042}\""),
        (
            DbValue::Timestamp("2026-12-19T01:00:00.123456Z".into()),
            r#""2026-12-19T01:00:00.123456Z""#,
        ),
    ] {
        assert_eq!(json(value), expected);
    }
    for (id, expected) in [
        (DbBatchId::int16(7), "7"),
        (DbBatchId::int32(-7), "-7"),
        (DbBatchId::int64(7), r#""7""#),
        (DbBatchId::string("007").unwrap(), r#""007""#),
    ] {
        assert_eq!(json(id.0), expected);
    }
}

#[test]
fn float32_survives_the_hubs_f64_reading() {
    let mut bits = 1u32;
    let mut checked = 0;
    while bits < 0x7f80_0000 {
        for value in [f32::from_bits(bits), -f32::from_bits(bits)] {
            let text = serde_json::to_string(&WireValue(&DbValue::Float32(value))).unwrap();
            assert_eq!(text.parse::<f64>().unwrap() as f32, value, "{text}");
            assert!(
                text.bytes().filter(u8::is_ascii_digit).count() <= 20,
                "{text}"
            );
        }
        checked += 1;
        bits += 40_009;
    }
    assert!(checked > 50_000);
}

#[test]
fn refuses_malformed_requests() {
    type Edit = fn(&mut DbCommandRequest);
    let named = |name: &str| name.to_owned();
    let cases: Vec<(Edit, DbRequestError)> = vec![
        (
            |r| r.contract_version.clear(),
            DbRequestError::EmptyContractVersion,
        ),
        (
            |r| r.correlation_id.clear(),
            DbRequestError::InvalidCorrelationId,
        ),
        (
            |r| r.correlation_id = "a".repeat(129),
            DbRequestError::InvalidCorrelationId,
        ),
        (
            |r| r.correlation_id = "a.b".into(),
            DbRequestError::InvalidCorrelationId,
        ),
        (|r| r.record_name.clear(), DbRequestError::EmptyRecordName),
        (
            |r| r.triggered_at = "2026-12-19".into(),
            DbRequestError::InvalidTriggeredAt,
        ),
        (
            |r| r.values = (0..257).map(|i| (format!("v{i}"), DbValue::Null)).collect(),
            DbRequestError::TooManyValues,
        ),
        (
            |r| r.values[0].0 = "Weight".into(),
            DbRequestError::InvalidValueName {
                name: named("Weight"),
            },
        ),
        (
            |r| r.values.push(("weight".into(), DbValue::Null)),
            DbRequestError::DuplicateValueName {
                name: named("weight"),
            },
        ),
        (
            |r| r.values[0].1 = DbValue::Decimal("1e3".into()),
            DbRequestError::InvalidDecimal {
                name: named("weight"),
            },
        ),
        (
            |r| r.values[0].1 = DbValue::Timestamp("2026-12-19T01:00:00+09:00".into()),
            DbRequestError::InvalidTimestamp {
                name: named("weight"),
            },
        ),
        (
            |r| r.values[0].1 = DbValue::Float32(f32::NAN),
            DbRequestError::NonFiniteFloat {
                name: named("weight"),
            },
        ),
        (
            |r| r.values[0].1 = DbValue::Float64(f64::INFINITY),
            DbRequestError::NonFiniteFloat {
                name: named("weight"),
            },
        ),
        (
            |r| r.values[0].1 = DbValue::String("x".repeat(MAX_REQUEST_BYTES)),
            DbRequestError::RequestTooLarge,
        ),
    ];
    for (edit, expected) in cases {
        let mut request = sample();
        edit(&mut request);
        assert_eq!(encode(&request), Err(expected));
    }
    assert_eq!(DbBatchId::string(""), Err(DbRequestError::EmptyBatchId));
    let mut most = sample();
    most.correlation_id = "aZ9-_".repeat(25);
    most.values = (0..256).map(|i| (format!("v{i}"), DbValue::Null)).collect();
    assert!(encode(&most).is_ok());
    // Exactly the Hub's limit still goes.
    let mut full = sample();
    full.values[0].1 = DbValue::String(String::new());
    let rest = MAX_REQUEST_BYTES - encode(&full).unwrap().len();
    full.values[0].1 = DbValue::String("x".repeat(rest));
    assert_eq!(encode(&full).unwrap().len(), MAX_REQUEST_BYTES);
    full.values[0].1 = DbValue::String("x".repeat(rest + 1));
    assert_eq!(encode(&full), Err(DbRequestError::RequestTooLarge));
}

#[test]
fn names_decimals_and_timestamps_follow_the_hub() {
    for good in ["a", "save_batch", "a9", &"a".repeat(63)] {
        assert!(public_name(good), "{good}");
    }
    for bad in ["", "_a", "9a", "A", "a-b", "a b", "\u{e9}", &"a".repeat(64)] {
        assert!(!public_name(bad), "{bad}");
    }
    for good in ["0", "-0", "007.50", "-11.25", &"9".repeat(200)] {
        assert!(decimal(good), "{good}");
    }
    for bad in [
        "", "-", ".5", "5.", "+1", "1e3", "1,0", " 1", "1.2.3", "--1", "\u{ff11}",
    ] {
        assert!(!decimal(bad), "{bad}");
    }
    for good in [
        "2026-12-19T01:00:00Z",
        "0001-01-01T00:00:00Z",
        "9999-12-31T23:59:59.999999Z",
        "2024-02-29T00:00:00.1Z",
    ] {
        assert!(timestamp(good), "{good}");
    }
    for bad in [
        "",
        "Z",
        "2026-12-19T01:00:00",
        "2026-12-19 01:00:00Z",
        "2026-12-19t01:00:00Z",
        "2026-12-19T01:00:00z",
        "2026-12-19T01:00:00.Z",
        "2026-12-19T01:00:00.1234567Z",
        "2026-12-19T01:00:00+00:00",
        "0000-01-01T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-00-01T00:00:00Z",
        "2026-01-32T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01T00:60:00Z",
        "2026-01-01T00:00:60Z",
        "2026-01-01T00:00:0\u{ff10}Z",
    ] {
        assert!(!timestamp(bad), "{bad}");
    }
}

#[tokio::test]
async fn malformed_requests_neither_connect_nor_confirm() {
    let (url, seen) = serve(Then::Reply(reply("200 OK", SUCCESS))).await;
    let client = client(&url);
    let mut bad = sample();
    bad.values.push(("weight".into(), DbValue::Null));
    for (name, request, expected) in [
        ("Save", &sample(), DbRequestError::InvalidCommandName),
        ("a/b", &sample(), DbRequestError::InvalidCommandName),
        (
            "save_batch",
            &bad,
            DbRequestError::DuplicateValueName {
                name: "weight".into(),
            },
        ),
    ] {
        let outcome = client
            .execute(name, request, || async { panic!("confirm was called") })
            .await;
        assert_eq!(outcome, not_sent(DbNotSentReason::InvalidRequest(expected)));
    }
    let error = client.command_schema("a/b").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidDbCommandName);
    sleep(Duration::from_millis(50)).await;
    assert_eq!(seen.connections(), 0);
}

#[tokio::test]
async fn sends_one_exact_request() {
    let (url, seen) = serve(Then::Reply(reply("200 OK", SUCCESS))).await;
    let client = client(&format!("{url}/hub/"));
    assert_eq!(run(&client).await, DbExecuteOutcome::Success);
    seen.wait_closed().await;
    let text = seen.text();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("POST /hub/api/v1/db-commands/save_batch/execute HTTP/1.1\r\n"));
    let head = head.to_ascii_lowercase();
    assert!(head.contains(&format!("\r\nhost: {}", url.trim_start_matches("http://"))));
    assert!(head.contains(&format!("\r\nauthorization: bearer {}", test_key())));
    assert!(head.contains("\r\ncontent-type: application/json"));
    assert_eq!(body, encode(&sample()).unwrap());
    // A second call uses a new connection.
    assert_eq!(run(&client).await, DbExecuteOutcome::Success);
    assert_eq!((seen.connections(), seen.requests()), (2, 2));
}

// ---- the confirmation ----

#[tokio::test]
async fn cancelling_sends_no_byte_and_closes() {
    let (url, seen) = serve(Then::Reply(reply("200 OK", SUCCESS))).await;
    let outcome = client(&url)
        .execute("save_batch", &sample(), || ready(false))
        .await;
    assert_eq!(outcome, not_sent(DbNotSentReason::Cancelled));
    seen.wait_closed().await;
    assert_eq!((seen.connections(), seen.text().as_str()), (1, ""));
}

#[tokio::test]
async fn nothing_arrives_while_confirming_and_the_wait_is_not_counted() {
    let (url, seen) = serve(Then::Reply(reply("200 OK", SUCCESS))).await;
    let client = quick(client(&url), 2000, 400);
    let calls = AtomicUsize::new(0);
    // Borrows from the test: neither 'static nor a spawned task is needed.
    let outcome = client
        .execute("save_batch", &sample(), || async {
            calls.fetch_add(1, Ordering::SeqCst);
            sleep(Duration::from_millis(900)).await;
            assert_eq!(seen.connections(), 1);
            assert_eq!(seen.text(), "");
            true
        })
        .await;
    assert_eq!(outcome, DbExecuteOutcome::Success);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(seen.requests(), 1);
}

#[tokio::test]
async fn a_connection_lost_while_confirming_is_never_resent() {
    for reset in [false, true] {
        for answer in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client = client(&format!("http://{}", listener.local_addr().unwrap()));
            let calls = AtomicUsize::new(0);
            let outcome = client
                .execute("save_batch", &sample(), || async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let (stream, _) = listener.accept().await.unwrap();
                    if reset {
                        stream.set_zero_linger().unwrap();
                    }
                    drop(stream);
                    sleep(Duration::from_millis(100)).await;
                    answer
                })
                .await;
            let expected = if answer {
                DbNotSentReason::ConnectionLost
            } else {
                DbNotSentReason::Cancelled
            };
            assert_eq!(outcome, not_sent(expected));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            // No second connection.
            assert!(timeout(Duration::from_millis(200), listener.accept())
                .await
                .is_err());
        }
    }
}

#[tokio::test]
async fn dropping_the_future_before_the_answer_of_confirm_sends_nothing() {
    let (url, seen) = serve(Then::Reply(reply("200 OK", SUCCESS))).await;
    let client = client(&url);
    let request = sample();
    let entered = tokio::sync::Notify::new();
    tokio::select! {
        outcome = client.execute("save_batch", &request, || async {
            entered.notify_one();
            std::future::pending::<bool>().await
        }) => panic!("{outcome:?}"),
        () = async {
            entered.notified().await;
            sleep(Duration::from_millis(50)).await;
        } => {}
    }
    seen.wait_closed().await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!((seen.connections(), seen.text().as_str()), (1, ""));
}

#[test]
fn the_future_is_send() {
    fn assert_send<T: Send>(value: T) -> T {
        value
    }
    let client = client("http://127.0.0.1:1");
    let request = sample();
    let flag = Mutex::new(true);
    drop(assert_send(client.execute(
        "save_batch",
        &request,
        || async {
            tokio::task::yield_now().await;
            *flag.lock().unwrap()
        },
    )));
    drop(assert_send(client.list_commands()));
    drop(assert_send(client.command_schema("save_batch")));
    fn assert_sync<T: Send + Sync + 'static>() {}
    assert_sync::<DbClient>();
}

// ---- failing to connect ----

async fn refused(client: &DbClient) -> DbExecuteOutcome {
    client
        .execute("save_batch", &sample(), || async {
            panic!("confirm was called")
        })
        .await
}

#[tokio::test]
async fn a_refused_connection_is_not_sent() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let client = quick(client(&url), 20_000, 1000);
    assert_eq!(refused(&client).await, not_sent(DbNotSentReason::Connect));
}

/// This PC's address on its network, if it has one. No packet is sent.
fn own_address() -> std::io::Result<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
    socket.connect("192.0.2.1:9")?;
    Ok(socket.local_addr()?.ip())
}

/// Stands for a `localhost` that resolves to another PC, so the check of
/// [`DbClient::new`] is passed by.
#[tokio::test]
async fn plain_http_sends_nothing_to_a_non_loopback_address() {
    let ip = match own_address() {
        Ok(ip) if !ip.is_loopback() && !ip.is_unspecified() => ip,
        other => {
            eprintln!("skipped: no non-loopback address on this PC ({other:?})");
            return;
        }
    };
    let listener = TcpListener::bind("0.0.0.0:0").await.unwrap();
    let url = format!("http://{ip}:{}", listener.local_addr().unwrap().port());
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            log.connections.fetch_add(1, Ordering::SeqCst);
            let then = Then::Reply(reply("200 OK", SUCCESS));
            tokio::spawn(answer(stream, then, log.clone()));
        }
    });
    let client = DbClient::build(Endpoint::new(url).unwrap(), key(), None).unwrap();
    let asked = AtomicUsize::new(0);
    let outcome = quick(client, 20_000, 1000)
        .execute("save_batch", &sample(), || {
            asked.fetch_add(1, Ordering::SeqCst);
            ready(true)
        })
        .await;
    assert_eq!(outcome, not_sent(DbNotSentReason::Connect));
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    seen.wait_closed().await;
    assert_eq!((seen.connections(), seen.text().as_str()), (1, ""));
}

#[tokio::test]
async fn a_silent_tls_server_is_a_connect_timeout() {
    let cert = TestCertificate::generate();
    let pins = PinnedHubTls::from_pem(std::slice::from_ref(&cert.pem)).unwrap();
    // Never accepted, so the handshake gets no answer.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let client = DbClient::new_pinned(Endpoint::new(url).unwrap(), key(), pins).unwrap();
    let outcome = refused(&quick(client, 300, 1000)).await;
    assert_eq!(outcome, not_sent(DbNotSentReason::ConnectTimeout));
}

#[tokio::test]
async fn tls_needs_the_right_certificate() {
    let real = TestCertificate::generate();
    let other = TestCertificate::generate();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let acceptor = TlsAcceptor::from(real.server.clone());
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            log.connections.fetch_add(1, Ordering::SeqCst);
            if let Ok(stream) = acceptor.accept(stream).await {
                tokio::spawn(answer(
                    stream,
                    Then::Reply(reply("200 OK", SUCCESS)),
                    log.clone(),
                ));
            }
        }
    });
    let endpoint = || Endpoint::new(&url).unwrap();
    let pinned = |pem: &String| {
        let pins = PinnedHubTls::from_pem(std::slice::from_ref(pem)).unwrap();
        DbClient::new_pinned(endpoint(), key(), pins).unwrap()
    };
    // The wrong pin, and the operating system's trust (self-signed certificate).
    for client in [
        pinned(&other.pem),
        DbClient::new(endpoint(), key()).unwrap(),
    ] {
        let client = quick(client, 20_000, 1000);
        assert_eq!(refused(&client).await, not_sent(DbNotSentReason::Tls));
    }
    assert_eq!((seen.connections(), seen.text().as_str()), (2, ""));

    let client = pinned(&real.pem);
    let outcome = client
        .execute("save_batch", &sample(), || async {
            sleep(Duration::from_millis(100)).await;
            assert_eq!(seen.text(), "", "request bytes before the confirmation");
            true
        })
        .await;
    assert_eq!(outcome, DbExecuteOutcome::Success);
    assert_eq!((seen.connections(), seen.requests()), (3, 1));
}

#[test]
fn a_pin_refuses_plain_http() {
    let cert = TestCertificate::generate();
    let pins = PinnedHubTls::from_pem(std::slice::from_ref(&cert.pem)).unwrap();
    let endpoint = Endpoint::new("http://127.0.0.1:1").unwrap();
    let error = DbClient::new_pinned(endpoint, key(), pins).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidEndpoint);
}

#[test]
fn plain_http_is_only_for_a_loopback_host() {
    let new = |url: &str| DbClient::new(Endpoint::new(url).unwrap(), key());
    for host in ["localhost", "LOCALHOST", "127.0.0.1", "127.0.0.2", "[::1]"] {
        assert!(new(&format!("http://{host}:8721")).is_ok(), "{host}");
    }
    for host in [
        "192.0.2.10",
        "hub",
        "localhost.example",
        "127.0.0.1.example",
    ] {
        let error = new(&format!("http://{host}:8721")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidEndpoint, "{host}");
        assert!(new(&format!("https://{host}:8721")).is_ok(), "{host}");
    }
}

#[test]
fn timeouts_are_kept_in_range() {
    let short = DbTimeouts::default()
        .with_connect(Duration::ZERO)
        .with_response(Duration::from_secs(5));
    assert_eq!((short.connect, short.response), (MIN_CONNECT, MIN_RESPONSE));
    let long = DbTimeouts::default()
        .with_connect(Duration::MAX)
        .with_response(Duration::MAX);
    assert_eq!((long.connect, long.response), (MAX_TIMEOUT, MAX_TIMEOUT));
}

// ---- after the first byte ----

#[tokio::test]
async fn failures_after_sending_are_unknown_and_sent_once() {
    let whole = reply("200 OK", SUCCESS);
    let huge = reply("200 OK", &format!("{{{}", " ".repeat(MAX_RESULT_BYTES)));
    for (then, expected) in [
        (
            Then::ReplyAndClose(String::new()),
            DbUnknownReason::ConnectionLost,
        ),
        (
            Then::ReplyAndClose("HTTP/1.1 200".into()),
            DbUnknownReason::ConnectionLost,
        ),
        // Everything but the last byte.
        (
            Then::ReplyAndClose(whole[..whole.len() - 1].to_owned()),
            DbUnknownReason::ConnectionLost,
        ),
        (Then::Silence, DbUnknownReason::ResponseTimeout),
        (
            Then::Reply(whole[..whole.len() - 1].to_owned()),
            DbUnknownReason::ResponseTimeout,
        ),
        (Then::Reply(huge), DbUnknownReason::ResponseTooLarge),
        (
            Then::Reply(
                "HTTP/1.1 307 T\r\nLocation: /elsewhere\r\nContent-Length: 0\r\n\r\n".into(),
            ),
            DbUnknownReason::UnreadableResponse,
        ),
        (
            Then::Reply(reply("200 OK", "<html>")),
            DbUnknownReason::UnreadableResponse,
        ),
        (
            Then::Reply(reply("404 Not Found", r#"{"kind":"not_found"}"#)),
            DbUnknownReason::UnreadableResponse,
        ),
    ] {
        let (url, seen) = serve(then).await;
        let client = quick(client(&url), 2000, 500);
        let started = Instant::now();
        assert_eq!(run(&client).await, unknown(expected));
        assert!(started.elapsed() < Duration::from_secs(4));
        seen.wait_closed().await;
        sleep(Duration::from_millis(50)).await;
        assert_eq!((seen.connections(), seen.requests()), (1, 1));
    }
}

#[test]
fn classifies_answers() {
    use DbUnknownReason::*;
    const IDS: &str = r#""contractVersion":"v-c9","correlationId":"run-52""#;
    let failed = |code: &str| DbExecuteOutcome::Failed { code: code.into() };
    let duplicate = |content| DbExecuteOutcome::Duplicate { content };
    let rejected = |code: &str| DbExecuteOutcome::Rejected { code: code.into() };
    let unsure = |reason, code: &str| DbExecuteOutcome::Unknown {
        reason,
        code: (!code.is_empty()).then(|| code.to_owned()),
    };
    // `@` stands for the matching version and correlation id.
    for (status, body, expected) in [
        (200, r#"{@,"outcome":"success"}"#, DbExecuteOutcome::Success),
        (
            200,
            r#"{@,"outcome":"success","added":[1]}"#,
            DbExecuteOutcome::Success,
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","code":"already_recorded"}"#,
            duplicate(DbDuplicateContent::NotReported),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","content":"match"}"#,
            duplicate(DbDuplicateContent::Match),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","content":"mismatch"}"#,
            duplicate(DbDuplicateContent::Mismatch),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","content":"unverified"}"#,
            duplicate(DbDuplicateContent::Unverified),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","content":"newer"}"#,
            duplicate(DbDuplicateContent::NotReported),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","content":null}"#,
            duplicate(DbDuplicateContent::NotReported),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","content":{"match":true}}"#,
            duplicate(DbDuplicateContent::NotReported),
        ),
        // `content` never changes another outcome.
        (
            200,
            r#"{@,"outcome":"success","content":"mismatch"}"#,
            DbExecuteOutcome::Success,
        ),
        (
            409,
            r#"{@,"outcome":"failed","code":"contract_changed","content":7}"#,
            failed("contract_changed"),
        ),
        (
            409,
            r#"{@,"outcome":"failed","code":"contract_changed"}"#,
            failed("contract_changed"),
        ),
        (
            422,
            r#"{@,"outcome":"failed","code":"invalid_request"}"#,
            failed("invalid_request"),
        ),
        (
            503,
            r#"{@,"outcome":"failed","code":"busy"}"#,
            failed("busy"),
        ),
        (
            504,
            r#"{@,"outcome":"failed","code":"Newer code"}"#,
            failed("Newer code"),
        ),
        // Early rejection: without the ids, or with the right ones.
        (
            401,
            r#"{"outcome":"failed","code":"unauthorized","started":false}"#,
            rejected("unauthorized"),
        ),
        (
            404,
            r#"{"outcome":"failed","code":"gone","started":false}"#,
            rejected("gone"),
        ),
        (
            403,
            r#"{@,"outcome":"failed","code":"forbidden","started":false}"#,
            rejected("forbidden"),
        ),
        (
            403,
            r#"{"contractVersion":"v-c9","correlationId":"other","outcome":"failed","code":"forbidden","started":false}"#,
            unsure(IdentityMismatch, "forbidden"),
        ),
        (
            403,
            r#"{"contractVersion":"old","correlationId":"run-52","outcome":"failed","code":"forbidden","started":false}"#,
            unsure(IdentityMismatch, "forbidden"),
        ),
        (
            403,
            r#"{"correlationId":"other","outcome":"failed","code":"forbidden","started":false}"#,
            unsure(IdentityMismatch, "forbidden"),
        ),
        (
            403,
            r#"{"contractVersion":"v-c9","outcome":"failed","code":"forbidden","started":false}"#,
            unsure(IdentityMismatch, "forbidden"),
        ),
        // Without `"started": false` the ids are required.
        (
            404,
            r#"{"outcome":"failed","code":"gone"}"#,
            unsure(IdentityMismatch, "gone"),
        ),
        (
            403,
            r#"{"outcome":"failed","code":"forbidden","started":true}"#,
            unsure(IdentityMismatch, "forbidden"),
        ),
        (
            200,
            r#"{"outcome":"success"}"#,
            unsure(IdentityMismatch, ""),
        ),
        (
            200,
            r#"{"correlationId":"run-52","outcome":"success"}"#,
            unsure(IdentityMismatch, ""),
        ),
        (
            200,
            r#"{"contractVersion":"v-c9","outcome":"success"}"#,
            unsure(IdentityMismatch, ""),
        ),
        (
            200,
            r#"{"contractVersion":"v-c9","correlationId":"run-53","outcome":"success"}"#,
            unsure(IdentityMismatch, ""),
        ),
        (
            409,
            r#"{"contractVersion":"v-c8","correlationId":"run-52","outcome":"duplicate"}"#,
            unsure(IdentityMismatch, ""),
        ),
        // Reported by the Hub, with and without the ids.
        (
            504,
            r#"{@,"outcome":"unknown","code":"timeout"}"#,
            unsure(ReportedByHub, "timeout"),
        ),
        (
            503,
            r#"{"outcome":"unknown","code":"client_disconnected"}"#,
            unsure(ReportedByHub, "client_disconnected"),
        ),
        // Contradictions.
        (500, r#"{@,"outcome":"success"}"#, unsure(Contradictory, "")),
        (201, r#"{@,"outcome":"success"}"#, unsure(Contradictory, "")),
        (409, r#"{@,"outcome":"success"}"#, unsure(Contradictory, "")),
        (
            200,
            r#"{@,"outcome":"duplicate"}"#,
            unsure(Contradictory, ""),
        ),
        (
            200,
            r#"{@,"outcome":"failed","code":"busy"}"#,
            unsure(Contradictory, "busy"),
        ),
        (
            302,
            r#"{@,"outcome":"failed","code":"busy"}"#,
            unsure(Contradictory, "busy"),
        ),
        (
            500,
            r#"{@,"outcome":"failed","code":"busy"}"#,
            unsure(Contradictory, "busy"),
        ),
        (
            200,
            r#"{"outcome":"failed","code":"busy","started":false}"#,
            unsure(Contradictory, "busy"),
        ),
        (
            200,
            r#"{@,"outcome":"success","started":false}"#,
            unsure(Contradictory, ""),
        ),
        (
            409,
            r#"{@,"outcome":"duplicate","started":false}"#,
            unsure(Contradictory, ""),
        ),
        (
            503,
            r#"{"outcome":"unknown","started":false}"#,
            unsure(Contradictory, ""),
        ),
        (
            200,
            r#"{@,"outcome":"stored"}"#,
            unsure(UnrecognizedOutcome, ""),
        ),
        // Unreadable, repeated keys and `null` in place of a value included.
        (200, r#"{@}"#, unsure(UnreadableResponse, "")),
        (
            422,
            r#"{@,"outcome":"failed"}"#,
            unsure(UnreadableResponse, ""),
        ),
        (
            200,
            r#"{@,"outcome":"failed","outcome":"success"}"#,
            unsure(UnreadableResponse, ""),
        ),
        (
            200,
            r#"{@,"correlationId":"run-52","outcome":"success"}"#,
            unsure(UnreadableResponse, ""),
        ),
        (
            401,
            r#"{"outcome":"failed","code":"a","started":false,"correlationId":null,"contractVersion":null}"#,
            unsure(UnreadableResponse, ""),
        ),
        (
            200,
            r#"["success","v-c9","run-52","",true]"#,
            unsure(UnreadableResponse, ""),
        ),
        (
            200,
            r#"{@,"outcome":"success"} {}"#,
            unsure(UnreadableResponse, ""),
        ),
        (200, "", unsure(UnreadableResponse, "")),
    ] {
        let body = body.replace('@', IDS);
        let status = StatusCode::from_u16(status).unwrap();
        assert_eq!(
            classify(status, body.as_bytes(), &sample()),
            expected,
            "{status} {body}"
        );
    }
}

// ---- list and schema ----

#[tokio::test]
async fn reads_the_list_and_the_schema() {
    let list = r#"[{"name":"save_batch","contractVersion":"v-c9"}]"#;
    let (url, seen) = serve(Then::Reply(reply("200 OK", list))).await;
    assert_eq!(
        client(&url).list_commands().await.unwrap(),
        [DbCommandEntry {
            name: "save_batch".into(),
            contract_version: "v-c9".into()
        }]
    );
    assert!(seen
        .text()
        .starts_with("GET /api/v1/db-commands HTTP/1.1\r\n"));

    let schema = r#"{"name":"save_batch","contractVersion":"v-c9","recordName":"line1",
        "batchId":{"type":"string","nullable":false,"maxBytes":64},
        "values":[{"name":"weight","type":"decimal","precision":8,"scale":2,"nullable":false}],
        "operations":["schema","execute"]}"#;
    let (url, seen) = serve(Then::Reply(reply("200 OK", schema))).await;
    let client = client(&url);
    let read = client.command_schema("save_batch").await.unwrap();
    assert!(seen
        .text()
        .starts_with("GET /api/v1/db-commands/save_batch/schema HTTP/1.1\r\n"));
    assert_eq!(read.record_name, "line1");
    assert_eq!(
        (read.batch_id.name, read.batch_id.max_bytes),
        (None, Some(64))
    );
    assert_eq!(read.values[0].name.as_deref(), Some("weight"));
    assert_eq!(
        (read.values[0].precision, read.values[0].scale),
        (Some(8), Some(2))
    );
    assert_eq!(read.operations, ["schema", "execute"]);
    // A Hub without the setting.
    assert_eq!(read.resend, DbResendPolicy::Manual);
    for (value, expected) in [
        ("automatic", DbResendPolicy::Automatic),
        ("manual", DbResendPolicy::Manual),
        ("newer", DbResendPolicy::Manual),
    ] {
        let schema = schema.replacen('{', &format!(r#"{{"resend":"{value}","#), 1);
        let (url, _seen) = serve(Then::Reply(reply("200 OK", &schema))).await;
        let read = self::client(&url)
            .command_schema("save_batch")
            .await
            .unwrap();
        assert_eq!(read.resend, expected, "{value}");
    }
    // The answer is about another command.
    let error = client.command_schema("other").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::ProtocolError);
}

#[tokio::test]
async fn list_errors_are_told_apart() {
    let too_large = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n[{}",
        " ".repeat(MAX_METADATA_BYTES)
    );
    for (then, expected) in [
        (Then::Reply(reply("401 U", "{}")), ErrorKind::Unauthorized),
        (
            Then::Reply(reply("403 F", "{}")),
            ErrorKind::DbCommandForbidden,
        ),
        // What a Hub without the route answers.
        (
            Then::Reply(reply("404 N", r#"{"kind":"not_found","resource":"api"}"#)),
            ErrorKind::DbCommandsUnsupported,
        ),
        (
            Then::Reply(reply("503 S", "{}")),
            ErrorKind::DbCommandUnavailable,
        ),
        (
            Then::Reply("HTTP/1.1 302 F\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n".into()),
            ErrorKind::ProtocolError,
        ),
        (
            Then::Reply(reply("200 OK", "<html>")),
            ErrorKind::ProtocolError,
        ),
        (Then::ReplyAndClose(too_large), ErrorKind::ProtocolError),
        (Then::Silence, ErrorKind::Transport),
    ] {
        let (url, seen) = serve(then).await;
        let client = quick(client(&url), 2000, 1500);
        let error = client.list_commands().await.unwrap_err();
        assert_eq!(error.kind(), expected);
        assert_eq!((seen.connections(), seen.requests()), (1, 1));
    }
}

// ---- secrets ----

#[tokio::test]
async fn neither_debug_nor_logs_show_the_key_or_a_value() {
    let (log, _guard) = crate::test_support::capture();
    let (url, _seen) = serve(Then::ReplyAndClose(String::new())).await;
    let client = client(&format!("{url}/private-prefix"));
    let mut request = sample();
    request.batch_id = DbBatchId::string("SECRET-id").unwrap();
    request.record_name = "SECRET-record".into();
    request.triggered_at = "2031-01-01T00:00:00Z".into();
    request.values = vec![
        ("weight".into(), DbValue::Decimal("987654.321".into())),
        ("note".into(), DbValue::String("SECRET-text".into())),
        ("ratio".into(), DbValue::Float64(987_654.25)),
    ];
    let shown = format!("{client:?} {request:?}");
    let sent = client.execute("save_batch", &request, || ready(true)).await;
    assert_eq!(sent, unknown(DbUnknownReason::ConnectionLost));
    client.list_commands().await.unwrap_err();
    request.values[0].1 = DbValue::Decimal("SECRET-number".into());
    let refused = client.execute("save_batch", &request, || ready(true)).await;
    let error = encode(&request).unwrap_err();
    let shown = format!("{shown} {refused:?} {error} {error:?}");
    assert!(shown.contains("weight"));
    assert!(log.contains("result is unknown"));
    for hidden in [
        "SECRET",
        "987654",
        "2031-01-01",
        "private-prefix",
        &test_key(),
    ] {
        assert!(!shown.contains(hidden), "{shown}");
        assert!(!log.contains(hidden), "{hidden} was logged");
    }
}
