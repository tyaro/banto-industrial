//! 記憶上の通信路で、期限・契約違反・致命後の破棄を実通信と同じ実行系に通す。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use banto_driver_api::{
    AddressError, Capabilities, DataType, DriverAddress, DriverBase, DriverDescriptor, DriverId,
    FieldError, Planned, StringEncoding, TagKind,
};

use super::*;

const T: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Stats {
    sends: AtomicUsize,
    closes: AtomicUsize,
    transport_drops: AtomicUsize,
    conn_drops: AtomicUsize,
    writes: AtomicUsize,
    clock_calls: AtomicUsize,
    clock_read_calls: AtomicUsize,
}

#[derive(Default)]
struct Recorder(Mutex<Vec<EngineEvent>>);
impl EngineEvents for Recorder {
    fn record(&self, event: EngineEvent) {
        self.0.lock().unwrap().push(event);
    }
}
impl Recorder {
    fn has(&self, check: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, EngineEvent::Violation { check: c, .. } if *c == check))
    }
}

struct Wire {
    stats: Arc<Stats>,
    send_delay: Duration,
    recv_delay: Duration,
    chunks: VecDeque<Vec<u8>>,
    pending_send: bool,
    pending_close: bool,
    zero_recv: bool,
    /// 送信を始めた時刻・返った時刻と受信が返った時刻（止めた時計の Instant）。
    log: Log,
    tx_time: Duration,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    SendStart,
    SendReturned,
    Recv,
    Close,
}
impl Wire {
    fn new(stats: Arc<Stats>) -> Self {
        Self {
            stats,
            send_delay: Duration::ZERO,
            recv_delay: Duration::ZERO,
            chunks: VecDeque::new(),
            pending_send: false,
            pending_close: false,
            zero_recv: false,
            log: Arc::default(),
            tx_time: Duration::ZERO,
        }
    }
}
impl Drop for Wire {
    fn drop(&mut self) {
        self.stats.transport_drops.fetch_add(1, Ordering::SeqCst);
    }
}
impl Transport for Wire {
    fn tx_time(&self, len: usize) -> Duration {
        self.tx_time * len as u32
    }
    fn send<'a>(&'a mut self, _bytes: &'a [u8]) -> BoxFuture<'a, Result<(), FatalError>> {
        Box::pin(async move {
            self.stats.sends.fetch_add(1, Ordering::SeqCst);
            self.log
                .lock()
                .unwrap()
                .push((Kind::SendStart, Instant::now()));
            if self.pending_send {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(self.send_delay).await;
            self.log
                .lock()
                .unwrap()
                .push((Kind::SendReturned, Instant::now()));
            Ok(())
        })
    }
    fn recv<'a>(&'a mut self, buf: &'a mut Vec<u8>) -> BoxFuture<'a, Result<usize, FatalError>> {
        Box::pin(async move {
            if self.zero_recv {
                return Ok(0);
            }
            tokio::time::sleep(self.recv_delay).await;
            let bytes = self.chunks.pop_front().unwrap_or_else(|| vec![7]);
            let n = bytes.len();
            buf.extend(bytes);
            self.log.lock().unwrap().push((Kind::Recv, Instant::now()));
            Ok(n)
        })
    }
    fn discard_input(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            panic!("TCP の致命後は破棄せず閉じる");
        })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.stats.closes.fetch_add(1, Ordering::SeqCst);
            self.log.lock().unwrap().push((Kind::Close, Instant::now()));
            if self.pending_close {
                std::future::pending::<()>().await;
            }
        })
    }
}

#[derive(Clone)]
struct Conn {
    stats: Arc<Stats>,
    step: Step,
    plan: Option<Vec<Planned>>,
    /// `None` なら `plan_read` と同じ（trait の既定）。
    plan_together: Option<Vec<Planned>>,
    raw: RawValue,
    decode_count: Option<usize>,
    handshake_steps: usize,
    handshake_sent: usize,
    write_steps: usize,
    write_sent: usize,
    done_count: Option<usize>,
    write_covers: Vec<u32>,
    /// `write_together_next` の答え（順に 1 つずつ。最後の答えを繰り返す）。
    /// 空なら trait の既定。
    together: Vec<TogetherProgress>,
    together_sent: usize,
    check: Option<FrameCheck>,
    error: Option<(&'static str, FatalError)>,
    farewell: bool,
    gap: Duration,
    unplanned_reason: Option<String>,
    clock_supported: bool,
    clock_steps: usize,
    /// `Some` なら各 step を `SendAfter(待ち, ..)` で返す。
    clock_wait: Option<Duration>,
    clock_sent: usize,
    clock_result: Result<(), ItemError>,
    /// `set_clock_next` が受け取った（時刻, 前の応答があったか）。
    clock_seen: Arc<Mutex<Vec<(CivilTime, bool)>>>,
    clock_read_supported: bool,
    clock_read_steps: usize,
    clock_read_sent: usize,
    clock_read_result: Result<CivilTime, ItemError>,
    /// `read_clock_next` が受け取った「前の応答があったか」。
    clock_read_seen: Arc<Mutex<Vec<bool>>>,
}
impl Conn {
    fn new(stats: Arc<Stats>) -> Self {
        Self {
            stats,
            step: Step::new(vec![1], FrameRule::Fixed(1), 32),
            plan: None,
            plan_together: None,
            raw: RawValue::Uint(7),
            decode_count: None,
            handshake_steps: 0,
            handshake_sent: 0,
            write_steps: 1,
            write_sent: 0,
            done_count: None,
            write_covers: vec![0],
            together: Vec::new(),
            together_sent: 0,
            check: None,
            error: None,
            farewell: false,
            gap: Duration::ZERO,
            unplanned_reason: None,
            clock_supported: true,
            clock_steps: 4,
            clock_wait: None,
            clock_sent: 0,
            clock_result: Ok(()),
            clock_seen: Arc::default(),
            clock_read_supported: true,
            clock_read_steps: 2,
            clock_read_sent: 0,
            clock_read_result: Ok(CLOCK_TIME),
            clock_read_seen: Arc::default(),
        }
    }
    fn fail(&self, method: &str) -> Result<(), FatalError> {
        match &self.error {
            Some((m, e)) if *m == method => Err(e.clone()),
            _ => Ok(()),
        }
    }
}
impl Drop for Conn {
    fn drop(&mut self) {
        self.stats.conn_drops.fetch_add(1, Ordering::SeqCst);
    }
}
impl FrameConnection for Conn {
    fn handshake_next(&mut self, _previous: Option<&[u8]>) -> Result<Option<Step>, FatalError> {
        self.fail("handshake_next")?;
        if self.handshake_sent == self.handshake_steps {
            return Ok(None);
        }
        self.handshake_sent += 1;
        Ok(Some(self.step.clone()))
    }
    fn farewell(&mut self) -> Option<Step> {
        self.farewell.then(|| self.step.clone())
    }
    fn inter_frame_gap(&self) -> Duration {
        self.gap
    }
    fn is_complete(&self, _step: &Step, _buf: &[u8]) -> Result<FrameCheck, FatalError> {
        self.fail("is_complete")?;
        Ok(self.check.unwrap_or(FrameCheck::Incomplete))
    }
    fn plan_read(&mut self, specs: &[TagSpec]) -> Result<Vec<Planned>, FatalError> {
        self.fail("plan_read")?;
        Ok(self.plan.clone().unwrap_or_else(|| {
            vec![Planned::new(
                self.step.clone(),
                (0..specs.len() as u32).collect(),
            )]
        }))
    }
    fn plan_read_together(&mut self, specs: &[TagSpec]) -> Result<Vec<Planned>, FatalError> {
        match &self.plan_together {
            Some(plan) => Ok(plan.clone()),
            None => self.plan_read(specs),
        }
    }
    fn unplanned_reason(&self, _spec: &TagSpec) -> Option<String> {
        self.unplanned_reason.clone()
    }
    fn decode_read(
        &self,
        planned: &Planned,
        _specs: &[TagSpec],
        _response: &[u8],
    ) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
        self.fail("decode_read")?;
        Ok(vec![
            Ok(self.raw.clone());
            self.decode_count.unwrap_or(planned.covers.len())
        ])
    }
    fn supports_clock(&self) -> bool {
        self.clock_supported
    }
    fn set_clock_next(
        &mut self,
        time: &CivilTime,
        previous: Option<&[u8]>,
    ) -> Result<ClockProgress, FatalError> {
        self.stats.clock_calls.fetch_add(1, Ordering::SeqCst);
        self.clock_seen
            .lock()
            .unwrap()
            .push((*time, previous.is_some()));
        self.fail("set_clock_next")?;
        if previous.is_none() {
            self.clock_sent = 0;
        }
        if self.clock_sent == self.clock_steps {
            return Ok(ClockProgress::Done(self.clock_result.clone()));
        }
        self.clock_sent += 1;
        Ok(match self.clock_wait {
            Some(wait) => ClockProgress::SendAfter(wait, self.step.clone()),
            None => ClockProgress::Send(self.step.clone()),
        })
    }
    fn supports_clock_read(&self) -> bool {
        self.clock_read_supported
    }
    fn read_clock_next(
        &mut self,
        previous: Option<&[u8]>,
    ) -> Result<ClockReadProgress, FatalError> {
        self.stats.clock_read_calls.fetch_add(1, Ordering::SeqCst);
        self.clock_read_seen
            .lock()
            .unwrap()
            .push(previous.is_some());
        self.fail("read_clock_next")?;
        if previous.is_none() {
            self.clock_read_sent = 0;
        }
        if self.clock_read_sent == self.clock_read_steps {
            return Ok(ClockReadProgress::Done(self.clock_read_result.clone()));
        }
        self.clock_read_sent += 1;
        Ok(ClockReadProgress::Send(self.step.clone()))
    }
    fn write_next(
        &mut self,
        items: &[WriteItem],
        previous: Option<&[u8]>,
    ) -> Result<WriteProgress, FatalError> {
        self.stats.writes.fetch_add(1, Ordering::SeqCst);
        self.fail("write_next")?;
        if previous.is_none() {
            self.write_sent = 0;
        }
        if self.write_sent == self.write_steps {
            return Ok(WriteProgress::Done(vec![
                Ok(());
                self.done_count
                    .unwrap_or(items.len())
            ]));
        }
        self.write_sent += 1;
        Ok(WriteProgress::Send(Planned::new(
            self.step.clone(),
            self.write_covers.clone(),
        )))
    }
    fn write_together_next(
        &mut self,
        _items: &[WriteItem],
        previous: Option<&[u8]>,
    ) -> Result<TogetherProgress, FatalError> {
        self.fail("write_together_next")?;
        if previous.is_none() {
            self.together_sent = 0;
        }
        let at = self.together_sent;
        self.together_sent += 1;
        let answer = self.together.get(at).or(self.together.last());
        Ok(answer.cloned().unwrap_or(TogetherProgress::Unsupported))
    }
}

