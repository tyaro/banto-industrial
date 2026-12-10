//! Reading labels with 041C Label Read Random (#1501 段 ②-b,
//! docs/hub/driver/native-slmp-label-design.md §3.1, §3.3, §4).
//!
//! `plan_read` (`frame_conn.rs`) hands the label tags (address `@name`) here
//! after the device steps are planned, so the device plan is exactly what it
//! was without labels. The tags are packed in batch order into 041C steps:
//!
//! - Tags whose canonical is exactly equal share one name slot (a case-only
//!   difference is another slot, design §2.3). One slot may cover several
//!   tags; the type and length checks are per tag.
//! - A step is cut before it passes any of the three limits below.
//! - A series Q connection plans no label ([`unplanned_reason`]); the engine
//!   answers those tags `Unsupported`.
//!
//! [`decode`] takes the names from the step's own bytes
//! (`frame::parse_label_request`), so it keeps no state. A type ID or data
//! length that does not fit a tag is that tag's `Rejected`; the other tags of
//! the step still decode. `word_order` does not apply (a label's bytes are
//! little-endian as they are).

use banto_driver_api::{
    DataType, FatalError, ItemError, Planned, RawValue, Step, TagKind, TagSpec,
};

use crate::frame::{self, LabelAnswer, Route, Series};

/// Most labels (name slots) in one 041C. **Provisional**: neither the
/// documentation nor a real machine gives a limit; this is a cautious value
/// (a real R08 answered 6 in one request, design §9, §4.2 and U2).
pub(crate) const MAX_LABELS_PER_STEP: usize = 64;
/// Most bytes of request data in one 041C: **documented** (SLMP reference
/// SH-080956ENG p.79: at most 1920 bytes of sent data). Counted as the label
/// count (2) + abbreviation count (2) + per name 2 + 2 × UTF-16 units.
pub(crate) const MAX_REQUEST_DATA: usize = 1920;
/// Most bytes of expected response data in one 041C. **Provisional**: the
/// 0401 word limit (960 words = 1920 bytes) carried over, no source of its
/// own. Counted as the label count (2) + per label 4 (type ID, reserved,
/// length) + the tag kind's byte length.
pub(crate) const MAX_RESPONSE_DATA: usize = 1920;

/// The request data bytes that are not names: label count + abbreviation
/// count.
pub(crate) const REQUEST_FIXED: usize = 4;
/// The response data bytes that are not labels: the label count.
pub(crate) const RESPONSE_FIXED: usize = 2;
/// Type ID + reserved + data length, per label of the response.
pub(crate) const ANSWER_HEAD: usize = 4;
/// The longest single label datum accepted without breaking the connection
/// (GX Works3 STRING(255) = 256 bytes, WSTRING(255) = 512 bytes). Anything
/// longer is not a type we read and is treated as a broken response.
pub(crate) const LONGEST_LABEL_DATA: usize = 512;

/// What a tag kind must be on the PLC: the 041C type ID and the data length.
/// Also what a label write (`label_write.rs`) checks before its 141B.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Expect {
    pub(crate) type_id: u8,
    pub(crate) len: usize,
}

pub(crate) fn expect(kind: &TagKind) -> Option<Expect> {
    let (type_id, len) = match kind {
        TagKind::Numeric(DataType::Bit) => (1, 2),
        TagKind::Numeric(DataType::U16) => (2, 2),
        TagKind::Numeric(DataType::U32) => (3, 4),
        TagKind::Numeric(DataType::I16) => (4, 2),
        TagKind::Numeric(DataType::I32) => (5, 4),
        TagKind::Numeric(DataType::F32) => (6, 4),
        TagKind::Numeric(DataType::F64) => (7, 8),
        TagKind::Str { words, .. } => (9, usize::from(*words) * 2),
        _ => return None,
    };
    Some(Expect { type_id, len })
}

/// The GX Works3 type of a 041C type ID, for the messages (design §3.1).
fn type_name(type_id: u8) -> &'static str {
    match type_id {
        1 => "BOOL",
        2 => "WORD",
        3 => "DWORD",
        4 => "INT",
        5 => "DINT",
        6 => "REAL",
        7 => "LREAL",
        9 => "STRING",
        _ => "未確認の型",
    }
}

