//! Session-type drivers: the driver owns its I/O
//! (docs/hub/driver/banto-driver-api-design.md §5).
//!
//! For protocols whose client library does framing and I/O together (OPC UA,
//! a database, the `push` receiver of external-db-design §9.5), the driver
//! connects by itself and returns a [`Session`]. Since R2b-3a-2 the broker
//! (`banto-broker`) runs every connection on one: **`Err` means the
//! connection is unusable** (the host drops it and reconnects with backoff),
//! and `Ok` carries exactly one result per request, in request order, with
//! per-item failures as [`ItemError`].
//!
//! The API has no tokio dependency: futures are hand-boxed [`BoxFuture`]s
//! (the same definition as `banto_plc::BoxFuture`), and the host runs
//! [`SessionDriver::connect`] on its own runtime, so an implementation may
//! call `tokio::spawn` directly.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::driver::DriverBase;
use crate::error::{FatalError, ItemError};
use crate::settings::Settings;
use crate::types::{Reading, TagSpec, TogetherRead, TogetherWrite, Value, WriteItem};

/// A boxed, `Send` future - what keeps [`SessionDriver`] and [`Session`]
/// object-safe. The same definition as `banto_plc::BoxFuture`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the host tells a driver when connecting. No runtime handle (tokio
/// is not part of the API).
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct ConnectContext {
    /// The host's key for this connection (for logs).
    pub connection_key: String,
    /// How long establishing the connection may take.
    pub connect_timeout: Duration,
    /// How long one request may wait for its response.
    pub response_timeout: Duration,
}

impl ConnectContext {
    /// A context for `connection_key` with the two timeouts.
    pub fn new(
        connection_key: impl Into<String>,
        connect_timeout: Duration,
        response_timeout: Duration,
    ) -> Self {
        ConnectContext {
            connection_key: connection_key.into(),
            connect_timeout,
            response_timeout,
        }
    }
}

/// A session-type driver (design §5).
pub trait SessionDriver: DriverBase {
    /// Connect and return the live session. Failure is fatal (the host backs
    /// off and retries). `'static` for the same reason as
    /// `banto_broker::Connector`: the attempt runs on its own task.
    fn connect(
        &self,
        settings: &Settings,
        cx: ConnectContext,
    ) -> BoxFuture<'static, Result<Box<dyn Session>, FatalError>>;
}

