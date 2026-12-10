//! The PLC clock set and read through the PLC program (#1501 段 ①-b, #1505,
//! docs/hub/driver/native-slmp-clock-design.md §3・§4.1):
//! `clock_method = "handshake"`. The PLC program owns the clock (`DATEWR`,
//! `DATERD`); this side only writes the wanted time to seven words, raises
//! a request bit and watches a done bit (and an optional error bit), all
//! with the ordinary bulk read / write (`0x0401` / `0x1401`) of `frame.rs`.
//!
//! ## Settings ([`parse`])
//!
//! The seven `clock_*` keys (`banto_tags::SLMP_CLOCK_KEYS`, so a flat
//! update keeps them). `clock_method` is `none` (default, nothing offered),
//! `handshake` or `special_relay` (段 ①-c, [`relay`]: SM210 / SD210 as the
//! WASM guest does, iQ-R only; the other keys are not looked at, like with
//! `none`, but a wrong `clock_timeout_ms` is still refused). With `handshake`, `clock_set_words`,
//! `clock_request_bit`, `clock_done_bit` and `clock_read_words` are
//! required; the words are seven points of a word device inside the device
//! range, the bits bit devices (`D100.5` is refused), the request, done and
//! error bits three different points, and the written and the read seven
//! words do not overlap. `clock_timeout_ms` is 500-5000 (default 3000). The
//! other keys are not looked at while the method is `none`.
//!
//! ## The clock set ([`Run`], design §4.1 with the owner's review of #1506)
//!
//! 1. The calendar (`CivilTime::weekday`) and the year 1980-2079 (`DATEWR`'s
//!    range); otherwise `Rejected` with nothing sent.
//! 2. Read the request, done and error bits. Any of them ON: `Rejected`,
//!    nothing written (a request left ON by a previous run whose outcome was
//!    unknown must not let its done bit pass for this run's).
//! 3. Write the seven words (year, month, day, hour, minute, second,
//!    weekday 0 = Sunday; BIN). 4. Request ON.
//! 5. Every [`POLL_INTERVAL`] (`SendAfter`) read done and error, at most
//!    [`Handshake::polls`] = `ceil(clock_timeout_ms / 200)` times. Error ON:
//!    `CircuitError`; done ON: on to 6; still neither at the last read:
//!    `TimedOut`.
//! 6. Request OFF, sent at once. 7. Every [`POLL_INTERVAL`] read done, at
//!    most the same number of times, until it is OFF: `Ok`; still ON at the
//!    last read: `TimedOut` ("the clock was set but done did not go off").
//!
//! A failure after the request went ON (error bit, timeout in 5, an end
//! code in 5) withdraws the request once (one OFF write, not resent)
//! before answering. The answer keeps the failure's kind; its text says
//! whether the OFF was taken or refused (with its end code: the request is
//! then likely still ON, and the next run stops at step 2). An end code anywhere
//! else is `ItemError::Device` at once. A broken response is fatal
//! (`FatalError::Framing`, the engine drops the connection). Time is counted
//! as reads × [`POLL_INTERVAL`], never by a clock (the test decides).
//!
//! Bits are read together when they are of one device within
//! [`GROUP_SPAN`] points (one `0x0401`), else one read each; the whole worst
//! case must fit the engine's [`STEP_LIMIT`], which [`parse`] checks.
//!
//! ## The clock read ([`read_next`])
//!
//! One read of the seven `clock_read_words`; the weekday word is not looked
//! at. A value that is not a calendar date and time is
//! `VerificationFailed`.

use std::time::Duration;

use banto_driver_api::{
    CivilTime, ClockProgress, ClockReadProgress, FatalError, FieldError, ItemError, Settings, Step,
};
use banto_plc::slmp::address::{check_word_span, format as slmp_format};
use banto_plc::{Address, SlmpAccess, SlmpDevice};

use crate::frame::{self, Answer, Route, Series, Span};

pub(crate) mod relay;

pub(crate) const CLOCK_METHOD: &str = "clock_method";
pub(crate) const CLOCK_SET_WORDS: &str = "clock_set_words";
pub(crate) const CLOCK_REQUEST_BIT: &str = "clock_request_bit";
pub(crate) const CLOCK_DONE_BIT: &str = "clock_done_bit";
pub(crate) const CLOCK_ERROR_BIT: &str = "clock_error_bit";
pub(crate) const CLOCK_READ_WORDS: &str = "clock_read_words";
pub(crate) const CLOCK_TIMEOUT_MS: &str = "clock_timeout_ms";

pub(crate) const METHOD_NONE: &str = "none";
pub(crate) const METHOD_HANDSHAKE: &str = "handshake";
pub(crate) const METHOD_SPECIAL_RELAY: &str = "special_relay";

/// `clock_timeout_ms`'s default and range (2026-12-10 owner).
pub(crate) const DEFAULT_TIMEOUT_MS: u32 = 3000;
pub(crate) const TIMEOUT_MS: std::ops::RangeInclusive<u32> = 500..=5000;

/// The interval between two reads of the done bit (design §3, a constant).
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// The engine's cap on the steps of one clock set
/// (`banto_driver_engine::MAX_CLOCK_STEPS`, a dev-dependency only; a test
/// keeps the two equal).
pub(crate) const STEP_LIMIT: usize = 64;

/// Bits of one device this close (points from the lowest to the highest)
/// are read with one request.
pub(crate) const GROUP_SPAN: u32 = 64;

/// Seven words: year, month, day, hour, minute, second, weekday.
const CLOCK_WORDS: u16 = 7;

/// `DATEWR`'s years.
const YEARS: std::ops::RangeInclusive<u16> = 1980..=2079;

/// One bit point of a bit device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bit {
    pub(crate) device: SlmpDevice,
    pub(crate) number: u32,
}

impl std::fmt::Display for Bit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&slmp_format(self.device, self.number, None))
    }
}

/// The seven words starting at `start` of the word device `device`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Words {
    pub(crate) device: SlmpDevice,
    pub(crate) start: u32,
}

impl Words {
    fn span(self) -> Span {
        Span {
            device: self.device,
            start: self.start,
            count: CLOCK_WORDS,
        }
    }

    fn overlaps(self, other: Words) -> bool {
        self.device == other.device && self.start.abs_diff(other.start) < u32::from(CLOCK_WORDS)
    }
}

/// A connection's handshake settings, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Handshake {
    pub(crate) set_words: Words,
    pub(crate) request: Bit,
    pub(crate) done: Bit,
    pub(crate) error: Option<Bit>,
    pub(crate) read_words: Words,
    /// Reads of the done bit in each of the two waits:
    /// `ceil(clock_timeout_ms / 200)`.
    pub(crate) polls: u16,
}

