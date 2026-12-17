//! The PLC clock set and read through the special relays (#1501 段 ①-c,
//! docs/hub/driver/native-slmp-clock-design.md §4.2):
//! `clock_method = "special_relay"`, iQ-R only (2026-12-10 owner). The
//! requests are byte for byte the WASM SLMP guest's (`clock-v1` and
//! `clock-read-v1`, the expected bytes of
//! `crates/banto-driver-wasm/tests/slmp_h_clock.rs` and
//! `slmp_h3_clock_read.rs`, which the tests below copy) except the state
//! reads of the clock set: this driver reads SM210-SM213 (4 points, like the
//! clock read) where the guest reads SM210-SM211, so that an SM213 ON can be
//! seen (below).
//!
//! ## The clock set ([`Relay::start`] / [`Relay::next`])
//!
//! 1. A Q series connection (`cpu_type = Q`): `Unsupported`, nothing sent.
//!    The settings are not refused for it, so changing `cpu_type` later
//!    breaks nothing. (The guest also answers a standard Q `unsupported`.)
//! 2. The calendar and the years 1980-2079 (as `handshake`); otherwise
//!    `Rejected` with nothing sent.
//! 3. Read SM210-SM213 (bits). SM210 ON (a clock set still pending):
//!    `Rejected`, nothing written. Then SM213 ON (clock data read request):
//!    `Rejected`, nothing written: while it is ON the PLC keeps overwriting
//!    SD210-SD216 with its own clock, so the time written in 4
//!    would be lost and SM210 would still go OFF (a false `Ok`, seen on an
//!    R08 5 of 5). SM211 is not looked at here.
//! 4. Write SD210-SD216 (year, month, day, hour, minute, second, weekday
//!    0 = Sunday; BIN). 5. SM210 ON.
//! 6. Every [`CONFIRM_INTERVAL`] (`SendAfter`, the first read too) read
//!    SM210-SM213, at most [`CONFIRM_READS`] times: SM211 ON is
//!    `Device` with code 211 (the clock data was wrong); SM210 OFF is
//!    `VerificationFailed` when SM213 was ON at this read or at any earlier
//!    confirm read (SM213 came ON meanwhile, so whether the clock changed is
//!    unknown; an SM213 that was ON only between two reads cannot be told),
//!    and `Ok` otherwise; SM210 still ON at the last read is
//!    `VerificationFailed`.
//!
//! An end code at any step is `Device` and nothing more is sent (no
//! withdrawal: the PLC turns SM210 OFF itself). A broken response is fatal.
//! At most 6 steps and 300 ms of waits, well inside the engine's limits.
//!
//! ## The clock read ([`Relay::read_start`] / [`Relay::read_next`])
//!
//! On a Q series connection `Unsupported`, nothing sent (the guest reads a
//! standard Q's SD210-SD213 in BCD; this driver does not, owner's iQ-R only).
//! Read SM210-SM213: SM213 OFF (SD210 onward is not the clock) or SM210 ON
//! (a clock set pending) is `Rejected`. Then read SD210-SD216 (BIN, the
//! weekday not looked at); a value off the calendar is `VerificationFailed`.

use std::time::Duration;

use banto_driver_api::{
    CivilTime, ClockProgress, ClockReadProgress, DeviceError, FatalError, ItemError, Step,
};
use banto_plc::SlmpDevice;

use super::{ack_step, broken, clock_words, refuse_time, show, time_of, CLOCK_WORDS};
use crate::frame::{self, Answer, Route, Series, Span};

/// The interval before each confirm read (the guest has no waits; a clock
/// set is taken at the END of a scan).
pub(crate) const CONFIRM_INTERVAL: Duration = Duration::from_millis(100);

/// The confirm reads after SM210 ON (the guest's three).
pub(crate) const CONFIRM_READS: u16 = 3;

/// SM210: clock data set request. SM211: clock data error. SM213: clock
/// data read request (SD210 onward is updated while it is ON).
const SM210: u32 = 210;
/// SD210-SD216: the clock data.
const SD210: u32 = 210;