/// One live connection (what `banto-broker`'s job loop runs since R2b-3a-2).
/// Owned by one host task, which serializes reads and writes (`&mut self`).
pub trait Session: Send + 'static {
    /// Whether a previous operation already established that this session
    /// cannot be used again. Inspect local state only, without I/O. The host
    /// can then refuse a new write before sending it and reconnect, preserving
    /// the previous operation's per-item results. `false` makes no guarantee
    /// that the next operation will succeed.
    fn is_broken(&self) -> bool {
        false
    }

    /// Reacquire device evidence on the existing physical session before a
    /// new diagnostic attempt. Old drivers have no optional diagnostics.
    fn refresh_diagnostic<'a>(&'a mut self) -> BoxFuture<'a, Result<(), FatalError>> {
        Box::pin(async { Ok(()) })
    }

    /// Optional read-only diagnostic on the same connection as normal reads.
    /// `None` means the driver has no diagnostic contract, not an unlimited
    /// range or successful validation.
    fn diagnose_batch<'a>(
        &'a mut self,
        _specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Option<crate::DiagnosticReport>, FatalError>> {
        Box::pin(async { Ok(None) })
    }

    /// Optional PLC clock set on the same connection as normal reads and
    /// writes (WIT `clock-v1`). `None` means the driver has no clock
    /// contract (or this connection may not write), not a successful set.
    /// `Some(Err)` is the device's or driver's refusal and keeps the
    /// connection; `Err` is connection-fatal, and the outcome of a fatal or
    /// abandoned set is unknown (the clock may already have changed).
    fn set_clock<'a>(
        &'a mut self,
        _time: crate::CivilTime,
    ) -> BoxFuture<'a, Result<Option<Result<(), ItemError>>, FatalError>> {
        Box::pin(async { Ok(None) })
    }

    /// Optional PLC clock read on the same connection as normal reads and
    /// writes (WIT `clock-read-v1`). It writes nothing, so it is offered on
    /// a read-only connection as well. `None` means the driver has no clock
    /// read contract, nothing was sent. `Some(Err)` is the device's or
    /// driver's refusal and keeps the connection; `Err` is connection-fatal.
    fn read_clock(
        &mut self,
    ) -> BoxFuture<'_, Result<Option<Result<crate::CivilTime, ItemError>>, FatalError>> {
        Box::pin(async { Ok(None) })
    }

    /// Apply a diagnostic only after its caller has accepted the complete
    /// report. A timed-out or superseded diagnostic must have no read effect.
    fn accept_diagnostic(&mut self, _specs: &[TagSpec], _report: &crate::DiagnosticReport) {}

    /// Drop a previously accepted diagnostic when publication lost its
    /// catalog/driver generation race.
    fn discard_diagnostic(&mut self) {}

    /// Read `specs`. `Ok` has `specs.len()` results in `specs` order; `Err`
    /// is connection-fatal.
    fn read_batch<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Vec<Result<Value, ItemError>>, FatalError>>;

    /// Read `specs` with a quality and a source time per value (design
    /// `docs/chronogazer/opcua-client-design.md` §3.6).
    ///
    /// Same contract as [`read_batch`](Self::read_batch): `Ok` has
    /// `specs.len()` results in `specs` order, and `Err` is a per-connection
    /// failure. An item that has no value (a Bad status) is an `Err`
    /// [`ItemError`]; an item with a usable but doubtful value is an `Ok`
    /// [`Reading`] with [`ReadQuality::Uncertain`](crate::ReadQuality).
    ///
    /// The default calls [`read_batch`](Self::read_batch) and wraps each
    /// `Ok(value)` as a Good reading with no source time (`Err` passes
    /// through). A driver that overrides this must agree with `read_batch`
    /// on every Good item (same value, same order) and on every `Err`; the
    /// one allowed difference is an Uncertain item with a value, which is an
    /// `Ok(Reading)` with `ReadQuality::Uncertain` here and an `ItemError`
    /// from `read_batch` (which has no quality, so it must not hand the value
    /// over as if it were Good). The periodic collection calls this method;
    /// `read_batch` remains for callers without quality (read-now, the
    /// connection test).
    fn read_batch_detailed<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Vec<Result<Reading, ItemError>>, FatalError>> {
        Box::pin(async move {
            let items = self.read_batch(specs).await?;
            Ok(items.into_iter().map(|r| r.map(Reading::good)).collect())
        })
    }

    /// Read `specs` only if one request and its one response give every value
    /// (#1670). `None` means the driver has no such contract, nothing was
    /// sent. `Some(NotOneRequest)` means these tags need more than one
    /// request, nothing was sent. `Err` is connection-fatal.
    ///
    /// In `Some(Read)` the results are `specs.len()`, in `specs` order. When a
    /// tag cannot be read at all (no request can carry it), nothing is sent:
    /// that tag has its own [`ItemError`] and every other tag is
    /// [`ItemError::Rejected`].
    ///
    /// The values come from one request and one response. That they are from
    /// the same scan of the device's program is **not** promised.
    fn read_batch_together<'a>(
        &'a mut self,
        _specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Option<TogetherRead>, FatalError>> {
        Box::pin(async { Ok(None) })
    }

    /// Write `items`, with the same contract as
    /// [`read_batch`](Self::read_batch). The default refuses with
    /// [`FatalError::Protocol`] (a read-only driver).
    fn write_batch<'a>(
        &'a mut self,
        _items: &'a [WriteItem],
    ) -> BoxFuture<'a, Result<Vec<Result<(), ItemError>>, FatalError>> {
        Box::pin(async {
            Err(FatalError::Protocol(
                "このドライバは書き込みに対応していません".into(),
            ))
        })
    }

    /// Write all of `items` with one write request, or none of them (#1668).
    /// `None` means the driver has no such contract, nothing was sent.
    /// Reads before and after the write are separate requests.
    ///
    /// `may_write` is called exactly once, right before the write request is
    /// sent; `false` sends nothing and gives [`TogetherWrite::Held`]. It is
    /// not called when there is no write to send.
    ///
    /// `Err` is connection-fatal. If `may_write` had returned `true`, the
    /// values may have been written; if it had not been called, the write
    /// was not sent.
    ///
    /// That the values reach the same scan of the device's program is **not**
    /// promised.
    fn write_batch_together<'a>(
        &'a mut self,
        _items: &'a [WriteItem],
        _may_write: &'a mut (dyn FnMut() -> bool + Send),
    ) -> BoxFuture<'a, Result<Option<TogetherWrite>, FatalError>> {
        Box::pin(async { Ok(None) })
    }

    /// Close the connection gracefully. Called once, when the host task
    /// stops; never concurrently with a read or write.
    fn disconnect(&mut self) -> BoxFuture<'_, ()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};

    /// Polls a future that never actually waits (std only; no runtime).
    fn block_on_ready<T>(mut fut: BoxFuture<'_, T>) -> T {
        let mut cx = Context::from_waker(Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("future was not ready"),
        }
    }

    struct ReadOnly;

    impl Session for ReadOnly {
        fn read_batch<'a>(
            &'a mut self,
            specs: &'a [TagSpec],
        ) -> BoxFuture<'a, Result<Vec<Result<Value, ItemError>>, FatalError>> {
            Box::pin(async move { Ok(specs.iter().map(|_| Ok(Value::Bit(true))).collect()) })
        }
        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    #[test]
    fn connect_context_new() {
        let cx = ConnectContext::new("c1", Duration::from_secs(3), Duration::from_millis(500));
        assert_eq!(cx.connection_key, "c1");
        assert_eq!(cx.connect_timeout, Duration::from_secs(3));
        assert_eq!(cx.response_timeout, Duration::from_millis(500));
    }

    #[test]
    fn default_write_batch_refuses_and_the_trait_is_object_safe() {
        let mut s: Box<dyn Session> = Box::new(ReadOnly);
        assert!(matches!(
            block_on_ready(s.write_batch(&[])),
            Err(FatalError::Protocol(_))
        ));
        assert_eq!(block_on_ready(s.read_batch(&[])), Ok(Vec::new()));
        block_on_ready(s.disconnect());
    }

    #[test]
    fn default_set_clock_has_no_contract_and_the_trait_stays_object_safe() {
        let mut s: Box<dyn Session> = Box::new(ReadOnly);
        let time = crate::CivilTime::new(2026, 11, 7, 9, 5, 30);
        assert_eq!(block_on_ready(s.set_clock(time)), Ok(None));
        assert_eq!(block_on_ready(s.diagnose_batch(&[])), Ok(None));
    }

    #[test]
    fn default_read_clock_has_no_contract() {
        let mut s: Box<dyn Session> = Box::new(ReadOnly);
        assert_eq!(block_on_ready(s.read_clock()), Ok(None));
    }

    #[test]
    fn default_read_batch_together_has_no_contract() {
        let mut s: Box<dyn Session> = Box::new(ReadOnly);
        assert_eq!(block_on_ready(s.read_batch_together(&[])), Ok(None));
    }

    #[test]
    fn default_write_batch_together_has_no_contract() {
        let mut s: Box<dyn Session> = Box::new(ReadOnly);
        let mut may_write = || panic!("nothing to send");
        assert_eq!(
            block_on_ready(s.write_batch_together(&[], &mut may_write)),
            Ok(None)
        );
    }

    #[test]
    fn default_read_batch_detailed_wraps_good_without_time_and_passes_errors() {
        struct Mixed(bool);
        impl Session for Mixed {
            fn read_batch<'a>(
                &'a mut self,
                specs: &'a [TagSpec],
            ) -> BoxFuture<'a, Result<Vec<Result<Value, ItemError>>, FatalError>> {
                let fail = self.0;
                Box::pin(async move {
                    if fail {
                        return Err(FatalError::Protocol("down".into()));
                    }
                    Ok(specs
                        .iter()
                        .enumerate()
                        .map(|(i, _)| {
                            if i == 1 {
                                Err(ItemError::Rejected("bad".into()))
                            } else {
                                Ok(Value::F64(i as f64))
                            }
                        })
                        .collect())
                })
            }
            fn disconnect(&mut self) -> BoxFuture<'_, ()> {
                Box::pin(async {})
            }
        }
        let spec = |n: u16| {
            TagSpec::new(
                crate::DriverAddress::new(
                    crate::DriverId::new("t").unwrap(),
                    format!("D{n}"),
                    "D",
                    true,
                    1,
                ),
                crate::TagKind::numeric(crate::DataType::U16),
            )
        };
        let specs = [spec(0), spec(1), spec(2)];
        let mut s: Box<dyn Session> = Box::new(Mixed(false));
        let got = block_on_ready(s.read_batch_detailed(&specs)).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], Ok(Reading::good(Value::F64(0.0))));
        assert_eq!(got[0].as_ref().unwrap().quality, crate::ReadQuality::Good);
        assert_eq!(got[0].as_ref().unwrap().source_time_ms, None);
        assert_eq!(got[1], Err(ItemError::Rejected("bad".into())));
        assert_eq!(got[2], Ok(Reading::good(Value::F64(2.0))));
        let mut s: Box<dyn Session> = Box::new(Mixed(true));
        assert!(matches!(
            block_on_ready(s.read_batch_detailed(&specs)),
            Err(FatalError::Protocol(_))
        ));
    }
}