/// What a connection does about the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClockSetup {
    /// `clock_method` absent or `none`: nothing offered.
    None,
    Handshake(Handshake),
    /// `special_relay` (段 ①-c, [`relay`]).
    SpecialRelay,
}

/// Read and check the clock keys of `settings` (module doc, "Settings").
pub(crate) fn parse(settings: &Settings) -> Result<ClockSetup, Vec<FieldError>> {
    let mut errors = Vec::new();
    let text = |key: &str| settings.get(key).map(str::trim).filter(|v| !v.is_empty());
    let timeout = match text(CLOCK_TIMEOUT_MS) {
        None => Some(DEFAULT_TIMEOUT_MS),
        Some(v) => match v.parse::<u32>() {
            Ok(n) if TIMEOUT_MS.contains(&n) => Some(n),
            _ => {
                errors.push(FieldError::new(
                    CLOCK_TIMEOUT_MS,
                    format!(
                        "{CLOCK_TIMEOUT_MS} は {}〜{} の整数（ミリ秒）で指定してください",
                        TIMEOUT_MS.start(),
                        TIMEOUT_MS.end()
                    ),
                ));
                None
            }
        },
    };
    let method = text(CLOCK_METHOD).unwrap_or(METHOD_NONE);
    match method {
        METHOD_NONE => {
            return if errors.is_empty() {
                Ok(ClockSetup::None)
            } else {
                Err(errors)
            }
        }
        METHOD_HANDSHAKE => {}
        METHOD_SPECIAL_RELAY => {
            return if errors.is_empty() {
                Ok(ClockSetup::SpecialRelay)
            } else {
                Err(errors)
            }
        }
        _ => {
            errors.push(FieldError::new(
                CLOCK_METHOD,
                format!(
                    "{CLOCK_METHOD} は none / handshake / special_relay のどれかで指定してください"
                ),
            ));
            return Err(errors);
        }
    }
    let set_words = words(text(CLOCK_SET_WORDS), CLOCK_SET_WORDS, &mut errors);
    let read_words = words(text(CLOCK_READ_WORDS), CLOCK_READ_WORDS, &mut errors);
    let request = bit(
        text(CLOCK_REQUEST_BIT),
        CLOCK_REQUEST_BIT,
        true,
        &mut errors,
    );
    let done = bit(text(CLOCK_DONE_BIT), CLOCK_DONE_BIT, true, &mut errors);
    let error = bit(text(CLOCK_ERROR_BIT), CLOCK_ERROR_BIT, false, &mut errors);
    if let (Some(set), Some(read)) = (set_words, read_words) {
        if set.overlaps(read) {
            errors.push(FieldError::new(
                CLOCK_READ_WORDS,
                "書く 7 点（clock_set_words）と読む 7 点（clock_read_words）が重なっています",
            ));
        }
    }
    if let (Ok(Some(request)), Ok(Some(done))) = (request, done) {
        if request == done {
            errors.push(FieldError::new(
                CLOCK_DONE_BIT,
                "依頼のビットと完了のビットは別の番地にしてください",
            ));
        }
    }
    if let Ok(Some(error)) = error {
        if request == Ok(Some(error)) || done == Ok(Some(error)) {
            errors.push(FieldError::new(
                CLOCK_ERROR_BIT,
                "エラーのビットは依頼・完了のビットと別の番地にしてください",
            ));
        }
    }
    let (
        Some(set_words),
        Some(read_words),
        Ok(Some(request)),
        Ok(Some(done)),
        Ok(error),
        Some(timeout),
    ) = (set_words, read_words, request, done, error, timeout)
    else {
        return Err(errors);
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    let handshake = Handshake {
        set_words,
        request,
        done,
        error,
        read_words,
        polls: polls_of(timeout),
    };
    let steps = handshake.worst_case_steps();
    if steps > STEP_LIMIT {
        return Err(vec![FieldError::new(
            CLOCK_TIMEOUT_MS,
            format!(
                "この設定では時計合わせの手順が最大 {steps} 回のやりとりになり、上限 {STEP_LIMIT} 回を超えます。\
                 完了とエラーのビットを同じデバイスの近く（{GROUP_SPAN} 点以内）に置くか、時間切れを短くしてください"
            ),
        )]);
    }
    Ok(ClockSetup::Handshake(handshake))
}

/// `ceil(timeout_ms / 200)`.
pub(crate) fn polls_of(timeout_ms: u32) -> u16 {
    let interval = POLL_INTERVAL.as_millis() as u32;
    u16::try_from(timeout_ms.div_ceil(interval)).unwrap_or(u16::MAX)
}

/// Seven words of a word device (required with `handshake`).
fn words(text: Option<&str>, key: &str, errors: &mut Vec<FieldError>) -> Option<Words> {
    let Some(text) = text else {
        errors.push(FieldError::new(
            key,
            format!("handshake では {key} を指定してください（例 D3000）"),
        ));
        return None;
    };
    let parsed = Address::parse_slmp(text).ok().and_then(|a| a.as_slmp());
    match parsed {
        Some((device, start, None))
            if check_word_span(device, start, u32::from(CLOCK_WORDS)).is_ok() =>
        {
            Some(Words { device, start })
        }
        _ => {
            errors.push(FieldError::new(
                key,
                format!(
                    "{key} はワードデバイスの先頭の番地で、そこから 7 点がデバイスの範囲に収まるように指定してください（例 D3000、ビット指定は使えません）"
                ),
            ));
            None
        }
    }
}

/// `Ok(None)` when absent and optional; `Err(())` when wrong or missing
/// (the error is in `errors`).
fn bit(
    text: Option<&str>,
    key: &str,
    required: bool,
    errors: &mut Vec<FieldError>,
) -> Result<Option<Bit>, ()> {
    let Some(text) = text else {
        if required {
            errors.push(FieldError::new(
                key,
                format!("handshake では {key} を指定してください（例 M1000）"),
            ));
            return Err(());
        }
        return Ok(None);
    };
    match Address::parse_slmp(text).ok().and_then(|a| a.as_slmp()) {
        Some((device, number, None)) if device.access() == SlmpAccess::Bit => {
            Ok(Some(Bit { device, number }))
        }
        _ => {
            errors.push(FieldError::new(
                key,
                format!(
                    "{key} はビットデバイスの番地で指定してください（例 M1000。D100.5 の形は使えません）"
                ),
            ));
            Err(())
        }
    }
}

/// One `0x0401` of a probe: its span and, for each point it serves, the
/// probe's bit index and the offset in the span.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Read {
    span: Span,
    members: Vec<(usize, usize)>,
}

