//! Writing labels with 141B Label Write Random (#1501 段 ③-a,
//! docs/hub/driver/native-slmp-label-design.md §10).
//!
//! `begin_write` (`frame_conn.rs`) hands the label items (address `@name`)
//! here and puts the job this returns after every device job, so a mixed
//! write sends its devices first (§10.2 5). Nothing is written to a label
//! unless every check below passed:
//!
//! 1. [`prepare`]: on a series Q connection every label item is that item's
//!    `Unsupported` (the read path's text) and nothing is sent. Otherwise
//!    each item's bytes are assembled (§10.4: the kind's size,
//!    little-endian, `word_order` does not apply; a bit is `01 00` /
//!    `00 00`; a string is the tag's words × 2 bytes with its NUL
//!    terminator and zero padding; f64 is 8 bytes). The numbers and strings
//!    go through the same `plan_slmp_write_batch` range checks and string
//!    encoding as a device write (on a placeholder `D0` / `M0`, whose number
//!    is never sent), so a value a device refuses a label refuses with the
//!    same words. Items pointing at the same label (the same
//!    `label::compare_key`, §10.2a) with the same kind and bytes are sent
//!    once and share one result; different values are a conflict. **Any
//!    assembly error or conflict fails every label item and sends nothing**,
//!    not even the type check (§10.2 1).
//! 2. The type check: every label is read with 041C (split like the read
//!    path when it passes the limits) and its type ID and data length are
//!    compared with the tag's kind (`label_read::check_answer`, the read's
//!    own texts). A non-zero end code fails every label item with that
//!    code; a mismatch in any of the 041Cs fails every label item (the
//!    mismatched ones with the type text, the others as collateral). **No
//!    141B is sent until every 041C has passed** (§10.2 2, 3, §10.3).
//! 3. The write: one 141B for all the labels, split only past the limits of
//!    §10.3. 141B is all-or-nothing per frame. If the Nth 141B of a split is
//!    refused, the earlier frames' items succeeded, the Nth frame's items
//!    fail with its end code and the later frames are not sent (§10.3).
//!
//! No read-back after the write (U10).

use banto_driver_api::{
    DataType, DeviceError, FatalError, ItemError, Planned, Step, StringEncoding, TagKind, Value,
    WordOrder, WriteItem,
};
use banto_plc::Address;
use banto_plc_write::{
    plan_slmp_write_batch, BatchWriteRequest, StringWriteRequest, TagValue, WritePayload,
    WriteRequest,
};

use crate::classify_write;
use crate::frame::{self, Answer, Route, Series};
use crate::label_read::{
    self, Expect, ANSWER_HEAD, LONGEST_LABEL_DATA, MAX_LABELS_PER_STEP, MAX_REQUEST_DATA,
    MAX_RESPONSE_DATA, REQUEST_FIXED, RESPONSE_FIXED,
};

/// The other label items of a write that had an item refused while its
/// bytes were assembled, or a conflict (§10.2 1).
pub(crate) const NOT_WRITTEN_OTHER_UNWRITABLE: &str =
    "同じ書込みの別のラベルが書けないので書きませんでした";
/// The other label items of a write in which a label's type did not match
/// (§10.2 3).
pub(crate) const NOT_WRITTEN_OTHER_MISMATCH: &str =
    "同じ書込みの別のラベルの型が合わないので書きませんでした";
/// The items of the 141Bs after a refused one (§10.3).
pub(crate) const NOT_SENT_AFTER_REFUSAL: &str = "前の電文が断られたので送りませんでした";
/// Items that put different values on the same label (§10.2a).
pub(crate) const CONFLICTING_VALUES: &str =
    "同じラベル（比較キー）に別の値を同時に書こうとしました";

/// The step of a label job in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LabelStage {
    /// The Nth type check (041C).
    Check(usize),
    /// The Nth write (141B).
    Write(usize),
}

/// One label written once, and the items it serves.
#[derive(Debug)]
struct Entry {
    /// As sent: the first item's spelling without `@` (design §2.3: the
    /// spelling is never rewritten).
    name: String,
    kind: TagKind,
    data: Vec<u8>,
    items: Vec<u32>,
}

