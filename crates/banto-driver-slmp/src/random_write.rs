//! Items that must be written with one request (#1668,
//! docs/hub/write-together-design.md §3). Only `write_together_next` comes
//! here; the ordinary `write_next` never sends what this module builds.
//!
//! Everything is decided before the first step:
//!
//! - labels only: `label_write.rs`'s own job, when it is one 041C and one 141B;
//!   labels with devices never fit;
//! - each device item is encoded on its own by the ordinary write's gates
//!   (`write_request`, `plan_slmp_write_batch`), so range, word order and text
//!   are what an ordinary write gives; one that cannot be written refuses all;
//! - items that overlap refuse all, since which of them stays is undefined;
//! - what the ordinary plan already does with one 1401 is that 1401;
//! - bit devices only: 1402 in bit units, which touches no other point;
//! - otherwise 1402 in word units. A bit in a word is that word, a bit device
//!   the 16 points around it (from a multiple of 16), read before the write
//!   and written back with only the given bits changed, then read again to
//!   compare those bits alone.
//!
//! The device may have applied part of a write it refuses, so once the write
//! was sent anything but success is `Uncertain`.

use std::collections::{BTreeMap, BTreeSet};

use banto_driver_api::{
    FatalError, ItemError, Planned, Step, TogetherProgress, WordOrder, WriteItem,
};
use banto_plc::SlmpDevice;
use banto_plc_write::{plan_slmp_write_batch, BatchWriteRequest, WritePayload};

use crate::classify_write;
use crate::frame::{
    self, Answer, Point, RandomPoints, RandomValues, RequestError, Route, Series, Span,
};
use crate::frame_conn::{bit_mismatch, refusal, write_back_word};
use crate::label_write::{self, LabelJob, LabelStage, Prepared};
use crate::request::{write_request, Prep};

/// The items that are not to blame when nothing is written.
const NOT_SENT: &str = "ほかに書けないタグがあるため送っていません";
/// Items that write the same word or bit.
const OVERLAP: &str = "同じ要求のほかのタグと、書く範囲が重なっています";

fn broken(what: impl std::fmt::Display) -> FatalError {
    FatalError::Protocol(format!(
        "SLMP の 1 回の書き込みの計画が壊れています: {what}"
    ))
}

/// What the connection gives every step.
pub(crate) struct Link<'a> {
    pub(crate) route: &'a Route,
    pub(crate) series: Series,
    pub(crate) order: WordOrder,
}

/// A write in progress: the step sent and not yet answered.
pub(crate) struct Run {
    job: Job,
    stage: Stage,
}

enum Job {
    Labels { job: LabelJob, items: usize },
    Devices(Devices),
}

enum Stage {
    /// The read before the write (for labels, the type check).
    Read,
    /// The write, with the words that go back for `Devices::masks`.
    Write(Vec<u16>),
    /// The read after it.
    Confirm,
}

/// The one write of device items.
struct Devices {
    /// The number of items.
    items: usize,
    body: Body,
    /// The words written back with some bits changed. Empty: no reads.
    masks: Vec<Mask>,
    /// The items `masks` serves.
    masked: Vec<u32>,
}

enum Body {
    /// One 1401 of `payload`.
    Bulk { span: Span, payload: WritePayload },
    /// One 1401 of the one word of `masks`.
    BulkBack,
    /// One 1402 in bit units.
    Bits(Vec<(Point, bool)>),
    /// One 1402 in word units: these, and every word of `masks`.
    Words(RandomValues),
}

/// Some bits of one word, or of 16 points of a bit device.
struct Mask {
    point: Point,
    set: u16,
    clear: u16,
}

/// One item, encoded.
struct Piece {
    device: SlmpDevice,
    number: u32,
    what: What,
}

enum What {
    Words(Vec<u16>),
    /// A point of a bit device.
    Point(bool),
    /// A bit of a word device's word.
    Bit(u8, bool),
}

/// What `start` / `next` leave behind, and their answer.
type Next = (Option<Run>, TogetherProgress);