struct Driver {
    descriptor: DriverDescriptor,
    conn: Conn,
}
impl Driver {
    fn new(conn: Conn, can_write: bool) -> Self {
        let mut capabilities = Capabilities::READ_ONLY;
        capabilities.write = can_write;
        Self {
            descriptor: DriverDescriptor::new(
                DriverId::new("test").unwrap(),
                "0.1.0",
                "試験",
                capabilities,
            ),
            conn,
        }
    }
}
impl DriverBase for Driver {
    fn descriptor(&self) -> &DriverDescriptor {
        &self.descriptor
    }
    fn validate_config(&self, _s: &Settings) -> Vec<FieldError> {
        Vec::new()
    }
    fn parse_address(&self, text: &str, kind: &TagKind) -> Result<DriverAddress, AddressError> {
        Ok(DriverAddress::new(
            self.descriptor.id.clone(),
            text,
            "a",
            true,
            kind.word_count(),
        ))
    }
    fn offset_address(&self, text: &str, _kind: &TagKind, _n: i64) -> Result<String, AddressError> {
        Ok(text.into())
    }
    fn address_help(&self) -> String {
        String::new()
    }
}
impl FrameDriver for Driver {
    fn create_connection(&self, _s: &Settings) -> Result<Box<dyn FrameConnection>, FatalError> {
        self.conn.fail("create_connection")?;
        Ok(Box::new(self.conn.clone()))
    }
}

fn spec() -> TagSpec {
    TagSpec::new(
        DriverAddress::new(DriverId::new("test").unwrap(), "x", "a", true, 1),
        TagKind::numeric(DataType::U16),
    )
}
fn item() -> WriteItem {
    WriteItem::new(spec(), Value::F64(7.0))
}
fn session(conn: Conn, wire: Wire, events: Arc<Recorder>) -> FrameSession {
    FrameSession {
        core: Some(Core {
            conn: Box::new(conn),
            transport: Box::new(wire),
            response_timeout: T,
            can_write: true,
            outside: std::collections::HashSet::new(),
            outside_before_accept: None,
            events: Some(events),
            last_quiet_from: None,
        }),
    }
}

#[tokio::test(start_paused = true)]
async fn abandoned_diagnostic_does_not_suppress_reads_and_rejected_adoption_rolls_back() {
    let stats = Arc::<Stats>::default();
    let mut session = session(
        Conn::new(stats.clone()),
        Wire::new(stats.clone()),
        Arc::default(),
    );
    let spec = spec();
    let report = DiagnosticReport {
        model: None,
        model_reason: None,
        counts: Vec::new(),
        tags: vec![banto_driver_api::TagDiagnostic {
            address: spec.address.canonical.clone(),
            verdict: banto_driver_api::TagVerdict::Outside("configured-count".into()),
        }],
    };
    // Constructing or returning a report is inert until the caller accepts it.
    assert!(session
        .read_batch(std::slice::from_ref(&spec))
        .await
        .unwrap()[0]
        .is_ok());
    let sent = stats.sends.load(Ordering::SeqCst);
    session.accept_diagnostic(std::slice::from_ref(&spec), &report);
    assert!(session
        .read_batch(std::slice::from_ref(&spec))
        .await
        .unwrap()[0]
        .is_err());
    assert_eq!(stats.sends.load(Ordering::SeqCst), sent);
    session.discard_diagnostic();
    assert!(session.read_batch(&[spec]).await.unwrap()[0].is_ok());
    assert!(stats.sends.load(Ordering::SeqCst) > sent);
}