/// The label part of one write: the 041C checks, then the 141B writes.
#[derive(Debug)]
pub(crate) struct LabelJob {
    entries: Vec<Entry>,
    /// The entries of each 041C.
    checks: Vec<Vec<usize>>,
    /// The entries of each 141B.
    writes: Vec<Vec<usize>>,
    /// The items whose type did not match, from the checks answered so far.
    mismatched: Vec<(u32, ItemError)>,
}

/// What [`prepare`] made of the label items.
pub(crate) enum Prepared {
    /// Nothing is sent: every label item's result.
    Decided(Vec<(u32, ItemError)>),
    /// Check, then write.
    Job(LabelJob),
}

fn broken(what: impl std::fmt::Display) -> FatalError {
    FatalError::Protocol(format!("SLMP のラベルの書込みの計画が壊れています: {what}"))
}

/// Prepare the label items `indices` of `items` (in batch order).
pub(crate) fn prepare(
    series: Series,
    items: &[WriteItem],
    indices: &[usize],
) -> Result<Prepared, FatalError> {
    let index_of = |i: usize| u32::try_from(i).map_err(|_| broken("items が多すぎる"));
    if series == Series::Q {
        return indices
            .iter()
            .map(|&i| {
                let reason =
                    label_read::unplanned_reason(series, &items[i].spec).unwrap_or_else(|| {
                        "ラベルは iQ-R（CPU種別 R）の接続だけで読み書きできます".to_owned()
                    });
                Ok((index_of(i)?, ItemError::Unsupported(reason)))
            })
            .collect::<Result<_, _>>()
            .map(Prepared::Decided);
    }
    // Assemble every item's bytes; any refusal stops the whole label part.
    let mut assembled: Vec<(u32, &WriteItem, Vec<u8>)> = Vec::with_capacity(indices.len());
    let mut refused: Vec<(u32, ItemError)> = Vec::new();
    for &i in indices {
        let index = index_of(i)?;
        match assemble(&items[i])? {
            Ok(data) => assembled.push((index, &items[i], data)),
            Err(e) => refused.push((index, e)),
        }
    }
    if !refused.is_empty() {
        return Ok(Prepared::Decided(fail_the_rest(
            indices,
            refused,
            NOT_WRITTEN_OTHER_UNWRITABLE,
        )?));
    }
    // Group by the compare key (§10.2a).
    let mut entries: Vec<Entry> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    for (index, item, data) in assembled {
        let canonical = item.spec.address.canonical.trim();
        let key = crate::label::compare_key(canonical);
        match keys.iter().position(|k| *k == key) {
            Some(at) => {
                let entry = &mut entries[at];
                if (entry.kind != item.spec.kind || entry.data != data) && !conflicts.contains(&key)
                {
                    conflicts.push(key);
                }
                entry.items.push(index);
            }
            None => {
                keys.push(key);
                entries.push(Entry {
                    name: label_read::name_of(&item.spec).to_owned(),
                    kind: item.spec.kind.clone(),
                    data,
                    items: vec![index],
                });
            }
        }
    }
    if !conflicts.is_empty() {
        let refused = keys
            .iter()
            .zip(&entries)
            .filter(|(key, _)| conflicts.contains(key))
            .flat_map(|(_, entry)| entry.items.iter())
            .map(|&item| (item, ItemError::Rejected(CONFLICTING_VALUES.to_owned())))
            .collect();
        return Ok(Prepared::Decided(fail_the_rest(
            indices,
            refused,
            NOT_WRITTEN_OTHER_UNWRITABLE,
        )?));
    }
    let expect = |e: &Entry| label_read::expect(&e.kind).map_or(0, |x| x.len);
    // The checks: packed like the read path (§4.2).
    let checks = pack(
        entries
            .iter()
            .map(|e| (label_read::name_len(&e.name), ANSWER_HEAD + expect(e))),
        RESPONSE_FIXED,
        MAX_RESPONSE_DATA,
    );
    // The writes: request data only (the answer carries no data). The
    // 1920-byte limit is 041C's documented one carried over; the 141B limit
    // itself has not been measured (§10.3).
    let writes = pack(
        entries
            .iter()
            .map(|e| (label_read::name_len(&e.name) + 2 + e.data.len(), 0)),
        0,
        usize::MAX,
    );
    Ok(Prepared::Job(LabelJob {
        entries,
        checks,
        writes,
        mismatched: Vec::new(),
    }))
}