/// The end code the guest reports for SM211 ON (`device` 211).
pub(crate) const SM211_CODE: u32 = 211;

/// Where a clock set is between two calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Run {
    /// 3: the read of SM210-SM213.
    Status,
    /// 4: SD210-SD216.
    Data,
    /// 5: SM210 ON.
    Set,
    /// 6: the `n`-th confirm read. `sm213_seen`: SM213 was ON at an earlier
    /// confirm read (kept even while SM210 was still ON, so a later read
    /// with SM210 OFF is not taken for a clean set).
    Confirm { n: u16, sm213_seen: bool },
}

/// Where a clock read is between two calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadRun {
    /// The read of SM210-SM213.
    Status,
    /// The read of SD210-SD216.
    Data,
}

/// The connection's side of a special relay clock set or read.
pub(crate) struct Relay<'a> {
    pub(crate) route: &'a Route,
    pub(crate) series: Series,
}

fn status(count: u16) -> Span {
    Span {
        device: SlmpDevice::SM,
        start: SM210,
        count,
    }
}

fn data() -> Span {
    Span {
        device: SlmpDevice::SD,
        start: SD210,
        count: CLOCK_WORDS,
    }
}

fn unsupported() -> ItemError {
    ItemError::Unsupported(
        "特殊リレーの方式（special_relay）は iQ-R（cpu_type R）だけで使えます。Q シリーズでは handshake（PLC の回路とのやりとり）を使ってください"
            .into(),
    )
}

/// The answer to a read, or the end code as a finished `Device`.
enum Got<'a> {
    Data(&'a [u8]),
    Refused(ItemError),
}

