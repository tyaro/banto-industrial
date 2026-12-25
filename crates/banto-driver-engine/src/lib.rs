//! フレーム型のドライバを、期限つきの Session として動かす実行系（設計 §5）。
//!
//! 接続と手順の途中の状態は 1 個の Core が所有する。操作中は Session から取り出し、
//! 成功した時だけ戻すため、外側の future のキャンセルでも接続を再利用しない。
//! 任意の診断（`diagnostics-v1`）と時計合わせ（`clock-v1`、`MAX_CLOCK_STEPS`）も同じ Core の
//! 上で、読み書きと同じく 1 回ずつ排他に実行する。時計の読取り（`clock-read-v1`、
//! `MAX_CLOCK_READ_STEPS`、H3）も同じ。読取りは PLC に何も書かないので、時計合わせと違い
//! 書けない接続（`capabilities.write` が偽）でも出す。上限超過・途中の致命・キャンセルで
//! 接続を閉じるのは時計合わせと同じ。
//! broker は Frame をこの Session で実行する。接続の外側期限は TCP 接続 +
//! 32 step × response_timeout + CLOSE_TIMEOUT + ゆとりを含む。
//! シリアルの同期（設計 §7.3）は #803 で行う（2026-10-23 に後回しにした）。
//! 各 step の送信の前に、ドライバの `inter_frame_gap`（Modbus RTU の t3.5）だけ、
//! 前のフレームの最後のバイト（送り終え・受け終えの遅い方）から無音を空ける（§7.3.1）。
//! シリアルの send は flush（Unix では同期の tcdrain で runtime を止める）を呼ばないので、
//! 送り終えた時刻は `Transport::tx_time` で見積もる。
//! データグラムの通信路（UDP、#916。`Transport::datagram`）では、1 回の受信を 1 応答として
//! フレーム規則をそのデータグラム単体に当て（足りない・余る・`max_len` 超過はフレーム不正。
//! 次の受信を足し込まない）、各送信の前に溜まった受信を捨て、0 往復のハンドシェイクを断る
//! （接続が生きている根拠は応答だけ）。再送はしない（io-design §7.6）。
//! 公開する crate は API → engine → conformance の順に公開する。

pub mod decode;
pub mod sim;
pub mod transport;

use std::sync::Arc;
use std::time::Duration;

use banto_driver_api::{
    BoxFuture, CivilTime, ClockProgress, ClockReadProgress, ConnectContext, DiagnosticProgress,
    DiagnosticReport, FatalError, FrameCheck, FrameConnection, FrameDriver, FrameRule, ItemError,
    Planned, PrefixEncoding, PrefixSpec, RawValue, Session, Settings, Step, TagSpec,
    TogetherProgress, TogetherRead, TogetherWrite, Value, WriteItem, WriteProgress,
};
use tokio::time::{sleep_until, timeout, timeout_at, Instant};
use transport::{Transport, TransportSpec};

pub const MAX_HANDSHAKE_STEPS: usize = 32;
/// 時計合わせ（WIT `clock-v1`）1 回の step の上限（`Send`・`SendAfter` とも数える）。これを超える
/// 送信はドライバの契約違反（C16）として致命にし、接続を閉じる（結果は不明。自動では送り直さない）。
/// broker の外側の上限も同じ数で計る。
pub const MAX_CLOCK_STEPS: usize = 64;
/// 時計合わせの `SendAfter` の待ちの合計の上限。超える待ちは C16 として致命にする。
/// 待ちは応答の期限に数えないので、broker の外側の上限にはそのまま足す。
/// 12 秒は、回路の方式の完了の ON 待ち・OFF 待ちにそれぞれ最大 5 秒を許すため。
pub const MAX_CLOCK_WAIT: Duration = Duration::from_secs(12);
/// 時計合わせの `SendAfter` 1 回の待ちの上限。超える待ちは C16 として致命にする。
pub const MAX_CLOCK_SINGLE_WAIT: Duration = Duration::from_secs(1);
/// 時計の読取り（WIT `clock-read-v1`、H3）1 回の step の上限。超える `Send` は時計合わせと同じく
/// 契約違反（C16）として致命にし、接続を閉じる。SLMP の手順は 2 step（SM210–SM213 の確認と
/// SD の読取り）。broker の外側の上限も同じ数で計る。
pub const MAX_CLOCK_READ_STEPS: usize = 4;
/// broker の停止の上限（2 秒）より短い、致命時の後始末の上限。
pub const CLOSE_TIMEOUT: Duration = Duration::from_millis(100);
/// `inter_frame_gap` の上限。これを超える値はドライバの契約違反として、送信の前に
/// `FatalError::Protocol` で断る（縮めない。API は「エンジンが守る最小の無音」と定めている）。
/// 待ちは step の応答の期限 T の中に入る（T がこれより短ければ、待ちの途中で期限が来て `Timeout` になる）。
/// 300 baud 8N1 の t3.5 でも約 117 ms。
pub const MAX_INTER_FRAME_GAP: Duration = Duration::from_millis(500);

/// 適合テストとホストの診断で観測する出来事。通信の結果は変えない。
#[derive(Debug, Clone)]
pub enum EngineEvent {
    Violation {
        check: &'static str,
        detail: String,
    },
    DriverFatal {
        method: &'static str,
        error: FatalError,
    },
    StepStarted(Step),
    WriteStep(Vec<u32>),
}

/// 観測の実装は待機せずに返すこと。未指定なら契約違反だけをログに残す。
/// `StepStarted` の送信バイトにはハンドシェイクの認証情報などの秘密値が含まれうるため、
/// 観測側は送信バイトやイベント全体の Debug 表示をログに残してはならない。
pub trait EngineEvents: Send + Sync + 'static {
    fn record(&self, event: EngineEvent);
}