/// `refused` and every other item of `indices` with `other`.
fn fail_the_rest(
    indices: &[usize],
    refused: Vec<(u32, ItemError)>,
    other: &str,
) -> Result<Vec<(u32, ItemError)>, FatalError> {
    indices
        .iter()
        .map(|&i| {
            let index = u32::try_from(i).map_err(|_| broken("items が多すぎる"))?;
            Ok(refused
                .iter()
                .find(|(item, _)| *item == index)
                .cloned()
                .unwrap_or_else(|| (index, ItemError::Rejected(other.to_owned()))))
        })
        .collect()
}

/// Pack entries of `(request bytes, response bytes)` into steps in order,
/// cutting before any limit (the same three limits as `label_read::plan`;
/// one entry alone always makes a step, `prepare` has checked that its
/// request fits).
fn pack(
    sizes: impl Iterator<Item = (usize, usize)>,
    response_fixed: usize,
    response_limit: usize,
) -> Vec<Vec<usize>> {
    let mut steps: Vec<Vec<usize>> = Vec::new();
    let (mut request, mut response) = (0, 0);
    for (i, (req, resp)) in sizes.enumerate() {
        let fits = steps.last().is_some_and(|step| {
            step.len() < MAX_LABELS_PER_STEP
                && request + req <= MAX_REQUEST_DATA
                && response + resp <= response_limit
        });
        if !fits {
            steps.push(Vec::new());
            request = REQUEST_FIXED;
            response = response_fixed;
        }
        request += req;
        response += resp;
        if let Some(step) = steps.last_mut() {
            step.push(i);
        }
    }
    steps
}