/// The reads that take `bits` (module doc: one per device within
/// [`GROUP_SPAN`] points, else one each).
fn plan_reads(bits: &[Bit]) -> Vec<Read> {
    let mut devices: Vec<SlmpDevice> = Vec::new();
    for b in bits {
        if !devices.contains(&b.device) {
            devices.push(b.device);
        }
    }
    let mut reads = Vec::new();
    for device in devices {
        let of: Vec<(usize, Bit)> = bits
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, b)| b.device == device)
            .collect();
        let low = of.iter().map(|(_, b)| b.number).min().unwrap_or(0);
        let high = of.iter().map(|(_, b)| b.number).max().unwrap_or(0);
        if high - low < GROUP_SPAN {
            reads.push(Read {
                span: Span {
                    device,
                    start: low,
                    count: (high - low + 1) as u16,
                },
                members: of
                    .iter()
                    .map(|&(i, b)| (i, (b.number - low) as usize))
                    .collect(),
            });
        } else {
            for (i, b) in of {
                reads.push(Read {
                    span: Span {
                        device,
                        start: b.number,
                        count: 1,
                    },
                    members: vec![(i, 0)],
                });
            }
        }
    }
    reads
}

/// Which bits a probe reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// 2: request, done, error.
    Start,
    /// 5: done, error.
    Done,
    /// 7: done.
    Off,
}

impl Handshake {
    fn bits(&self, probe: Probe) -> Vec<Bit> {
        let mut bits = match probe {
            Probe::Start => vec![self.request, self.done],
            Probe::Done | Probe::Off => vec![self.done],
        };
        if probe != Probe::Off {
            bits.extend(self.error);
        }
        bits
    }

    fn reads(&self, probe: Probe) -> Vec<Read> {
        plan_reads(&self.bits(probe))
    }

    /// The most steps one clock set can take: the start probe, the words,
    /// request ON, every read of both waits, request OFF.
    pub(crate) fn worst_case_steps(&self) -> usize {
        let polls = usize::from(self.polls);
        self.reads(Probe::Start).len()
            + 2
            + polls * self.reads(Probe::Done).len()
            + 1
            + polls * self.reads(Probe::Off).len()
    }
}

/// Where a clock set is between two calls.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Run {
    stage: Stage,
}

#[derive(Debug, Clone, PartialEq)]
enum Stage {
    /// The `read`-th read of `probe`'s `poll`-th look (`seen` so far).
    Probe {
        probe: Probe,
        poll: u16,
        read: usize,
        seen: Vec<bool>,
    },
    /// 3: the seven words.
    Words,
    /// 4: request ON.
    RequestOn,
    /// 6: request OFF.
    RequestOff,
    /// The one OFF after a failure; then this result.
    Withdraw(ItemError),
}

/// The connection's side of a clock set or read.
pub(crate) struct Ctx<'a> {
    pub(crate) route: &'a Route,
    pub(crate) series: Series,
    pub(crate) handshake: &'a Handshake,
}

fn broken(what: impl std::fmt::Display) -> FatalError {
    FatalError::Protocol(format!("SLMP の時計合わせの手順が壊れています: {what}"))
}

fn ack_step(send: Vec<u8>) -> Step {
    Step::new(send, frame::response_rule(), frame::max_response_len(0))
}