struct Core {
    conn: Box<dyn FrameConnection>,
    transport: Box<dyn Transport>,
    response_timeout: Duration,
    can_write: bool,
    outside: std::collections::HashSet<(String, banto_driver_api::TagKind)>,
    outside_before_accept: Option<std::collections::HashSet<(String, banto_driver_api::TagKind)>>,
    events: Option<Arc<dyn EngineEvents>>,
    /// 最後に送り終えた・受け終えた時刻の遅い方（フレーム間の無音の起点）。
    last_quiet_from: Option<Instant>,
}

/// 前のフレームの最後のバイトの時刻 `from` から `gap` が過ぎるまで待つ（`gap` は呼び手が
/// `MAX_INTER_FRAME_GAP` 以下を確かめ済み）。`gap` が 0 か `from` が無いなら待たない。
async fn wait_quiet(from: Option<Instant>, gap: Duration) {
    if let (Some(from), false) = (from, gap.is_zero()) {
        tokio::time::sleep_until(from + gap).await;
    }
}

/// 1 接続につき 1 個だけを作り、読み書きを直列に呼ぶ。
pub struct FrameSession {
    core: Option<Core>,
}

impl FrameSession {
    /// トランスポートを開き、プロトコルのハンドシェイクを完了する。
    pub async fn connect(
        driver: &dyn FrameDriver,
        settings: &Settings,
        spec: &TransportSpec,
        cx: &ConnectContext,
        events: Option<Arc<dyn EngineEvents>>,
    ) -> Result<Self, FatalError> {
        let transport = spec.connect(cx.connect_timeout).await?;
        Self::with_transport(driver, settings, transport, cx.response_timeout, events).await
    }

    /// ホストが開いた通信路も、実通信と同じ検証と期限で実行する。
    pub async fn with_transport(
        driver: &dyn FrameDriver,
        settings: &Settings,
        mut transport: Box<dyn Transport>,
        response_timeout: Duration,
        events: Option<Arc<dyn EngineEvents>>,
    ) -> Result<Self, FatalError> {
        let conn = match driver.create_connection(settings) {
            Ok(conn) => conn,
            Err(error) => {
                record_driver_error(&events, "create_connection", &error);
                let _ = timeout(CLOSE_TIMEOUT, transport.close()).await;
                return Err(error);
            }
        };
        let mut core = Core {
            conn,
            transport,
            response_timeout,
            can_write: driver.descriptor().capabilities.write,
            events,
            last_quiet_from: None,
            outside: std::collections::HashSet::new(),
            outside_before_accept: None,
        };
        let result = core.handshake().await;
        match result {
            Ok(()) => Ok(Self { core: Some(core) }),
            Err(error) => {
                core.close().await;
                Err(error)
            }
        }
    }

    pub fn is_connected(&self) -> bool {
        self.core.is_some()
    }

    /// C11 の純粋なドライバ呼び出し用。I/O や内部の受信バッファは公開しない。
    pub fn connection(&self) -> Option<&dyn FrameConnection> {
        self.core.as_ref().map(|core| core.conn.as_ref())
    }

    /// C11 の適合テスト専用の観測口。通常の読み書きは Session 経由で行う。
    /// ここを直接呼ぶ場合の違反処理は適合テスト側が担う。
    #[doc(hidden)]
    pub fn connection_mut(&mut self) -> Option<&mut (dyn FrameConnection + 'static)> {
        self.core.as_mut().map(|core| core.conn.as_mut())
    }

    /// 適合テストでは f64 への変換前の整数・浮動小数点・文字列を照合する。
    /// 計画・送受信・検証は Session::read_batch と同じ実行系を通る。
    pub async fn read_raw_batch(
        &mut self,
        specs: &[TagSpec],
    ) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
        let mut core = self.take_core()?;
        match core.read(specs).await {
            Ok(values) => {
                self.core = Some(core);
                Ok(values)
            }
            Err(error) => {
                core.close().await;
                Err(error)
            }
        }
    }

    fn take_core(&mut self) -> Result<Core, FatalError> {
        self.core
            .take()
            .ok_or_else(|| FatalError::Protocol("接続は破棄済みです".into()))
    }
}

const NOT_PLANNED: &str = "計画に含まれない";

fn outside_error() -> ItemError {
    ItemError::Unsupported("diagnostic proved tag outside the configured range".into())
}

/// 読めない件があり、まとめ読みを送らなかったときの結果。ほかの件は `Rejected`。
fn refuse_together(errors: Vec<Option<ItemError>>) -> Vec<Result<RawValue, ItemError>> {
    let not_sent = || ItemError::Rejected("ほかに読めないタグがあるため送っていません".into());
    errors
        .into_iter()
        .map(|error| Err(error.unwrap_or_else(not_sent)))
        .collect()
}

fn emit(events: &Option<Arc<dyn EngineEvents>>, event: EngineEvent) {
    if let Some(events) = events {
        events.record(event);
    }
}

fn record_driver_error(
    events: &Option<Arc<dyn EngineEvents>>,
    method: &'static str,
    error: &FatalError,
) {
    emit(
        events,
        EngineEvent::DriverFatal {
            method,
            error: error.clone(),
        },
    );
    if matches!(error, FatalError::Io(_) | FatalError::Timeout) {
        let detail = format!(
            "{method} が {error:?} を返した（フレーム型は Io / Timeout を返してはならない）"
        );
        tracing::warn!(%detail, "フレーム型ドライバの契約違反");
        emit(
            events,
            EngineEvent::Violation {
                check: "C4",
                detail,
            },
        );
    }
}