/// The bytes of one label item (§10.4), or why that item is refused.
/// `Err` is this module's own bug.
fn assemble(item: &WriteItem) -> Result<Result<Vec<u8>, ItemError>, FatalError> {
    let spec = &item.spec;
    let Some(Expect { len, .. }) = label_read::expect(&spec.kind) else {
        return Ok(Err(ItemError::Unsupported(format!(
            "ラベルは型 {} では読み書きできません（bit・u16・i16・u32・i32・f32・f64・string）",
            label_read::kind_name(&spec.kind)
        ))));
    };
    let name = label_read::name_of(spec);
    if REQUEST_FIXED + label_read::name_len(name) + 2 + len > MAX_REQUEST_DATA {
        return Ok(Err(ItemError::Unsupported(format!(
            "ラベル名と値が長すぎます（要求の上限 {MAX_REQUEST_DATA} バイトに入りません）"
        ))));
    }
    // A placeholder device, never sent: only the encoding is used.
    let placeholder = |text: &str| {
        Address::parse_slmp(text).map_err(|e| broken(format_args!("{text} を組めない: {e}")))
    };
    let numeric = |data_type: DataType, value: TagValue| {
        let at = if data_type == DataType::Bit {
            "M0"
        } else {
            "D0"
        };
        Ok::<_, FatalError>(BatchWriteRequest::Numeric(WriteRequest {
            address: placeholder(at)?,
            data_type,
            value,
        }))
    };
    let request = match (&spec.kind, &item.value) {
        (TagKind::Numeric(data_type), Value::Bit(b)) => numeric(*data_type, TagValue::Bit(*b))?,
        (TagKind::Numeric(data_type), Value::F64(x)) => numeric(*data_type, TagValue::F64(*x))?,
        (TagKind::Str { words, encoding }, Value::Str(s)) => {
            if s.contains('\0') {
                return Ok(Err(ItemError::Unsupported(
                    "ラベルの文字列に NUL（\\0）は書けません".to_owned(),
                )));
            }
            BatchWriteRequest::String(StringWriteRequest {
                address: placeholder("D0")?,
                words: *words,
                value: s.clone(),
                encoding: *encoding,
            })
        }
        (kind, value) => {
            return Ok(Err(ItemError::Unsupported(format!(
                "{kind:?} に {value:?} は書けない"
            ))))
        }
    };
    let outcome = plan_slmp_write_batch(std::slice::from_ref(&request), WordOrder::LowHigh);
    if let Some((_, reason)) = outcome.immediate_bad.into_iter().next() {
        return Ok(Err(classify_write(reason)?));
    }
    // Low word first, each word low byte first: the label's own
    // little-endian bytes, whatever the connection's `word_order`.
    let data: Vec<u8> = match outcome.writes.first().map(|w| &w.payload) {
        Some(WritePayload::Words(words)) => words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        Some(WritePayload::Bits(bits)) if bits.len() == 1 => vec![u8::from(bits[0]), 0x00],
        other => return Err(broken(format_args!("組み立ての結果が {other:?}"))),
    };
    if data.len() != len {
        return Err(broken(format_args!(
            "{} バイトに組んだ（型は {len} バイト）",
            data.len()
        )));
    }
    if let TagKind::Str { words, encoding } = &spec.kind {
        // The content is limited to `words × 2 − 2` bytes. 041C returns a
        // STRING(n) as (n+1) bytes rounded up to words, so a tag of w words
        // matches both STRING(2w−2) and STRING(2w−1): n cannot be read back,
        // and only a content that fits the smaller one is safe for both.
        // The value holds no NUL, and neither encoding makes a 0x00 byte of
        // any other character, so the text ends at the first 0x00.
        let text = data.iter().position(|&b| b == 0).unwrap_or(data.len());
        let limit = len.saturating_sub(2);
        if text > limit {
            let label = match encoding {
                StringEncoding::Utf8 => "UTF-8",
                StringEncoding::ShiftJis => "Shift-JIS",
            };
            return Ok(Err(ItemError::Unsupported(format!(
                "ラベルの文字列は {words} 語のタグで {limit} バイトまでです（{label} で {text} バイト。PLC の STRING の宣言の長さを確かめられないため、語数×2−2 バイトまでに抑えます）"
            ))));
        }
    }
    Ok(Ok(data))
}

impl LabelJob {
    pub(crate) fn first_stage(&self) -> Option<LabelStage> {
        (!self.checks.is_empty()).then_some(LabelStage::Check(0))
    }

    /// One 041C and one 141B are enough (#1668).
    pub(crate) fn is_one_write(&self) -> bool {
        self.checks.len() == 1 && self.writes.len() == 1
    }