impl Ctx<'_> {
    fn read_step(&self, span: &Span) -> Result<Step, FatalError> {
        Ok(Step::new(
            frame::bulk_read(self.route, self.series, span).map_err(broken)?,
            frame::response_rule(),
            frame::max_response_len(span.read_data_len()),
        ))
    }

    fn bit_step(&self, bit: Bit, on: bool) -> Result<Step, FatalError> {
        let span = Span {
            device: bit.device,
            start: bit.number,
            count: 1,
        };
        Ok(ack_step(
            frame::bulk_write_bits(self.route, self.series, &span, &[on]).map_err(broken)?,
        ))
    }

    /// The first read of `probe`'s `poll`-th look; after `wait` when given.
    fn look(
        &self,
        probe: Probe,
        poll: u16,
        wait: bool,
    ) -> Result<(Stage, ClockProgress), FatalError> {
        let reads = self.handshake.reads(probe);
        let step = self.read_step(&reads[0].span)?;
        let stage = Stage::Probe {
            probe,
            poll,
            read: 0,
            seen: vec![false; self.handshake.bits(probe).len()],
        };
        Ok((
            stage,
            if wait {
                ClockProgress::SendAfter(POLL_INTERVAL, step)
            } else {
                ClockProgress::Send(step)
            },
        ))
    }

    /// Withdraw the request once, then answer `err`.
    fn withdraw(&self, err: ItemError) -> Result<(Stage, ClockProgress), FatalError> {
        let step = self.bit_step(self.handshake.request, false)?;
        Ok((Stage::Withdraw(err), ClockProgress::Send(step)))
    }

    /// Start a clock set of `time` (`None`: nothing more to remember).
    pub(crate) fn start(
        &self,
        time: &CivilTime,
    ) -> Result<(Option<Run>, ClockProgress), FatalError> {
        if let Some(reason) = refuse_time(time) {
            return Ok((None, ClockProgress::Done(Err(ItemError::Rejected(reason)))));
        }
        let (stage, progress) = self.look(Probe::Start, 1, false)?;
        Ok((Some(Run { stage }), progress))
    }

    /// Take `response` to the step of `run` and say what comes next.
    pub(crate) fn next(
        &self,
        run: Run,
        time: &CivilTime,
        response: &[u8],
    ) -> Result<(Option<Run>, ClockProgress), FatalError> {
        let h = self.handshake;
        let (stage, progress) = match run.stage {
            Stage::Probe {
                probe,
                poll,
                read,
                mut seen,
            } => {
                let reads = h.reads(probe);
                let this = reads
                    .get(read)
                    .ok_or_else(|| broken("読みの番号が計画の外"))?;
                let data = match frame::check_response(self.route, response)? {
                    Answer::Refused(code) => {
                        let err = crate::frame_conn::refusal(code)?;
                        return if probe == Probe::Done {
                            self.withdraw(err).map(|(s, p)| (Some(Run { stage: s }), p))
                        } else {
                            Ok((None, ClockProgress::Done(Err(err))))
                        };
                    }
                    Answer::Data(data) => data,
                };
                let points = frame::bits(data, this.span.count)?;
                for &(index, offset) in &this.members {
                    seen[index] = points[offset];
                }
                if let Some(following) = reads.get(read + 1) {
                    let step = self.read_step(&following.span)?;
                    (
                        Stage::Probe {
                            probe,
                            poll,
                            read: read + 1,
                            seen,
                        },
                        ClockProgress::Send(step),
                    )
                } else {
                    return self.judge(probe, poll, &seen, time);
                }
            }
            Stage::Words => match frame::write_ack(self.route, response)? {
                Answer::Refused(code) => {
                    return Ok((
                        None,
                        ClockProgress::Done(Err(crate::frame_conn::refusal(code)?)),
                    ))
                }
                Answer::Data(_) => (
                    Stage::RequestOn,
                    ClockProgress::Send(self.bit_step(h.request, true)?),
                ),
            },
            Stage::RequestOn => match frame::write_ack(self.route, response)? {
                // Refused: the request did not go ON.
                Answer::Refused(code) => {
                    return Ok((
                        None,
                        ClockProgress::Done(Err(crate::frame_conn::refusal(code)?)),
                    ))
                }
                Answer::Data(_) => self.look(Probe::Done, 1, true)?,
            },
            Stage::RequestOff => match frame::write_ack(self.route, response)? {
                Answer::Refused(code) => {
                    return Ok((
                        None,
                        ClockProgress::Done(Err(crate::frame_conn::refusal(code)?)),
                    ))
                }
                Answer::Data(_) => self.look(Probe::Off, 1, true)?,
            },
            Stage::Withdraw(err) => {
                // The result is the failure's; its text says whether the OFF
                // was taken (#1507 review: never claim an OFF the PLC refused).
                let note = match frame::write_ack(self.route, response)? {
                    Answer::Data(_) => WITHDRAWN.to_string(),
                    Answer::Refused(code) => not_withdrawn(code),
                };
                return Ok((None, ClockProgress::Done(Err(noted(err, &note)))));
            }
        };
        Ok((Some(Run { stage }), progress))
    }

    /// A probe's look is complete: decide (module doc, steps 2, 5 and 7).
    fn judge(
        &self,
        probe: Probe,
        poll: u16,
        seen: &[bool],
        time: &CivilTime,
    ) -> Result<(Option<Run>, ClockProgress), FatalError> {
        let h = self.handshake;
        let some = |(s, p): (Stage, ClockProgress)| (Some(Run { stage: s }), p);
        let named = h.bits(probe);
        match probe {
            Probe::Start => {
                let on: Vec<String> = named
                    .iter()
                    .zip(seen)
                    .filter(|(_, &on)| on)
                    .map(|(b, _)| b.to_string())
                    .collect();
                if !on.is_empty() {
                    return Ok((
                        None,
                        ClockProgress::Done(Err(ItemError::Rejected(format!(
                            "始める前に {} が ON のままです（前の回が終わっていない・回路の確かめが要る）。何も書いていません",
                            on.join("・")
                        )))),
                    ));
                }
                let words = clock_words(time).ok_or_else(|| broken("確かめた時刻が暦に無い"))?;
                let step = ack_step(
                    frame::bulk_write_words(self.route, self.series, &h.set_words.span(), &words)
                        .map_err(broken)?,
                );
                Ok((
                    Some(Run {
                        stage: Stage::Words,
                    }),
                    ClockProgress::Send(step),
                ))
            }
            Probe::Done => {
                let done = seen[0];
                let error = seen.get(1).copied().unwrap_or(false);
                if error {
                    let bit = h.error.map(|b| b.to_string()).unwrap_or_default();
                    return self
                        .withdraw(ItemError::CircuitError(format!(
                        "エラーのビット {bit} が ON になりました（時計は変わっていない見込みです）"
                    )))
                        .map(some);
                }
                if done {
                    let step = self.bit_step(h.request, false)?;
                    return Ok((
                        Some(Run {
                            stage: Stage::RequestOff,
                        }),
                        ClockProgress::Send(step),
                    ));
                }
                if poll >= h.polls {
                    return self.withdraw(ItemError::TimedOut(format!(
                        "完了のビット {} が {} ms の間に ON になりませんでした（時計が変わったかは分かりません）",
                        h.done,
                        u32::from(h.polls) * POLL_INTERVAL.as_millis() as u32
                    ))).map(some);
                }
                self.look(Probe::Done, poll + 1, true).map(some)
            }
            Probe::Off => {
                if !seen[0] {
                    return Ok((None, ClockProgress::Done(Ok(()))));
                }
                if poll >= h.polls {
                    return Ok((
                        None,
                        ClockProgress::Done(Err(ItemError::TimedOut(format!(
                            "時計は合わせましたが、依頼を OFF にした後 {} ms の間に完了のビット {} が OFF に戻りませんでした",
                            u32::from(h.polls) * POLL_INTERVAL.as_millis() as u32,
                            h.done
                        )))),
                    ));
                }
                self.look(Probe::Off, poll + 1, true).map(some)
            }
        }
    }

    /// One step of the clock read (module doc, "The clock read").
    pub(crate) fn read_next(
        &self,
        prev_response: Option<&[u8]>,
    ) -> Result<ClockReadProgress, FatalError> {
        let span = self.handshake.read_words.span();
        let Some(response) = prev_response else {
            return Ok(ClockReadProgress::Send(self.read_step(&span)?));
        };
        let data = match frame::check_response(self.route, response)? {
            Answer::Refused(code) => {
                return Ok(ClockReadProgress::Done(Err(crate::frame_conn::refusal(
                    code,
                )?)))
            }
            Answer::Data(data) => data,
        };
        let w = frame::words(data, CLOCK_WORDS)?;
        Ok(ClockReadProgress::Done(time_of(&w).ok_or_else(|| {
            ItemError::VerificationFailed(format!(
                "{} からの 7 点 {:?} は暦にある日時ではありません",
                slmp_format(span.device, span.start, None),
                &w[..6]
            ))
        })))
    }
}

/// The date and time of seven words (year, month, day, hour, minute,
/// second; the weekday word is not looked at). `None`: not on the calendar.
fn time_of(w: &[u16]) -> Option<CivilTime> {
    let small = |v: u16| u8::try_from(v).ok();
    match (
        small(w[1]),
        small(w[2]),
        small(w[3]),
        small(w[4]),
        small(w[5]),
    ) {
        (Some(mo), Some(d), Some(h), Some(mi), Some(s)) => {
            Some(CivilTime::new(w[0], mo, d, h, mi, s))
        }
        _ => None,
    }
    .filter(|t| t.weekday().is_some())
}

