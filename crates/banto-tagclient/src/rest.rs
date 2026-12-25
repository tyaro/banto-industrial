//! REST transport for the banto-hub catalog, value snapshot, and (Issue
//! #123) single-tag write.

use std::fmt;
use std::time::Duration;

use reqwest::{Client, ClientBuilder, StatusCode};

use crate::binding::BindingRequest;
use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::handle::{validate_start_requests, TagClientHandle};
use crate::pinned_tls::PinnedHubTls;
use crate::read_now::ReadNowValue;
use crate::read_together::ReadTogetherValues;
use crate::secret::SecretApiKey;
use crate::types::{CatalogSnapshot, HubStatus, ValuesSnapshot};
use crate::write::{send_write, validate_write_name, RequestedValue, WriteOptions, WriteReceipt};
use crate::write_sequence::{send_sequence, SequenceReport, WriteSequence};
use crate::write_together::{send_together, TogetherReport};
use crate::ws_transport::WebSocketConnection;

/// A banto-hub REST client that connects directly to its endpoint, without
/// redirects or system/environment proxy configuration. Reads
/// ([`fetch_catalog`](Self::fetch_catalog), [`fetch_values`](Self::fetch_values))
/// may be reused freely; [`write_tag`](Self::write_tag) additionally never
/// retries (see the `write` module doc for why).
pub struct RestClient {
    endpoint: Endpoint,
    secret: SecretApiKey,
    http: Client,
    pinned_tls: Option<PinnedHubTls>,
    ping_interval: Duration,
    pong_timeout: Duration,
}

/// Default idle time before the worker sends an application-layer `ping`
/// while `Live` / `Unbound` (#1294).
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(10);
/// Default time to wait for any frame after that `ping` before the connection
/// is cut and the normal reconnect backoff takes over (#1294).
pub const DEFAULT_LIVENESS_PONG_TIMEOUT: Duration = Duration::from_secs(5);
/// Lower bound of both liveness durations, so a zero never spins.
pub(crate) const MIN_LIVENESS_DURATION: Duration = Duration::from_millis(100);
/// Upper bound of both liveness durations, so an absurd value cannot
/// overflow an `Instant`.
pub(crate) const MAX_LIVENESS_DURATION: Duration = Duration::from_secs(3600);

impl RestClient {
    /// Construct a client with redirects disabled. No per-request time limit
    /// is applied: a caller that owns a deadline (for example an outer
    /// `tokio::time::timeout` that reports its own timeout reason) keeps that
    /// contract. Use [`with_request_timeout`](Self::with_request_timeout) to
    /// opt in to a bound on each call.
    pub fn new(endpoint: Endpoint, secret: SecretApiKey) -> Result<Self> {
        Self::build(endpoint, secret, None, None)
    }

    /// Like [`new`](Self::new), but bound each REST call made through this
    /// client by `timeout`: [`fetch_catalog`](Self::fetch_catalog),
    /// [`fetch_values`](Self::fetch_values), [`write_tag`](Self::write_tag),
    /// and the catalog/snapshot requests of the worker started by
    /// [`start`](Self::start), each including reading the response body. A
    /// call that runs out of time fails with [`ErrorKind::Transport`], the
    /// same category as any other failed send. The WebSocket stream is not
    /// bounded by it.
    ///
    /// Opt-in so that a bound wanted by one caller never changes another
    /// caller's deadline contract (#589: a limit applied to every client made
    /// the SDK fail before a caller's own, longer deadline, and that caller's
    /// timeout reason was lost).
    pub fn with_request_timeout(
        endpoint: Endpoint,
        secret: SecretApiKey,
        timeout: Duration,
    ) -> Result<Self> {
        Self::build(endpoint, secret, Some(timeout), None)
    }

    /// Like [`new`](Self::new) (no per-request time limit), but trust only the
    /// provided, protected Hub certificate pins on both REST and WebSocket
    /// connections. Anything but an `https` endpoint is refused with
    /// [`ErrorKind::InvalidEndpoint`]: a pin never falls back to plain HTTP.
    pub fn new_pinned(
        endpoint: Endpoint,
        secret: SecretApiKey,
        pins: PinnedHubTls,
    ) -> Result<Self> {
        if endpoint.scheme() != "https" {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }
        Self::build(endpoint, secret, None, Some(pins))
    }