pub(crate) fn kind_name(kind: &TagKind) -> String {
    match kind {
        TagKind::Numeric(data_type) => data_type.to_string(),
        TagKind::Str { .. } => "string".to_owned(),
        other => format!("{other:?}"),
    }
}

/// The name as 041C wants it: the canonical without the leading `@`.
pub(crate) fn name_of(spec: &TagSpec) -> &str {
    let canonical = spec.address.canonical.trim();
    canonical
        .strip_prefix(crate::label::PREFIX)
        .unwrap_or(canonical)
}

/// The request data bytes one name takes.
pub(crate) fn name_len(name: &str) -> usize {
    2 + 2 * name.encode_utf16().count()
}

/// Why a label tag is in no step (the engine makes it `Unsupported`), or
/// `None` when [`plan`] puts it in one.
pub(crate) fn unplanned_reason(series: Series, spec: &TagSpec) -> Option<String> {
    if series == Series::Q {
        return Some("ラベルは iQ-R（CPU種別 R）の接続だけで読み書きできます".to_owned());
    }
    if expect(&spec.kind).is_none() {
        return Some(format!(
            "ラベルは型 {} では読み書きできません（bit・u16・i16・u32・i32・f32・f64・string）",
            kind_name(&spec.kind)
        ));
    }
    let name = name_of(spec);
    if REQUEST_FIXED + name_len(name) > MAX_REQUEST_DATA {
        return Some(format!(
            "ラベル名が長すぎます（要求の上限 {MAX_REQUEST_DATA} バイトに入りません）"
        ));
    }
    None
}

/// One name of a 041C and the tags it serves.
struct Slot<'a> {
    name: &'a str,
    covers: Vec<u32>,
    request: usize,
    /// Packing size of the answer: head + the expected data bytes.
    response: usize,
    /// The expected data bytes alone (largest of the tags on this name).
    expected: usize,
}

/// The 041C steps of the label tags among `specs` (`indices`, in batch
/// order). Tags [`unplanned_reason`] refuses are left out.
///
/// Two budgets per label slot. **Packing** (the three limits) uses the
/// expected size of the tag kinds. **`max_len`** of the step (beyond which
/// the engine breaks the connection) uses `ANSWER_HEAD + max(expected,
/// LONGEST_LABEL_DATA)`: the PLC answers with the label's real type, so a
/// type or length mismatch (a u16 tag on an LREAL label, a short string tag
/// on STRING(255)) must arrive intact and become that tag's own `Rejected`
/// in `decode_read`, never a connection error.
pub(crate) fn plan(
    route: &Route,
    series: Series,
    specs: &[TagSpec],
    indices: &[usize],
) -> Result<Vec<Planned>, FatalError> {
    // The name slots, in the order of their first tag.
    let mut slots: Vec<Slot<'_>> = Vec::new();
    for &i in indices {
        let spec = &specs[i];
        if unplanned_reason(series, spec).is_some() {
            continue;
        }
        let cover = u32::try_from(i).map_err(|_| plan_error("specs が多すぎる"))?;
        let name = name_of(spec);
        let expected = expect(&spec.kind).map_or(0, |e| e.len);
        let response = ANSWER_HEAD + expected;
        match slots.iter_mut().find(|s| s.name == name) {
            Some(slot) => {
                slot.covers.push(cover);
                slot.response = slot.response.max(response);
                slot.expected = slot.expected.max(expected);
            }
            None => slots.push(Slot {
                name,
                covers: vec![cover],
                request: name_len(name),
                response,
                expected,
            }),
        }
    }
    // Pack them, cutting before any limit.
    let mut steps: Vec<Vec<&Slot<'_>>> = Vec::new();
    let (mut request, mut response) = (0, 0);
    for slot in &slots {
        let fits = steps.last().is_some_and(|step| {
            step.len() < MAX_LABELS_PER_STEP
                && request + slot.request <= MAX_REQUEST_DATA
                && response + slot.response <= MAX_RESPONSE_DATA
        });
        if !fits {
            steps.push(Vec::new());
            request = REQUEST_FIXED;
            response = RESPONSE_FIXED;
        }
        request += slot.request;
        response += slot.response;
        if let Some(step) = steps.last_mut() {
            step.push(slot);
        }
    }
    steps
        .iter()
        .map(|step| {
            let names: Vec<&str> = step.iter().map(|s| s.name).collect();
            let send = frame::label_read(route, &names).map_err(plan_error)?;
            let data_len = RESPONSE_FIXED
                + step
                    .iter()
                    .map(|s| ANSWER_HEAD + s.expected.max(LONGEST_LABEL_DATA))
                    .sum::<usize>();
            let covers = step.iter().flat_map(|s| s.covers.clone()).collect();
            Ok(Planned::new(
                Step::new(
                    send,
                    frame::response_rule(),
                    frame::max_response_len(data_len),
                ),
                covers,
            ))
        })
        .collect()
}