impl Link<'_> {
    /// Decide how `items` are written, and the first step.
    pub(crate) fn start(&self, items: &[WriteItem]) -> Result<Next, FatalError> {
        let labels: Vec<usize> = (0..items.len())
            .filter(|&i| crate::label::is_label(&items[i].spec.address.canonical))
            .collect();
        if labels.is_empty() {
            return self.start_devices(items);
        }
        if labels.len() != items.len() {
            return Ok((None, TogetherProgress::NotOneRequest));
        }
        match label_write::prepare(self.series, items, &labels)? {
            // One entry per label item, in order.
            Prepared::Decided(errors) => {
                let errors = errors.into_iter().map(|(_, e)| e).collect();
                Ok((None, TogetherProgress::Rejected(errors)))
            }
            Prepared::Job(job) if job.is_one_write() => self.send(
                Job::Labels {
                    job,
                    items: items.len(),
                },
                Stage::Read,
            ),
            Prepared::Job(_) => Ok((None, TogetherProgress::NotOneRequest)),
        }
    }

    fn start_devices(&self, items: &[WriteItem]) -> Result<Next, FatalError> {
        let (requests, pieces) = match self.encode(items)? {
            Ok(encoded) => encoded,
            Err(errors) => return Ok((None, TogetherProgress::Rejected(errors))),
        };
        let overlapping = overlapping(&pieces);
        if !overlapping.is_empty() {
            let error = |i| {
                let why = if overlapping.contains(&i) {
                    OVERLAP
                } else {
                    NOT_SENT
                };
                ItemError::Rejected(why.to_owned())
            };
            let errors = (0..pieces.len()).map(error).collect();
            return Ok((None, TogetherProgress::Rejected(errors)));
        }
        let devices = self.devices(&requests, pieces)?;
        // Both reads are the same request, so this is every request's limit.
        let fits = match devices.body {
            Body::Bulk { .. } | Body::BulkBack => true,
            Body::Bits(_) | Body::Words(_) => {
                self.write_frame(&devices, &vec![0; devices.masks.len()])
                    .is_ok()
                    && (devices.masks.is_empty() || self.read_frame(&devices).is_ok())
            }
        };
        if !fits {
            return Ok((None, TogetherProgress::NotOneRequest));
        }
        let stage = if devices.masks.is_empty() {
            Stage::Write(Vec::new())
        } else {
            Stage::Read
        };
        self.send(Job::Devices(devices), stage)
    }

    /// Every item as the ordinary write encodes it, or one error per item when
    /// any cannot be written.
    #[allow(clippy::type_complexity)]
    fn encode(
        &self,
        items: &[WriteItem],
    ) -> Result<Result<(Vec<BatchWriteRequest>, Vec<Piece>), Vec<ItemError>>, FatalError> {
        let mut requests = Vec::with_capacity(items.len());
        let mut pieces = Vec::with_capacity(items.len());
        let mut errors: Vec<Option<ItemError>> = vec![None; items.len()];
        for (item, error) in items.iter().zip(&mut errors) {
            let request = match write_request(item)? {
                Prep::Item(e) => {
                    *error = Some(e);
                    continue;
                }
                Prep::Request(request) => request,
            };
            let mut plan = plan_slmp_write_batch(std::slice::from_ref(&request), self.order);
            if let Some((_, reason)) = plan.immediate_bad.pop() {
                *error = Some(classify_write(reason)?);
                continue;
            }
            pieces.push(match (plan.writes.pop(), plan.bit_writes.pop()) {
                (Some(write), None) => Piece {
                    device: write.device,
                    number: write.start,
                    what: match write.payload {
                        WritePayload::Words(words) => What::Words(words),
                        WritePayload::Bits(bits) if bits.len() == 1 => What::Point(bits[0]),
                        WritePayload::Bits(_) => return Err(broken("1 件が複数のビット")),
                    },
                },
                (None, Some(write)) if write.mapping.len() == 1 => Piece {
                    device: write.device,
                    number: write.number,
                    what: What::Bit(write.mapping[0].bit, write.mapping[0].value),
                },
                _ => return Err(broken("1 件が 1 つの書き込みにならない")),
            });
            requests.push(request);
        }
        if errors.iter().all(Option::is_none) {
            return Ok(Ok((requests, pieces)));
        }
        let not_sent = || ItemError::Rejected(NOT_SENT.to_owned());
        Ok(Err(errors
            .into_iter()
            .map(|e| e.unwrap_or_else(not_sent))
            .collect()))
    }

    /// The one write of `pieces`, none of which overlap.
    fn devices(
        &self,
        requests: &[BatchWriteRequest],
        pieces: Vec<Piece>,
    ) -> Result<Devices, FatalError> {
        let items = pieces.len();
        let mut plan = plan_slmp_write_batch(requests, self.order);
        if !plan.immediate_bad.is_empty() {
            return Err(broken("1 件ずつなら書ける値が、まとめると書けない"));
        }
        let bulk_back = match (plan.writes.len(), plan.bit_writes.len()) {
            (1, 0) => {
                let write = plan.writes.remove(0);
                let count = u16::try_from(write.payload.len())
                    .map_err(|_| broken(format_args!("{} 点", write.payload.len())))?;
                return Ok(Devices {
                    items,
                    body: Body::Bulk {
                        span: Span {
                            device: write.device,
                            start: write.start,
                            count,
                        },
                        payload: write.payload,
                    },
                    masks: Vec::new(),
                    masked: Vec::new(),
                });
            }
            writes => writes == (0, 1),
        };
        if pieces.iter().all(|p| matches!(p.what, What::Point(_))) {
            let bits = pieces.iter().filter_map(|p| match p.what {
                What::Point(on) => Some((
                    Point {
                        device: p.device,
                        number: p.number,
                    },
                    on,
                )),
                _ => None,
            });
            return Ok(Devices {
                items,
                body: Body::Bits(bits.collect()),
                masks: Vec::new(),
                masked: Vec::new(),
            });
        }
        let mut values = RandomValues::default();
        // (set, clear) of every word written back.
        let mut masks: BTreeMap<(SlmpDevice, u32), (u16, u16)> = BTreeMap::new();
        let mut masked = Vec::new();
        for (index, piece) in (0u32..).zip(pieces) {
            let Piece {
                device,
                number,
                what,
            } = piece;
            let (number, bit, on) = match what {
                What::Words(words) => {
                    for (at, pair) in (number..).step_by(2).zip(words.chunks(2)) {
                        let point = Point { device, number: at };
                        match *pair {
                            [first, second] => values.dwords.push((point, [first, second])),
                            [word] => values.words.push((point, word)),
                            _ => return Err(broken("空のワード")),
                        }
                    }
                    continue;
                }
                What::Point(on) => (number - number % 16, number % 16, on),
                What::Bit(bit, on) => (number, u32::from(bit), on),
            };
            let (set, clear) = masks.entry((device, number)).or_default();
            *(if on { set } else { clear }) |= 1 << bit;
            masked.push(index);
        }
        Ok(Devices {
            items,
            body: if bulk_back {
                Body::BulkBack
            } else {
                Body::Words(values)
            },
            masks: masks
                .into_iter()
                .map(|((device, number), (set, clear))| Mask {
                    point: Point { device, number },
                    set,
                    clear,
                })
                .collect(),
            masked,
        })
    }

    /// The read of every word of `masks`: one word each, in order.
    fn read_frame(&self, devices: &Devices) -> Result<Vec<u8>, RequestError> {
        if let (Body::BulkBack, [mask]) = (&devices.body, &devices.masks[..]) {
            return frame::bulk_read(self.route, self.series, &one_word(mask));
        }
        let points = RandomPoints {
            words: devices.masks.iter().map(|m| m.point).collect(),
            dwords: Vec::new(),
        };
        frame::random_read(self.route, self.series, &points)
    }

    /// The write, with `back` for the words of `masks`.
    fn write_frame(&self, devices: &Devices, back: &[u16]) -> Result<Vec<u8>, RequestError> {
        let (route, series) = (self.route, self.series);
        if back.len() != devices.masks.len() {
            return Err(RequestError(format!(
                "書き戻す {} 語に値が {} 語",
                devices.masks.len(),
                back.len()
            )));
        }
        match &devices.body {
            Body::Bulk { span, payload } => match payload {
                WritePayload::Words(words) => frame::bulk_write_words(route, series, span, words),
                WritePayload::Bits(bits) => frame::bulk_write_bits(route, series, span, bits),
            },
            Body::BulkBack => match &devices.masks[..] {
                [mask] => frame::bulk_write_words(route, series, &one_word(mask), back),
                masks => Err(RequestError(format!("書き戻しが {} 語", masks.len()))),
            },
            Body::Bits(bits) => frame::random_write_bits(route, series, bits),
            Body::Words(values) => {
                let mut values = values.clone();
                let masks = devices.masks.iter().map(|m| m.point);
                values.words.extend(masks.zip(back.iter().copied()));
                frame::random_write_words(route, series, &values)
            }
        }
    }

    /// The step of `job` at `stage`, kept in flight.
    fn send(&self, job: Job, stage: Stage) -> Result<Next, FatalError> {
        let planned = match (&job, &stage) {
            (Job::Labels { job, .. }, Stage::Read) => job.step(self.route, LabelStage::Check(0))?,
            (Job::Labels { job, .. }, Stage::Write(_)) => {
                job.step(self.route, LabelStage::Write(0))?
            }
            (Job::Labels { .. }, Stage::Confirm) => return Err(broken("ラベルの確認読み")),
            (Job::Devices(d), Stage::Read | Stage::Confirm) => Planned::new(
                Step::new(
                    self.read_frame(d).map_err(broken)?,
                    frame::response_rule(),
                    frame::max_response_len(d.masks.len() * 2),
                ),
                d.masked.clone(),
            ),
            (Job::Devices(d), Stage::Write(back)) => Planned::new(
                Step::new(
                    self.write_frame(d, back).map_err(broken)?,
                    frame::response_rule(),
                    frame::max_response_len(0),
                ),
                (0u32..).take(d.items).collect(),
            ),
        };
        let progress = match stage {
            Stage::Write(_) => TogetherProgress::Write(planned),
            Stage::Read | Stage::Confirm => TogetherProgress::Read(planned),
        };
        Ok((Some(Run { job, stage }), progress))
    }

    /// Take `response` to the step in flight: the next step, or the end.
    pub(crate) fn next(&self, run: Run, response: &[u8]) -> Result<Next, FatalError> {
        let devices = match run.job {
            Job::Labels { job, items } => return self.next_label(job, items, run.stage, response),
            Job::Devices(devices) => devices,
        };
        let answer = match run.stage {
            Stage::Write(_) => frame::write_ack(self.route, response)?,
            Stage::Read | Stage::Confirm => frame::check_response(self.route, response)?,
        };
        let data = match (answer, &run.stage) {
            (Answer::Refused(code), Stage::Read) => {
                let errors = vec![refusal(code)?; devices.items];
                return Ok((None, TogetherProgress::Rejected(errors)));
            }
            (Answer::Refused(code), _) => {
                return Ok((None, TogetherProgress::Uncertain(refusal(code)?)));
            }
            (Answer::Data(data), _) => data,
        };
        let words = || {
            let count = u16::try_from(devices.masks.len()).map_err(|_| broken("語が多すぎる"))?;
            frame::words(data, count)
        };
        match run.stage {
            Stage::Read => {
                let back = devices
                    .masks
                    .iter()
                    .zip(words()?)
                    .map(|(m, current)| write_back_word(current, m.set, m.clear))
                    .collect();
                self.send(Job::Devices(devices), Stage::Write(back))
            }
            Stage::Write(_) if devices.masks.is_empty() => Ok((None, TogetherProgress::Written)),
            Stage::Write(_) => self.send(Job::Devices(devices), Stage::Confirm),
            Stage::Confirm => {
                for (mask, word) in devices.masks.iter().zip(words()?) {
                    let wrong = (word ^ mask.set) & (mask.set | mask.clear);
                    if wrong != 0 {
                        let Point { device, number } = mask.point;
                        let error = bit_mismatch(device, number, wrong.trailing_zeros() as u8)?;
                        return Ok((None, TogetherProgress::Uncertain(error)));
                    }
                }
                Ok((None, TogetherProgress::Written))
            }
        }
    }

    fn next_label(
        &self,
        mut job: LabelJob,
        items: usize,
        stage: Stage,
        response: &[u8],
    ) -> Result<Next, FatalError> {
        let written = matches!(stage, Stage::Write(_));
        let sent = if written {
            LabelStage::Write(0)
        } else {
            LabelStage::Check(0)
        };
        let mut results = vec![None; items];
        match job.answer(self.route, sent, response, &mut results)? {
            Some(LabelStage::Write(0)) if !written => {
                return self.send(Job::Labels { job, items }, Stage::Write(Vec::new()));
            }
            Some(next) => return Err(broken(format_args!("ラベルの {sent:?} の次が {next:?}"))),
            None => {}
        }
        let mut errors: Vec<ItemError> = results
            .into_iter()
            .filter_map(|r: Option<Result<(), ItemError>>| r.and_then(Result::err))
            .collect();
        Ok((
            None,
            if !written {
                TogetherProgress::Rejected(errors)
            } else if errors.is_empty() {
                TogetherProgress::Written
            } else {
                TogetherProgress::Uncertain(errors.remove(0))
            },
        ))
    }
}