    /// Use only the provided, protected Hub certificate pins on both REST and
    /// WebSocket connections. A new TLS handshake rechecks the pin on reconnect.
    pub fn with_pinned_tls(
        endpoint: Endpoint,
        secret: SecretApiKey,
        timeout: Duration,
        pins: PinnedHubTls,
    ) -> Result<Self> {
        if endpoint.scheme() != "https" {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }
        Self::build(endpoint, secret, Some(timeout), Some(pins))
    }

    fn build(
        endpoint: Endpoint,
        secret: SecretApiKey,
        timeout: Option<Duration>,
        pinned_tls: Option<PinnedHubTls>,
    ) -> Result<Self> {
        let mut builder = ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if let Some(pins) = &pinned_tls {
            builder = builder.tls_backend_preconfigured((*pins.rustls_config()).clone());
        }
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        let http = builder.build().map_err(|_| {
            tracing::warn!("failed to build the banto-hub REST client");
            Error::new(ErrorKind::Transport)
        })?;
        Ok(Self {
            endpoint,
            secret,
            http,
            pinned_tls,
            ping_interval: DEFAULT_PING_INTERVAL,
            pong_timeout: DEFAULT_LIVENESS_PONG_TIMEOUT,
        })
    }

    /// Tune the liveness watch of the subscription worker (#1294). While
    /// `Live` (and while waiting as `Unbound`), a value-change stream is
    /// silent when nothing changes, so a path that dropped without a close
    /// frame is otherwise invisible. After `ping_interval` without any
    /// received frame the worker sends `{"op":"ping"}`; if nothing at all is
    /// received within `pong_timeout`, it cuts the connection and the usual
    /// reconnect backoff applies. Defaults: 10 s and 5 s. Each value is
    /// clamped to 100 ms..=1 hour. `pong_timeout` also covers sending the
    /// ping itself. This detects a dead connection only, not
    /// missed deliveries on a live one.
    #[must_use]
    pub fn with_liveness(mut self, ping_interval: Duration, pong_timeout: Duration) -> Self {
        self.ping_interval = ping_interval.clamp(MIN_LIVENESS_DURATION, MAX_LIVENESS_DURATION);
        self.pong_timeout = pong_timeout.clamp(MIN_LIVENESS_DURATION, MAX_LIVENESS_DURATION);
        self
    }

    pub(crate) fn endpoint_host(&self) -> Option<String> {
        self.endpoint.host().map(str::to_owned)
    }

    pub(crate) fn endpoint_port(&self) -> Option<u16> {
        self.endpoint.port()
    }

    pub(crate) fn liveness(&self) -> (Duration, Duration) {
        (self.ping_interval, self.pong_timeout)
    }

    /// Start one owned connection generation on the current Tokio runtime.
    ///
    /// Requests are validated before a task or network operation is created.
    /// Reconnect and rebinding are handled by the supervisor; use
    /// [`TagClientHandle::restart`] to replace this consumed client and its
    /// credentials after the old handle has stopped and joined.
    pub fn start(self, requests: Vec<BindingRequest>) -> Result<TagClientHandle> {
        validate_start_requests(&requests)?;
        let runtime =
            tokio::runtime::Handle::try_current().map_err(|_| Error::new(ErrorKind::Transport))?;
        Ok(TagClientHandle::spawn(self, requests, runtime))
    }