fn plan_error(what: impl std::fmt::Display) -> FatalError {
    FatalError::Protocol(format!(
        "SLMP のラベルの読み取りの計画と応答の解釈が合いません: {what}"
    ))
}

/// The values of the tags a 041C step covers (`planned.covers`, in that
/// order) out of its normal answer `answers` (one per name of `names`).
pub(crate) fn decode(
    names: &[String],
    covers: &[u32],
    specs: &[TagSpec],
    answers: &[LabelAnswer<'_>],
) -> Result<Vec<Result<RawValue, ItemError>>, FatalError> {
    covers
        .iter()
        .map(|&cover| {
            let spec = specs
                .get(cover as usize)
                .ok_or_else(|| plan_error(format_args!("covers の添字 {cover} が specs の外")))?;
            let name = name_of(spec);
            let answer = names
                .iter()
                .position(|n| n == name)
                .and_then(|slot| answers.get(slot))
                .ok_or_else(|| plan_error(format_args!("@{name} がこの手順の名前に無い")))?;
            Ok(decode_one(name, answer, spec))
        })
        .collect()
}

/// Whether a label's 041C answer fits a tag of `kind`: the type ID and the
/// data length (design §3.1, §3.3), or why that tag alone is `Rejected`
/// (`Unsupported` for a kind no label has). Shared by the read
/// ([`decode`]) and the type check before a label write (`label_write.rs`,
/// design §10.2), so the two say the same thing.
pub(crate) fn check_answer(
    name: &str,
    answer: &LabelAnswer<'_>,
    kind: &TagKind,
) -> Result<(), ItemError> {
    let Some(want) = expect(kind) else {
        return Err(ItemError::Unsupported(format!(
            "ラベルは型 {} では読み書きできません",
            kind_name(kind)
        )));
    };
    let (id, data) = (answer.type_id, answer.data);
    if id != want.type_id {
        return Err(ItemError::Rejected(format!(
            "ラベル {name} の型 ID は {id}（{}）で、タグの型 {} と合いません",
            type_name(id),
            kind_name(kind)
        )));
    }
    if data.len() == want.len {
        return Ok(());
    }
    Err(ItemError::Rejected(match kind {
        TagKind::Str { words, .. } => format!(
            "ラベル {name} の文字列の PLC のデータ長は {} バイトで、タグは {words} ワード（{} バイト）です。\
             STRING(n) のタグの文字列長は (n+2)/2 ワード（{} ワード）にしてください",
            data.len(),
            want.len,
            data.len() / 2
        ),
        _ => format!(
            "ラベル {name} のデータ長は {} バイト（型 ID {id}、{}）で、タグの型 {}（{} バイト）と合いません",
            data.len(),
            type_name(id),
            kind_name(kind),
            want.len
        ),
    }))
}

/// One tag's value out of its label's answer, or why that tag alone is
/// `Rejected`.
fn decode_one(name: &str, answer: &LabelAnswer<'_>, spec: &TagSpec) -> Result<RawValue, ItemError> {
    check_answer(name, answer, &spec.kind)?;
    let data = answer.data;
    if let TagKind::Str { .. } = &spec.kind {
        return Ok(RawValue::Bytes(data.to_vec()));
    }
    let word = || u16::from_le_bytes([data[0], data[1]]);
    let dword = || u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    Ok(match &spec.kind {
        TagKind::Numeric(DataType::Bit) => match data[0] {
            0 => RawValue::Bool(false),
            1 => RawValue::Bool(true),
            other => {
                return Err(ItemError::Rejected(format!(
                    "ラベル {name} のビットの値が 0・1 ではありません（{other}）"
                )))
            }
        },
        TagKind::Numeric(DataType::U16) => RawValue::Uint(u64::from(word())),
        TagKind::Numeric(DataType::I16) => RawValue::Int(i64::from(word() as i16)),
        TagKind::Numeric(DataType::U32) => RawValue::Uint(u64::from(dword())),
        TagKind::Numeric(DataType::I32) => RawValue::Int(i64::from(dword() as i32)),
        TagKind::Numeric(DataType::F32) => RawValue::Float(f64::from(f32::from_bits(dword()))),
        TagKind::Numeric(DataType::F64) => {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(data);
            RawValue::Float(f64::from_bits(u64::from_le_bytes(bytes)))
        }
        // `check_answer` passes no other kind.
        other => {
            return Err(ItemError::Unsupported(format!(
                "ラベルは型 {} では読み書きできません",
                kind_name(other)
            )))
        }
    })
}

/// The name of an end code answering a label read (041C) or a label write
/// (141B, and its type check 041C). #1501 段 ②-b: the label-specific codes
/// seen on an R08ENCPU (design §9); `slmp::end_code_name` does not know them.
/// 段 ③-a (design §10.6) adds 0x40CB (141B, tyaro/gx3-simulator#27) and
/// 0x40C6 (041C right after the label assignment was written; whether 141B
/// answers it too is for the R08 acceptance). Kept apart from `frame::end_code_name` because the
/// same codes (0x4030 in particular) can answer a device request, where a
/// pointer to the label settings would mislead.
pub(crate) fn label_end_code_name(code: u16) -> &'static str {
    match code {
        0x40C0 => "ラベルが無いか、外部機器からのアクセスが許されていません（GX Works3 のグローバルラベルの設定を確かめてください）",
        0x40C1 => "ラベルの添字が範囲外です",
        0x40CE => "構造体または配列そのものは読み書きできません（メンバー・要素を指定してください）",
        0x4030 => "同じ要求のどれかのラベルが無いか、読み書きできません",
        0x40CB => "ラベルの型とデータの長さが合いません",
        0x40C6 => "PLC のラベルの割付情報が切り替わっていません（GX Works3 で書き込んだ後は PLC をリセットまたは電源を入れ直してください）",
        _ => frame::end_code_name(code),
    }
}