/// The withdrawal's note when the OFF was taken.
const WITHDRAWN: &str = "依頼を OFF にしました";

/// The withdrawal's note when the PLC refused the OFF with `code`.
fn not_withdrawn(code: u16) -> String {
    format!(
        "依頼の OFF は終了コード 0x{code:04X} で断られました。依頼は ON のまま残っている見込みです（自動では送り直しません。次の回は始める前の確かめで止まります）"
    )
}

/// `err` with the withdrawal's `note` added to its text; its kind is kept.
fn noted(err: ItemError, note: &str) -> ItemError {
    let add = |m: String| {
        if m.is_empty() {
            note.to_string()
        } else {
            format!("{m}。{note}")
        }
    };
    match err {
        ItemError::Device(mut e) => {
            e.message = add(e.message);
            ItemError::Device(e)
        }
        ItemError::Unsupported(m) => ItemError::Unsupported(add(m)),
        ItemError::Rejected(m) => ItemError::Rejected(add(m)),
        ItemError::VerificationFailed(m) => ItemError::VerificationFailed(add(m)),
        ItemError::Indeterminate(m) => ItemError::Indeterminate(add(m)),
        ItemError::TargetChanged(m) => ItemError::TargetChanged(add(m)),
        ItemError::CircuitError(m) => ItemError::CircuitError(add(m)),
        ItemError::TimedOut(m) => ItemError::TimedOut(add(m)),
        // A kind added later: as it is (the withdrawal only adds text).
        other => other,
    }
}

/// Why `time` is not sent (`None`: it can be).
fn refuse_time(time: &CivilTime) -> Option<String> {
    if time.weekday().is_none() {
        return Some(format!("暦に無い日時です: {}", show(time)));
    }
    if !YEARS.contains(&time.year) {
        return Some(format!(
            "年 {} は PLC の時計の範囲 {}〜{} の外です",
            time.year,
            YEARS.start(),
            YEARS.end()
        ));
    }
    None
}

/// The seven words of `time` (`None`: not a calendar date).
fn clock_words(time: &CivilTime) -> Option<[u16; 7]> {
    let weekday = time.weekday()?;
    Some([
        time.year,
        u16::from(time.month),
        u16::from(time.day),
        u16::from(time.hour),
        u16::from(time.minute),
        u16::from(time.second),
        u16::from(weekday),
    ])
}

/// `YYYY-MM-DD HH:MM:SS` for a message.
fn show(t: &CivilTime) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

#[cfg(test)]
mod tests {
    use banto_driver_api::{DeviceError, FrameConnection, FrameDriver};

    use super::*;
    use crate::SlmpDriver;

    const READ: u16 = frame::COMMAND_BULK_READ;
    const WRITE: u16 = frame::COMMAND_BULK_WRITE;
    const WAIT: Option<Duration> = Some(POLL_INTERVAL);

    /// A connection with the gx3sim sample's handshake and `extra`.
    fn conn(extra: &[(&str, &str)]) -> Box<dyn FrameConnection> {
        let mut s = Settings::from_pairs([
            ("host", "h"),
            ("port", "1"),
            ("clock_method", "handshake"),
            ("clock_set_words", "D3000"),
            ("clock_request_bit", "M1000"),
            ("clock_done_bit", "M1001"),
            ("clock_read_words", "D3010"),
        ])
        .unwrap();
        for (k, v) in extra {
            s.insert(*k, *v);
        }
        SlmpDriver.create_connection(&s).unwrap()
    }

    fn with_error() -> Box<dyn FrameConnection> {
        conn(&[("clock_error_bit", "M1002")])
    }