    /// Fetch and deserialize `GET /api/v1/tags`.
    pub async fn fetch_catalog(&self) -> Result<CatalogSnapshot> {
        let response = self
            .secret
            .apply_authorization(self.http.get(self.endpoint.tags_url()))
            .send()
            .await
            .map_err(|error| self.log_send_failure("fetch_catalog", &error))?;
        let status = response.status();
        classify_catalog_status(&self.endpoint, status)?;
        let body = response
            .bytes()
            .await
            .map_err(|error| self.log_send_failure("fetch_catalog_body", &error))?;
        serde_json::from_slice(&body).map_err(|_| {
            tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                body_len = body.len() as u64,
                "banto-hub catalog response was not valid JSON"
            );
            Error::new(ErrorKind::ProtocolError)
        })
    }

    /// Fetch and deserialize `GET /api/v1/status` (a read key is enough).
    ///
    /// Use [`HubStatus::supports_write_contract`] before writing: a Hub that
    /// omits `capabilities` is older than the #1201 write contract.
    pub async fn fetch_status(&self) -> Result<HubStatus> {
        let response = self
            .secret
            .apply_authorization(self.http.get(self.endpoint.status_url()))
            .send()
            .await
            .map_err(|error| self.log_send_failure("fetch_status", &error))?;
        let status = response.status();
        classify_catalog_status(&self.endpoint, status)?;
        let body = response
            .bytes()
            .await
            .map_err(|error| self.log_send_failure("fetch_status_body", &error))?;
        serde_json::from_slice(&body).map_err(|_| {
            tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                body_len = body.len() as u64,
                "banto-hub status response was not valid JSON"
            );
            Error::new(ErrorKind::ProtocolError)
        })
    }

    /// Fetch and deserialize `GET /api/v1/values` for exactly the supplied
    /// external tag names. An empty slice still sends `tags=`.
    pub async fn fetch_values(&self, tags: &[&str]) -> Result<ValuesSnapshot> {
        if tags.iter().any(|tag| tag.contains(',')) {
            return Err(Error::new(ErrorKind::InvalidTagSelection));
        }
        let mut url = self.endpoint.values_url();
        let joined = tags.join(",");
        url.query_pairs_mut().append_pair("tags", &joined);
        let response = self
            .secret
            .apply_authorization(self.http.get(url))
            .send()
            .await
            .map_err(|error| self.log_send_failure("fetch_values", &error))?;
        let status = response.status();
        classify_values_status(&self.endpoint, status)?;
        let body = response
            .bytes()
            .await
            .map_err(|error| self.log_send_failure("fetch_values_body", &error))?;
        serde_json::from_slice(&body).map_err(|_| {
            tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                body_len = body.len() as u64,
                "banto-hub values response was not valid JSON"
            );
            Error::new(ErrorKind::ProtocolError)
        })
    }

    /// Write one tag by its `external_name` (Issue #123, tag-server-design.md
    /// §6; 2026-09-30 owner decision, docs/scada/scada-design.md §9.6).
    ///
    /// This is a single `POST /api/v1/values/{external_name}` and nothing
    /// else - see the `write` module doc for why it is not part of
    /// `worker.rs`'s reconnect/backoff machinery and never retries
    /// automatically. No catalog is fetched: the name is what the Hub's write
    /// contract is keyed by, so a name that no longer exists (for example
    /// right after a rename) is answered by the Hub with 404 and surfaces as
    /// [`ErrorKind::WriteRejected`]. An empty, whitespace-only, or
    /// comma-containing name is rejected before any request is sent
    /// ([`ErrorKind::InvalidTagSelection`]); options the Hub would refuse are
    /// rejected the same way ([`ErrorKind::InvalidWriteOptions`]).
    ///
    /// A 200 is a successful write even when its body cannot be read (the
    /// receipt then has no `audit_id`). A failure after the request was sent
    /// whose outcome is unknown is [`ErrorKind::WriteUncertain`]; the caller
    /// decides what to do (tag-server-design.md §6.6).
    pub async fn write_tag(
        &self,
        external_name: &str,
        value: RequestedValue,
        options: WriteOptions,
    ) -> Result<WriteReceipt> {
        validate_write_name(external_name)?;
        send_write(
            &self.http,
            &self.endpoint,
            &self.secret,
            external_name,
            value,
            &options,
        )
        .await
    }

    /// Write several tags of one PLC connection in the given order, stopping
    /// at the first one that is not confirmed (#1669,
    /// `POST /api/v1/values/sequence`, docs/hub/write-sequence-design.md). One
    /// request, never retried.
    ///
    /// Check [`HubStatus::supports_write_sequence`] first: an older Hub
    /// refuses the request without writing anything.
    ///
    /// **`Ok` does not mean everything was written.** Look at
    /// [`SequenceReport::is_completed`] and, otherwise, at each
    /// [`SequenceReport::writes`] state.
    ///
    /// After [`ErrorKind::WriteUncertain`] (a timeout included), or an
    /// [`SequenceState::Uncertain`](crate::write_sequence::SequenceState)
    /// item, do not resend automatically. The Hub may still be working, so a
    /// write can land later: reading back the old value does not show that
    /// nothing was written, not even with [`Self::read_tag_now`] (see the
    /// [`crate::read_now`] module doc). Treat it as unknown until evidence
    /// specific to this request (a response from the PLC program or the Hub's
    /// audit row) settles it; an audit row says `failed` provisionally until
    /// the Hub is done, so `failed` without a reason settles nothing. If the
    /// Hub's settings changed in between, a name may also mean another place.
    ///
    /// A request timeout
    /// ([`Self::with_request_timeout`]) should be longer than the sum of the
    /// Hub's per-item limits.
    ///
    /// The Hub only keeps out other writes that go through the same Hub and
    /// the same connection. Nothing is promised about writes landing in one
    /// PLC scan, and nothing already written is rolled back. Once the Hub
    /// stops accepting writes or starts shutting down it sends no further
    /// item.
    ///
    /// Refused before anything is sent ([`ErrorKind::InvalidTagSelection`]):
    /// no write, the same tag written twice, or a name (that of `only_if`
    /// included) that [`Self::write_tag`] would refuse. The other rules (the
    /// number of writes, the `only_if` type, one connection) are the Hub's:
    /// [`ErrorKind::WriteRejected`] or a `Rejected` report.
    ///
    /// [`ErrorKind::InvalidTagSelection`]: crate::ErrorKind::InvalidTagSelection
    /// [`ErrorKind::WriteRejected`]: crate::ErrorKind::WriteRejected
    /// [`ErrorKind::WriteUncertain`]: crate::ErrorKind::WriteUncertain
    pub async fn write_sequence(
        &self,
        sequence: &WriteSequence,
        options: WriteOptions,
    ) -> Result<SequenceReport> {
        send_sequence(&self.http, &self.endpoint, &self.secret, sequence, &options).await
    }

    /// Write several tags of one connection with one write request to the PLC,
    /// or nothing (#1668, `POST /api/v1/values/write-together`,
    /// docs/hub/write-together-design.md): one request, never retried. Check
    /// [`HubStatus::supports_write_together`](crate::HubStatus::supports_write_together)
    /// and each tag's
    /// [`CatalogTag::write_together`](crate::types::CatalogTag::write_together)
    /// first. `options` are as for [`Self::write_tag`].
    ///
    /// **`Ok` does not mean that anything was written**: check
    /// [`TogetherReport::is_completed`].
    ///
    /// After [`TogetherOutcome::Uncertain`] or
    /// [`ErrorKind::WriteUncertain`] (a timeout included) do not resend
    /// automatically. A read that shows the old value does not prove that
    /// nothing was written: the Hub may still be writing. The Hub's audit, or
    /// a PLC response specific to the request, can settle it.
    ///
    /// Writing a bit inside a word (or a bit device together with words) is a
    /// read and write back by the driver and can lose a change the PLC made in
    /// between. Nothing is promised about one PLC scan. A simulated connection
    /// checks neither overlapping ranges nor the limits of the real request,
    /// so `Completed` there does not promise that a real connection can write
    /// the same set.
    ///
    /// Refused before anything is sent ([`ErrorKind::InvalidTagSelection`]):
    /// no write, the same tag written twice, or a name that
    /// [`Self::write_tag`] would refuse. The other rules (at most 64 writes,
    /// one connection) are the Hub's: [`ErrorKind::WriteRejected`] or a
    /// `Rejected` report. A Hub without the route answers
    /// [`ErrorKind::WriteRejected`].
    ///
    /// [`TogetherOutcome::Uncertain`]: crate::TogetherOutcome::Uncertain
    /// [`ErrorKind::InvalidTagSelection`]: crate::ErrorKind::InvalidTagSelection
    /// [`ErrorKind::WriteRejected`]: crate::ErrorKind::WriteRejected
    /// [`ErrorKind::WriteUncertain`]: crate::ErrorKind::WriteUncertain
    pub async fn write_together(
        &self,
        writes: &[(&str, RequestedValue)],
        options: WriteOptions,
    ) -> Result<TogetherReport> {
        send_together(&self.http, &self.endpoint, &self.secret, writes, &options).await
    }

    /// Have the Hub read one tag from the device now (#1670,
    /// `GET /api/v1/values/{external_name}/read-now`), without its collection
    /// cache. One request, never retried. The name is checked as for
    /// [`Self::write_tag`] ([`ErrorKind::InvalidTagSelection`], nothing sent).
    /// Only [`Self::with_request_timeout`] bounds the wait.
    ///
    /// **Ordering**: a read-now issued after [`Self::write_tag`] returned `Ok`
    /// returns a value read from the PLC later than that write, when both tags
    /// are on the same connection of the same Hub. It does **not** promise
    /// that the value equals what was written, that the PLC program has
    /// already reacted to the write, anything after
    /// [`ErrorKind::WriteUncertain`], anything for a concurrent write or a
    /// write through another connection or Hub, or anything when the tag's
    /// connection or address was changed in between. See the
    /// [`crate::read_now`] module doc.
    ///
    /// The returned `t` is the Hub's clock when it built the response, not the
    /// PLC's sampling time, and two read-nows are not one instant.
    ///
    /// [`ErrorKind::InvalidTagSelection`]: crate::ErrorKind::InvalidTagSelection
    /// [`ErrorKind::WriteUncertain`]: crate::ErrorKind::WriteUncertain
    pub async fn read_tag_now(&self, external_name: &str) -> Result<ReadNowValue> {
        validate_write_name(external_name)?;
        let url = self.endpoint.read_now_url(external_name);
        let response = self
            .secret
            .apply_authorization(self.http.get(url))
            .send()
            .await
            .map_err(|error| self.log_send_failure("read_tag_now", &error))?;
        crate::read_now::handle_response(&self.endpoint, external_name, response).await
    }

    /// Have the Hub read several tags with one request to the PLC (#1670,
    /// `POST /api/v1/values/read-now`,
    /// docs/hub/read-now-together-design.md). One request, never retried.
    ///
    /// Check [`HubStatus::supports_read_together`] first: an older Hub refuses
    /// the request.
    ///
    /// Values are returned only when every tag was read with one request to
    /// the PLC and one response; any failure fails the whole call, without
    /// saying which tag caused it. They are **not** promised to be from one
    /// PLC scan. See the [`crate::read_together`] module doc, and
    /// [`crate::read_now`] for the ordering after a write.
    ///
    /// Refused before anything is sent ([`ErrorKind::InvalidTagSelection`]):
    /// no name, the same name twice, or a name that [`Self::write_tag`] would
    /// refuse. The limit on the number of tags (64) is the Hub's and fails with
    /// the same kind.
    ///
    /// [`ErrorKind::InvalidTagSelection`]: crate::ErrorKind::InvalidTagSelection
    pub async fn read_tags_now(&self, external_names: &[&str]) -> Result<ReadTogetherValues> {
        let body = crate::read_together::request_body(external_names)?;
        let request = self
            .http
            .post(self.endpoint.read_together_url())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        let response = self
            .secret
            .apply_authorization(request)
            .send()
            .await
            .map_err(|error| self.log_send_failure("read_tags_now", &error))?;
        crate::read_together::handle_response(&self.endpoint, external_names, response).await
    }

    /// Connect the stream using this client's endpoint and secret.
    pub(crate) async fn connect_stream(&self) -> Result<WebSocketConnection> {
        crate::ws_transport::connect(&self.endpoint, &self.secret, self.pinned_tls.as_ref()).await
    }

    /// Log a safe, secret-free diagnostic for a failed REST send or body
    /// read and return the stable `transport` classification.
    ///
    /// Only `reqwest::Error`'s boolean classifiers (`is_timeout`,
    /// `is_connect`) and any underlying `io::ErrorKind` are recorded. The
    /// error's own `Display`/`Debug` is never logged: reqwest's error
    /// formatting echoes the request URL back, which would leak the
    /// endpoint's path prefix (see `Endpoint`'s redaction contract).
    fn log_send_failure(&self, operation: &'static str, error: &reqwest::Error) -> Error {
        tracing::warn!(
            host = ?self.endpoint.host(),
            port = ?self.endpoint.port(),
            operation,
            timeout = error.is_timeout(),
            connect = error.is_connect(),
            io_kind = ?io_error_kind(error),
            "banto-hub REST request failed"
        );
        Error::new(ErrorKind::Transport)
    }
}