#[cfg(test)]
mod tests {
    use banto_driver_api::{
        DeviceError, DriverBase, FrameConnection, FrameDriver, Settings, StringEncoding,
    };

    use super::*;
    use crate::SlmpDriver;

    fn connection(cpu: &str) -> Box<dyn FrameConnection> {
        let s = Settings::from_pairs([("host", "h"), ("port", "1"), ("cpu_type", cpu)]).unwrap();
        SlmpDriver.create_connection(&s).unwrap()
    }

    fn spec(text: &str, kind: TagKind) -> TagSpec {
        TagSpec::new(SlmpDriver.parse_address(text, &kind).unwrap(), kind)
    }

    fn n(data_type: DataType) -> TagKind {
        TagKind::numeric(data_type)
    }

    fn ok(data: &[u8]) -> Vec<u8> {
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

    fn refused(code: u16) -> Vec<u8> {
        let mut r = ok(&[]);
        r[13..15].copy_from_slice(&code.to_le_bytes());
        r
    }

    /// An answer's data: the count, then (type ID, reserved, data) each.
    fn answer(items: &[(u8, u8, &[u8])]) -> Vec<u8> {
        let mut out = (items.len() as u16).to_le_bytes().to_vec();
        for (id, reserved, data) in items {
            out.extend_from_slice(&[*id, *reserved]);
            out.extend_from_slice(&(data.len() as u16).to_le_bytes());
            out.extend_from_slice(data);
        }
        out
    }

    /// The WASM test helper's bytes (`slmp_g3_labels.rs` `label_read` and
    /// `wire_name`) with this driver's default route (serial id 1).
    fn wasm_label_read(names: &[&str]) -> Vec<u8> {
        let mut data = vec![0x1c, 0x04, 0x00, 0x00];
        data.extend_from_slice(&(names.len() as u16).to_le_bytes());
        data.extend_from_slice(&[0, 0]);
        for name in names {
            let units = name.encode_utf16().collect::<Vec<_>>();
            data.extend_from_slice(&(units.len() as u16).to_le_bytes());
            data.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        }
        let mut frame = vec![0x54, 0x00, 0x01, 0x00, 0x00, 0x00];
        frame.extend_from_slice(&[0x00, 0xFF, 0xFF, 0x03, 0x00]);
        frame.extend_from_slice(&((data.len() + 2) as u16).to_le_bytes());
        frame.extend_from_slice(&0x0010u16.to_le_bytes());
        frame.extend_from_slice(&data);
        frame
    }

    fn names_of(p: &Planned) -> Vec<String> {
        frame::parse_label_request(&p.step.send).expect("a 041C step")
    }

    fn device(code: u16, name: &str) -> ItemError {
        ItemError::Device(DeviceError::new(u32::from(code), name))
    }

    fn one(spec_: TagSpec, answer_data: &[u8]) -> Result<RawValue, ItemError> {
        let specs = [spec_];
        let mut c = connection("R");
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        c.decode_read(&p[0], &specs, &ok(answer_data))
            .unwrap()
            .remove(0)
    }

    #[test]
    fn the_request_bytes_are_the_wasm_helpers() {
        let mut c = connection("R");
        let specs = [
            spec("@Arr[2].x", n(DataType::U16)),
            spec("@タンク.Level", n(DataType::F32)),
            spec("@タ", n(DataType::Bit)),
        ];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0].step.send,
            wasm_label_read(&["Arr[2].x", "タンク.Level", "タ"])
        );
        assert_eq!(p[0].covers, vec![0, 1, 2]);
        // `タ` is U+30BF: length 1, then `bf 30`.
        let one = c.plan_read(&specs[2..]).unwrap();
        assert_eq!(&one[0].step.send[23..], &[0x01, 0x00, 0xBF, 0x30]);
        assert_eq!(one[0].step.send, wasm_label_read(&["タ"]));
        assert_eq!(names_of(&p[0]), ["Arr[2].x", "タンク.Level", "タ"]);
    }

    #[test]
    fn the_r08_answers_decode() {
        let mut c = connection("R");
        let specs = [
            spec("@BANTO_ARR[0].vInt", n(DataType::I16)),
            spec("@BANTO_ARR[1].vDint", n(DataType::I32)),
            spec("@BANTO_ARR[2].vUdint", n(DataType::U32)),
            spec("@BANTO_ARR[3].vReal", n(DataType::F32)),
            spec("@BANTO_ARR[0].vLreal", n(DataType::F64)),
            spec("@BANTO_ARR[0].vBit", n(DataType::Bit)),
            spec(
                "@BANTO_ARR[0].vStr",
                TagKind::string(6, StringEncoding::Utf8),
            ),
            spec("@BANTO_ARR[0].番号", n(DataType::U16)),
        ];
        let mut text = b"ABC".to_vec();
        text.resize(12, 0);
        let lreal = 2.25f64.to_le_bytes();
        let data = answer(&[
            (4, 0, &[0x2e, 0xfb]),
            (5, 0, &[0xc0, 0x1d, 0xfe, 0xff]),
            (3, 0, &[0x00, 0x5e, 0xd0, 0xb2]),
            (6, 0, &[0x00, 0x00, 0xc0, 0x3f]),
            (7, 0, &lreal),
            (1, 0, &[0x01, 0x00]),
            (9, 0, &text),
            (2, 0, &[0x34, 0x12]),
        ]);
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(
            c.decode_read(&p[0], &specs, &ok(&data)).unwrap(),
            vec![
                Ok(RawValue::Int(-1234)),
                Ok(RawValue::Int(-123456)),
                Ok(RawValue::Uint(3_000_000_000)),
                Ok(RawValue::Float(1.5)),
                Ok(RawValue::Float(2.25)),
                Ok(RawValue::Bool(true)),
                Ok(RawValue::Bytes(text)),
                Ok(RawValue::Uint(4660)),
            ]
        );
    }

    #[test]
    fn the_reserved_byte_is_not_looked_at() {
        assert_eq!(
            one(
                spec("@W", n(DataType::U16)),
                &answer(&[(2, 0x7F, &[0x34, 0x12])])
            ),
            Ok(RawValue::Uint(4660))
        );
    }

    #[test]
    fn a_type_mismatch_rejects_that_tag_alone() {
        let mut c = connection("R");
        // The same name as u16 and as i16 (one slot), and another label.
        let specs = [
            spec("@X", n(DataType::U16)),
            spec("@X", n(DataType::I16)),
            spec("@Y", n(DataType::I32)),
        ];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(names_of(&p[0]), ["X", "Y"]);
        assert_eq!(p[0].covers, vec![0, 1, 2]);
        let data = answer(&[(4, 0, &[0xFF, 0xFF]), (5, 0, &[1, 0, 0, 0])]);
        let got = c.decode_read(&p[0], &specs, &ok(&data)).unwrap();
        let Err(ItemError::Rejected(m)) = &got[0] else {
            panic!("{got:?}");
        };
        assert!(
            m.contains("ラベル X") && m.contains("4（INT）") && m.contains("u16"),
            "{m}"
        );
        assert_eq!(got[1], Ok(RawValue::Int(-1)));
        assert_eq!(got[2], Ok(RawValue::Int(1)));
    }

    #[test]
    fn a_longer_real_type_fits_max_len_and_is_that_tags_rejection() {
        let mut c = connection("R");
        let specs = [spec("@A", n(DataType::U16)), spec("@B", n(DataType::U16))];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        // A is really an LREAL (8 bytes); B is fine.
        let data = answer(&[(7, 0, &[0; 8]), (2, 0, &[0x34, 0x12])]);
        let frame = ok(&data);
        assert!(p[0].step.max_len as usize >= frame.len());
        let got = c.decode_read(&p[0], &specs, &frame).unwrap();
        assert!(matches!(got[0], Err(ItemError::Rejected(_))), "{got:?}");
        assert_eq!(got[1], Ok(RawValue::Uint(4660)));
    }

    #[test]
    fn a_string_255_on_a_short_string_tag_fits_max_len_and_is_rejected() {
        let mut c = connection("R");
        let specs = [
            spec("@S", TagKind::string(1, StringEncoding::Utf8)),
            spec("@B", n(DataType::U16)),
        ];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        let text = vec![0x41; 256];
        let data = answer(&[(9, 0, &text), (2, 0, &[0x34, 0x12])]);
        let frame = ok(&data);
        assert!(p[0].step.max_len as usize >= frame.len());
        let got = c.decode_read(&p[0], &specs, &frame).unwrap();
        let Err(ItemError::Rejected(m)) = &got[0] else {
            panic!("{got:?}");
        };
        assert!(m.contains("256 バイト") && m.contains("(n+2)/2"), "{m}");
        assert_eq!(got[1], Ok(RawValue::Uint(4660)));
    }

    #[test]
    fn a_length_mismatch_a_bad_bit_and_a_string_length_are_rejected() {
        // INT answered with 4 bytes.
        let Err(ItemError::Rejected(m)) = one(
            spec("@W", n(DataType::I16)),
            &answer(&[(4, 0, &[1, 0, 0, 0])]),
        ) else {
            panic!()
        };
        assert!(m.contains("4 バイト") && m.contains("INT"), "{m}");
        // BOOL 2.
        let Err(ItemError::Rejected(m)) = one(
            spec("@B", n(DataType::Bit)),
            &answer(&[(1, 0, &[0x02, 0x00])]),
        ) else {
            panic!()
        };
        assert!(m.contains("0・1"), "{m}");
        // STRING(10) is 12 bytes: a 5-word tag is refused with the hint, a
        // 6-word tag reads.
        let mut text = b"ABC".to_vec();
        text.resize(12, 0);
        let Err(ItemError::Rejected(m)) = one(
            spec("@S", TagKind::string(5, StringEncoding::Utf8)),
            &answer(&[(9, 0, &text)]),
        ) else {
            panic!()
        };
        assert!(
            m.contains("12 バイト") && m.contains("(n+2)/2") && m.contains("6 ワード"),
            "{m}"
        );
        assert_eq!(
            one(
                spec("@S", TagKind::string(6, StringEncoding::Utf8)),
                &answer(&[(9, 0, &text)])
            ),
            Ok(RawValue::Bytes(text))
        );
        // Unknown type ID.
        let Err(ItemError::Rejected(m)) =
            one(spec("@T", n(DataType::U16)), &answer(&[(12, 0, &[0, 0])]))
        else {
            panic!()
        };
        assert!(m.contains("12"), "{m}");
    }

    #[test]
    fn a_refusal_is_device_for_every_tag_of_the_step() {
        let mut c = connection("R");
        let specs = [spec("@A", n(DataType::U16)), spec("@B", n(DataType::U16))];
        let p = c.plan_read(&specs).unwrap();
        for code in [0x4030u16, 0x40C0, 0x40C1, 0x40CE] {
            let got = c.decode_read(&p[0], &specs, &refused(code)).unwrap();
            let want = device(code, label_end_code_name(code));
            assert_eq!(got, vec![Err(want.clone()), Err(want)], "{code:04X}");
            assert_ne!(label_end_code_name(code), "Unknown Error", "{code:04X}");
            // The shared (device) table stays as before ②-b.
            assert_eq!(frame::end_code_name(code), "Unknown Error", "{code:04X}");
            assert!(!frame::end_code_name(code).contains("ラベル"));
        }
        assert!(label_end_code_name(0x4030).contains("どれかのラベル"));
        assert!(label_end_code_name(0x40C0).contains("外部機器からのアクセス"));
        assert_eq!(label_end_code_name(0xCEE0), "Busy");
    }

    #[test]
    fn a_broken_answer_is_framing() {
        let mut c = connection("R");
        let specs = [spec("@A", n(DataType::U16)), spec("@B", n(DataType::U16))];
        let p = c.plan_read(&specs).unwrap();
        let good = [(2u8, 0u8, &[1u8, 0][..]), (2, 0, &[2, 0][..])];
        assert!(c.decode_read(&p[0], &specs, &ok(&answer(&good))).is_ok());
        // Count mismatch.
        let bad = answer(&good[..1]);
        // Short data (the last label's data cut).
        let mut short = answer(&good);
        short.truncate(short.len() - 1);
        // Leftover bytes.
        let mut left = answer(&good);
        left.push(0);
        // No count at all.
        for data in [bad, short, left, vec![]] {
            assert!(
                matches!(
                    c.decode_read(&p[0], &specs, &ok(&data)),
                    Err(FatalError::Framing(_))
                ),
                "{data:02X?}"
            );
        }
    }

    #[test]
    fn a_foreign_label_step_is_a_framing_or_protocol_error_not_a_panic() {
        let mut c = connection("R");
        let specs = [spec("@A", n(DataType::U16))];
        let mut p = c.plan_read(&specs).unwrap();
        // A spec whose name is not in the step.
        let other = [spec("@Z", n(DataType::U16))];
        assert!(matches!(
            c.decode_read(&p[0], &other, &ok(&answer(&[(2, 0, &[0, 0])]))),
            Err(FatalError::Protocol(_))
        ));
        // Bytes cut from the step's own request are no longer its shape.
        p[0].step.send.pop();
        assert!(c
            .decode_read(&p[0], &specs, &ok(&answer(&[(2, 0, &[0, 0])])))
            .is_err());
    }

    #[test]
    fn devices_come_first_and_stay_as_they_were() {
        let devices = [spec("D0", n(DataType::U16)), spec("M5", n(DataType::Bit))];
        let mixed = [
            spec("@A", n(DataType::U16)),
            devices[0].clone(),
            spec("@B", n(DataType::F32)),
            devices[1].clone(),
        ];
        let mut c = connection("R");
        let alone = c.plan_read(&devices).unwrap();
        let p = c.plan_read(&mixed).unwrap();
        assert_eq!(p.len(), alone.len() + 1);
        for (got, want) in p.iter().zip(&alone) {
            assert_eq!(got.step.send, want.step.send);
            // The covers are the device specs' places in the mixed batch.
            assert!(got.covers.iter().all(|&i| i == 1 || i == 3));
        }
        let last = p.last().unwrap();
        assert_eq!(names_of(last), ["A", "B"]);
        assert_eq!(last.covers, vec![0, 2]);
    }

    #[test]
    fn exact_duplicates_share_a_slot_and_a_case_difference_does_not() {
        let mut c = connection("R");
        let specs = [
            spec("@tank1.level", n(DataType::F32)),
            spec("@Tank1.Level", n(DataType::F32)),
            spec("@tank1.level", n(DataType::F32)),
        ];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(names_of(&p[0]), ["tank1.level", "Tank1.Level"]);
        assert_eq!(p[0].covers, vec![0, 2, 1]);
        let data = answer(&[(6, 0, &[0, 0, 0x80, 0x3f]), (6, 0, &[0, 0, 0, 0x40])]);
        assert_eq!(
            c.decode_read(&p[0], &specs, &ok(&data)).unwrap(),
            vec![
                Ok(RawValue::Float(1.0)),
                Ok(RawValue::Float(1.0)),
                Ok(RawValue::Float(2.0)),
            ]
        );
    }

    fn steps_of(specs: &[TagSpec]) -> Vec<(usize, usize)> {
        let mut c = connection("R");
        c.plan_read(specs)
            .unwrap()
            .iter()
            .map(|p| (names_of(p).len(), p.covers.len()))
            .collect()
    }

    #[test]
    fn a_step_is_cut_before_each_limit() {
        // 64 labels.
        let specs: Vec<TagSpec> = (0..130)
            .map(|i| spec(&format!("@L{i}"), n(DataType::U16)))
            .collect();
        assert_eq!(steps_of(&specs), [(64, 64), (64, 64), (2, 2)]);
        // Request bytes: a name of 100 units takes 202 of the 1920 - 4.
        let long = |i: usize| format!("@N{i:03}{}", "x".repeat(95));
        let specs: Vec<TagSpec> = (0..20).map(|i| spec(&long(i), n(DataType::U16))).collect();
        assert_eq!(steps_of(&specs), [(9, 9), (9, 9), (2, 2)]);
        let mut c = connection("R");
        for p in c.plan_read(&specs).unwrap() {
            assert!(p.step.send.len() - 15 - 4 <= MAX_REQUEST_DATA);
        }
        // Response bytes: a 128-word string takes 260 of the 1920 - 2.
        let specs: Vec<TagSpec> = (0..15)
            .map(|i| {
                spec(
                    &format!("@S{i}"),
                    TagKind::string(128, StringEncoding::Utf8),
                )
            })
            .collect();
        assert_eq!(steps_of(&specs), [(7, 7), (7, 7), (1, 1)]);
    }

    #[test]
    fn series_q_plans_no_label() {
        let mut c = connection("Q");
        let specs = [spec("@A", n(DataType::U16)), spec("D0", n(DataType::U16))];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        assert!(frame::parse_label_request(&p[0].step.send).is_none());
        assert_eq!(p[0].covers, vec![1]);
        assert_eq!(
            c.unplanned_reason(&specs[0]).as_deref(),
            Some("ラベルは iQ-R（CPU種別 R）の接続だけで読み書きできます")
        );
        assert_eq!(c.unplanned_reason(&specs[1]), None);
    }

    #[test]
    fn a_kind_that_cannot_be_read_and_a_name_too_long_are_left_out() {
        let mut c = connection("R");
        let long = format!("@N{}", "x".repeat(1000));
        let specs = [
            spec("@A", n(DataType::U16)),
            // The save path refuses i64 on a label; a hand-made spec gets here.
            TagSpec::new(
                banto_driver_api::DriverAddress::new(
                    SlmpDriver.descriptor().id.clone(),
                    "@I",
                    "D",
                    true,
                    4,
                ),
                n(DataType::I64),
            ),
            TagSpec::new(
                banto_driver_api::DriverAddress::new(
                    SlmpDriver.descriptor().id.clone(),
                    long,
                    "D",
                    true,
                    1,
                ),
                n(DataType::U16),
            ),
        ];
        let p = c.plan_read(&specs).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].covers, vec![0]);
        assert!(c.unplanned_reason(&specs[1]).unwrap().contains("i64"));
        assert!(c.unplanned_reason(&specs[2]).unwrap().contains("長すぎ"));
        assert_eq!(c.unplanned_reason(&specs[0]), None);
    }
}
