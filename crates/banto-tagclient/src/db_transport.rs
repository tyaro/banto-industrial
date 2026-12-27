//! One HTTP/1.1 request on one fresh connection, for [`crate::db_command`]
//! (#1692).
//!
//! `reqwest` hides the moment between "connected" and "sending", and may
//! resend on its own, so this module drives hyper's HTTP/1 connection
//! directly:
//!
//! 1. Name resolution, TCP and TLS, all under one time limit.
//! 2. The caller's confirmation, while the idle connection is watched.
//! 3. The request, once, and the response, under one time limit.
//!
//! **"Not sent" is not derived from an error kind.** [`Tracked`] sits between
//! hyper and the TCP/TLS stream and records the first write hyper makes. Only
//! when hyper never wrote, and the connection has been dropped so that it
//! cannot write any more, is a failure reported as not sent. A TLS handshake
//! happens below [`Tracked`] and is not a request. TLS early data is off
//! (rustls' default), so no request byte travels in a handshake either.
//!
//! The connection is polled inside the caller's future and no task is
//! spawned: dropping the future closes the connection, and nothing goes on
//! in the background.

use std::future::{poll_fn, Future};
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Incoming};
use hyper::client::conn::http1;
use hyper::{Request, StatusCode, Uri};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioIo;
use rustls::client::Resumption;
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{timeout, timeout_at, Instant};
use tokio_rustls::TlsConnector;
use tower_service::Service;

use crate::db_command::{DbNotSentReason, DbUnknownReason};
use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::pinned_tls::PinnedHubTls;

/// Why there is no complete response.
#[derive(Debug)]
pub(crate) enum Failure {
    /// No byte of the request was written, and none will be.
    NotSent(DbNotSentReason),
    /// Anything after the first byte.
    Unknown(DbUnknownReason),
}

pub(crate) struct Transport {
    connector: HttpConnector,
    origin: Uri,
    tls: Option<(TlsConnector, ServerName<'static>)>,
}

impl Transport {
    pub(crate) fn new(endpoint: &Endpoint, pins: Option<&PinnedHubTls>) -> Result<Self> {
        let invalid = || Error::new(ErrorKind::InvalidEndpoint);
        let origin = format!("{}://{}", endpoint.scheme(), authority(endpoint)?)
            .parse()
            .map_err(|_| invalid())?;
        let tls = if endpoint.scheme() == "https" {
            let host = endpoint.host().ok_or_else(invalid)?;
            let host = host.trim_start_matches('[').trim_end_matches(']');
            let name = ServerName::try_from(host.to_owned()).map_err(|_| invalid())?;
            let mut config = match pins {
                Some(pins) => (*pins.rustls_config()).clone(),
                None => platform_config()?,
            };
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            // Every connection verifies the certificate again.
            config.resumption = Resumption::disabled();
            Some((TlsConnector::from(Arc::new(config)), name))
        } else {
            None
        };
        let mut connector = HttpConnector::new();
        connector.enforce_http(false);
        connector.set_nodelay(true);
        Ok(Self {
            connector,
            origin,
            tls,
        })
    }

    async fn connect(&self) -> std::result::Result<Box<dyn Stream>, DbNotSentReason> {
        let tcp = self
            .connector
            .clone()
            .call(self.origin.clone())
            .await
            .map_err(|_| DbNotSentReason::Connect)?
            .into_inner();
        match &self.tls {
            // Plain HTTP: the name may have led to another PC, so check where
            // the connection really goes before anything is written.
            None => match tcp.peer_addr() {
                Ok(peer) if peer.ip().to_canonical().is_loopback() => Ok(Box::new(tcp)),
                _ => Err(DbNotSentReason::Connect),
            },
            Some((tls, name)) => match tls.connect(name.clone(), tcp).await {
                Ok(stream) => Ok(Box::new(stream)),
                Err(_) => Err(DbNotSentReason::Tls),
            },
        }
    }