/// Walk a `std::error::Error` source chain looking for the underlying
/// `std::io::Error` and return only its `ErrorKind` (a plain enum, never the
/// OS-provided message text) so DNS/refused/timeout-style failures can be
/// told apart in logs without risking secret-bearing text from any layer.
fn io_error_kind(error: &(dyn std::error::Error + 'static)) -> Option<std::io::ErrorKind> {
    let mut source = error.source();
    while let Some(current) = source {
        if let Some(io_error) = current.downcast_ref::<std::io::Error>() {
            return Some(io_error.kind());
        }
        source = current.source();
    }
    None
}

fn classify_catalog_status(endpoint: &Endpoint, status: StatusCode) -> Result<()> {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        tracing::warn!(
            host = ?endpoint.host(),
            port = ?endpoint.port(),
            status = u64::from(status.as_u16()),
            "banto-hub rejected the catalog request as unauthorized"
        );
        Err(Error::new(ErrorKind::Unauthorized))
    } else if status.is_redirection() {
        tracing::warn!(
            host = ?endpoint.host(),
            port = ?endpoint.port(),
            status = u64::from(status.as_u16()),
            "banto-hub catalog response was a redirect; redirects are not followed"
        );
        Err(Error::new(ErrorKind::InvalidEndpoint))
    } else if !status.is_success() {
        tracing::warn!(
            host = ?endpoint.host(),
            port = ?endpoint.port(),
            status = u64::from(status.as_u16()),
            "banto-hub catalog request failed"
        );
        Err(Error::new(ErrorKind::CatalogUnavailable))
    } else {
        Ok(())
    }
}