impl Session for FrameSession {
    fn refresh_diagnostic<'a>(&'a mut self) -> BoxFuture<'a, Result<(), FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            let result = match core.conn.refresh_for_diagnostic() {
                Ok(true) => core.handshake().await,
                Ok(false) => Ok(()),
                Err(error) => Err(error),
            };
            match result {
                Ok(()) => {
                    self.core = Some(core);
                    Ok(())
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    fn diagnose_batch<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Option<DiagnosticReport>, FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            if !core.conn.supports_diagnostics() {
                self.core = Some(core);
                return Ok(None);
            }
            match core.diagnose(specs).await {
                Ok(report) => {
                    self.core = Some(core);
                    Ok(Some(report))
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    /// 時計合わせ。契約の無いドライバ・書けない接続（`capabilities.write` が偽）では
    /// 何も送らずに `None`。手順の途中の失敗（致命・step 超過・期限切れ・外側のキャンセル）は
    /// 接続を閉じる（診断と同じ。時計が既に変わっているかは分からない）。
    fn set_clock<'a>(
        &'a mut self,
        time: CivilTime,
    ) -> BoxFuture<'a, Result<Option<Result<(), ItemError>>, FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            if !core.can_write || !core.conn.supports_clock() {
                self.core = Some(core);
                return Ok(None);
            }
            match core.set_clock(&time).await {
                Ok(result) => {
                    self.core = Some(core);
                    Ok(Some(result))
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    /// 時計の読取り。契約の無いドライバでは何も送らずに `None`。PLC に何も書かないので、
    /// 書けない接続でも出す。手順の途中の失敗（致命・step 超過・期限切れ・外側のキャンセル）は
    /// 時計合わせと同じく接続を閉じる。
    fn read_clock(
        &mut self,
    ) -> BoxFuture<'_, Result<Option<Result<CivilTime, ItemError>>, FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            if !core.conn.supports_clock_read() {
                self.core = Some(core);
                return Ok(None);
            }
            match core.read_clock().await {
                Ok(result) => {
                    self.core = Some(core);
                    Ok(Some(result))
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    fn accept_diagnostic(&mut self, specs: &[TagSpec], report: &DiagnosticReport) {
        if specs.len() != report.tags.len() {
            return;
        }
        if let Some(core) = self.core.as_mut() {
            for (spec, result) in specs.iter().zip(&report.tags) {
                if spec.address.canonical != result.address {
                    return;
                }
            }
            core.outside_before_accept = Some(core.outside.clone());
            for (spec, result) in specs.iter().zip(&report.tags) {
                let key = (spec.address.canonical.clone(), spec.kind.clone());
                if matches!(result.verdict, banto_driver_api::TagVerdict::Outside(_)) {
                    core.outside.insert(key);
                } else {
                    core.outside.remove(&key);
                }
            }
        }
    }

    fn discard_diagnostic(&mut self) {
        if let Some(core) = self.core.as_mut() {
            if let Some(previous) = core.outside_before_accept.take() {
                core.outside = previous;
            }
        }
    }

    fn read_batch<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Vec<Result<Value, ItemError>>, FatalError>> {
        Box::pin(async move {
            self.read_raw_batch(specs)
                .await
                .map(|values| decode::decode_values(specs, values))
        })
    }

    /// 計画が送る step 1 つのときだけ送る。
    fn read_batch_together<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> BoxFuture<'a, Result<Option<TogetherRead>, FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            match core.read_together(specs).await {
                Ok(values) => {
                    self.core = Some(core);
                    Ok(Some(match values {
                        Some(values) => TogetherRead::Read(decode::decode_values(specs, values)),
                        None => TogetherRead::NotOneRequest,
                    }))
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    fn write_batch<'a>(
        &'a mut self,
        items: &'a [WriteItem],
    ) -> BoxFuture<'a, Result<Vec<Result<(), ItemError>>, FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            match core.write(items).await {
                Ok(values) => {
                    self.core = Some(core);
                    Ok(values)
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    fn write_batch_together<'a>(
        &'a mut self,
        items: &'a [WriteItem],
        may_write: &'a mut (dyn FnMut() -> bool + Send),
    ) -> BoxFuture<'a, Result<Option<TogetherWrite>, FatalError>> {
        Box::pin(async move {
            let mut core = self.take_core()?;
            match core.write_together(items, may_write).await {
                Ok(outcome) => {
                    self.core = Some(core);
                    Ok(outcome)
                }
                Err(error) => {
                    core.close().await;
                    Err(error)
                }
            }
        })
    }

    fn disconnect(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some(mut core) = self.core.take() {
                if let Some(step) = core.conn.farewell() {
                    // 別れの応答は待たず、送信（と手前の無音の待ち）にも期限を掛ける。
                    let gap = core.conn.inter_frame_gap();
                    if gap > MAX_INTER_FRAME_GAP {
                        // 応答を待たない後始末なので、送らずに閉じる（違反の記録は残す）。
                        let _ = core.gap_violation(gap);
                        core.close().await;
                        return;
                    }
                    let from = core.last_quiet_from;
                    let _ = timeout(core.response_timeout.min(Duration::from_secs(1)), async {
                        wait_quiet(from, gap).await;
                        let send_start = Instant::now();
                        if core.transport.send(&step.send).await.is_ok() {
                            // シリアルの send は drain しないので、閉じると
                            // 送信待ちのフレームが切れるので、送り終えの見積もりまで待ってから閉じる。
                            sleep_until(send_start + core.transport.tx_time(step.send.len())).await;
                        }
                    })
                    .await;
                }
                core.close().await;
            }
        })
    }
}

impl Core {
    fn driver_fatal(&self, method: &'static str, error: FatalError) -> FatalError {
        record_driver_error(&self.events, method, &error);
        error
    }

    fn violation_fatal(&self, check: &'static str, detail: String) -> FatalError {
        tracing::warn!(%check, %detail, "フレーム型ドライバの契約違反");
        emit(
            &self.events,
            EngineEvent::Violation {
                check,
                detail: detail.clone(),
            },
        );
        FatalError::Protocol(detail)
    }

    fn gap_violation(&self, gap: Duration) -> FatalError {
        self.violation_fatal(
            "C9",
            format!("inter_frame_gap {gap:?} が上限 {MAX_INTER_FRAME_GAP:?} を超えている"),
        )
    }

    async fn close(&mut self) {
        let _ = timeout(CLOSE_TIMEOUT, self.transport.close()).await;
    }

    async fn handshake(&mut self) -> Result<(), FatalError> {
        let mut previous = None;
        // 応答を待つ step（`FrameRule::None` 以外）を往復できた数。
        let mut round_trips = 0usize;
        for steps in 0..=MAX_HANDSHAKE_STEPS {
            match self
                .conn
                .handshake_next(previous.as_deref())
                .map_err(|e| self.driver_fatal("handshake_next", e))?
            {
                None if round_trips == 0 && self.transport.datagram() => {
                    // UDP には接続の確立がなく、相手が居る根拠はハンドシェイクの応答だけ（#916 の作者決定）。
                    return Err(FatalError::Protocol(
                        "UDP の接続には応答を待つハンドシェイクが 1 往復以上必要です\
                         （このドライバのハンドシェイクは往復しない）"
                            .into(),
                    ));
                }
                None => return Ok(()),
                Some(_) if steps == MAX_HANDSHAKE_STEPS => {
                    return Err(self.violation_fatal(
                        "C7",
                        format!("ハンドシェイクが {MAX_HANDSHAKE_STEPS} step で終わらない"),
                    ))
                }
                Some(step) => {
                    let response = self.exchange(&step).await?;
                    if !matches!(step.expect, FrameRule::None) {
                        round_trips += 1;
                    }
                    previous = Some(response);
                }
            }
        }
        unreachable!()
    }

    async fn diagnose(&mut self, specs: &[TagSpec]) -> Result<DiagnosticReport, FatalError> {
        const MAX_DIAGNOSTIC_STEPS: usize = 16;
        let mut previous = None;
        for step in 0..=MAX_DIAGNOSTIC_STEPS {
            match self
                .conn
                .diagnose_next(specs, previous.as_deref())
                .map_err(|e| self.driver_fatal("diagnose_next", e))?
            {
                DiagnosticProgress::Send(_) if step == MAX_DIAGNOSTIC_STEPS => {
                    return Err(
                        self.violation_fatal("C16", "diagnostic step limit exceeded".into())
                    );
                }
                DiagnosticProgress::Send(next) => previous = Some(self.exchange(&next).await?),
                DiagnosticProgress::Done(report) => {
                    if report.tags.len() != specs.len()
                        || report
                            .tags
                            .iter()
                            .zip(specs)
                            .any(|(result, spec)| result.address != spec.address.canonical)
                    {
                        return Err(self.violation_fatal(
                            "C3",
                            "diagnostic results differ from requested tags".into(),
                        ));
                    }
                    // Guest-owned range semantics are opaque to the host, but
                    // the result shape and display strings remain bounded.
                    let text_ok = |text: &str| text.len() <= 256;
                    let model_ok = report.model.as_ref().is_none_or(|model| {
                        model.raw_name.len() <= 64 && text_ok(&model.name) && text_ok(&model.family)
                    });
                    let counts_ok = report.counts.len() <= 16
                        && report.counts.iter().all(|count| {
                            text_ok(&count.area)
                                && text_ok(&count.scope)
                                && text_ok(&count.unit)
                                && text_ok(&count.source)
                                && match &count.bound {
                                    banto_driver_api::CountBound::Unknown(reason) => {
                                        text_ok(reason)
                                    }
                                    _ => true,
                                }
                        });
                    let verdicts_ok = report.tags.iter().all(|tag| {
                        let reason = match &tag.verdict {
                            banto_driver_api::TagVerdict::Inside(reason)
                            | banto_driver_api::TagVerdict::Outside(reason)
                            | banto_driver_api::TagVerdict::Unknown(reason)
                            | banto_driver_api::TagVerdict::Invalid(reason)
                            | banto_driver_api::TagVerdict::Unsupported(reason) => reason,
                        };
                        text_ok(reason)
                    });
                    if !model_ok
                        || !report.model_reason.as_deref().is_none_or(text_ok)
                        || !counts_ok
                        || !verdicts_ok
                    {
                        return Err(self.violation_fatal(
                            "C9",
                            "diagnostic report exceeds host display limits".into(),
                        ));
                    }
                    return Ok(report);
                }
            }
        }
        unreachable!()
    }

    async fn set_clock(&mut self, time: &CivilTime) -> Result<Result<(), ItemError>, FatalError> {
        let mut previous = None;
        let mut waited = Duration::ZERO;
        for step in 0..=MAX_CLOCK_STEPS {
            match self
                .conn
                .set_clock_next(time, previous.as_deref())
                .map_err(|e| self.driver_fatal("set_clock_next", e))?
            {
                ClockProgress::Send(_) | ClockProgress::SendAfter(..)
                    if step == MAX_CLOCK_STEPS =>
                {
                    return Err(self.violation_fatal(
                        "C16",
                        format!("時計合わせの手順が上限 {MAX_CLOCK_STEPS} step を超えた"),
                    ));
                }
                ClockProgress::Send(next) => previous = Some(self.exchange(&next).await?),
                ClockProgress::SendAfter(wait, next) => {
                    waited = waited.saturating_add(wait);
                    if wait > MAX_CLOCK_SINGLE_WAIT || waited > MAX_CLOCK_WAIT {
                        return Err(self.violation_fatal(
                            "C16",
                            format!(
                                "時計合わせの待ちが上限を超えた（今回 {wait:?}、合計 {waited:?}、\
                                 1 回 {MAX_CLOCK_SINGLE_WAIT:?}・合計 {MAX_CLOCK_WAIT:?}）"
                            ),
                        ));
                    }
                    tokio::time::sleep(wait).await;
                    previous = Some(self.exchange(&next).await?);
                }
                ClockProgress::Done(result) => return Ok(result),
                other => {
                    return Err(self.violation_fatal(
                        "C10",
                        format!("set_clock_next が未知の ClockProgress を返した: {other:?}"),
                    ))
                }
            }
        }
        unreachable!()
    }

    async fn read_clock(&mut self) -> Result<Result<CivilTime, ItemError>, FatalError> {
        let mut previous = None;
        for step in 0..=MAX_CLOCK_READ_STEPS {
            match self
                .conn
                .read_clock_next(previous.as_deref())
                .map_err(|e| self.driver_fatal("read_clock_next", e))?
            {
                ClockReadProgress::Send(_) if step == MAX_CLOCK_READ_STEPS => {
                    return Err(self.violation_fatal(
                        "C16",
                        format!("時計の読取りの手順が上限 {MAX_CLOCK_READ_STEPS} step を超えた"),
                    ));
                }
                ClockReadProgress::Send(next) => previous = Some(self.exchange(&next).await?),
                ClockReadProgress::Done(result) => return Ok(result),
                other => {
                    return Err(self.violation_fatal(
                        "C10",
                        format!("read_clock_next が未知の ClockReadProgress を返した: {other:?}"),
                    ))
                }
            }
        }
        unreachable!()
    }

    async fn read(
        &mut self,
        specs: &[TagSpec],
    ) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
        if self.outside.is_empty() {
            return self.read_unchecked(specs).await;
        }
        let active: Vec<(usize, TagSpec)> = specs
            .iter()
            .enumerate()
            .filter(|(_, spec)| !self.is_outside(spec))
            .map(|(index, spec)| (index, spec.clone()))
            .collect();
        let mut results = vec![Err(outside_error()); specs.len()];
        if !active.is_empty() {
            let requested: Vec<_> = active.iter().map(|(_, spec)| spec.clone()).collect();
            let values = self.read_unchecked(&requested).await?;
            for ((index, _), value) in active.into_iter().zip(values) {
                results[index] = value;
            }
        }
        Ok(results)
    }

    async fn read_unchecked(
        &mut self,
        specs: &[TagSpec],
    ) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
        let (planned, unplanned) = self.plan_read(specs)?;
        self.run_read(specs, &planned, unplanned).await
    }

    /// 全件を 1 つの step で読む。`None` は 2 つ以上要るとき。読めない件があるときも含め、
    /// 1 つの step で全件を覆えなければ何も送らない。
    async fn read_together(
        &mut self,
        specs: &[TagSpec],
    ) -> Result<Option<Vec<Result<RawValue, ItemError>>>, FatalError> {
        let outside: Vec<_> = specs
            .iter()
            .map(|spec| self.is_outside(spec).then(outside_error))
            .collect();
        if outside.iter().any(Option::is_some) {
            return Ok(Some(refuse_together(outside)));
        }
        let planned = self
            .conn
            .plan_read_together(specs)
            .map_err(|e| self.driver_fatal("plan_read_together", e))?;
        let unplanned = self.check_plan(specs, &planned)?;
        if unplanned.iter().any(Option::is_some) {
            return Ok(Some(refuse_together(unplanned)));
        }
        if planned.len() > 1 {
            return Ok(None);
        }
        self.run_read(specs, &planned, unplanned).await.map(Some)
    }

    fn is_outside(&self, spec: &TagSpec) -> bool {
        !self.outside.is_empty()
            && self
                .outside
                .contains(&(spec.address.canonical.clone(), spec.kind.clone()))
    }

    /// 読取りの計画と、計画に含まれない件の理由（件ごと。`None` は計画に含まれる）。何も送らない。
    fn plan_read(
        &mut self,
        specs: &[TagSpec],
    ) -> Result<(Vec<Planned>, Vec<Option<ItemError>>), FatalError> {
        let planned = self
            .conn
            .plan_read(specs)
            .map_err(|e| self.driver_fatal("plan_read", e))?;
        let unplanned = self.check_plan(specs, &planned)?;
        Ok((planned, unplanned))
    }

    /// 計画の契約（C9・C3）を確かめ、計画に含まれない件の理由を返す。
    fn check_plan(
        &mut self,
        specs: &[TagSpec],
        planned: &[Planned],
    ) -> Result<Vec<Option<ItemError>>, FatalError> {
        if planned.len() > specs.len().saturating_add(8) {
            return Err(self.violation_fatal(
                "C9",
                "読み取りの手順が specs.len() + 8 step を超えた".into(),
            ));
        }
        let mut seen = vec![false; specs.len()];
        for p in planned {
            for &cover in &p.covers {
                let Some(slot) = seen.get_mut(cover as usize) else {
                    return Err(self.violation_fatal(
                        "C3",
                        format!("plan_read の covers に範囲外の添字 {cover}"),
                    ));
                };
                if *slot {
                    return Err(self.violation_fatal(
                        "C3",
                        format!("plan_read の covers で添字 {cover} が 2 回出た"),
                    ));
                }
                *slot = true;
            }
        }
        Ok(specs
            .iter()
            .zip(&seen)
            .map(|(spec, &covered)| {
                (!covered).then(|| {
                    ItemError::Unsupported(
                        self.conn
                            .unplanned_reason(spec)
                            .unwrap_or_else(|| NOT_PLANNED.into()),
                    )
                })
            })
            .collect())
    }

    /// 確かめた計画を送り、件ごとの結果にする。
    async fn run_read(
        &mut self,
        specs: &[TagSpec],
        planned: &[Planned],
        unplanned: Vec<Option<ItemError>>,
    ) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
        // 計画に含まれる件は、下で読んだ値に置き換わる。
        let mut out: Vec<Result<RawValue, ItemError>> = unplanned
            .into_iter()
            .map(|error| Err(error.unwrap_or_else(|| ItemError::Unsupported(NOT_PLANNED.into()))))
            .collect();
        for p in planned {
            let response = self.exchange(&p.step).await?;
            let decoded = self
                .conn
                .decode_read(p, specs, &response)
                .map_err(|e| self.driver_fatal("decode_read", e))?;
            if decoded.len() != p.covers.len() {
                return Err(self.violation_fatal(
                    "C3",
                    format!(
                        "decode_read が {} 件を返した（covers は {} 件）",
                        decoded.len(),
                        p.covers.len()
                    ),
                ));
            }
            for (&cover, value) in p.covers.iter().zip(decoded) {
                out[cover as usize] = value;
            }
        }
        Ok(out)
    }

    async fn write(
        &mut self,
        items: &[WriteItem],
    ) -> Result<Vec<Result<(), ItemError>>, FatalError> {
        if !self.can_write {
            return Ok(vec![
                Err(ItemError::Unsupported(
                    "このドライバは書き込みに対応していません".into()
                ));
                items.len()
            ]);
        }
        let max_steps = items.len().saturating_mul(3).saturating_add(8);
        let mut previous = None;
        for steps in 0..=max_steps {
            match self
                .conn
                .write_next(items, previous.as_deref())
                .map_err(|e| self.driver_fatal("write_next", e))?
            {
                WriteProgress::Done(results) => {
                    if results.len() != items.len() {
                        return Err(self.violation_fatal("C3", format!("書き込みの結果の件数が要求と合わない（Done が {} 件、items は {} 件）", results.len(), items.len())));
                    }
                    return Ok(results);
                }
                WriteProgress::Send(_) if steps == max_steps => {
                    return Err(self.violation_fatal(
                        "C16",
                        format!("書き込みの手順が上限 {max_steps} step を超えた"),
                    ))
                }
                WriteProgress::Send(planned) => {
                    self.check_write_covers("write_next", &planned, items.len())?;
                    if let Some(events) = &self.events {
                        events.record(EngineEvent::WriteStep(planned.covers.clone()));
                    }
                    previous = Some(self.exchange(&planned.step).await?);
                }
                other => {
                    return Err(self.violation_fatal(
                        "C10",
                        format!("write_next が未知の WriteProgress を返した: {other:?}"),
                    ))
                }
            }
        }
        unreachable!()
    }

    fn check_write_covers(
        &self,
        method: &str,
        planned: &Planned,
        items: usize,
    ) -> Result<(), FatalError> {
        let mut seen = std::collections::BTreeSet::new();
        for &cover in &planned.covers {
            if cover as usize >= items || !seen.insert(cover) {
                return Err(self.violation_fatal(
                    "C10",
                    format!("{method} の covers に範囲外か重複の添字 {cover}"),
                ));
            }
        }
        Ok(())
    }

    /// 全件を 1 つの書込みの要求で書く（#1668）。`may_write` は書込みの step を送る直前に
    /// 1 回だけ呼ぶ。書けない接続と、契約の無いドライバでは何も送らずに `None`。
    async fn write_together(
        &mut self,
        items: &[WriteItem],
        may_write: &mut (dyn FnMut() -> bool + Send),
    ) -> Result<Option<TogetherWrite>, FatalError> {
        if !self.can_write {
            return Ok(None);
        }
        let max_steps = items.len().saturating_mul(3).saturating_add(8);
        let mut previous = None;
        let mut written = false;
        for steps in 0..=max_steps {
            let progress = self
                .conn
                .write_together_next(items, previous.as_deref())
                .map_err(|e| self.driver_fatal("write_together_next", e))?;
            // 送る前にしか返せない答えと、書込みの前・後にしか返せない答え。
            let in_order = match &progress {
                TogetherProgress::Unsupported | TogetherProgress::NotOneRequest => steps == 0,
                TogetherProgress::Rejected(_) | TogetherProgress::Write(_) => !written,
                TogetherProgress::Written | TogetherProgress::Uncertain(_) => written,
                _ => true,
            };
            if !in_order {
                return Err(self.violation_fatal(
                    "C10",
                    format!(
                        "write_together_next が {steps} step の後（書込みは{}）に {progress:?} を返した",
                        if written { "送信済み" } else { "未送信" }
                    ),
                ));
            }
            let is_write = matches!(progress, TogetherProgress::Write(_));
            let planned = match progress {
                TogetherProgress::Unsupported => return Ok(None),
                TogetherProgress::NotOneRequest => return Ok(Some(TogetherWrite::NotOneRequest)),
                TogetherProgress::Rejected(errors) if errors.len() != items.len() => {
                    return Err(self.violation_fatal(
                        "C3",
                        format!(
                            "書き込みの結果の件数が要求と合わない（Rejected が {} 件、items は {} 件）",
                            errors.len(),
                            items.len()
                        ),
                    ));
                }
                TogetherProgress::Rejected(errors) => {
                    return Ok(Some(TogetherWrite::Rejected(errors)))
                }
                TogetherProgress::Written => return Ok(Some(TogetherWrite::Written)),
                TogetherProgress::Uncertain(error) => {
                    return Ok(Some(TogetherWrite::Uncertain(error)))
                }
                TogetherProgress::Read(planned) | TogetherProgress::Write(planned) => planned,
                other => {
                    return Err(self.violation_fatal(
                        "C10",
                        format!(
                            "write_together_next が未知の TogetherProgress を返した: {other:?}"
                        ),
                    ))
                }
            };
            if steps == max_steps {
                return Err(self.violation_fatal(
                    "C16",
                    format!("書き込みの手順が上限 {max_steps} step を超えた"),
                ));
            }
            self.check_write_covers("write_together_next", &planned, items.len())?;
            // 重複と範囲外は上で断ったので、件数が合えば全件。
            if is_write && planned.covers.len() != items.len() {
                return Err(self.violation_fatal(
                    "C10",
                    format!(
                        "write_together_next の Write の covers が全件でない（{} 件、items は {} 件）",
                        planned.covers.len(),
                        items.len()
                    ),
                ));
            }
            let events = self.events.clone();
            let record_write_step = move || {
                if let Some(events) = &events {
                    events.record(EngineEvent::WriteStep(planned.covers.clone()));
                }
            };
            if is_write {
                // 送らなかった step はイベントに残さないので、記録は関門の中。
                let mut may_send = || {
                    let allowed = may_write();
                    if allowed {
                        record_write_step();
                    }
                    allowed
                };
                let Some(response) = self.exchange_if(&planned.step, Some(&mut may_send)).await?
                else {
                    return Ok(Some(TogetherWrite::Held));
                };
                previous = Some(response);
                written = true;
            } else {
                record_write_step();
                previous = Some(self.exchange(&planned.step).await?);
            }
        }
        unreachable!()
    }

    async fn exchange(&mut self, step: &Step) -> Result<Vec<u8>, FatalError> {
        let response = self.exchange_if(step, None).await?;
        Ok(response.expect("関門の無い step は必ず送る"))
    }

    /// `may_send` があれば、送る前の待ち（フレーム間の無音、データグラムの破棄）がすべて済んだ後、
    /// 送る直前（間に await を挟まない）に 1 回だけ呼ぶ。`false` なら何も送らず `Ok(None)`。
    /// 送れない step と、待ちで失敗した step では呼ばない。呼んで `true` の後の `Err` は、
    /// 相手に届いたかもしれない。
    async fn exchange_if(
        &mut self,
        step: &Step,
        may_send: Option<&mut (dyn FnMut() -> bool + Send)>,
    ) -> Result<Option<Vec<u8>>, FatalError> {
        self.validate_step(step)?;
        if may_send.is_none() {
            self.record_started(step);
        }
        // 期限は待ちの前に決める。フレーム間の無音（設計 §7.3.1）の待ちも step の応答の期限 T の中
        // （長さは MAX_INTER_FRAME_GAP 以下）。broker の外側の上限 `2T × step 上限 + 1 秒` の前提を保つ。
        let deadline = Instant::now()
            .checked_add(self.response_timeout)
            .ok_or_else(|| {
                FatalError::InvalidConfig("応答の期限が時刻の範囲を超えました".into())
            })?;
        let gap = self.conn.inter_frame_gap();
        if gap > MAX_INTER_FRAME_GAP {
            return Err(self.gap_violation(gap));
        }
        timeout_at(deadline, wait_quiet(self.last_quiet_from, gap))
            .await
            .map_err(|_| FatalError::Timeout)?;
        let datagram = self.transport.datagram();
        if datagram {
            // 前の要求への重複・遅れたデータグラムを、この要求の応答と取り違えない。
            timeout_at(deadline, self.transport.discard_input())
                .await
                .map_err(|_| FatalError::Timeout)?;
        }
        if let Some(may_send) = may_send {
            if !may_send() {
                return Ok(None);
            }
            self.record_started(step);
        }
        // tx_time の見積もりの起点は、待ちの後の時刻。
        let send_start = Instant::now();
        timeout_at(deadline, self.transport.send(&step.send))
            .await
            .map_err(|_| FatalError::Timeout)??;
        // 送り終えた時刻の見積もり: send が返った時刻と、開始 + バイト数 × 1 文字の時間の遅い方。
        let sent_at = Instant::now().max(send_start + self.transport.tx_time(step.send.len()));
        self.last_quiet_from = Some(sent_at);
        if matches!(step.expect, FrameRule::None) {
            return Ok(Some(Vec::new()));
        }
        if datagram {
            return self.receive_datagram(step, deadline).await.map(Some);
        }
        let mut buf = Vec::new();
        loop {
            // recv も先頭ノイズの破棄も、同じ期限を延長しない。
            if Instant::now() >= deadline {
                return Err(FatalError::Timeout);
            }
            let before = buf.len();
            let n = timeout_at(deadline, self.transport.recv(&mut buf))
                .await
                .map_err(|_| FatalError::Timeout)??;
            let received_at = Instant::now();
            self.last_quiet_from = Some(
                self.last_quiet_from
                    .map_or(received_at, |t| t.max(received_at)),
            );
            if n == 0 {
                return Err(FatalError::Io("相手が接続を閉じた".into()));
            }
            if buf.len().checked_sub(before) != Some(n) {
                return Err(FatalError::Protocol(
                    "Transport::recv の件数と受信が合いません".into(),
                ));
            }
            if let Some(len) = self.check_complete(step, &mut buf)? {
                if len > step.max_len as usize {
                    return Err(FatalError::Framing("応答が max_len を超えた".into()));
                }
                buf.truncate(len);
                return Ok(Some(buf));
            }
            if buf.len() >= step.max_len as usize {
                return Err(FatalError::Framing(
                    "応答が max_len までに完結しない".into(),
                ));
            }
        }
    }

    fn record_started(&self, step: &Step) {
        if let Some(events) = &self.events {
            events.record(EngineEvent::StepStarted(step.clone()));
        }
    }

    /// データグラムの通信路の受信: 1 データグラム = 1 応答（io-design §7.6）。再送も、次の受信の
    /// 足し込みもしない。フレーム規則はこのデータグラム単体に当て、`max_len` 超過・足りない・
    /// 余りがあるはフレーム不正（接続を閉じる。同じ相手への次の接続は直前のポートを使わないので、遅れた応答はそこに届かない）。
    async fn receive_datagram(
        &mut self,
        step: &Step,
        deadline: Instant,
    ) -> Result<Vec<u8>, FatalError> {
        let mut buf = Vec::new();
        let n = timeout_at(deadline, self.transport.recv(&mut buf))
            .await
            .map_err(|_| FatalError::Timeout)??;
        let received_at = Instant::now();
        self.last_quiet_from = Some(
            self.last_quiet_from
                .map_or(received_at, |t| t.max(received_at)),
        );
        if buf.len() != n {
            return Err(FatalError::Protocol(
                "Transport::recv の件数と受信が合いません".into(),
            ));
        }
        if n > step.max_len as usize {
            return Err(FatalError::Framing(format!(
                "応答のデータグラム（{n} バイト）が max_len（{}）を超えた",
                step.max_len
            )));
        }
        match self.check_complete(step, &mut buf)? {
            Some(len) if len == buf.len() => Ok(buf),
            Some(len) => Err(FatalError::Framing(format!(
                "応答のデータグラムにフレームの後ろの余り（{} バイト）がある",
                buf.len() - len
            ))),
            None => Err(FatalError::Framing(format!(
                "応答のデータグラム（{n} バイト）でフレームが完結しない"
            ))),
        }
    }

    fn validate_step(&mut self, step: &Step) -> Result<(), FatalError> {
        let problem = match &step.expect {
            FrameRule::None => None,
            _ if step.max_len == 0 => Some("max_len が 0".to_owned()),
            FrameRule::Fixed(n) if *n == 0 || *n > step.max_len => {
                Some(format!("Fixed({n}) が 1..=max_len（{}）の外", step.max_len))
            }
            FrameRule::Terminator(t) if t.is_empty() || t.len() > step.max_len as usize => {
                Some("Terminator が空か max_len を超えた".to_owned())
            }
            FrameRule::LengthPrefixed(p)
                if p.width == 0 || (p.encoding == PrefixEncoding::Binary && p.width > 8) =>
            {
                Some(format!("LengthPrefixed の width {} は読めない", p.width))
            }
            FrameRule::LengthPrefixed(p)
                if p.offset
                    .checked_add(u32::from(p.width))
                    .is_none_or(|n| n > step.max_len) =>
            {
                Some("長さ欄が max_len の外です".into())
            }
            FrameRule::LengthPrefixed(p)
                if !matches!(
                    p.encoding,
                    PrefixEncoding::Binary | PrefixEncoding::AsciiHex | PrefixEncoding::AsciiDec
                ) =>
            {
                Some("未知の長さ欄の符号化です".into())
            }
            FrameRule::Fixed(_)
            | FrameRule::LengthPrefixed(_)
            | FrameRule::Terminator(_)
            | FrameRule::DriverDecides => None,
            other => Some(format!("未知の FrameRule: {other:?}")),
        };
        match problem {
            Some(p) => Err(self.violation_fatal("C9", format!("step が受信できない: {p}"))),
            None => Ok(()),
        }
    }

    fn check_complete(
        &mut self,
        step: &Step,
        buf: &mut Vec<u8>,
    ) -> Result<Option<usize>, FatalError> {
        match &step.expect {
            FrameRule::Fixed(n) => Ok((buf.len() >= *n as usize).then_some(*n as usize)),
            FrameRule::LengthPrefixed(p) => self.prefixed_len(p, step.max_len, buf),
            FrameRule::Terminator(t) => Ok(buf
                .windows(t.len())
                .position(|w| w == &t[..])
                .map(|i| i + t.len())),
            FrameRule::DriverDecides => loop {
                if buf.is_empty() {
                    return Ok(None);
                }
                let check = self.conn.as_ref().is_complete(step, buf);
                match check {
                    Err(e) => return Err(self.driver_fatal("is_complete", e)),
                    Ok(FrameCheck::Incomplete) => return Ok(None),
                    Ok(FrameCheck::Complete { len }) => {
                        if len == 0 || len as usize > buf.len() {
                            return Err(self.violation_fatal(
                                "C9",
                                format!(
                                    "is_complete が Complete {{ len: {len} }}（受信は {} バイト）",
                                    buf.len()
                                ),
                            ));
                        }
                        return Ok(Some(len as usize));
                    }
                    Ok(FrameCheck::Discard(n)) => {
                        if n == 0 || n as usize > buf.len() {
                            return Err(self.violation_fatal(
                                "C9",
                                format!(
                                    "is_complete が Discard({n})（受信は {} バイト。1 以上・受信以下）",
                                    buf.len()
                                ),
                            ));
                        }
                        buf.drain(..n as usize);
                    }
                    Ok(other) => {
                        return Err(self.violation_fatal(
                            "C9",
                            format!("is_complete が未知の FrameCheck を返した: {other:?}"),
                        ))
                    }
                }
            },
            other => {
                Err(self
                    .violation_fatal("C9", format!("このエンジンが知らない FrameRule: {other:?}")))
            }
        }
    }

    fn prefixed_len(
        &mut self,
        p: &PrefixSpec,
        max_len: u32,
        buf: &[u8],
    ) -> Result<Option<usize>, FatalError> {
        let start = p.offset as usize;
        let need = start
            .checked_add(usize::from(p.width))
            .ok_or_else(|| self.violation_fatal("C9", "長さ欄の位置が範囲外です".into()))?;
        if buf.len() < need {
            return Ok(None);
        }
        let field = &buf[start..need];
        let value: Option<u64> = match p.encoding {
            PrefixEncoding::Binary => {
                let mut v = 0u64;
                if p.big_endian {
                    for &b in field {
                        v = (v << 8) | u64::from(b);
                    }
                } else {
                    for &b in field.iter().rev() {
                        v = (v << 8) | u64::from(b);
                    }
                }
                Some(v)
            }
            PrefixEncoding::AsciiHex | PrefixEncoding::AsciiDec => {
                let radix = if p.encoding == PrefixEncoding::AsciiHex {
                    16
                } else {
                    10
                };
                field.iter().try_fold(0u64, |value, &byte| {
                    let digit = match byte {
                        b'0'..=b'9' => u64::from(byte - b'0'),
                        b'a'..=b'f' if radix == 16 => u64::from(byte - b'a' + 10),
                        b'A'..=b'F' if radix == 16 => u64::from(byte - b'A' + 10),
                        _ => return None,
                    };
                    value.checked_mul(radix)?.checked_add(digit)
                })
            }
            other => {
                return Err(self.violation_fatal(
                    "C9",
                    format!("このエンジンが知らない PrefixEncoding: {other:?}"),
                ))
            }
        };
        let Some(value) = value else {
            return Err(FatalError::Framing(format!(
                "長さ欄 {field:02X?} が読めない"
            )));
        };
        let total = value as i128 + i128::from(p.adjust);
        if total < need as i128 || total > i128::from(max_len) {
            return Err(FatalError::Framing(format!(
                "長さ欄が総長 {total} を示す（{need}..={max_len} の外）"
            )));
        }
        let total = total as usize;
        Ok((buf.len() >= total).then_some(total))
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod udp_tests;