fn one_word(mask: &Mask) -> Span {
    Span {
        device: mask.point.device,
        start: mask.point.number,
        count: 1,
    }
}

/// The pieces that write a word or a bit another one writes as well.
fn overlapping(pieces: &[Piece]) -> BTreeSet<usize> {
    // Per device number: the pieces there, each with the bits it takes.
    let mut taken: BTreeMap<(SlmpDevice, u32), Vec<(usize, u16)>> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for (i, piece) in pieces.iter().enumerate() {
        let (count, bits) = match &piece.what {
            What::Words(words) => (words.len(), u16::MAX),
            What::Point(_) => (1, 1),
            What::Bit(bit, _) => (1, 1 << bit),
        };
        for number in (piece.number..).take(count) {
            let here = taken.entry((piece.device, number)).or_default();
            for &(other, others) in here.iter() {
                if others & bits != 0 {
                    out.extend([other, i]);
                }
            }
            here.push((i, bits));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use banto_driver_api::{
        DataType, DriverBase, FrameConnection, FrameDriver, Settings, StringEncoding, TagKind,
        TagSpec, Value, WriteProgress,
    };
    use banto_plc::slmp::simulator::Simulator;
    use banto_plc::SlmpDevice::*;

    use super::*;
    use crate::SlmpDriver;

    fn conn(cpu: &str, order: &str) -> Box<dyn FrameConnection> {
        let settings = [
            ("host", "h"),
            ("port", "1"),
            ("cpu_type", cpu),
            ("word_order", order),
        ];
        SlmpDriver
            .create_connection(&Settings::from_pairs(settings).unwrap())
            .unwrap()
    }

    fn item(text: &str, kind: TagKind, value: Value) -> WriteItem {
        let address = SlmpDriver.parse_address(text, &kind).unwrap();
        WriteItem::new(TagSpec::new(address, kind), value)
    }

    fn num(text: &str, data_type: DataType, value: f64) -> WriteItem {
        item(text, TagKind::numeric(data_type), Value::F64(value))
    }

    fn word(text: &str) -> WriteItem {
        num(text, DataType::U16, 7.0)
    }

    fn bit(text: &str, on: bool) -> WriteItem {
        item(text, TagKind::numeric(DataType::Bit), Value::Bit(on))
    }

    fn string(text: &str, words: u16, value: &str) -> WriteItem {
        let kind = TagKind::string(words, StringEncoding::ShiftJis);
        item(text, kind, Value::Str(value.into()))
    }

    /// `count` items that never touch each other.
    fn far(count: u32, one: impl Fn(u32) -> WriteItem) -> Vec<WriteItem> {
        (0..count).map(|i| one(i * 100)).collect()
    }

    /// The end of one write against `sim`, and every request sent, the write
    /// ones marked.
    fn run(
        c: &mut dyn FrameConnection,
        sim: &Simulator,
        items: &[WriteItem],
    ) -> (TogetherProgress, Vec<(bool, Vec<u8>)>) {
        let mut sent = Vec::new();
        let mut answer: Option<Vec<u8>> = None;
        loop {
            let progress = c.write_together_next(items, answer.as_deref()).unwrap();
            let (write, planned) = match progress {
                TogetherProgress::Read(p) => (false, p),
                TogetherProgress::Write(p) => (true, p),
                end => return (end, sent),
            };
            answer = Some(sim.respond(&planned.step.send));
            sent.push((write, planned.step.send));
        }
    }

    /// Command and subcommand of each request.
    fn commands(sent: &[(bool, Vec<u8>)]) -> Vec<(u16, u16)> {
        let le = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        sent.iter().map(|(_, b)| (le(b, 15), le(b, 17))).collect()
    }

    fn rejected(progress: &TogetherProgress) -> &[ItemError] {
        match progress {
            TogetherProgress::Rejected(errors) => errors,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_set_goes_out_as_one_write_of_the_right_kind() {
        let sim = Simulator::start().await;
        for (cpu, w, b) in [("Q", 0, 1), ("R", 2, 3)] {
            let back = |read, write| vec![(read, w), (write, w), (read, w)];
            for (items, expected) in [
                // What one 1401 does stays that 1401.
                (vec![word("D0")], vec![(0x1401, w)]),
                (
                    vec![word("D1"), num("D2", DataType::F32, 1.5), word("D0")],
                    vec![(0x1401, w)],
                ),
                (vec![bit("M11", true), bit("M10", false)], vec![(0x1401, b)]),
                (vec![bit("D5.3", true)], back(0x0401, 0x1401)),
                (
                    vec![bit("D5.3", true), bit("D5.F", false)],
                    back(0x0401, 0x1401),
                ),
                // Bit devices only: no read.
                (
                    vec![bit("M0", true), bit("M8191", true), bit("Y2F", false)],
                    vec![(0x1402, b)],
                ),
                (vec![word("D0"), word("D100")], vec![(0x1402, w)]),
                (vec![word("D0"), word("W0")], vec![(0x1402, w)]),
                (vec![word("D0"), bit("D1.0", true)], back(0x0403, 0x1402)),
                (
                    vec![bit("D0.0", true), bit("D1.0", true)],
                    back(0x0403, 0x1402),
                ),
                (vec![word("D0"), bit("M0", true)], back(0x0403, 0x1402)),
                (
                    vec![bit("D0.0", true), bit("M0", true)],
                    back(0x0403, 0x1402),
                ),
            ] {
                let mut c = conn(cpu, "low_high");
                let (end, sent) = run(&mut *c, &sim, &items);
                assert_eq!(end, TogetherProgress::Written, "{items:?}");
                assert_eq!(commands(&sent), expected, "{items:?}");
                assert_eq!(sent.iter().filter(|(write, _)| *write).count(), 1);
            }
        }
        sim.stop();
    }

    /// One point per word and per 16 points, from a multiple of 16; the covers
    /// of the reads are the bits, those of the write everything.
    #[test]
    fn bits_of_one_word_are_one_point() {
        let mut c = conn("Q", "low_high");
        let items = [
            bit("M8191", true),
            word("D10"),
            bit("D20.1", true),
            bit("M8176", false),
            bit("D20.F", true),
        ];
        let TogetherProgress::Read(read) = c.write_together_next(&items, None).unwrap() else {
            panic!("a read first");
        };
        assert_eq!(read.covers, [0, 2, 3, 4]);
        let points = frame::parse_random_read(&read.step.send, Series::Q).unwrap();
        let list: Vec<_> = points.words.iter().map(|p| (p.device, p.number)).collect();
        assert_eq!(list, [(M, 8176), (D, 20)]);
        assert!(points.dwords.is_empty());
        // Started afresh, whatever was in progress.
        let again = c.write_together_next(&items, None).unwrap();
        assert_eq!(again, TogetherProgress::Read(read));
        // The ordinary write knows nothing of it.
        assert!(matches!(
            c.write_next(&items, Some(&[])),
            Err(FatalError::Protocol(_))
        ));
    }

    #[test]
    fn what_does_not_fit_is_refused_before_anything_is_sent() {
        let d = |i: u32| word(&format!("D{i}"));
        let dw = |i: u32| num(&format!("D{i}"), DataType::U32, 1.0);
        let m = |i: u32| bit(&format!("M{i}"), true);
        let db = |i: u32| bit(&format!("D{i}.0"), true);
        let with = |mut items: Vec<WriteItem>, extra: WriteItem| {
            items.push(extra);
            items
        };
        // (items, fits on Q, fits on R)
        for (items, q, r) in [
            (vec![], false, false),
            (far(80, d), true, true),
            (far(81, d), true, false),
            (far(160, d), true, false),
            (far(161, d), false, false),
            (far(68, dw), true, true),
            (far(69, dw), true, false),
            (far(137, dw), true, false),
            (far(138, dw), false, false),
            (far(94, m), true, true),
            (far(95, m), true, false),
            (far(188, m), true, false),
            (far(189, m), false, false),
            // A word turns every bit device into a 12-byte word point.
            (with(far(79, m), word("W0")), true, true),
            (with(far(80, m), word("W0")), true, false),
            (far(80, db), true, true),
            (far(81, db), true, false),
            // ZR counts twice in the 0403 of Q: 96, below the 160 of 1402.
            (far(96, |i| bit(&format!("ZR{i}.0"), true)), true, false),
            (far(97, |i| bit(&format!("ZR{i}.0"), true)), false, false),
            (vec![string("D0", 960, "x")], true, true),
            (vec![string("D0", 134, "x"), word("W0")], true, true),
            (vec![string("D0", 136, "x"), word("W0")], true, false),
            (
                vec![word("D0"), num("@Label", DataType::U16, 1.0)],
                false,
                false,
            ),
        ] {
            for (cpu, fits) in [("Q", q), ("R", r)] {
                let mut c = conn(cpu, "low_high");
                let first = c.write_together_next(&items, None).unwrap();
                let label = format!("{cpu} {} {:?}", items.len(), items.first());
                if fits {
                    assert!(
                        matches!(
                            first,
                            TogetherProgress::Read(_) | TogetherProgress::Write(_)
                        ),
                        "{label}: {first:?}"
                    );
                } else {
                    assert_eq!(first, TogetherProgress::NotOneRequest, "{label}");
                }
            }
        }
    }

    #[test]
    fn an_overlap_or_an_unwritable_item_refuses_everything() {
        let first = |items: &[WriteItem]| {
            conn("R", "low_high")
                .write_together_next(items, None)
                .unwrap()
        };
        let u32_at = |text: &str| num(text, DataType::U32, 1.0);
        for (a, b) in [
            (word("D100"), word("D100")),
            (word("D100"), bit("D100.3", true)),
            (u32_at("D100"), word("D101")),
            (u32_at("D100"), u32_at("D101")),
            (string("D98", 3, "abc"), bit("D100.F", false)),
            (bit("D100.A", true), bit("D100.A", true)),
            (bit("D100.A", true), bit("d0100.a", false)),
            (bit("M5", true), bit("M5", true)),
            (bit("X1F", true), bit("x01f", true)),
        ] {
            let end = first(&[word("W0"), a.clone(), b.clone()]);
            let texts: Vec<String> = rejected(&end)
                .iter()
                .map(|e| match e {
                    ItemError::Rejected(text) => text.clone(),
                    other => panic!("{other:?}"),
                })
                .collect();
            assert_eq!(texts, [NOT_SENT, OVERLAP, OVERLAP], "{a:?} {b:?}");
        }
        // Side by side is no overlap.
        for items in [
            [bit("D100.3", true), bit("D100.4", true)],
            [u32_at("D100"), word("D102")],
            [bit("M5", true), bit("M6", true)],
        ] {
            let next = first(&items);
            assert!(!matches!(next, TogetherProgress::Rejected(_)), "{items:?}");
        }

        // Out of range, a text too long, the wrong value for the kind.
        for bad in [
            num("D100", DataType::U16, 70000.0),
            string("D100", 1, "abc"),
            item("D100.3", TagKind::numeric(DataType::Bit), Value::F64(1.0)),
        ] {
            let end = first(&[word("D0"), bad.clone(), bit("M0", true)]);
            assert!(
                matches!(
                    rejected(&end),
                    [
                        ItemError::Rejected(a),
                        ItemError::Unsupported(_),
                        ItemError::Rejected(b)
                    ] if a == NOT_SENT && b == NOT_SENT
                ),
                "{bad:?}: {end:?}"
            );
        }
    }

    /// Everything at once leaves the device as the ordinary write of each item
    /// alone does, and every bit nobody asked for as it was.
    #[tokio::test]
    async fn one_write_leaves_what_the_ordinary_writes_leave() {
        let items = [
            num("D100", DataType::I16, -2.0),
            num("D110", DataType::U16, 65535.0),
            num("D120", DataType::I32, -100_000.0),
            num("D130", DataType::U32, 4_000_000_000.0),
            num("D140", DataType::F32, 42.5),
            string("D150", 4, "あいう"),
            string("D160", 5, "ABCDEFG"),
            string("D170", 1, "Z"),
            bit("D180.0", true),
            bit("D180.7", false),
            bit("D180.F", true),
            bit("W1F.3", false),
            bit("M100", true),
            bit("M103", false),
            bit("M111", true),
            bit("X20", true),
        ];
        let bits_only = [bit("M100", true), bit("M103", false), bit("X20", true)];
        for (cpu, order) in [
            ("Q", "low_high"),
            ("Q", "high_low"),
            ("R", "low_high"),
            ("R", "high_low"),
        ] {
            for items in [&items[..], &bits_only[..]] {
                let mut memory = Vec::new();
                for together in [true, false] {
                    let sim = Simulator::start().await;
                    for i in 0..100 {
                        sim.set_word(D, 95 + i, (0x9234 ^ (i * 0x1357)) as u16);
                        sim.set_word(W, i, (0x5A3C ^ (i * 0x0F11)) as u16);
                        sim.set_bit(M, 90 + i, i % 3 != 0);
                        sim.set_bit(X, i, i % 5 != 0);
                    }
                    let mut c = conn(cpu, order);
                    if together {
                        let (end, sent) = run(&mut *c, &sim, items);
                        assert_eq!(end, TogetherProgress::Written);
                        assert!(commands(&sent).iter().any(|&(c, _)| c == 0x1402));
                        assert_eq!(sim.write_command_count(), 1);
                    } else {
                        for one in items {
                            let one = std::slice::from_ref(one);
                            let mut answer: Option<Vec<u8>> = None;
                            while let WriteProgress::Send(p) =
                                c.write_next(one, answer.as_deref()).unwrap()
                            {
                                answer = Some(sim.respond(&p.step.send));
                            }
                        }
                    }
                    memory.push((
                        (0..120)
                            .map(|i| sim.get_word(D, 90 + i))
                            .collect::<Vec<_>>(),
                        (0..100).map(|i| sim.get_word(W, i)).collect::<Vec<_>>(),
                        (0..200).map(|i| sim.get_bit(M, i)).collect::<Vec<_>>(),
                        (0..200).map(|i| sim.get_bit(X, i)).collect::<Vec<_>>(),
                    ));
                    sim.stop();
                }
                assert!(memory[0] == memory[1], "{cpu} {order}");
            }
        }
    }

    /// The end code of each step, a half applied write, and a read-back that
    /// disagrees: on an asked bit, and on one nobody asked for.
    #[tokio::test]
    async fn refusals_and_mismatches_by_step() {
        let bulk = [bit("D5.3", true), bit("D5.4", false)];
        let mixed = [word("D0"), bit("D5.3", true), bit("M20", true)];
        let device = |e: &ItemError| matches!(e, ItemError::Device(d) if d.code == 0xC051);
        for items in [&bulk[..], &mixed[..]] {
            let sim = Simulator::start().await;
            let mut c = conn("R", "low_high");
            // The first read: nothing is written.
            sim.inject_end_code(D, 5, 0xC051);
            let (end, _) = run(&mut *c, &sim, items);
            assert_eq!(rejected(&end).len(), items.len());
            assert!(rejected(&end).iter().all(device));
            assert_eq!(sim.write_command_count(), 0);
            sim.clear_end_code(D, 5);

            // The write, then the confirming read.
            for refused_at in [1, 2] {
                let mut answer: Option<Vec<u8>> = None;
                let mut end = None;
                for step in 0..=refused_at + 1 {
                    match c.write_together_next(items, answer.as_deref()).unwrap() {
                        TogetherProgress::Read(p) | TogetherProgress::Write(p) => {
                            if step == refused_at {
                                sim.inject_end_code(D, 5, 0xC051);
                            }
                            answer = Some(sim.respond(&p.step.send));
                            sim.clear_end_code(D, 5);
                        }
                        other => end = Some(other),
                    }
                }
                assert!(
                    matches!(&end, Some(TogetherProgress::Uncertain(e)) if device(e)),
                    "{refused_at}: {end:?}"
                );
            }

            for (mask, agrees) in [(1 << 3, false), (1 << 9, true)] {
                sim.corrupt_after_next_write(D, 5, mask);
                let (end, sent) = run(&mut *c, &sim, items);
                assert_eq!(sent.len(), 3);
                match end {
                    TogetherProgress::Written => assert!(agrees),
                    TogetherProgress::Uncertain(ItemError::VerificationFailed(text)) => {
                        assert!(!agrees && text.contains("D5") && text.contains("ビット=3"));
                    }
                    other => panic!("{other:?}"),
                }
            }
            sim.stop();
        }

        let sim = Simulator::start().await;
        let mut c = conn("R", "low_high");
        sim.fail_next_random_write_after(1, 0xC051);
        let (end, sent) = run(&mut *c, &sim, &mixed);
        assert!(matches!(&end, TogetherProgress::Uncertain(e) if device(e)));
        assert_eq!(sent.len(), 2, "no confirming read after a refusal");
        assert_eq!((sim.get_word(D, 0), sim.get_word(D, 5)), (7, 0));
        sim.corrupt_after_next_write(M, 16, 1 << 4);
        let (end, _) = run(&mut *c, &sim, &mixed);
        assert!(
            matches!(&end, TogetherProgress::Uncertain(ItemError::VerificationFailed(text))
                if text.contains("M16") && text.contains("ビット=4")),
            "{end:?}"
        );
        sim.stop();
    }

    /// Labels: one 041C, one 141B, against the simulator that has labels.
    #[tokio::test]
    async fn labels_are_one_check_and_one_write() {
        use banto_plc_write::slmp::simulator::Simulator as LabelSim;
        let sim = LabelSim::start().await;
        sim.set_label("Mode", 0x02, &[0, 0]);
        sim.set_label("Run", 0x01, &[0, 0]);
        let settings = banto_driver_api::Settings::from_pairs([
            ("host", sim.addr.ip().to_string()),
            ("port", sim.addr.port().to_string()),
        ])
        .unwrap();
        let mut session = banto_driver_engine::FrameSession::connect(
            &SlmpDriver,
            &settings,
            &banto_driver_engine::transport::TransportSpec::Tcp {
                host: sim.addr.ip().to_string(),
                port: sim.addr.port(),
            },
            &banto_driver_api::ConnectContext::new(
                "labels",
                std::time::Duration::from_secs(2),
                std::time::Duration::from_secs(5),
            ),
            None,
        )
        .await
        .unwrap();
        use banto_driver_api::{Session, TogetherWrite};
        let run_label = bit("@Run", true);
        for (items, calls, writes) in [
            (vec![word("@Mode"), run_label.clone()], 1, 1),
            // The type does not match: checked, not written.
            (
                vec![num("@Mode", DataType::F32, 1.0), run_label.clone()],
                0,
                1,
            ),
            // A value no label takes: not even checked.
            (
                vec![num("@Mode", DataType::U16, -1.0), run_label.clone()],
                0,
                1,
            ),
        ] {
            let mut asked = 0;
            let mut may_write = || {
                asked += 1;
                true
            };
            let outcome = session
                .write_batch_together(&items, &mut may_write)
                .await
                .unwrap();
            match outcome {
                Some(TogetherWrite::Written) => assert_eq!(calls, 1),
                Some(TogetherWrite::Rejected(errors)) => {
                    assert!(calls == 0 && errors.len() == 2, "{errors:?}")
                }
                other => panic!("{other:?}"),
            }
            assert_eq!((asked, sim.label_write_count()), (calls, writes));
        }
        assert_eq!(sim.label_read_count(), 2);
        assert_eq!(sim.get_label("Mode").unwrap().1, [7, 0]);

        // More than one 141B, and a series without labels.
        let many: Vec<_> = (0..200)
            .map(|i| word(&format!("@A_rather_long_label_name_{i}")))
            .collect();
        let first = |cpu: &str, items: &[WriteItem]| {
            conn(cpu, "low_high")
                .write_together_next(items, None)
                .unwrap()
        };
        assert_eq!(first("R", &many), TogetherProgress::NotOneRequest);
        let on_q = first("Q", &[run_label]);
        assert!(matches!(rejected(&on_q), [ItemError::Unsupported(_)]));
        session.disconnect().await;
        sim.stop();
    }
}