fn classify_values_status(endpoint: &Endpoint, status: StatusCode) -> Result<()> {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        tracing::warn!(
            host = ?endpoint.host(),
            port = ?endpoint.port(),
            status = u64::from(status.as_u16()),
            "banto-hub rejected the values request as unauthorized"
        );
        Err(Error::new(ErrorKind::Unauthorized))
    } else if status.is_redirection() {
        tracing::warn!(
            host = ?endpoint.host(),
            port = ?endpoint.port(),
            status = u64::from(status.as_u16()),
            "banto-hub values response was a redirect; redirects are not followed"
        );
        Err(Error::new(ErrorKind::InvalidEndpoint))
    } else if !status.is_success() {
        tracing::warn!(
            host = ?endpoint.host(),
            port = ?endpoint.port(),
            status = u64::from(status.as_u16()),
            "banto-hub values request failed"
        );
        Err(Error::new(ErrorKind::Transport))
    } else {
        Ok(())
    }
}

impl fmt::Debug for RestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestClient")
            .field("endpoint", &self.endpoint)
            .field("ping_interval", &self.ping_interval)
            .field("pong_timeout", &self.pong_timeout)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;
    use crate::{Endpoint, ErrorKind, SecretApiKey};

    fn test_secret() -> String {
        ["test", "-", "secret", "-", "opaque"].concat()
    }
    const CATALOG: &str = r#"{"revision":1,"run_id":2,"collection_mode":"configured","tags":[]}"#;
    const VALUES: &str =
        r#"{"revision":1,"t":3,"run_id":2,"collection_mode":"configured","values":[]}"#;

    fn server(status: u16, body: &'static str) -> (String, thread::JoinHandle<String>) {
        server_with_headers(status, body, None, body.len())
    }

    fn server_with_headers(
        status: u16,
        body: &'static str,
        location: Option<&'static str>,
        content_length: usize,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            loop {
                let count = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..count]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let location_header = location
                .map(|value| format!("Location: {value}\r\n"))
                .unwrap_or_default();
            let response = format!(
                "HTTP/1.1 {status} Test\r\n{location_header}Content-Length: {content_length}\r\nConnection: close\r\n\r\n{body}",
            );
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (address, handle)
    }

    fn client(address: String) -> RestClient {
        RestClient::new(
            Endpoint::new(format!("{address}/private-prefix")).unwrap(),
            SecretApiKey::new(test_secret()).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn catalog_and_values_are_deserialized_and_query_is_encoded() {
        let (address, catalog_server) = server(200, CATALOG);
        assert_eq!(client(address).fetch_catalog().await.unwrap().revision, 1);
        let request = catalog_server.join().unwrap();
        assert!(request.contains("GET /private-prefix/api/v1/tags HTTP/1.1"));
        assert!(request.contains(&format!("authorization: Bearer {}", test_secret())));

        let (address, values_server) = server(200, VALUES);
        assert_eq!(
            client(address)
                .fetch_values(&["room A", "line/2"])
                .await
                .unwrap()
                .revision,
            1
        );
        assert!(values_server
            .join()
            .unwrap()
            .contains("GET /private-prefix/api/v1/values?tags=room+A%2Cline%2F2 HTTP/1.1"));
    }

    #[tokio::test]
    async fn status_capabilities_decide_write_contract_support() {
        let (address, handle) = server(
            200,
            r#"{"version":"0.3.0","capabilities":["write_contract_v1","x"],"extra":1}"#,
        );
        let status = client(address).fetch_status().await.unwrap();
        assert!(status.supports_write_contract());
        assert!(status.has_capability("x"));
        assert!(handle
            .join()
            .unwrap()
            .contains("GET /private-prefix/api/v1/status HTTP/1.1"));

        // An older Hub omits the field: unsupported.
        let (address, handle) = server(200, r#"{"version":"0.3.0-alpha.2"}"#);
        let status = client(address).fetch_status().await.unwrap();
        assert!(status.capabilities.is_empty());
        assert!(!status.supports_write_contract());
        assert_eq!(status.hub_id, None);
        handle.join().unwrap();

        // #1295: a Hub that reports its id.
        let (address, handle) = server(
            200,
            r#"{"version":"0.3.0","hub_id":"0b1f9c1e-5d5a-4d57-8f0e-3b1a2c4d5e6f"}"#,
        );
        let status = client(address).fetch_status().await.unwrap();
        assert_eq!(
            status.hub_id.as_deref(),
            Some("0b1f9c1e-5d5a-4d57-8f0e-3b1a2c4d5e6f")
        );
        handle.join().unwrap();

        for (code, kind) in [
            (401, ErrorKind::Unauthorized),
            (403, ErrorKind::Unauthorized),
            (500, ErrorKind::CatalogUnavailable),
        ] {
            let (address, handle) = server(code, "{}");
            assert_eq!(
                client(address).fetch_status().await.unwrap_err().kind(),
                kind
            );
            handle.join().unwrap();
        }

        let (address, handle) = server(200, "not json");
        assert_eq!(
            client(address).fetch_status().await.unwrap_err().kind(),
            ErrorKind::ProtocolError
        );
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn empty_selection_is_explicit_and_comma_names_fail_closed_before_io() {
        let (address, handle) = server(200, VALUES);
        client(address).fetch_values(&[]).await.unwrap();
        assert!(handle.join().unwrap().contains("/values?tags= HTTP/1.1"));

        let error = client("http://127.0.0.1:1".to_owned())
            .fetch_values(&["ambiguous,name"])
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidTagSelection);
    }

    #[tokio::test]
    async fn status_and_protocol_errors_are_stably_classified() {
        for (status, kind) in [
            (401, ErrorKind::Unauthorized),
            (403, ErrorKind::Unauthorized),
            (500, ErrorKind::CatalogUnavailable),
        ] {
            let (address, handle) = server(status, CATALOG);
            assert_eq!(
                client(address).fetch_catalog().await.unwrap_err().kind(),
                kind
            );
            assert!(handle
                .join()
                .unwrap()
                .contains("GET /private-prefix/api/v1/tags HTTP/1.1"));
        }
        let (address, handle) = server_with_headers(
            302,
            "secret-body-token",
            Some("http://127.0.0.1:1/redirect-target"),
            "secret-body-token".len(),
        );
        let error = client(address).fetch_catalog().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidEndpoint);
        let error_debug = format!("{error:?}");
        let error_display = error.to_string();
        assert!(!error_debug.contains("secret-body-token"));
        assert!(!error_debug.contains("private-prefix"));
        assert!(!error_display.contains("secret-body-token"));
        assert!(!error_display.contains("private-prefix"));
        assert!(handle.join().is_ok());

        let (address, _) = server_with_headers(
            302,
            "redirect-body",
            Some("http://127.0.0.1:1/redirect-target"),
            "redirect-body".len(),
        );
        assert_eq!(
            client(address)
                .fetch_values(&["tag"])
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidEndpoint
        );

        for status in [401, 403] {
            let (address, _) = server(status, VALUES);
            assert_eq!(
                client(address)
                    .fetch_values(&["tag"])
                    .await
                    .unwrap_err()
                    .kind(),
                ErrorKind::Unauthorized
            );
        }
        let (address, _) = server(500, VALUES);
        assert_eq!(
            client(address)
                .fetch_values(&["tag"])
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::Transport
        );
        let (address, _) = server(200, "not-json");
        assert_eq!(
            client(address).fetch_catalog().await.unwrap_err().kind(),
            ErrorKind::ProtocolError
        );

        let (address, handle) = server_with_headers(200, "secret-malformed-body", None, 999);
        let error = client(address).fetch_catalog().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);
        let error_debug = format!("{error:?}");
        let error_display = error.to_string();
        assert!(!error_debug.contains("secret-malformed-body"));
        assert!(!error_debug.contains("private-prefix"));
        assert!(!error_display.contains("secret-malformed-body"));
        assert!(!error_display.contains("private-prefix"));
        assert!(handle.join().is_ok());
    }

    #[tokio::test]
    async fn secret_path_and_body_are_redacted_from_public_surfaces() {
        let endpoint = Endpoint::new("http://example.test/private-prefix").unwrap();
        let client = RestClient::new(endpoint, SecretApiKey::new(test_secret()).unwrap()).unwrap();
        let debug = format!("{client:?}");
        assert!(!debug.contains(&test_secret()) && !debug.contains("private-prefix"));
        assert!(!Error::new(ErrorKind::ProtocolError)
            .to_string()
            .contains("not-json"));
    }

    #[tokio::test]
    async fn write_failed_502_carries_the_hub_detail() {
        let (address, hub) = server(
            502,
            r#"{"error":"write_failed","detail":"secret text","audit_id":9,"correlation_id":"c-1"}"#,
        );
        let error = client(address)
            .write_tag(
                "plc.g.t",
                RequestedValue::Bool(true),
                WriteOptions::default().with_correlation_id("c-1"),
            )
            .await
            .unwrap_err();
        hub.join().unwrap();
        assert_eq!(error.kind(), ErrorKind::WriteFailed);
        let detail = error.write_detail().unwrap();
        assert_eq!(detail.code(), Some("write_failed"));
        assert_eq!(detail.audit_id(), Some(9));
        assert_eq!(detail.correlation_id(), Some("c-1"));
        assert!(!format!("{error:?}").contains("secret text"));

        // A failure before any response carries no detail.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let error = client(address)
            .write_tag(
                "plc.g.t",
                RequestedValue::Bool(true),
                WriteOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(error.write_detail().is_none());
    }

    #[tokio::test]
    async fn connection_failure_is_transport() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert_eq!(
            client(address).fetch_catalog().await.unwrap_err().kind(),
            ErrorKind::Transport
        );
    }

    /// #589: the per-request bound is opt-in. A peer that accepts and never
    /// answers (the listener stays bound but never responds; the kernel
    /// completes the handshake from its backlog) fails the opted-in client
    /// as `transport`, while the default client keeps waiting so that a
    /// caller's own outer deadline - and its timeout reason - still wins.
    #[tokio::test]
    async fn request_timeout_is_opt_in_and_bounds_a_silent_peer() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let endpoint = || Endpoint::new(format!("{address}/private-prefix")).unwrap();
        let secret = || SecretApiKey::new(test_secret()).unwrap();

        let bounded =
            RestClient::with_request_timeout(endpoint(), secret(), Duration::from_millis(200))
                .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(10), bounded.fetch_catalog())
            .await
            .expect("the opted-in bound must end the call")
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);

        let unbounded = RestClient::new(endpoint(), secret()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(700), unbounded.fetch_catalog())
                .await
                .is_err(),
            "the default client must not impose its own limit"
        );
        drop(listener);
    }

    #[tokio::test]
    async fn connection_refused_diagnostic_omits_secret_and_path() {
        let (log, _guard) = crate::test_support::capture();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let error = client(address).fetch_catalog().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Transport);
        assert!(!log.contains(&test_secret()));
        assert!(!log.contains("private-prefix"));
        // The diagnostic exists and carries the operation name, so this test
        // would fail if the logging call were ever silently dropped.
        assert!(log.contains("fetch_catalog"));
    }

    #[tokio::test]
    async fn unauthorized_diagnostic_omits_secret_and_path() {
        let (log, _guard) = crate::test_support::capture();
        let (address, handle) = server(401, "");
        let error = client(address).fetch_catalog().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Unauthorized);
        assert!(!log.contains(&test_secret()));
        assert!(!log.contains("private-prefix"));
        assert!(log.contains("401"));
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn malformed_json_diagnostic_omits_body_secret_and_path() {
        let (log, _guard) = crate::test_support::capture();
        let (address, handle) = server(200, "not-json-super-secret-body");
        let error = client(address).fetch_catalog().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::ProtocolError);
        assert!(!log.contains("not-json-super-secret-body"));
        assert!(!log.contains(&test_secret()));
        assert!(!log.contains("private-prefix"));
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn redirect_diagnostic_omits_location_secret_and_path() {
        let (log, _guard) = crate::test_support::capture();
        let (address, handle) = server_with_headers(
            302,
            "secret-body-token",
            Some("http://127.0.0.1:1/redirect-target"),
            "secret-body-token".len(),
        );
        let error = client(address).fetch_catalog().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidEndpoint);
        assert!(!log.contains("secret-body-token"));
        assert!(!log.contains(&test_secret()));
        assert!(!log.contains("private-prefix"));
        assert!(!log.contains("redirect-target"));
        handle.join().unwrap();
    }
}