impl Relay<'_> {
    fn read_step(&self, span: &Span) -> Result<Step, FatalError> {
        Ok(Step::new(
            frame::bulk_read(self.route, self.series, span).map_err(broken)?,
            frame::response_rule(),
            frame::max_response_len(span.read_data_len()),
        ))
    }

    fn got<'r>(&self, response: &'r [u8]) -> Result<Got<'r>, FatalError> {
        Ok(match frame::check_response(self.route, response)? {
            Answer::Refused(code) => Got::Refused(crate::frame_conn::refusal(code)?),
            Answer::Data(data) => Got::Data(data),
        })
    }

    /// The confirm read `n` (after [`CONFIRM_INTERVAL`]).
    fn confirm(
        &self,
        n: u16,
        sm213_seen: bool,
    ) -> Result<(Option<Run>, ClockProgress), FatalError> {
        Ok((
            Some(Run::Confirm { n, sm213_seen }),
            ClockProgress::SendAfter(CONFIRM_INTERVAL, self.read_step(&status(4))?),
        ))
    }

    /// Start a clock set of `time` (`None`: nothing more to remember).
    pub(crate) fn start(
        &self,
        time: &CivilTime,
    ) -> Result<(Option<Run>, ClockProgress), FatalError> {
        if self.series != Series::R {
            return Ok((None, ClockProgress::Done(Err(unsupported()))));
        }
        if let Some(reason) = refuse_time(time) {
            return Ok((None, ClockProgress::Done(Err(ItemError::Rejected(reason)))));
        }
        Ok((
            Some(Run::Status),
            ClockProgress::Send(self.read_step(&status(4))?),
        ))
    }

    /// Take `response` to the step of `run` and say what comes next.
    pub(crate) fn next(
        &self,
        run: Run,
        time: &CivilTime,
        response: &[u8],
    ) -> Result<(Option<Run>, ClockProgress), FatalError> {
        let done = |result: Result<(), ItemError>| Ok((None, ClockProgress::Done(result)));
        match run {
            Run::Status => {
                let points = match self.got(response)? {
                    Got::Refused(err) => return done(Err(err)),
                    Got::Data(data) => frame::bits(data, 4)?,
                };
                if points[0] {
                    return done(Err(ItemError::Rejected(
                        "始める前に SM210（時計データの設定の依頼）が ON のままです（前の時計合わせが終わっていない）。何も書いていません"
                            .into(),
                    )));
                }
                if points[3] {
                    return done(Err(ItemError::Rejected(
                        "SM213（時計データの読み出しの依頼）が ON の間は、書いた時刻が PLC の今の時計の値で上書きされるので、時計を合わせられません。何も書いていません。SM213 を OFF にするか、handshake（PLC の回路とのやりとり）の方式を使ってください"
                            .into(),
                    )));
                }
                let words = clock_words(time).ok_or_else(|| broken("確かめた時刻が暦に無い"))?;
                let step = ack_step(
                    frame::bulk_write_words(self.route, self.series, &data(), &words)
                        .map_err(broken)?,
                );
                Ok((Some(Run::Data), ClockProgress::Send(step)))
            }
            Run::Data => match frame::write_ack(self.route, response)? {
                Answer::Refused(code) => done(Err(crate::frame_conn::refusal(code)?)),
                Answer::Data(_) => {
                    let step = ack_step(
                        frame::bulk_write_bits(self.route, self.series, &status(1), &[true])
                            .map_err(broken)?,
                    );
                    Ok((Some(Run::Set), ClockProgress::Send(step)))
                }
            },
            Run::Set => match frame::write_ack(self.route, response)? {
                Answer::Refused(code) => done(Err(crate::frame_conn::refusal(code)?)),
                Answer::Data(_) => self.confirm(1, false),
            },
            Run::Confirm { n, sm213_seen } => {
                let points = match self.got(response)? {
                    Got::Refused(err) => return done(Err(err)),
                    Got::Data(data) => frame::bits(data, 4)?,
                };
                if points[1] {
                    return done(Err(ItemError::Device(DeviceError::new(
                        SM211_CODE,
                        format!(
                            "SM211（時計データの誤り）が ON になりました。{} は時計に入っていません",
                            show(time)
                        ),
                    ))));
                }
                if !points[0] {
                    if sm213_seen || points[3] {
                        return done(Err(ItemError::VerificationFailed(
                            "SM213（時計データの読み出しの依頼）が確かめの間に ON になっていました。SD210〜SD216 が PLC の今の時計の値で上書きされた可能性があり、時計が変わったかは分かりません"
                                .into(),
                        )));
                    }
                    return done(Ok(()));
                }
                if n >= CONFIRM_READS {
                    return done(Err(ItemError::VerificationFailed(format!(
                        "SM210 を ON にした後、{CONFIRM_READS} 回の確かめの読み（{} ms ごと）で SM210 が OFF に戻りませんでした（時計が変わったかは分かりません）",
                        CONFIRM_INTERVAL.as_millis()
                    ))));
                }
                self.confirm(n + 1, sm213_seen || points[3])
            }
        }
    }

    /// Start a clock read.
    pub(crate) fn read_start(&self) -> Result<(Option<ReadRun>, ClockReadProgress), FatalError> {
        if self.series != Series::R {
            return Ok((None, ClockReadProgress::Done(Err(unsupported()))));
        }
        Ok((
            Some(ReadRun::Status),
            ClockReadProgress::Send(self.read_step(&status(4))?),
        ))
    }

    /// Take `response` to the step of `run` and say what comes next.
    pub(crate) fn read_next(
        &self,
        run: ReadRun,
        response: &[u8],
    ) -> Result<(Option<ReadRun>, ClockReadProgress), FatalError> {
        let done =
            |result: Result<CivilTime, ItemError>| Ok((None, ClockReadProgress::Done(result)));
        match run {
            ReadRun::Status => {
                let points = match self.got(response)? {
                    Got::Refused(err) => return done(Err(err)),
                    Got::Data(data) => frame::bits(data, 4)?,
                };
                if !points[3] {
                    return done(Err(ItemError::Rejected(
                        "SM213（時計データの読み出しの依頼）が OFF なので、SD210〜SD216 は時計の値ではありません。読んでいません"
                            .into(),
                    )));
                }
                if points[0] {
                    return done(Err(ItemError::Rejected(
                        "SM210（時計データの設定の依頼）が ON です（時計合わせの途中）。SD210〜SD216 は読んでいません"
                            .into(),
                    )));
                }
                Ok((
                    Some(ReadRun::Data),
                    ClockReadProgress::Send(self.read_step(&data())?),
                ))
            }
            ReadRun::Data => {
                let w = match self.got(response)? {
                    Got::Refused(err) => return done(Err(err)),
                    Got::Data(data) => frame::words(data, CLOCK_WORDS)?,
                };
                done(time_of(&w).ok_or_else(|| {
                    ItemError::VerificationFailed(format!(
                        "SD210〜SD215 の {:?} は暦にある日時ではありません",
                        &w[..6]
                    ))
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use banto_driver_api::{FrameConnection, FrameDriver, Settings};

    use super::*;
    use crate::clock::tests::{ack, bits, device, ok, refused, words};
    use crate::SlmpDriver;

    const WAIT: Option<Duration> = Some(CONFIRM_INTERVAL);

    const SD: u8 = 0xa9;
    const SM: u8 = 0x91;

    /// The guest's own-station route, as in the WASM tests.
    const OWN: [u8; 5] = [0x00, 0xff, 0xff, 0x03, 0x00];

    /// A 4E request (serial zeroed) with the own-station route and timer
    /// 0010H: `frame_4e` of `slmp_h_clock.rs` / `slmp_h3_clock_read.rs`.
    fn frame_4e(data: &[u8]) -> Vec<u8> {
        let mut frame = vec![0x54, 0x00, 0x00, 0x00, 0x00, 0x00];
        frame.extend_from_slice(&OWN);
        frame.extend_from_slice(&u16::try_from(data.len() + 2).unwrap().to_le_bytes());
        frame.extend_from_slice(&0x0010u16.to_le_bytes());
        frame.extend_from_slice(data);
        frame
    }

    // From `crates/banto-driver-wasm/tests/slmp_h_clock.rs` (the guest's
    // `slmp-runtime/tests/clock.rs`): 2026-11-07 (a Saturday) 09:05:30.
    const TIME: CivilTime = CivilTime::new(2026, 11, 7, 9, 5, 30);
    /// 0401 subcommand 0003 (bit, iQ-R) of SM210, four points (the guest's
    /// reads two: this driver also looks at SM213).
    const STATUS_BODY: [u8; 12] = [1, 4, 3, 0, 0xd2, 0, 0, 0, SM, 0, 4, 0];
    /// 1401 subcommand 0002 (word) of SD210-SD216: 2026, 11, 7, 9, 5, 30, 6.
    const DATA_BODY: [u8; 26] = [
        1, 0x14, 2, 0, 0xd2, 0, 0, 0, SD, 0, 7, 0, 0xea, 0x07, 11, 0, 7, 0, 9, 0, 5, 0, 30, 0, 6, 0,
    ];
    /// 1401 subcommand 0003 (bit) of SM210 ON.
    const SET_BODY: [u8; 13] = [1, 0x14, 3, 0, 0xd2, 0, 0, 0, SM, 0, 1, 0, 0x10];

    // From `crates/banto-driver-wasm/tests/slmp_h3_clock_read.rs` (the
    // guest's `slmp-runtime/tests/clock_read.rs`): 2026-11-07 13:04:59.
    const R_STATUS_BODY: [u8; 12] = [1, 4, 3, 0, 0xd2, 0, 0, 0, SM, 0, 4, 0];
    const R_DATA_BODY: [u8; 12] = [1, 4, 2, 0, 0xd2, 0, 0, 0, SD, 0, 7, 0];
    const R_WORDS: [u16; 7] = [2026, 11, 7, 13, 4, 59, 6];
    const EXPECTED: CivilTime = CivilTime::new(2026, 11, 7, 13, 4, 59);

    fn conn(cpu: &str) -> Box<dyn FrameConnection> {
        let s = Settings::from_pairs([
            ("host", "h"),
            ("port", "1"),
            ("cpu_type", cpu),
            ("clock_method", "special_relay"),
        ])
        .unwrap();
        SlmpDriver.create_connection(&s).unwrap()
    }

    /// A step's bytes with the 4E serial zeroed, as the guest tests record.
    fn wire(step: &Step) -> Vec<u8> {
        assert_eq!(step.expect, frame::response_rule());
        let mut bytes = step.send.clone();
        bytes[2] = 0;
        bytes[3] = 0;
        bytes
    }

    /// Run a clock set answering each step with the next of `responses`.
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
            out.push((wait, wire(&step)));
            let answer = answers.next().expect("a response for each step");
            progress = c.set_clock_next(&time, Some(answer)).unwrap();
        }
    }

    /// A step as sent: the wait before it and its bytes.
    type Sent = (Option<Duration>, Vec<u8>);

    fn status_read(wait: Option<Duration>) -> Sent {
        (wait, frame_4e(&STATUS_BODY))
    }

    /// Status, data, set and the first confirm read: the guest's four.
    fn success() -> Vec<Sent> {
        vec![
            status_read(None),
            (None, frame_4e(&DATA_BODY)),
            (None, frame_4e(&SET_BODY)),
            status_read(WAIT),
        ]
    }

    /// `standard_r_sets_the_clock_with_four_exact_requests`.
    #[test]
    fn the_clock_set_is_the_guests_four_requests() {
        let mut c = conn("R");
        assert!(c.supports_clock() && c.supports_clock_read());
        let (steps, result) = drive(
            &mut c,
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[false, false, false, false]),
            ],
        );
        assert_eq!((steps, result), (success(), Ok(())));
        // A second run starts again from the status read.
        let (steps, result) = drive(
            &mut c,
            TIME,
            &[
                bits(&[false, true, false, false]),
                ack(),
                ack(),
                bits(&[false, false, false, false]),
            ],
        );
        assert_eq!((steps, result), (success(), Ok(())));
    }

    /// `sm210_and_sm211_outcomes_are_item_errors_and_keep_the_connection`.
    #[test]
    fn sm210_and_sm211_outcomes() {
        // SM210 ON at the start: the one read, nothing written.
        let (steps, result) = drive(&mut conn("R"), TIME, &[bits(&[true, false, false, false])]);
        assert_eq!(steps, vec![status_read(None)]);
        assert!(
            matches!(&result, Err(ItemError::Rejected(m)) if m.contains("SM210")),
            "{result:?}"
        );

        // SM211 ON at the confirm read: device 211.
        let (steps, result) = drive(
            &mut conn("R"),
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[false, true, false, false]),
            ],
        );
        assert_eq!(steps, success());
        assert!(
            matches!(&result, Err(ItemError::Device(e)) if e.code == 211 && e.message.contains("SM211")),
            "{result:?}"
        );

        // SM210 still ON at three confirm reads: verification failed.
        let (steps, result) = drive(
            &mut conn("R"),
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[true, false, false, false]),
                bits(&[true, false, false, false]),
                bits(&[true, false, false, false]),
            ],
        );
        let mut want = success();
        want.extend([status_read(WAIT), status_read(WAIT)]);
        assert_eq!(steps, want, "three confirm reads, nothing else");
        assert!(
            matches!(&result, Err(ItemError::VerificationFailed(m)) if m.contains("SM210")),
            "{result:?}"
        );

        // OFF at the second read is a success.
        let (steps, result) = drive(
            &mut conn("R"),
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[true, false, false, false]),
                bits(&[false, false, false, false]),
            ],
        );
        assert_eq!(steps.len(), 5);
        assert_eq!(result, Ok(()));
    }

    /// SM213 ON at the start: the one read, nothing written. SM213 coming ON
    /// during the confirm reads: verification failed.
    #[test]
    fn sm213_on_refuses_the_clock_set() {
        let (steps, result) = drive(&mut conn("R"), TIME, &[bits(&[false, false, false, true])]);
        assert_eq!(steps, vec![status_read(None)], "only the status, no write");
        assert!(
            matches!(&result, Err(ItemError::Rejected(m)) if m.contains("SM213") && m.contains("何も書いていません")),
            "{result:?}"
        );
        // SM210 ON is still looked at first.
        let (_, result) = drive(&mut conn("R"), TIME, &[bits(&[true, false, false, true])]);
        assert!(
            matches!(&result, Err(ItemError::Rejected(m)) if m.contains("SM210")),
            "{result:?}"
        );
        // SM213 came ON after the set: SM210 is OFF but the clock is unknown.
        let (steps, result) = drive(
            &mut conn("R"),
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[false, false, false, true]),
            ],
        );
        assert_eq!(steps, success());
        assert!(
            matches!(&result, Err(ItemError::VerificationFailed(m)) if m.contains("SM213")),
            "{result:?}"
        );
    }

    /// SM213 seen ON at a confirm read while SM210 was still ON is kept: a
    /// later read with SM210 OFF and SM213 OFF is still verification failed.
    #[test]
    fn sm213_seen_at_an_earlier_confirm_read_is_remembered() {
        let (steps, result) = drive(
            &mut conn("R"),
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[true, false, false, true]),
                bits(&[false, false, false, false]),
            ],
        );
        let mut want = success();
        want.push(status_read(WAIT));
        assert_eq!(steps, want, "two confirm reads");
        assert!(
            matches!(&result, Err(ItemError::VerificationFailed(m)) if m.contains("SM213")),
            "{result:?}"
        );
        // SM211 ON at the second read is still `Device`.
        let (_, result) = drive(
            &mut conn("R"),
            TIME,
            &[
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[true, false, false, true]),
                bits(&[false, true, false, false]),
            ],
        );
        assert!(
            matches!(&result, Err(ItemError::Device(e)) if e.code == 211),
            "{result:?}"
        );
    }

    /// `an_end_code_is_a_device_error_and_stops_sending` (step 2), and the
    /// same at every other step.
    #[test]
    fn an_end_code_is_device_and_stops_sending() {
        for failing in 1..=4 {
            let mut answers = vec![
                bits(&[false, false, false, false]),
                ack(),
                ack(),
                bits(&[false, false, false, false]),
            ];
            answers.truncate(failing);
            answers[failing - 1] = refused(0xC051);
            let (steps, result) = drive(&mut conn("R"), TIME, &answers);
            assert_eq!(steps, success()[..failing].to_vec(), "{failing}");
            assert_eq!(result, Err(device(0xC051)), "{failing}");
        }
    }

    /// `the_guest_gate_and_standard_q_send_nothing` (the Q part).
    #[test]
    fn a_q_cpu_is_unsupported_and_sends_nothing() {
        let mut c = conn("Q");
        assert!(c.supports_clock() && c.supports_clock_read());
        let (steps, result) = drive(&mut c, TIME, &[]);
        assert!(steps.is_empty());
        assert!(
            matches!(result, Err(ItemError::Unsupported(_))),
            "{result:?}"
        );
        assert!(matches!(
            c.read_clock_next(None).unwrap(),
            ClockReadProgress::Done(Err(ItemError::Unsupported(_)))
        ));
    }

    #[test]
    fn a_time_off_the_calendar_or_the_plc_years_sends_nothing() {
        for time in [
            CivilTime::new(2026, 2, 29, 0, 0, 0),
            CivilTime::new(2026, 1, 1, 24, 0, 0),
            CivilTime::new(1979, 12, 31, 23, 59, 59),
            CivilTime::new(2080, 1, 1, 0, 0, 0),
        ] {
            let (steps, result) = drive(&mut conn("R"), time, &[]);
            assert!(steps.is_empty(), "{time:?}");
            assert!(matches!(result, Err(ItemError::Rejected(_))), "{time:?}");
        }
    }

    #[test]
    fn a_broken_response_is_fatal() {
        let mut c = conn("R");
        c.set_clock_next(&TIME, None).unwrap();
        assert!(matches!(
            c.set_clock_next(&TIME, Some(&ok(&[]))),
            Err(FatalError::Framing(_))
        ));
        // Nothing left behind: an answer without a start is refused.
        assert!(c.set_clock_next(&TIME, Some(&ack())).is_err());
    }

    #[test]
    fn the_steps_and_waits_fit_the_engines_limits() {
        let steps = 3 + usize::from(CONFIRM_READS);
        assert!(steps <= banto_driver_engine::MAX_CLOCK_STEPS);
        assert!(CONFIRM_INTERVAL <= banto_driver_engine::MAX_CLOCK_SINGLE_WAIT);
        assert!(CONFIRM_INTERVAL * u32::from(CONFIRM_READS) <= banto_driver_engine::MAX_CLOCK_WAIT);
    }

    /// Run a clock read; the bytes of each step and the result.
    fn read(
        c: &mut Box<dyn FrameConnection>,
        responses: &[Vec<u8>],
    ) -> (Vec<Vec<u8>>, Result<CivilTime, ItemError>) {
        let mut out = Vec::new();
        let mut progress = c.read_clock_next(None).unwrap();
        let mut answers = responses.iter();
        loop {
            match progress {
                ClockReadProgress::Send(step) => {
                    out.push(wire(&step));
                    let answer = answers.next().expect("a response for each step");
                    progress = c.read_clock_next(Some(answer)).unwrap();
                }
                ClockReadProgress::Done(result) => {
                    assert!(answers.next().is_none(), "responses left over");
                    return (out, result);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    fn ready() -> Vec<u8> {
        bits(&[false, false, false, true])
    }

    /// `standard_r_reads_the_clock_with_two_exact_requests`.
    #[test]
    fn the_clock_read_is_the_guests_two_requests() {
        let mut c = conn("R");
        for _ in 0..2 {
            let (steps, result) = read(&mut c, &[ready(), words(&R_WORDS)]);
            assert_eq!(
                steps,
                vec![frame_4e(&R_STATUS_BODY), frame_4e(&R_DATA_BODY)]
            );
            assert_eq!(result, Ok(EXPECTED));
        }
    }

    /// `sm213_off_or_sm210_on_is_rejected_after_the_status_read` (iQ-R).
    #[test]
    fn sm213_off_or_sm210_on_is_rejected_after_the_status_read() {
        for (points, needle) in [
            ([false, false, false, false], "SM213"),
            ([true, false, false, true], "SM210"),
        ] {
            let (steps, result) = read(&mut conn("R"), &[bits(&points)]);
            assert_eq!(steps, vec![frame_4e(&R_STATUS_BODY)], "only the status");
            assert!(
                matches!(&result, Err(ItemError::Rejected(m)) if m.contains(needle) && m.contains("SD210〜SD216")),
                "{result:?}"
            );
        }
    }

    /// `values_that_are_not_a_clock_are_verification_failed` (iQ-R) and
    /// `an_end_code_at_either_step_is_a_device_error_and_stops_sending`.
    #[test]
    fn values_off_the_calendar_and_end_codes() {
        let mut feb_30 = R_WORDS;
        feb_30[1] = 2;
        feb_30[2] = 30;
        let (steps, result) = read(&mut conn("R"), &[ready(), words(&feb_30)]);
        assert_eq!(steps.len(), 2);
        assert!(
            matches!(&result, Err(ItemError::VerificationFailed(m)) if m.contains("30")),
            "{result:?}"
        );
        let (steps, result) = read(&mut conn("R"), &[refused(0xC051)]);
        assert_eq!((steps.len(), result), (1, Err(device(0xC051))));
        let (steps, result) = read(&mut conn("R"), &[ready(), refused(0xC051)]);
        assert_eq!((steps.len(), result), (2, Err(device(0xC051))));
        // A short answer is fatal.
        let mut c = conn("R");
        c.read_clock_next(None).unwrap();
        assert!(matches!(
            c.read_clock_next(Some(&ok(&[0x01]))),
            Err(FatalError::Framing(_))
        ));
    }
}