    /// Connect, ask `confirm` once, then send `request` once and read a
    /// response of at most `limit` bytes.
    pub(crate) async fn exchange<C, Fut>(
        &self,
        request: Request<String>,
        connect_limit: Duration,
        response_limit: Duration,
        limit: usize,
        confirm: C,
    ) -> std::result::Result<(StatusCode, Vec<u8>), Failure>
    where
        C: FnOnce() -> Fut + Send,
        Fut: Future<Output = bool> + Send,
    {
        let not_sent = |reason| Err(Failure::NotSent(reason));
        let stream = match timeout(connect_limit, self.connect()).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(reason)) => return not_sent(reason),
            Err(_) => return not_sent(DbNotSentReason::ConnectTimeout),
        };
        let written = Arc::new(AtomicBool::new(false));
        let io = TokioIo::new(Tracked {
            stream,
            written: written.clone(),
        });
        // Sets up hyper's state only; no I/O.
        let Ok((mut sender, connection)) = http1::handshake(io).await else {
            return not_sent(DbNotSentReason::Connect);
        };
        let mut driver = Driver(Some(connection));

        if !driver.run(confirm()).await {
            return not_sent(DbNotSentReason::Cancelled);
        }
        let deadline = Instant::now() + response_limit;
        // Queues the request; the first poll of `driver` below writes it. If
        // the connection has already ended, hyper hands it back unwritten.
        let response = sender.try_send_request(request);
        let result = timeout_at(deadline, async {
            let response = driver
                .run(response)
                .await
                .map_err(|_| DbUnknownReason::ConnectionLost)?;
            let status = response.status();
            let body = read_body(&mut driver, response.into_body(), limit).await?;
            Ok((status, body))
        })
        .await
        .unwrap_or(Err(DbUnknownReason::ResponseTimeout));

        // From here on nothing can write, so `written` is final.
        drop(driver);
        result.map_err(|reason| {
            if reason == DbUnknownReason::ConnectionLost && !written.load(Ordering::SeqCst) {
                Failure::NotSent(DbNotSentReason::ConnectionLost)
            } else {
                Failure::Unknown(reason)
            }
        })
    }
}

/// `host[:port]`, also used as the `Host` header.
pub(crate) fn authority(endpoint: &Endpoint) -> Result<String> {
    let host = endpoint
        .host()
        .ok_or_else(|| Error::new(ErrorKind::InvalidEndpoint))?;
    Ok(match endpoint.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// The operating system's trust, as `RestClient` uses without a pin.
fn platform_config() -> Result<ClientConfig> {
    let failed = |_| {
        tracing::warn!("failed to build the banto-hub DB client TLS configuration");
        Error::new(ErrorKind::Transport)
    };
    let provider = Arc::new(banto_tls_provider::ring_provider());
    let verifier = rustls_platform_verifier::Verifier::new(provider.clone()).map_err(failed)?;
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(failed)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

async fn read_body(
    driver: &mut Driver,
    mut body: Incoming,
    limit: usize,
) -> std::result::Result<Vec<u8>, DbUnknownReason> {
    let mut buffer = Vec::new();
    while let Some(frame) = driver
        .run(poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)))
        .await
    {
        let frame = frame.map_err(|_| DbUnknownReason::ConnectionLost)?;
        if let Ok(data) = frame.into_data() {
            if buffer.len() + data.len() > limit {
                return Err(DbUnknownReason::ResponseTooLarge);
            }
            buffer.extend_from_slice(&data);
        }
    }
    Ok(buffer)
}

/// The connection, polled together with whatever is being awaited. `None`
/// once it ended (dropping it delivers hyper's error to a waiting request).
struct Driver(Option<http1::Connection<TokioIo<Tracked>, String>>);

impl Driver {
    async fn run<F: Future>(&mut self, future: F) -> F::Output {
        let mut future = pin!(future);
        poll_fn(|cx| {
            // The connection first: a close that is already visible is seen
            // before the confirmation's answer is acted on.
            if let Some(connection) = &mut self.0 {
                if Pin::new(connection).poll(cx).is_ready() {
                    self.0 = None;
                }
            }
            future.as_mut().poll(cx)
        })
        .await
    }
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// Records that hyper started to write (before the write is attempted).
struct Tracked {
    stream: Box<dyn Stream>,
    written: Arc<AtomicBool>,
}

impl AsyncRead for Tracked {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

/// `poll_write_vectored` keeps its default, which goes through `poll_write`.
impl AsyncWrite for Tracked {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.written.store(true, Ordering::SeqCst);
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