    /// A step as the PLC sees it: the wait before it, the command, the first
    /// point, the points and (for a write) the data.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Sent {
        wait: Option<Duration>,
        command: u16,
        at: String,
        count: u16,
        data: Vec<u8>,
    }

    fn sent(wait: Option<Duration>, step: &Step) -> Sent {
        let req = frame::parse_request(&step.send).expect("one of frame.rs's requests");
        let data = if req.command == WRITE {
            step.send[step.send.len() - req.span.read_data_len()..].to_vec()
        } else {
            Vec::new()
        };
        assert_eq!(step.expect, frame::response_rule());
        Sent {
            wait,
            command: req.command,
            at: slmp_format(req.span.device, req.span.start, None),
            count: req.span.count,
            data,
        }
    }

    fn rd(wait: Option<Duration>, at: &str, count: u16) -> Sent {
        Sent {
            wait,
            command: READ,
            at: at.into(),
            count,
            data: Vec::new(),
        }
    }

    fn bit_write(at: &str, on: bool) -> Sent {
        Sent {
            wait: None,
            command: WRITE,
            at: at.into(),
            count: 1,
            data: vec![if on { 0x10 } else { 0x00 }],
        }
    }

    fn words_write(at: &str, words: [u16; 7]) -> Sent {
        Sent {
            wait: None,
            command: WRITE,
            at: at.into(),
            count: 7,
            data: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    pub(super) fn ok(data: &[u8]) -> Vec<u8> {
        let r = Route::default();
        let mut out = vec![0xD4, 0x00];
        out.extend_from_slice(&r.serial_id.to_le_bytes());
        out.extend_from_slice(&[0, 0, r.network_id, r.pc_id]);
        out.extend_from_slice(&r.io_id.to_le_bytes());
        out.push(r.area_id);
        out.extend_from_slice(&((2 + data.len()) as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(data);
        out
    }

    pub(super) fn ack() -> Vec<u8> {
        ok(&[])
    }

    /// A bit read's answer, two points a byte (the earlier high).
    pub(super) fn bits(points: &[bool]) -> Vec<u8> {
        let data: Vec<u8> = points
            .chunks(2)
            .map(|p| (u8::from(p[0]) << 4) | p.get(1).copied().map(u8::from).unwrap_or(0))
            .collect();
        ok(&data)
    }

    pub(super) fn words(w: &[u16]) -> Vec<u8> {
        ok(&w.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>())
    }

    pub(super) fn refused(code: u16) -> Vec<u8> {
        let mut r = ok(&[0; 9]);
        r[13..15].copy_from_slice(&code.to_le_bytes());
        r
    }

    pub(super) fn device(code: u16) -> ItemError {
        ItemError::Device(DeviceError::new(u32::from(code), "Unknown Error"))
    }

    const TIME: CivilTime = CivilTime::new(2026, 12, 10, 13, 45, 30);
    /// 2026-12-10 is a Thursday (4).
    const TIME_WORDS: [u16; 7] = [2026, 12, 10, 13, 45, 30, 4];

    /// Run a clock set answering each step with the next of `responses`;
    /// every response must be used and the run must then be over.
    fn drive(
        c: &mut Box<dyn FrameConnection>,
        time: CivilTime,
        responses: &[Vec<u8>],
    ) -> (Vec<Sent>, Result<(), ItemError>) {
        let mut out = Vec::new();
        let mut progress = c.set_clock_next(&time, None).unwrap();
        let mut answers = responses.iter();
        loop {
            let (wait, step) = match progress {
                ClockProgress::Send(step) => (None, step),
                ClockProgress::SendAfter(wait, step) => (Some(wait), step),
                ClockProgress::Done(result) => {
                    assert!(answers.next().is_none(), "responses left over");
                    return (out, result);
                }
                other => panic!("{other:?}"),
            };
            out.push(sent(wait, &step));
            let answer = answers
                .next()
                .unwrap_or_else(|| panic!("no response for step {}: {:?}", out.len(), out.last()));
            progress = c.set_clock_next(&time, Some(answer)).unwrap();
        }
    }

    /// The steps up to request ON (no error bit).
    fn opening() -> (Vec<Sent>, Vec<Vec<u8>>) {
        (
            vec![
                rd(None, "M1000", 2),
                words_write("D3000", TIME_WORDS),
                bit_write("M1000", true),
            ],
            vec![bits(&[false, false]), ack(), ack()],
        )
    }

    #[test]
    fn the_whole_handshake_with_an_error_bit() {
        let mut c = with_error();
        assert!(c.supports_clock() && c.supports_clock_read());
        let (steps, result) = drive(
            &mut c,
            TIME,
            &[
                bits(&[false, false, false]),
                ack(),
                ack(),
                bits(&[false, false]),
                bits(&[true, false]),
                ack(),
                bits(&[true]),
                bits(&[false]),
            ],
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            steps,
            vec![
                // Request, done and error together; nothing written yet.
                rd(None, "M1000", 3),
                words_write("D3000", TIME_WORDS),
                bit_write("M1000", true),
                rd(WAIT, "M1001", 2),
                rd(WAIT, "M1001", 2),
                // Request OFF at once.
                bit_write("M1000", false),
                rd(WAIT, "M1001", 1),
                rd(WAIT, "M1001", 1),
            ]
        );
    }

    #[test]
    fn the_whole_handshake_without_an_error_bit_on_a_q_cpu() {
        let mut c = conn(&[("cpu_type", "Q")]);
        let (mut want, mut answers) = opening();
        want.extend([
            rd(WAIT, "M1001", 1),
            bit_write("M1000", false),
            rd(WAIT, "M1001", 1),
        ]);
        answers.extend([bits(&[true]), ack(), bits(&[false])]);
        let (steps, result) = drive(&mut c, TIME, &answers);
        assert_eq!((steps, result), (want, Ok(())));
        // The frames are the Q series' (3-byte device number).
        let step = match c.set_clock_next(&TIME, None).unwrap() {
            ClockProgress::Send(step) => step,
            other => panic!("{other:?}"),
        };
        assert_eq!(frame::parse_request(&step.send).unwrap().series, Series::Q);
    }

    #[test]
    fn a_bit_left_on_at_the_start_is_rejected_and_nothing_is_written() {
        for (on, name) in [(0, "M1000"), (1, "M1001"), (2, "M1002")] {
            let mut points = [false; 3];
            points[on] = true;
            let (steps, result) = drive(&mut with_error(), TIME, &[bits(&points)]);
            assert_eq!(steps, vec![rd(None, "M1000", 3)], "{name}");
            match result {
                Err(ItemError::Rejected(m)) => assert!(m.contains(name), "{m}"),
                other => panic!("{name}: {other:?}"),
            }
        }
    }

    #[test]
    fn the_error_bit_withdraws_the_request_then_answers_circuit_error() {
        let (steps, result) = drive(
            &mut with_error(),
            TIME,
            &[
                bits(&[false, false, false]),
                ack(),
                ack(),
                bits(&[false, false]),
                // Done too: the error bit wins.
                bits(&[true, true]),
                ack(),
            ],
        );
        assert_eq!(steps[5..], [bit_write("M1000", false)]);
        assert_eq!(steps.len(), 6);
        match result {
            Err(ItemError::CircuitError(m)) => assert!(m.contains("M1002"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    /// The done bit comes ON at the `on`-th look of the first wait, or not
    /// at all (`None`); then goes OFF at the `off`-th look of the second.
    fn waits(
        timeout: &str,
        on: Option<usize>,
        off: Option<usize>,
    ) -> (Vec<Sent>, Result<(), ItemError>) {
        let mut c = conn(&[("clock_timeout_ms", timeout)]);
        let (_, mut answers) = opening();
        let looks = usize::from(polls_of(timeout.parse().unwrap()));
        for n in 1..=on.unwrap_or(looks) {
            answers.push(bits(&[Some(n) == on]));
        }
        answers.push(ack());
        if on.is_some() {
            for n in 1..=off.unwrap_or(looks) {
                answers.push(bits(&[Some(n) != off]));
            }
        }
        drive(&mut c, TIME, &answers)
    }

    fn looks(steps: &[Sent]) -> usize {
        steps.iter().filter(|s| s.wait == WAIT).count()
    }

    #[test]
    fn the_first_wait_is_ceil_timeout_over_200_looks() {
        assert_eq!(polls_of(3000), 15);
        assert_eq!(polls_of(5000), 25);
        assert_eq!(polls_of(500), 3);
        assert_eq!(polls_of(2900), 15);
        assert_eq!(polls_of(2901), 15);
        assert_eq!(polls_of(3001), 16);
        for (timeout, n) in [("3000", 15), ("5000", 25), ("500", 3)] {
            // Done at the last look: in time.
            let (steps, result) = waits(timeout, Some(n), Some(1));
            assert_eq!(result, Ok(()), "{timeout}");
            assert_eq!(looks(&steps), n + 1, "{timeout}");
            // Never: the request is withdrawn, then the timeout.
            let (steps, result) = waits(timeout, None, None);
            assert_eq!(looks(&steps), n, "{timeout}");
            assert_eq!(steps.last(), Some(&bit_write("M1000", false)));
            assert_eq!(steps.len(), 3 + n + 1);
            match result {
                Err(ItemError::TimedOut(m)) => {
                    assert!(m.contains("M1001") && m.contains("ON"), "{m}")
                }
                other => panic!("{timeout}: {other:?}"),
            }
        }
    }

    #[test]
    fn the_second_wait_is_as_long_and_a_done_bit_left_on_is_a_timeout() {
        for (timeout, n) in [("3000", 15), ("5000", 25)] {
            // OFF at the last look: in time.
            let (steps, result) = waits(timeout, Some(1), Some(n));
            assert_eq!(result, Ok(()), "{timeout}");
            assert_eq!(looks(&steps), 1 + n);
            // Still ON at the last look.
            let (steps, result) = waits(timeout, Some(1), None);
            assert_eq!(looks(&steps), 1 + n);
            assert_eq!(steps.last(), Some(&rd(WAIT, "M1001", 1)));
            match result {
                Err(ItemError::TimedOut(m)) => assert!(m.contains("合わせました"), "{m}"),
                other => panic!("{timeout}: {other:?}"),
            }
        }
    }

    /// Both waits used up at the longest timeout: within the engine's step
    /// cap, every wait 200 ms (the engine's total wait cap is #1506's).
    #[test]
    fn the_longest_run_fits_the_step_limit() {
        assert_eq!(STEP_LIMIT, banto_driver_engine::MAX_CLOCK_STEPS);
        assert!(POLL_INTERVAL <= banto_driver_engine::MAX_CLOCK_SINGLE_WAIT);
        let (steps, result) = waits("5000", Some(25), None);
        assert!(matches!(result, Err(ItemError::TimedOut(_))));
        assert_eq!(steps.len(), 3 + 25 + 1 + 25);
        assert!(steps.len() <= STEP_LIMIT);
        let waited: Duration = steps.iter().filter_map(|s| s.wait).sum();
        assert_eq!(waited, Duration::from_secs(10));
        // The worst case `parse` checks is the same count.
        let ClockSetup::Handshake(h) = parse(
            &Settings::from_pairs([
                ("clock_method", "handshake"),
                ("clock_set_words", "D3000"),
                ("clock_request_bit", "M1000"),
                ("clock_done_bit", "M1001"),
                ("clock_read_words", "D3010"),
                ("clock_timeout_ms", "5000"),
            ])
            .unwrap(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(h.worst_case_steps(), steps.len());
        // Done and error far apart: a look is two reads, still counted.
        let mut c = conn(&[("clock_error_bit", "L5000")]);
        let (steps, result) = drive(
            &mut c,
            TIME,
            &[
                bits(&[false, false]),
                bits(&[false]),
                ack(),
                ack(),
                bits(&[false]),
                bits(&[true]),
                ack(),
            ],
        );
        assert_eq!(
            steps[..6],
            [
                rd(None, "M1000", 2),
                rd(None, "L5000", 1),
                words_write("D3000", TIME_WORDS),
                bit_write("M1000", true),
                rd(WAIT, "M1001", 1),
                // The second read of one look does not wait.
                rd(None, "L5000", 1),
            ]
        );
        assert!(matches!(result, Err(ItemError::CircuitError(_))));
    }

    #[test]
    fn an_end_code_is_device_and_withdraws_only_after_the_request_went_on() {
        let (open, answers) = opening();
        // At the start read, the words, request ON: nothing to withdraw.
        for at in 0..3 {
            let mut script = answers[..at].to_vec();
            script.push(refused(0xC051));
            let (steps, result) = drive(&mut conn(&[]), TIME, &script);
            assert_eq!(steps, open[..=at], "{at}");
            assert_eq!(result, Err(device(0xC051)));
        }
        // In the first wait: withdraw once, whatever its answer (the text is
        // `a_refused_withdrawal_is_not_reported_as_done`'s).
        for withdraw in [ack(), refused(0xC059)] {
            let mut script = answers.clone();
            script.extend([refused(0xC051), withdraw]);
            let (steps, result) = drive(&mut conn(&[]), TIME, &script);
            assert_eq!(steps.last(), Some(&bit_write("M1000", false)));
            assert_eq!(steps.len(), 5);
            match result {
                Err(ItemError::Device(e)) => assert_eq!(e.code, 0xC051),
                other => panic!("{other:?}"),
            }
        }
        // Request OFF refused, or the second wait's read: as is.
        let mut script = answers.clone();
        script.extend([bits(&[true]), refused(0xC051)]);
        let (steps, result) = drive(&mut conn(&[]), TIME, &script);
        assert_eq!(steps.len(), 5);
        assert_eq!(result, Err(device(0xC051)));
        let mut script = answers.clone();
        script.extend([bits(&[true]), ack(), refused(0xC051)]);
        let (steps, result) = drive(&mut conn(&[]), TIME, &script);
        assert_eq!(steps.len(), 6);
        assert_eq!(result, Err(device(0xC051)));
    }

    /// #1507 review: the withdrawal's text follows its answer. Each failure
    /// after request ON × the OFF taken or refused: the kind is the
    /// failure's, the text says OFF only when it was taken, and a refused
    /// OFF names its end code and the request likely left ON.
    #[test]
    fn a_refused_withdrawal_is_not_reported_as_done() {
        let (_, answers) = opening();
        let timeout_looks = usize::from(polls_of(3000));
        let cases: [(&str, Vec<Vec<u8>>); 3] = [
            ("error bit", vec![bits(&[false, true])]),
            ("timeout", vec![bits(&[false]); timeout_looks]),
            ("end code", vec![refused(0xC051)]),
        ];
        for (name, failure) in cases {
            for (off, taken) in [(ack(), true), (refused(0xC059), false)] {
                let mut c = if name == "error bit" {
                    conn(&[("clock_error_bit", "M1002")])
                } else {
                    conn(&[])
                };
                let mut script = answers.clone();
                if name == "error bit" {
                    // The start read is of three bits with the error bit.
                    script[0] = bits(&[false, false, false]);
                }
                script.extend(failure.iter().cloned());
                script.push(off);
                let (steps, result) = drive(&mut c, TIME, &script);
                assert_eq!(steps.last(), Some(&bit_write("M1000", false)), "{name}");
                let err = result.expect_err(name);
                let text = match &err {
                    ItemError::CircuitError(m) if name == "error bit" => m.clone(),
                    ItemError::TimedOut(m) if name == "timeout" => m.clone(),
                    ItemError::Device(e) if name == "end code" => {
                        assert_eq!(e.code, 0xC051);
                        err.to_string()
                    }
                    other => panic!("{name}: {other:?}"),
                };
                if taken {
                    assert!(text.contains("依頼を OFF にしました"), "{name}: {text}");
                    assert!(!text.contains("断られました"), "{name}: {text}");
                } else {
                    assert!(!text.contains("依頼を OFF にしました"), "{name}: {text}");
                    assert!(
                        text.contains("0xC059") && text.contains("ON のまま"),
                        "{name}: {text}"
                    );
                    if name == "end code" {
                        // Both end codes: the failure's and the OFF's.
                        assert!(text.contains("0xC051"), "{text}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_broken_response_is_fatal_and_the_next_set_starts_afresh() {
        let mut c = conn(&[]);
        c.set_clock_next(&TIME, None).unwrap();
        assert!(matches!(
            c.set_clock_next(&TIME, Some(&[0xD4])),
            Err(FatalError::Framing(_))
        ));
        assert!(matches!(
            c.set_clock_next(&TIME, Some(&ack())),
            Err(FatalError::Protocol(_))
        ));
        // A bit read answered with the wrong length.
        c.set_clock_next(&TIME, None).unwrap();
        assert!(matches!(
            c.set_clock_next(&TIME, Some(&ok(&[0, 0]))),
            Err(FatalError::Framing(_))
        ));
        let (steps, result) = drive(&mut c, TIME, &[bits(&[true, false])]);
        assert_eq!(steps.len(), 1);
        assert!(matches!(result, Err(ItemError::Rejected(_))));
    }

    #[test]
    fn a_time_off_the_calendar_or_the_plc_years_sends_nothing() {
        for time in [
            CivilTime::new(2026, 2, 29, 0, 0, 0),
            CivilTime::new(2026, 13, 1, 0, 0, 0),
            CivilTime::new(2026, 1, 1, 24, 0, 0),
            CivilTime::new(1979, 12, 31, 23, 59, 59),
            CivilTime::new(2080, 1, 1, 0, 0, 0),
            CivilTime::new(0, 1, 1, 0, 0, 0),
        ] {
            let (steps, result) = drive(&mut conn(&[]), time, &[]);
            assert_eq!(steps, vec![], "{time:?}");
            assert!(matches!(result, Err(ItemError::Rejected(_))), "{time:?}");
        }
        // The edges are sent; the weekday is the date's.
        for (time, weekday) in [
            (CivilTime::new(1980, 1, 1, 0, 0, 0), 2),
            (CivilTime::new(2079, 12, 31, 23, 59, 59), 0),
            (CivilTime::new(2024, 2, 29, 12, 0, 0), 4),
        ] {
            let (steps, _) = drive(&mut conn(&[]), time, &[bits(&[false, false]), refused(1)]);
            let w = &steps[1].data;
            assert_eq!(u16::from_le_bytes([w[12], w[13]]), weekday, "{time:?}");
            assert_eq!(u16::from_le_bytes([w[0], w[1]]), time.year);
        }
    }

    fn read(c: &mut Box<dyn FrameConnection>, answer: Vec<u8>) -> Result<CivilTime, ItemError> {
        let step = match c.read_clock_next(None).unwrap() {
            ClockReadProgress::Send(step) => step,
            other => panic!("{other:?}"),
        };
        assert_eq!(sent(None, &step), rd(None, "D3010", 7));
        match c.read_clock_next(Some(&answer)).unwrap() {
            ClockReadProgress::Done(result) => result,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_clock_read_is_one_read_of_seven_words() {
        let mut c = conn(&[]);
        // The weekday word is not looked at.
        assert_eq!(
            read(&mut c, words(&[2026, 12, 10, 13, 45, 30, 9])),
            Ok(TIME)
        );
        for bad in [
            [2026, 2, 29, 0, 0, 0, 0],
            [2026, 0, 1, 0, 0, 0, 0],
            [2026, 1, 1, 24, 0, 0, 0],
            [2026, 1, 1, 0, 0, 60, 0],
            [2026, 257, 1, 0, 0, 0, 0],
        ] {
            assert!(
                matches!(
                    read(&mut c, words(&bad)),
                    Err(ItemError::VerificationFailed(_))
                ),
                "{bad:?}"
            );
        }
        assert_eq!(read(&mut c, refused(0xC051)), Err(device(0xC051)));
        c.read_clock_next(None).unwrap();
        assert!(matches!(
            c.read_clock_next(Some(&words(&[2026, 1]))),
            Err(FatalError::Framing(_))
        ));
    }

    #[test]
    fn without_handshake_nothing_is_offered() {
        let s = Settings::from_pairs([("host", "h"), ("port", "1")]).unwrap();
        let mut c = SlmpDriver.create_connection(&s).unwrap();
        assert!(!c.supports_clock() && !c.supports_clock_read());
        assert!(c.set_clock_next(&TIME, None).is_err());
        assert!(c.read_clock_next(None).is_err());
    }

    #[test]
    fn the_clock_keys_are_the_ones_a_flat_update_keeps() {
        assert_eq!(
            [
                CLOCK_METHOD,
                CLOCK_SET_WORDS,
                CLOCK_REQUEST_BIT,
                CLOCK_DONE_BIT,
                CLOCK_ERROR_BIT,
                CLOCK_READ_WORDS,
                CLOCK_TIMEOUT_MS,
            ],
            banto_tags::SLMP_CLOCK_KEYS
        );
    }

    /// #1501 段 ②-a (design §2.5): the clock addresses are devices; a label
    /// (`@...`) is refused per key, never read as a device.
    #[test]
    fn clock_addresses_refuse_labels() {
        for (key, value) in [
            (CLOCK_SET_WORDS, "@Clock.Set"),
            (CLOCK_REQUEST_BIT, "@Clock.Req"),
            (CLOCK_DONE_BIT, "@Clock.Done"),
            (CLOCK_ERROR_BIT, "@Clock.Err"),
            (CLOCK_READ_WORDS, "@Clock.Now"),
        ] {
            let mut s = Settings::new();
            for (k, v) in [
                ("host", "192.168.0.10"),
                ("port", "5007"),
                (CLOCK_METHOD, "handshake"),
                (CLOCK_SET_WORDS, "D3000"),
                (CLOCK_REQUEST_BIT, "M1000"),
                (CLOCK_DONE_BIT, "M1001"),
                (CLOCK_READ_WORDS, "D3010"),
            ] {
                s.insert(k, v);
            }
            s.insert(key, value);
            let errors = parse(&s).err().unwrap_or_else(|| panic!("{key}"));
            assert!(errors.iter().any(|e| e.key == key), "{key}: {errors:?}");
        }
    }
}