    /// Every item the job serves.
    pub(crate) fn items(&self) -> impl Iterator<Item = u32> + '_ {
        self.entries.iter().flat_map(|e| e.items.iter().copied())
    }

    fn items_of<'a>(&'a self, entries: &'a [usize]) -> impl Iterator<Item = u32> + 'a {
        entries
            .iter()
            .flat_map(|&e| self.entries[e].items.iter().copied())
    }

    fn step_entries(&self, stage: LabelStage) -> Result<&[usize], FatalError> {
        match stage {
            LabelStage::Check(i) => self.checks.get(i),
            LabelStage::Write(i) => self.writes.get(i),
        }
        .map(Vec::as_slice)
        .ok_or_else(|| broken(format_args!("{stage:?} が無い")))
    }

    /// The step of `stage`.
    pub(crate) fn step(&self, route: &Route, stage: LabelStage) -> Result<Planned, FatalError> {
        let entries = self.step_entries(stage)?;
        let covers = self.items_of(entries).collect();
        let step = match stage {
            LabelStage::Check(_) => {
                let names: Vec<&str> = entries
                    .iter()
                    .map(|&e| self.entries[e].name.as_str())
                    .collect();
                // The read path's `max_len` budget: the PLC answers with the
                // label's real type, so a longer one must arrive whole and be
                // a mismatch, never a broken connection.
                let data_len = RESPONSE_FIXED
                    + entries
                        .iter()
                        .map(|&e| {
                            let expected =
                                label_read::expect(&self.entries[e].kind).map_or(0, |x| x.len);
                            ANSWER_HEAD + expected.max(LONGEST_LABEL_DATA)
                        })
                        .sum::<usize>();
                Step::new(
                    frame::label_read(route, &names).map_err(broken)?,
                    frame::response_rule(),
                    frame::max_response_len(data_len),
                )
            }
            LabelStage::Write(_) => {
                let labels: Vec<(&str, &[u8])> = entries
                    .iter()
                    .map(|&e| {
                        (
                            self.entries[e].name.as_str(),
                            self.entries[e].data.as_slice(),
                        )
                    })
                    .collect();
                Step::new(
                    frame::label_write(route, &labels).map_err(broken)?,
                    frame::response_rule(),
                    frame::max_response_len(0),
                )
            }
        };
        Ok(Planned::new(step, covers))
    }

    /// Take `response` to `stage`: fill the results it decides and say which
    /// step comes next (`None`: the job is over, every item has its result).
    pub(crate) fn answer(
        &mut self,
        route: &Route,
        stage: LabelStage,
        response: &[u8],
        results: &mut [Option<Result<(), ItemError>>],
    ) -> Result<Option<LabelStage>, FatalError> {
        let mut set = |item: u32, result: Result<(), ItemError>| {
            results
                .get_mut(item as usize)
                .map(|slot| *slot = Some(result))
                .ok_or_else(|| broken(format_args!("タグ {item} が items の外")))
        };
        let refusal = |code: u16| {
            ItemError::Device(DeviceError::new(
                u32::from(code),
                label_read::label_end_code_name(code),
            ))
        };
        match stage {
            LabelStage::Check(i) => {
                let entries = self.step_entries(stage)?.to_vec();
                match frame::check_response(route, response)? {
                    Answer::Refused(code) => {
                        // Nothing is written: every label item, this code.
                        for item in self.items().collect::<Vec<_>>() {
                            set(item, Err(refusal(code)))?;
                        }
                        return Ok(None);
                    }
                    Answer::Data(data) => {
                        let answers = frame::label_answers(data, entries.len())?;
                        for (&e, answer) in entries.iter().zip(&answers) {
                            let entry = &self.entries[e];
                            if let Err(reason) =
                                label_read::check_answer(&entry.name, answer, &entry.kind)
                            {
                                for &item in &entry.items {
                                    self.mismatched.push((item, reason.clone()));
                                }
                            }
                        }
                    }
                }
                if i + 1 < self.checks.len() {
                    return Ok(Some(LabelStage::Check(i + 1)));
                }
                if self.mismatched.is_empty() {
                    return Ok(Some(LabelStage::Write(0)));
                }
                for item in self.items().collect::<Vec<_>>() {
                    let result = self
                        .mismatched
                        .iter()
                        .find(|(m, _)| *m == item)
                        .map(|(_, reason)| reason.clone())
                        .unwrap_or_else(|| {
                            ItemError::Rejected(NOT_WRITTEN_OTHER_MISMATCH.to_owned())
                        });
                    set(item, Err(result))?;
                }
                Ok(None)
            }
            LabelStage::Write(i) => {
                let entries = self.step_entries(stage)?;
                match frame::write_ack(route, response)? {
                    Answer::Refused(code) => {
                        for item in self.items_of(entries) {
                            set(item, Err(refusal(code)))?;
                        }
                        for later in self.writes.get(i + 1..).unwrap_or_default() {
                            for item in self.items_of(later) {
                                set(
                                    item,
                                    Err(ItemError::Rejected(NOT_SENT_AFTER_REFUSAL.to_owned())),
                                )?;
                            }
                        }
                        Ok(None)
                    }
                    Answer::Data(_) => {
                        for item in self.items_of(entries) {
                            set(item, Ok(()))?;
                        }
                        Ok((i + 1 < self.writes.len()).then_some(LabelStage::Write(i + 1)))
                    }
                }
            }
        }
    }
}