#[tokio::test(start_paused = true)]
async fn send_and_receive_share_one_deadline() {
    for (send, recv, succeeds, elapsed) in [(45, 50, true, 95), (60, 45, false, 100)] {
        let stats = Arc::<Stats>::default();
        let mut wire = Wire::new(stats.clone());
        wire.send_delay = Duration::from_millis(send);
        wire.recv_delay = Duration::from_millis(recv);
        let mut s = session(Conn::new(stats.clone()), wire, Arc::default());
        let start = Instant::now();
        let result = s.read_batch(&[spec()]).await;
        assert_eq!(result.is_ok(), succeeds, "{result:?}");
        assert_eq!(Instant::now() - start, Duration::from_millis(elapsed));
        assert_eq!(s.is_connected(), succeeds);
        if !succeeds {
            assert_eq!(result, Err(FatalError::Timeout));
            assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
            assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
            assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn pending_send_and_close_have_finite_limits() {
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.pending_send = true;
    wire.pending_close = true;
    let mut s = session(Conn::new(stats.clone()), wire, Arc::default());
    let start = Instant::now();
    assert_eq!(s.write_batch(&[item()]).await, Err(FatalError::Timeout));
    assert_eq!(Instant::now() - start, T + CLOSE_TIMEOUT);
    assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
    assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
    assert!(s.write_batch(&[item()]).await.is_err());
    assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_an_operation_drops_transport_and_driver_and_disallows_reuse() {
    for writing in [false, true] {
        let stats = Arc::<Stats>::default();
        let mut wire = Wire::new(stats.clone());
        wire.recv_delay = Duration::from_secs(1);
        let mut s = session(Conn::new(stats.clone()), wire, Arc::default());
        if writing {
            assert!(timeout(Duration::from_millis(5), s.write_batch(&[item()]))
                .await
                .is_err());
        } else {
            assert!(timeout(Duration::from_millis(5), s.read_batch(&[spec()]))
                .await
                .is_err());
        }
        assert!(!s.is_connected());
        assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
        assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
        assert!(s.read_batch(&[spec()]).await.is_err());
        assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn write_step_budget_allows_slow_steps_and_rejects_an_extra_step() {
    for extra in [false, true] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.write_steps = 11 + usize::from(extra);
        let mut wire = Wire::new(stats.clone());
        wire.send_delay = Duration::from_millis(45);
        wire.recv_delay = Duration::from_millis(50);
        let mut s = session(conn, wire, events.clone());
        let outer_limit = T * 11 + Duration::from_secs(1);
        let result = timeout(outer_limit, s.write_batch(&[item()]))
            .await
            .unwrap();
        assert_eq!(result.is_ok(), !extra);
        assert_eq!(stats.sends.load(Ordering::SeqCst), 11);
        assert_eq!(events.has("C16"), extra);
    }
}

#[tokio::test(start_paused = true)]
async fn write_covers_can_repeat_across_steps_with_or_without_an_observer() {
    for observed in [false, true] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.write_steps = 2;
        let step = conn.step.clone();
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        if !observed {
            s.core.as_mut().unwrap().events = None;
        }
        assert_eq!(s.write_batch(&[item()]).await.unwrap(), vec![Ok(())]);
        assert!(s.is_connected());
        assert_eq!(stats.sends.load(Ordering::SeqCst), 2);
        assert!(!events.has("C10"));
        let recorded = events.0.lock().unwrap();
        if observed {
            assert_eq!(recorded.len(), 4);
            for pair in recorded.chunks_exact(2) {
                assert!(matches!(&pair[0], EngineEvent::WriteStep(covers) if covers == &[0]));
                assert!(matches!(&pair[1], EngineEvent::StepStarted(sent) if sent == &step));
            }
        } else {
            assert!(recorded.is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn read_step_budget_is_checked_before_sending() {
    for count in [9, 10] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.plan = Some(
            (0..count)
                .map(|i| Planned::new(conn.step.clone(), if i == 0 { vec![0] } else { vec![] }))
                .collect(),
        );
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        assert_eq!(s.read_batch(&[spec()]).await.is_ok(), count == 9);
        assert_eq!(
            stats.sends.load(Ordering::SeqCst),
            if count == 9 { 9 } else { 0 }
        );
        assert_eq!(events.has("C9"), count == 10);
    }
}

#[tokio::test(start_paused = true)]
async fn handshake_allows_32_steps_and_discards_an_endless_connection() {
    for count in [32, 33] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.handshake_steps = count;
        let driver = Driver::new(conn, true);
        let result = FrameSession::with_transport(
            &driver,
            &Settings::new(),
            Box::new(Wire::new(stats.clone())),
            T,
            Some(events.clone()),
        )
        .await;
        assert_eq!(result.is_ok(), count == 32);
        assert_eq!(stats.sends.load(Ordering::SeqCst), 32);
        assert_eq!(events.has("C7"), count == 33);
        if count == 33 {
            assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn read_only_driver_does_not_enter_the_write_state_machine() {
    let stats = Arc::<Stats>::default();
    let driver = Driver::new(Conn::new(stats.clone()), false);
    let mut s = FrameSession::with_transport(
        &driver,
        &Settings::new(),
        Box::new(Wire::new(stats.clone())),
        T,
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        s.write_batch(&[item()]).await.unwrap().as_slice(),
        [Err(ItemError::Unsupported(_))]
    ));
    assert_eq!(stats.writes.load(Ordering::SeqCst), 0);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert!(s.is_connected());
}

#[tokio::test(start_paused = true)]
async fn farewell_sends_without_receiving_and_disconnect_is_bounded() {
    for pending_send in [false, true] {
        let stats = Arc::<Stats>::default();
        let mut conn = Conn::new(stats.clone());
        conn.farewell = true;
        let mut wire = Wire::new(stats.clone());
        wire.pending_send = pending_send;
        wire.pending_close = true;
        let mut s = session(conn, wire, Arc::default());
        s.core.as_mut().unwrap().response_timeout = Duration::from_secs(30);
        let start = Instant::now();
        s.disconnect().await;
        assert!(!s.is_connected());
        assert_eq!(
            Instant::now() - start,
            CLOSE_TIMEOUT
                + if pending_send {
                    Duration::from_secs(1)
                } else {
                    Duration::ZERO
                }
        );
        assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
        assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn covers_counts_and_completion_checks_remain_fatal_violations() {
    for case in 0..9 {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        let writing = case >= 6;
        let check = match case {
            0 => {
                conn.plan = Some(vec![Planned::new(conn.step.clone(), vec![1])]);
                "C3"
            }
            1 => {
                conn.plan = Some(vec![Planned::new(conn.step.clone(), vec![0, 0])]);
                "C3"
            }
            2 => {
                conn.decode_count = Some(0);
                "C3"
            }
            3..=5 => {
                conn.step.expect = FrameRule::DriverDecides;
                conn.check = Some(match case {
                    3 => FrameCheck::Discard(0),
                    4 => FrameCheck::Discard(2),
                    _ => FrameCheck::Complete { len: 2 },
                });
                "C9"
            }
            6 => {
                conn.write_covers = vec![1];
                "C10"
            }
            7 => {
                conn.write_covers = vec![0, 0];
                "C10"
            }
            _ => {
                conn.done_count = Some(0);
                "C3"
            }
        };
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        let error = if writing {
            s.write_batch(&[item()]).await.unwrap_err()
        } else {
            s.read_batch(&[spec()]).await.unwrap_err()
        };
        assert!(
            matches!(error, FatalError::Protocol(_)),
            "case {case}: {error:?}"
        );
        assert!(events.has(check), "case {case}: {check}");
        assert!(!s.is_connected());
        assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
        if case == 6 || case == 7 {
            assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
            assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
            assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
            assert!(!events.0.lock().unwrap().iter().any(|event| matches!(
                event,
                EngineEvent::WriteStep(_) | EngineEvent::StepStarted(_)
            )));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn mismatched_raw_values_are_per_item_unsupported_and_keep_the_connection() {
    for raw in [
        RawValue::Bool(true),
        RawValue::Int(7),
        RawValue::Uint(7),
        RawValue::Float(7.0),
    ] {
        let stats = Arc::<Stats>::default();
        let mut conn = Conn::new(stats.clone());
        conn.raw = raw.clone();
        let mut bit = spec();
        bit.kind = TagKind::numeric(DataType::Bit);
        let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
        for _ in 0..2 {
            let values = s.read_batch(&[bit.clone(), spec()]).await.unwrap();
            if matches!(raw, RawValue::Bool(_)) {
                assert_eq!(values[0], Ok(Value::Bit(true)));
                assert!(matches!(&values[1], Err(ItemError::Unsupported(_))));
            } else {
                assert!(matches!(&values[0], Err(ItemError::Unsupported(_))));
                assert_eq!(values[1], Ok(Value::F64(7.0)));
            }
            assert!(s.is_connected());
        }
        assert_eq!(stats.sends.load(Ordering::SeqCst), 2);
        assert_eq!(stats.closes.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn missing_covers_are_per_item_unsupported_and_keep_the_connection() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.plan = Some(Vec::new());
    let mut s = session(conn, Wire::new(stats), Arc::default());
    assert!(matches!(
        s.read_batch(&[spec()]).await.unwrap().as_slice(),
        [Err(ItemError::Unsupported(_))]
    ));
    assert!(s.is_connected());
}

#[tokio::test(start_paused = true)]
async fn all_frame_methods_report_io_and_timeout_as_violations() {
    for method in [
        "create_connection",
        "handshake_next",
        "plan_read",
        "decode_read",
        "is_complete",
        "write_next",
    ] {
        for error in [FatalError::Io("試験".into()), FatalError::Timeout] {
            let stats = Arc::<Stats>::default();
            let events = Arc::<Recorder>::default();
            let mut conn = Conn::new(stats.clone());
            conn.error = Some((method, error.clone()));
            if method == "is_complete" {
                conn.step.expect = FrameRule::DriverDecides;
            }
            let driver = Driver::new(conn, true);
            let connected = FrameSession::with_transport(
                &driver,
                &Settings::new(),
                Box::new(Wire::new(stats.clone())),
                T,
                Some(events.clone()),
            )
            .await;
            let observed = match connected {
                Err(error) => error,
                Ok(mut s) if method == "write_next" => s.write_batch(&[item()]).await.unwrap_err(),
                Ok(mut s) => s.read_batch(&[spec()]).await.unwrap_err(),
            };
            assert_eq!(observed, error);
            assert!(events.has("C4"), "{method}");
            assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn invalid_rules_are_rejected_before_any_send() {
    for (rule, max) in [
        (FrameRule::Fixed(0), 32),
        (FrameRule::Fixed(33), 32),
        (FrameRule::Terminator(vec![]), 32),
        (FrameRule::Terminator(vec![0; 33]), 32),
        (
            FrameRule::LengthPrefixed(PrefixSpec::new(0, 0, true, 0)),
            32,
        ),
        (
            FrameRule::LengthPrefixed(PrefixSpec::new(0, 9, true, 0)),
            32,
        ),
        (
            FrameRule::LengthPrefixed(PrefixSpec::new(u32::MAX, 2, true, 0)),
            u32::MAX,
        ),
        (
            FrameRule::LengthPrefixed(PrefixSpec::new(32, 1, true, 0)),
            32,
        ),
        (FrameRule::DriverDecides, 0),
    ] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.step = Step::new(vec![1], rule, max);
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        assert!(matches!(
            s.read_batch(&[spec()]).await,
            Err(FatalError::Protocol(_))
        ));
        assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
        assert!(events.has("C9"));
    }
}

#[tokio::test(start_paused = true)]
async fn prefix_encodings_validate_digits_endianness_adjust_and_overflow() {
    let cases = [
        (PrefixSpec::new(0, 2, true, 2), vec![0, 1, 7], true),
        (PrefixSpec::new(0, 2, false, 2), vec![1, 0, 7], true),
        (
            PrefixSpec::new(0, 2, true, 0).with_encoding(PrefixEncoding::AsciiDec),
            b"03x".to_vec(),
            true,
        ),
        (
            PrefixSpec::new(0, 2, true, -1).with_encoding(PrefixEncoding::AsciiHex),
            b"04x".to_vec(),
            true,
        ),
        (
            PrefixSpec::new(0, 2, true, 0).with_encoding(PrefixEncoding::AsciiDec),
            b"+3x".to_vec(),
            false,
        ),
        (
            PrefixSpec::new(0, 2, true, 0).with_encoding(PrefixEncoding::AsciiHex),
            b"+3x".to_vec(),
            false,
        ),
        (
            PrefixSpec::new(0, 2, true, 0).with_encoding(PrefixEncoding::AsciiHex),
            b"GGx".to_vec(),
            false,
        ),
        (
            PrefixSpec::new(0, 2, true, -4).with_encoding(PrefixEncoding::AsciiDec),
            b"03x".to_vec(),
            false,
        ),
        (PrefixSpec::new(0, 8, true, 0), vec![255; 8], false),
        (
            PrefixSpec::new(0, 20, true, 0).with_encoding(PrefixEncoding::AsciiDec),
            b"18446744073709551616".to_vec(),
            false,
        ),
        (
            PrefixSpec::new(0, 16, true, 0).with_encoding(PrefixEncoding::AsciiHex),
            b"FFFFFFFFFFFFFFFF".to_vec(),
            false,
        ),
    ];
    for (prefix, bytes, valid) in cases {
        let stats = Arc::<Stats>::default();
        let mut conn = Conn::new(stats.clone());
        conn.step.expect = FrameRule::LengthPrefixed(prefix);
        let mut wire = Wire::new(stats);
        wire.chunks.push_back(bytes);
        let mut s = session(conn, wire, Arc::default());
        let result = s.read_batch(&[spec()]).await;
        assert_eq!(result.is_ok(), valid, "{prefix:?}: {result:?}");
        if !valid {
            assert!(matches!(result, Err(FatalError::Framing(_))));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn zero_byte_receive_and_overgrown_frames_close_and_drop_state() {
    for zero in [false, true] {
        let stats = Arc::<Stats>::default();
        let mut conn = Conn::new(stats.clone());
        conn.step.expect = FrameRule::Terminator(vec![10]);
        conn.step.max_len = 2;
        let mut wire = Wire::new(stats.clone());
        wire.zero_recv = zero;
        let mut s = session(conn, wire, Arc::default());
        let result = s.read_batch(&[spec()]).await;
        assert!(matches!(
            result,
            Err(FatalError::Io(_)) | Err(FatalError::Framing(_))
        ));
        assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
        assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn numeric_raw_values_match_bit_and_scalar_tag_kinds() {
    for data_type in [
        DataType::Bit,
        DataType::I16,
        DataType::U16,
        DataType::I32,
        DataType::U32,
        DataType::F32,
        DataType::I64,
        DataType::U64,
        DataType::F64,
    ] {
        for raw in [
            RawValue::Bool(true),
            RawValue::Int(-7),
            RawValue::Uint(7),
            RawValue::Float(7.5),
            RawValue::Bytes(vec![7]),
        ] {
            let expected = match (&data_type, &raw) {
                (DataType::Bit, RawValue::Bool(v)) => Some(Value::Bit(*v)),
                (DataType::Bit, _) | (_, RawValue::Bool(_) | RawValue::Bytes(_)) => None,
                (_, RawValue::Int(v)) => Some(Value::F64(*v as f64)),
                (_, RawValue::Uint(v)) => Some(Value::F64(*v as f64)),
                (_, RawValue::Float(v)) => Some(Value::F64(*v)),
                _ => unreachable!(),
            };
            let result = decode::decode_value(&TagKind::numeric(data_type), raw.clone());
            match expected {
                Some(value) => assert_eq!(result, Ok(value), "{data_type:?}: {raw:?}"),
                None => assert!(
                    matches!(result, Err(ItemError::Unsupported(_))),
                    "{data_type:?}: {raw:?}: {result:?}"
                ),
            }
        }
    }
    for raw in [
        RawValue::Bool(true),
        RawValue::Int(7),
        RawValue::Uint(7),
        RawValue::Float(7.0),
    ] {
        assert!(matches!(
            decode::decode_value(&TagKind::string(1, StringEncoding::Utf8), raw),
            Err(ItemError::Unsupported(_))
        ));
    }
}

#[test]
fn strings_are_decoded_at_the_first_nul_without_replacement() {
    assert_eq!(
        decode::decode_string(b"AB\0\xff", StringEncoding::Utf8).unwrap(),
        "AB"
    );
    assert_eq!(
        decode::decode_string(&[0x82, 0xA0], StringEncoding::ShiftJis).unwrap(),
        "あ"
    );
    for encoding in [StringEncoding::Utf8, StringEncoding::ShiftJis] {
        assert!(matches!(
            decode::decode_string(&[0x82], encoding),
            Err(ItemError::Unsupported(_))
        ));
    }
    assert!(
        decode::decode_value(&TagKind::numeric(DataType::U16), RawValue::Bytes(vec![1])).is_err()
    );
    assert!(decode::decode_value(
        &TagKind::string(1, StringEncoding::Utf8),
        RawValue::Bytes(vec![65; 3])
    )
    .is_err());
    assert_eq!(
        decode::decode_value(
            &TagKind::string(1, StringEncoding::Utf8),
            RawValue::Bytes(vec![65, 66])
        )
        .unwrap(),
        Value::Str("AB".into())
    );
}

#[tokio::test]
async fn tcp_transport_receives_split_data_and_closes_on_eof() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer = tokio::spawn(async move {
        let (mut socket, _) = timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = [0; 1];
        timeout(T, socket.read_exact(&mut request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request, [1]);
        timeout(T, socket.write_all(b"a")).await.unwrap().unwrap();
        tokio::task::yield_now().await;
        timeout(T, socket.write_all(b"b")).await.unwrap().unwrap();
    });
    let mut transport = TransportSpec::Tcp {
        host: "127.0.0.1".into(),
        port,
    }
    .connect(Duration::from_secs(2))
    .await
    .unwrap();
    timeout(T, transport.send(&[1])).await.unwrap().unwrap();
    let mut buf = Vec::new();
    while buf.len() < 2 {
        timeout(T, transport.recv(&mut buf)).await.unwrap().unwrap();
    }
    assert_eq!(buf, b"ab");
    assert!(matches!(
        timeout(T, transport.recv(&mut buf)).await.unwrap(),
        Err(FatalError::Io(_))
    ));
    timeout(T, transport.close()).await.unwrap();
    timeout(T, peer).await.unwrap().unwrap();
}

// ---- フレーム間の無音（設計 §7.3.1）----

type Log = Arc<Mutex<Vec<(Kind, Instant)>>>;

/// 各送信の開始と、その直前に最後に起きた「送信が返った・受信が返った」時刻との間隔の最小値。
fn min_spacing(log: &Log) -> Option<Duration> {
    let log = log.lock().unwrap();
    let mut quiet_from: Option<Instant> = None;
    let mut min: Option<Duration> = None;
    for &(kind, at) in log.iter() {
        match kind {
            Kind::SendStart => {
                if let Some(from) = quiet_from {
                    let d = at.duration_since(from);
                    min = Some(min.map_or(d, |m| m.min(d)));
                }
            }
            Kind::SendReturned | Kind::Recv => quiet_from = Some(at),
            Kind::Close => {}
        }
    }
    min
}

fn three_specs() -> Vec<TagSpec> {
    vec![spec(), spec(), spec()]
}

fn three_step_conn(stats: Arc<Stats>, gap: Duration) -> Conn {
    let mut conn = Conn::new(stats);
    conn.gap = gap;
    conn.plan = Some(
        (0..3)
            .map(|i| Planned::new(conn.step.clone(), vec![i]))
            .collect(),
    );
    conn.write_steps = 3;
    conn.write_covers = vec![0];
    conn
}

async fn run_read_and_write(gap: Duration) -> Log {
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.send_delay = Duration::from_micros(300);
    wire.recv_delay = Duration::from_millis(2);
    let log = wire.log.clone();
    let mut s = session(three_step_conn(stats.clone(), gap), wire, Arc::default());
    s.read_batch(&three_specs()).await.unwrap();
    assert_eq!(stats.sends.load(Ordering::SeqCst), 3);
    s.write_batch(&[item()]).await.unwrap();
    assert_eq!(stats.sends.load(Ordering::SeqCst), 6);
    log
}

#[tokio::test(start_paused = true)]
async fn consecutive_steps_keep_the_inter_frame_gap() {
    // 9600 8N1 の t3.5、8E1 の t3.5、19200 baud 超の固定 1.75 ms。
    for gap in [
        Duration::from_micros(3650),
        Duration::from_micros(4010),
        Duration::from_micros(1750),
    ] {
        let log = run_read_and_write(gap).await;
        let spacing = min_spacing(&log).unwrap();
        assert!(spacing >= gap, "gap {gap:?}: 最小の間隔は {spacing:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_gap_the_same_measurement_sees_a_short_spacing() {
    // 反証: 間隔が 0 なら、同じ測り方で t3.5 未満の間隔が検出される。
    let log = run_read_and_write(Duration::ZERO).await;
    let spacing = min_spacing(&log).unwrap();
    assert!(spacing < Duration::from_micros(1750), "{spacing:?}");
}

#[tokio::test(start_paused = true)]
async fn a_gap_over_the_cap_is_refused_before_any_send() {
    let stats = Arc::<Stats>::default();
    let wire = Wire::new(stats.clone());
    let events = Arc::<Recorder>::default();
    let over = MAX_INTER_FRAME_GAP + Duration::from_millis(1);
    let mut s = session(three_step_conn(stats.clone(), over), wire, events.clone());
    s.core.as_mut().unwrap().response_timeout = Duration::from_secs(10);
    let err = s.read_batch(&three_specs()).await.unwrap_err();
    assert!(matches!(err, FatalError::Protocol(_)), "{err:?}");
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert!(events.has("C9"));
}

#[tokio::test(start_paused = true)]
async fn a_gap_of_exactly_the_cap_is_accepted_and_kept() {
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.recv_delay = Duration::from_millis(90);
    let log = wire.log.clone();
    let mut s = session(
        three_step_conn(stats, MAX_INTER_FRAME_GAP),
        wire,
        Arc::default(),
    );
    s.core.as_mut().unwrap().response_timeout = Duration::from_secs(10);
    s.read_batch(&three_specs()).await.unwrap();
    let spacing = min_spacing(&log).unwrap();
    assert!(spacing >= MAX_INTER_FRAME_GAP, "{spacing:?}");
}

#[tokio::test(start_paused = true)]
async fn the_farewell_is_not_sent_when_the_gap_is_over_the_cap() {
    let stats = Arc::<Stats>::default();
    let wire = Wire::new(stats.clone());
    let events = Arc::<Recorder>::default();
    let mut conn = three_step_conn(
        stats.clone(),
        MAX_INTER_FRAME_GAP + Duration::from_millis(1),
    );
    conn.farewell = true;
    let mut s = session(conn, wire, events.clone());
    s.disconnect().await;
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
    assert!(events.has("C9"));
}

#[tokio::test(start_paused = true)]
async fn the_gap_wait_counts_against_a_shorter_response_deadline() {
    // gap 4 ms > T 2 ms: 前のフレームの直後の次の step は、待ちの途中で期限が来て Timeout になる。
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.recv_delay = Duration::from_millis(1);
    let mut s = session(
        three_step_conn(stats.clone(), Duration::from_millis(4)),
        wire,
        Arc::default(),
    );
    s.core.as_mut().unwrap().response_timeout = Duration::from_millis(2);
    let err = s.read_batch(&three_specs()).await.unwrap_err();
    assert!(format!("{err:?}").contains("Timeout"), "{err:?}");
    assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn the_next_send_waits_for_the_estimated_end_of_transmission() {
    // FrameRule::None の step（応答なし）の後は、送り終えた時刻の見積もりから gap を空ける。
    let gap = Duration::from_millis(2);
    for (send_delay, tx_per_byte, busy) in [
        // drain が速い（send がすぐ返る）: 見積もりの 5 ms が効く。
        (
            Duration::ZERO,
            Duration::from_millis(5),
            Duration::from_millis(5),
        ),
        // drain が遅い: send が返った時刻が効く。
        (
            Duration::from_millis(10),
            Duration::from_millis(5),
            Duration::from_millis(10),
        ),
    ] {
        let stats = Arc::<Stats>::default();
        let mut wire = Wire::new(stats.clone());
        wire.send_delay = send_delay;
        wire.tx_time = tx_per_byte; // step.send は 1 バイト
        let log = wire.log.clone();
        let mut conn = three_step_conn(stats, gap);
        let none = Step::new(vec![1], FrameRule::None, 32);
        conn.plan = Some(
            (0..2)
                .map(|i| Planned::new(none.clone(), vec![i]))
                .collect(),
        );
        let mut s = session(conn, wire, Arc::default());
        s.read_batch(&[spec(), spec()]).await.unwrap();
        let starts: Vec<Instant> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k == Kind::SendStart)
            .map(|(_, t)| *t)
            .collect();
        assert_eq!(starts.len(), 2);
        let between = starts[1] - starts[0];
        assert!(between >= busy + gap, "{between:?} < {busy:?} + {gap:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_farewell_keeps_the_gap_too() {
    let gap = Duration::from_millis(3);
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.recv_delay = Duration::from_millis(1);
    let log = wire.log.clone();
    let mut conn = three_step_conn(stats, gap);
    conn.farewell = true;
    let mut s = session(conn, wire, Arc::default());
    s.read_batch(&three_specs()).await.unwrap();
    s.disconnect().await;
    let sends = log
        .lock()
        .unwrap()
        .iter()
        .filter(|(k, _)| *k == Kind::SendStart)
        .count();
    assert_eq!(sends, 4);
    let spacing = min_spacing(&log).unwrap();
    assert!(spacing >= gap, "{spacing:?}");
}

#[tokio::test(start_paused = true)]
async fn the_farewell_waits_for_the_tx_estimate_before_closing() {
    // tx_time が farewell の期限（1 秒）より短いときは、見積もりまで待ってから閉じる。
    // 長いときは、期限の時点で閉じる（close が期限を超えて遅れない）。
    for (tx_ms, expected_ms) in [(300u64, 300u64), (5000, 1000)] {
        let stats = Arc::<Stats>::default();
        let mut wire = Wire::new(stats.clone());
        wire.tx_time = Duration::from_millis(tx_ms); // step.send は 1 バイト
        let log = wire.log.clone();
        let mut conn = Conn::new(stats);
        conn.farewell = true;
        let mut s = session(conn, wire, Arc::default());
        s.core.as_mut().unwrap().response_timeout = Duration::from_secs(30);
        s.disconnect().await;
        let log = log.lock().unwrap();
        let at = |kind| log.iter().find(|(k, _)| *k == kind).unwrap().1;
        let elapsed = at(Kind::Close) - at(Kind::SendStart);
        assert_eq!(elapsed, Duration::from_millis(expected_ms), "tx={tx_ms}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_unplanned_spec_carries_the_drivers_reason() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.plan = Some(vec![Planned::new(conn.step.clone(), vec![1])]);
    conn.unplanned_reason = Some("文字列の長さが上限 128 を超える".into());
    let mut s = session(conn, Wire::new(stats), Arc::default());
    let values = s.read_batch(&[spec(), spec()]).await.unwrap();
    assert_eq!(
        values[0],
        Err(ItemError::Unsupported(
            "文字列の長さが上限 128 を超える".into()
        ))
    );
    assert_eq!(values[1], Ok(Value::F64(7.0)));
}

#[tokio::test(start_paused = true)]
async fn an_unplanned_spec_without_a_reason_keeps_the_generic_text() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.plan = Some(vec![Planned::new(conn.step.clone(), vec![1])]);
    let mut s = session(conn, Wire::new(stats), Arc::default());
    let values = s.read_batch(&[spec(), spec()]).await.unwrap();
    assert_eq!(
        values[0],
        Err(ItemError::Unsupported("計画に含まれない".into()))
    );
    assert_eq!(values[1], Ok(Value::F64(7.0)));
}

const CLOCK_TIME: CivilTime = CivilTime::new(2026, 11, 7, 9, 5, 30);

#[tokio::test(start_paused = true)]
async fn clock_set_runs_its_steps_and_keeps_the_connection() {
    for steps in [0, 1, 4, MAX_CLOCK_STEPS] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.clock_steps = steps;
        let seen = conn.clock_seen.clone();
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        assert_eq!(s.set_clock(CLOCK_TIME).await, Ok(Some(Ok(()))), "{steps}");
        assert!(s.is_connected());
        assert_eq!(stats.sends.load(Ordering::SeqCst), steps);
        assert_eq!(stats.closes.load(Ordering::SeqCst), 0);
        assert!(!events.has("C16"));
        // 1 回目だけ応答なし、以降は前の応答と同じ時刻。
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), steps + 1);
        for (index, (time, had_response)) in seen.iter().enumerate() {
            assert_eq!(*time, CLOCK_TIME);
            assert_eq!(*had_response, index > 0);
        }
        drop(seen);
        // 後の読み取りは同じ接続で動く。
        assert!(s.read_batch(&[spec()]).await.unwrap()[0].is_ok());
        assert_eq!(stats.sends.load(Ordering::SeqCst), steps + 1);
    }
}

#[tokio::test(start_paused = true)]
async fn clock_refusal_is_passed_through_and_keeps_the_connection() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_steps = 1;
    conn.clock_result = Err(ItemError::Rejected("SM210 ON".into()));
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    assert_eq!(
        s.set_clock(CLOCK_TIME).await,
        Ok(Some(Err(ItemError::Rejected("SM210 ON".into()))))
    );
    assert!(s.is_connected());
    assert_eq!(stats.closes.load(Ordering::SeqCst), 0);
    assert!(s.read_batch(&[spec()]).await.unwrap()[0].is_ok());
    // 次の時計合わせは `None` から始まる。
    assert_eq!(
        s.set_clock(CLOCK_TIME).await,
        Ok(Some(Err(ItemError::Rejected("SM210 ON".into()))))
    );
    assert_eq!(stats.sends.load(Ordering::SeqCst), 3);
}

#[tokio::test(start_paused = true)]
async fn a_clock_send_over_the_step_limit_is_fatal_and_closes_the_connection() {
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_steps = MAX_CLOCK_STEPS + 1;
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    assert!(matches!(
        s.set_clock(CLOCK_TIME).await,
        Err(FatalError::Protocol(_))
    ));
    assert!(events.has("C16"));
    assert_eq!(stats.sends.load(Ordering::SeqCst), MAX_CLOCK_STEPS);
    assert!(!s.is_connected());
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
    assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
    assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
    // 破棄した接続は再利用しない（broker が張り直す）。
    assert!(s.read_batch(&[spec()]).await.is_err());
    assert!(s.set_clock(CLOCK_TIME).await.is_err());
    assert_eq!(stats.sends.load(Ordering::SeqCst), MAX_CLOCK_STEPS);
}

#[tokio::test(start_paused = true)]
async fn clock_send_after_waits_then_sends_and_keeps_the_connection() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_steps = 3;
    conn.clock_wait = Some(Duration::from_millis(500));
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    let started = tokio::time::Instant::now();
    assert_eq!(s.set_clock(CLOCK_TIME).await, Ok(Some(Ok(()))));
    assert_eq!(started.elapsed(), Duration::from_millis(1500));
    assert_eq!(stats.sends.load(Ordering::SeqCst), 3);
    assert!(s.is_connected());
    assert_eq!(stats.closes.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_clock_wait_over_the_single_or_total_limit_is_fatal_and_closes_the_connection() {
    // 1 回の待ちが上限を超える。
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_wait = Some(MAX_CLOCK_SINGLE_WAIT + Duration::from_millis(1));
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    let started = tokio::time::Instant::now();
    assert!(matches!(
        s.set_clock(CLOCK_TIME).await,
        Err(FatalError::Protocol(_))
    ));
    assert!(events.has("C16"));
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert!(!s.is_connected());
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);

    // 合計がちょうど上限（1 秒 × 12 回 = 12 秒）なら通る。
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_steps = 12;
    conn.clock_wait = Some(MAX_CLOCK_SINGLE_WAIT);
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    let started = tokio::time::Instant::now();
    assert_eq!(s.set_clock(CLOCK_TIME).await, Ok(Some(Ok(()))));
    assert_eq!(started.elapsed(), MAX_CLOCK_WAIT);
    assert!(s.is_connected());

    // 1 回ずつは上限内でも合計が上限を超える（1 秒 × 13 回目で 13 秒）。
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_steps = 20;
    conn.clock_wait = Some(MAX_CLOCK_SINGLE_WAIT);
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    let started = tokio::time::Instant::now();
    assert!(matches!(
        s.set_clock(CLOCK_TIME).await,
        Err(FatalError::Protocol(_))
    ));
    assert!(events.has("C16"));
    assert_eq!(started.elapsed(), MAX_CLOCK_WAIT);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 12);
    assert!(!s.is_connected());
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_clock_send_after_over_the_step_limit_is_fatal() {
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_steps = MAX_CLOCK_STEPS + 1;
    conn.clock_wait = Some(Duration::ZERO);
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    assert!(matches!(
        s.set_clock(CLOCK_TIME).await,
        Err(FatalError::Protocol(_))
    ));
    assert!(events.has("C16"));
    assert_eq!(stats.sends.load(Ordering::SeqCst), MAX_CLOCK_STEPS);
    assert!(!s.is_connected());
}

#[tokio::test(start_paused = true)]
async fn a_clock_driver_error_or_timeout_is_fatal_and_closes_the_connection() {
    // ドライバの Err（送る前）。
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.error = Some(("set_clock_next", FatalError::Framing("short".into())));
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    assert_eq!(
        s.set_clock(CLOCK_TIME).await,
        Err(FatalError::Framing("short".into()))
    );
    assert!(!s.is_connected());
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
    assert!(events.0.lock().unwrap().iter().any(|event| matches!(
        event,
        EngineEvent::DriverFatal {
            method: "set_clock_next",
            ..
        }
    )));
    assert!(s.read_batch(&[spec()]).await.is_err());

    // step の応答の期限切れ。
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.recv_delay = T * 2;
    let mut s = session(Conn::new(stats.clone()), wire, Arc::default());
    assert_eq!(s.set_clock(CLOCK_TIME).await, Err(FatalError::Timeout));
    assert!(!s.is_connected());
    assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn clock_set_without_the_contract_or_write_capability_sends_nothing() {
    // `supports_clock` が偽。
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_supported = false;
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    assert_eq!(s.set_clock(CLOCK_TIME).await, Ok(None));
    assert!(s.is_connected());
    assert_eq!(stats.clock_calls.load(Ordering::SeqCst), 0);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert!(s.read_batch(&[spec()]).await.unwrap()[0].is_ok());

    // 書き込みの能力を持たないドライバ（`capabilities.write` が偽）。
    let stats = Arc::<Stats>::default();
    let driver = Driver::new(Conn::new(stats.clone()), false);
    let mut s = FrameSession::with_transport(
        &driver,
        &Settings::new(),
        Box::new(Wire::new(stats.clone())),
        T,
        None,
    )
    .await
    .unwrap();
    assert_eq!(s.set_clock(CLOCK_TIME).await, Ok(None));
    assert!(s.is_connected());
    assert_eq!(stats.clock_calls.load(Ordering::SeqCst), 0);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn clock_read_runs_its_steps_and_keeps_the_connection() {
    for steps in [0, 1, 2, MAX_CLOCK_READ_STEPS] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        conn.clock_read_steps = steps;
        let seen = conn.clock_read_seen.clone();
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        assert_eq!(s.read_clock().await, Ok(Some(Ok(CLOCK_TIME))), "{steps}");
        assert!(s.is_connected());
        assert_eq!(stats.sends.load(Ordering::SeqCst), steps);
        assert_eq!(stats.closes.load(Ordering::SeqCst), 0);
        assert!(!events.has("C16"));
        // 1 回目だけ応答なし。
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), steps + 1);
        for (index, had_response) in seen.iter().enumerate() {
            assert_eq!(*had_response, index > 0);
        }
        // 時計合わせは呼ばれない。後の読み取りは同じ接続で動く。
        assert_eq!(stats.clock_calls.load(Ordering::SeqCst), 0);
        assert!(s.read_batch(&[spec()]).await.unwrap()[0].is_ok());
        assert_eq!(stats.sends.load(Ordering::SeqCst), steps + 1);
    }
}

#[tokio::test(start_paused = true)]
async fn clock_read_refusal_is_passed_through_and_keeps_the_connection() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_read_steps = 1;
    conn.clock_read_result = Err(ItemError::Rejected("SM213 is OFF".into()));
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    for _ in 0..2 {
        assert_eq!(
            s.read_clock().await,
            Ok(Some(Err(ItemError::Rejected("SM213 is OFF".into()))))
        );
        assert!(s.is_connected());
    }
    assert_eq!(stats.closes.load(Ordering::SeqCst), 0);
    // 2 回目も `None` から始まる（1 step ずつ）。
    assert_eq!(stats.sends.load(Ordering::SeqCst), 2);
    assert!(s.read_batch(&[spec()]).await.unwrap()[0].is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_clock_read_send_over_the_step_limit_is_fatal_and_closes_the_connection() {
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_read_steps = MAX_CLOCK_READ_STEPS + 1;
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    assert!(matches!(s.read_clock().await, Err(FatalError::Protocol(_))));
    assert!(events.has("C16"));
    assert_eq!(stats.sends.load(Ordering::SeqCst), MAX_CLOCK_READ_STEPS);
    assert!(!s.is_connected());
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
    assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
    assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
    assert!(s.read_batch(&[spec()]).await.is_err());
    assert!(s.read_clock().await.is_err());
    assert_eq!(stats.sends.load(Ordering::SeqCst), MAX_CLOCK_READ_STEPS);
}

#[tokio::test(start_paused = true)]
async fn a_clock_read_driver_error_timeout_or_cancel_closes_the_connection() {
    // ドライバの Err（送る前）。
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.error = Some(("read_clock_next", FatalError::Framing("short".into())));
    let mut s = session(conn, Wire::new(stats.clone()), events.clone());
    assert_eq!(
        s.read_clock().await,
        Err(FatalError::Framing("short".into()))
    );
    assert!(!s.is_connected());
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);
    assert!(events.0.lock().unwrap().iter().any(|event| matches!(
        event,
        EngineEvent::DriverFatal {
            method: "read_clock_next",
            ..
        }
    )));
    assert!(s.read_batch(&[spec()]).await.is_err());

    // step の応答の期限切れ。
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.recv_delay = T * 2;
    let mut s = session(Conn::new(stats.clone()), wire, Arc::default());
    assert_eq!(s.read_clock().await, Err(FatalError::Timeout));
    assert!(!s.is_connected());
    assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
    assert_eq!(stats.closes.load(Ordering::SeqCst), 1);

    // 外側のキャンセル（応答待ちの間に future を捨てる）。
    let stats = Arc::<Stats>::default();
    let mut wire = Wire::new(stats.clone());
    wire.recv_delay = Duration::from_secs(1);
    let mut s = session(Conn::new(stats.clone()), wire, Arc::default());
    assert!(timeout(Duration::from_millis(5), s.read_clock())
        .await
        .is_err());
    assert!(!s.is_connected());
    assert_eq!(stats.transport_drops.load(Ordering::SeqCst), 1);
    assert_eq!(stats.conn_drops.load(Ordering::SeqCst), 1);
    assert!(s.read_clock().await.is_err());
    assert_eq!(stats.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn clock_read_without_the_contract_sends_nothing_but_a_read_only_connection_reads() {
    // `supports_clock_read` が偽。
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.clock_read_supported = false;
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    assert_eq!(s.read_clock().await, Ok(None));
    assert!(s.is_connected());
    assert_eq!(stats.clock_read_calls.load(Ordering::SeqCst), 0);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert!(s.read_batch(&[spec()]).await.unwrap()[0].is_ok());

    // 書き込みの能力を持たないドライバ（`capabilities.write` が偽）でも読取りは出す
    // （時計合わせは出さない）。
    let stats = Arc::<Stats>::default();
    let driver = Driver::new(Conn::new(stats.clone()), false);
    let mut s = FrameSession::with_transport(
        &driver,
        &Settings::new(),
        Box::new(Wire::new(stats.clone())),
        T,
        None,
    )
    .await
    .unwrap();
    assert_eq!(s.set_clock(CLOCK_TIME).await, Ok(None));
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert_eq!(s.read_clock().await, Ok(Some(Ok(CLOCK_TIME))));
    assert!(s.is_connected());
    assert_eq!(stats.clock_read_calls.load(Ordering::SeqCst), 3);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 2);
}

/// `read_batch_together` は計画が 1 step で全件を覆うときだけ送り、それ以外は送らずに接続を保つ。
#[tokio::test(start_paused = true)]
async fn read_together_sends_exactly_one_step_or_nothing() {
    let unsupported = |r: &Result<Value, ItemError>| matches!(r, Err(ItemError::Unsupported(_)));
    let rejected = |r: &Result<Value, ItemError>| matches!(r, Err(ItemError::Rejected(_)));
    for (covers, sends) in [
        (vec![vec![1, 0]], 1),
        (vec![vec![0], vec![1]], 0),
        // 2 件目を覆う step が無い。
        (vec![vec![0]], 0),
        (vec![], 0),
    ] {
        let stats = Arc::<Stats>::default();
        let mut conn = Conn::new(stats.clone());
        let step = conn.step.clone();
        let plan = |c: &Vec<u32>| Planned::new(step.clone(), c.clone());
        conn.plan = Some(covers.iter().map(plan).collect());
        let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
        let read = s.read_batch_together(&[spec(), spec()]).await.unwrap();
        match (covers.len(), sends, read.unwrap()) {
            (1, 1, TogetherRead::Read(r)) => assert_eq!(r, vec![Ok(Value::F64(7.0)); 2]),
            (2, 0, TogetherRead::NotOneRequest) => {}
            (1, 0, TogetherRead::Read(r)) => assert!(rejected(&r[0]) && unsupported(&r[1])),
            (0, 0, TogetherRead::Read(r)) => assert!(r.len() == 2 && r.iter().all(unsupported)),
            (_, _, other) => panic!("{covers:?}: {other:?}"),
        }
        assert_eq!(stats.sends.load(Ordering::SeqCst), sends, "{covers:?}");
        assert!(s.is_connected());
    }
}

/// `plan_read_together` の計画を使うのは `read_batch_together` だけ。
#[tokio::test(start_paused = true)]
async fn only_read_together_uses_the_plan_for_reading_together() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    let plan = |covers: &[u32]| Planned::new(conn.step.clone(), covers.to_vec());
    let (ordinary, together) = (vec![plan(&[0]), plan(&[1])], vec![plan(&[0, 1])]);
    conn.plan = Some(ordinary);
    conn.plan_together = Some(together);
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    let specs = [spec(), spec()];
    let values = vec![Ok(Value::F64(7.0)); 2];
    assert_eq!(s.read_batch(&specs).await.unwrap(), values);
    assert_eq!(stats.sends.load(Ordering::SeqCst), 2);
    let read = s.read_batch_together(&specs).await.unwrap();
    assert_eq!(read, Some(TogetherRead::Read(values)));
    assert_eq!(stats.sends.load(Ordering::SeqCst), 3);
}

/// 診断で範囲外と分かっているタグがあれば、ほかのタグも読まない。
#[tokio::test(start_paused = true)]
async fn read_together_refuses_a_tag_the_diagnostic_put_outside() {
    let stats = Arc::<Stats>::default();
    let mut s = session(
        Conn::new(stats.clone()),
        Wire::new(stats.clone()),
        Arc::default(),
    );
    let (inside, mut outside) = (spec(), spec());
    outside.address.canonical = "y".into();
    let report = DiagnosticReport {
        model: None,
        model_reason: None,
        counts: Vec::new(),
        tags: vec![banto_driver_api::TagDiagnostic {
            address: "y".into(),
            verdict: banto_driver_api::TagVerdict::Outside("configured-count".into()),
        }],
    };
    s.accept_diagnostic(std::slice::from_ref(&outside), &report);
    let read = s.read_batch_together(&[inside, outside]).await.unwrap();
    assert!(matches!(
        read,
        Some(TogetherRead::Read(r))
            if matches!(r[..], [Err(ItemError::Rejected(_)), Err(ItemError::Unsupported(_))])
    ));
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
}

/// 計画と応答の契約違反は、普通の読取りと同じく接続を閉じる。
#[tokio::test(start_paused = true)]
async fn read_together_keeps_the_plan_and_response_checks_fatal() {
    for bad_cover in [true, false] {
        let stats = Arc::<Stats>::default();
        let events = Arc::<Recorder>::default();
        let mut conn = Conn::new(stats.clone());
        if bad_cover {
            conn.plan = Some(vec![Planned::new(conn.step.clone(), vec![0, 0])]);
        } else {
            conn.decode_count = Some(0);
        }
        let mut s = session(conn, Wire::new(stats.clone()), events.clone());
        let error = s.read_batch_together(&[spec()]).await.unwrap_err();
        assert!(matches!(error, FatalError::Protocol(_)), "{error:?}");
        assert!(events.has("C3") && !s.is_connected());
        assert_eq!(stats.sends.load(Ordering::SeqCst), usize::from(!bad_cover));
    }
}

/// `write_batch_together` に `answers` を順に返すドライバを 1 回走らせた結果
/// （結果、接続が残ったか、送信の数、`may_write` を呼んだときの送信の数）。
async fn run_together(
    answers: Vec<TogetherProgress>,
    allow: bool,
    events: Arc<Recorder>,
) -> (
    Result<Option<TogetherWrite>, FatalError>,
    bool,
    usize,
    Vec<usize>,
) {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.together = answers;
    let mut s = session(conn, Wire::new(stats.clone()), events);
    let mut asked = Vec::new();
    let mut may_write = || {
        asked.push(stats.sends.load(Ordering::SeqCst));
        allow
    };
    let items = [item(), item()];
    let outcome = s.write_batch_together(&items, &mut may_write).await;
    let sends = stats.sends.load(Ordering::SeqCst);
    (outcome, s.is_connected(), sends, asked)
}

fn together_step(covers: &[u32]) -> Planned {
    Planned::new(Step::new(vec![1], FrameRule::Fixed(1), 32), covers.to_vec())
}

/// 結果はどれも接続を保ち、`may_write` は書込みの step の直前に 1 回だけ呼ばれる。
#[tokio::test(start_paused = true)]
async fn write_together_asks_once_right_before_the_write() {
    use TogetherProgress::*;
    let (read, write) = (
        || Read(together_step(&[1])),
        || Write(together_step(&[0, 1])),
    );
    let error = || ItemError::Rejected("x".into());
    for (answers, allow, expected, sends, asked) in [
        (vec![], true, None, 0, vec![]),
        (
            vec![NotOneRequest],
            true,
            Some(TogetherWrite::NotOneRequest),
            0,
            vec![],
        ),
        (
            vec![Rejected(vec![error(); 2])],
            true,
            Some(TogetherWrite::Rejected(vec![error(); 2])),
            0,
            vec![],
        ),
        (
            vec![read(), Rejected(vec![error(); 2])],
            true,
            Some(TogetherWrite::Rejected(vec![error(); 2])),
            1,
            vec![],
        ),
        (
            vec![write(), Written],
            true,
            Some(TogetherWrite::Written),
            1,
            vec![0],
        ),
        (
            vec![read(), write(), read(), Written],
            true,
            Some(TogetherWrite::Written),
            3,
            vec![1],
        ),
        (
            vec![read(), write(), Uncertain(error())],
            true,
            Some(TogetherWrite::Uncertain(error())),
            2,
            vec![1],
        ),
        (
            vec![write(), Written],
            false,
            Some(TogetherWrite::Held),
            0,
            vec![0],
        ),
        (
            vec![read(), write(), read(), Written],
            false,
            Some(TogetherWrite::Held),
            1,
            vec![1],
        ),
    ] {
        let events = Arc::<Recorder>::default();
        let got = run_together(answers.clone(), allow, events).await;
        assert_eq!(got, (Ok(expected), true, sends, asked), "{answers:?}");
    }
}

/// 無音の待ちの間に許可が取り消されたら送らない。待ちが失敗するなら訊かない。
#[tokio::test(start_paused = true)]
async fn write_together_asks_after_the_quiet_wait() {
    let gap = Duration::from_millis(4);
    let stats = Arc::<Stats>::default();
    let events = Arc::<Recorder>::default();
    let mut conn = Conn::new(stats.clone());
    conn.gap = gap;
    conn.together = vec![
        TogetherProgress::Write(together_step(&[0])),
        TogetherProgress::Written,
    ];
    let mut s = session(conn.clone(), Wire::new(stats.clone()), events.clone());
    let start = Instant::now();
    s.core.as_mut().unwrap().last_quiet_from = Some(start);
    let allowed = std::sync::atomic::AtomicBool::new(true);
    let mut asked = None;
    let mut may_write = || {
        asked = Some(start.elapsed());
        allowed.load(Ordering::SeqCst)
    };
    let items = [item()];
    let (outcome, ()) = tokio::join!(s.write_batch_together(&items, &mut may_write), async {
        tokio::time::sleep(gap / 2).await;
        allowed.store(false, Ordering::SeqCst);
    });
    assert_eq!(outcome, Ok(Some(TogetherWrite::Held)));
    assert!(asked.unwrap() >= gap, "{asked:?}");
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
    assert!(s.is_connected() && events.0.lock().unwrap().is_empty());

    conn.gap = MAX_INTER_FRAME_GAP + Duration::from_millis(1);
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    let mut may_write = || panic!("nothing to send");
    let outcome = s.write_batch_together(&items, &mut may_write).await;
    assert!(
        matches!(outcome, Err(FatalError::Protocol(_))),
        "{outcome:?}"
    );
    assert_eq!(stats.sends.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn write_together_contract_violations_are_fatal() {
    use TogetherProgress::*;
    let (read, write) = (
        || Read(together_step(&[0])),
        || Write(together_step(&[0, 1])),
    );
    let error = || ItemError::Rejected("x".into());
    let bad_step = || Planned::new(Step::new(vec![1], FrameRule::Fixed(1), 0), vec![0, 1]);
    for (answers, check, sends, asked) in [
        (vec![write(), write()], "C10", 1, 1),
        (vec![write(), NotOneRequest], "C10", 1, 1),
        (vec![write(), Unsupported], "C10", 1, 1),
        (vec![write(), Rejected(vec![error(); 2])], "C10", 1, 1),
        (vec![read(), NotOneRequest], "C10", 1, 0),
        (vec![read(), Unsupported], "C10", 1, 0),
        (vec![Written], "C10", 0, 0),
        (vec![Uncertain(error())], "C10", 0, 0),
        (vec![read(), Written], "C10", 1, 0),
        (vec![Rejected(vec![error()])], "C3", 0, 0),
        (vec![Write(together_step(&[2]))], "C10", 0, 0),
        // Write の covers は全件。
        (vec![Write(together_step(&[0])), Written], "C10", 0, 0),
        (vec![Read(together_step(&[0, 0]))], "C10", 0, 0),
        (vec![Write(bad_step())], "C9", 0, 0),
        // 3 × 2 件 + 8 step まで。
        (vec![read()], "C16", 14, 0),
        (vec![write(), read()], "C16", 14, 1),
    ] {
        let events = Arc::<Recorder>::default();
        let (outcome, connected, sent, calls) =
            run_together(answers.clone(), true, events.clone()).await;
        assert!(
            matches!(outcome, Err(FatalError::Protocol(_))),
            "{answers:?}: {outcome:?}"
        );
        assert!(events.has(check) && !connected, "{answers:?}");
        assert_eq!((sent, calls.len()), (sends, asked), "{answers:?}");
    }
}

/// 書けない接続では、ドライバに訊かずに `None`。
#[tokio::test(start_paused = true)]
async fn write_together_needs_a_connection_that_may_write() {
    let stats = Arc::<Stats>::default();
    let mut conn = Conn::new(stats.clone());
    conn.error = Some(("write_together_next", FatalError::Protocol("asked".into())));
    let mut s = session(conn, Wire::new(stats.clone()), Arc::default());
    s.core.as_mut().unwrap().can_write = false;
    let mut may_write = || panic!("nothing to send");
    let outcome = s.write_batch_together(&[item()], &mut may_write).await;
    assert_eq!(outcome, Ok(None));
    assert!(s.is_connected());
}
