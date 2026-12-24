//! 警報の定義（設計 §4.3・§5・§6「P5a で決めたこと」、#1439 P5a）。
//!
//! temp-scada の Project の「警報サーバーへ適用」が `PUT /api/v1/definitions/{hubId}`
//! （[`crate::apply`]）で送る定義の列の形・検査・版の hash と、DB の適用済みの写し
//! （`applied_definitions`）の読み書きを持つ。P3 の仮の定義のファイルは P5a で消した。
//!
//! ## 定義の 1 件（temp-scada の `AlarmDefinition` と同じ欄の名前）
//!
//! ```json
//! {
//!   "id": "0193…",
//!   "name": "炉 1 異常",
//!   "enabled": true,
//!   "source": { "kind": "bit", "tag": "Line1.Fault", "activeWhen": true },
//!   "severity": "high",
//!   "message": "炉 1 が異常です",
//!   "onDelayMs": 0,
//!   "offDelayMs": 0,
//!   "ackMode": "manual"
//! }
//! ```
//!
//! - `id`・`name`・`enabled`・`source`・`severity` は必須。`message` は無ければ `name`
//!   （temp-scada の host と同じ）。`onDelayMs`・`offDelayMs` は無ければ 0、`ackMode` は
//!   無ければ `manual`。
//! - `source.bit`（任意、0〜31 の整数）はワード（整数）タグのビット番号（#1620。0 が最下位）。
//!   無ければ bit タグ（または 0/1 の整数）そのもの。`null` は「無い」と読まずに断る。
//!   有効な定義どうしで、同じタグを `bit` ありとなしの両方で使う列は断る（`conflict`。
//!   混ざると `bit` の無い側が 0/1 の整数を読めず、黙って評価不能になる）。
//! - `source.kind` は `bit`（警報ビット）だけを受ける。`threshold`（上下限）は形として
//!   読めるが、第 1 段階の受入の外なので `unsupported` で断る（U6）。
//! - `labels`（任意）は分類キー（#1620）: `{"process":"pretreat","equipment":"A-01"}` のような
//!   文字列のオブジェクト。省略と `{}` は同じ。表示の情報で、判定には使わない（変えても回を
//!   終えない）。キーの形は [`is_label_key`]、値は前後の空白と制御文字を除く 1〜
//!   [`MAX_LABEL_VALUE_CHARS`] 文字、数は [`MAX_LABELS`] まで。
//! - `enabled: false` の定義は判定しない（適用済みの写しには残る）。
//! - 知らない欄は断る（綴りの誤りで定義が黙って既定値になるのを防ぐ）。
//!
//! ## 版の hash（U8=a）
//!
//! 定義の列（JSON の配列。要求の本文の `definitions` そのもの）を [`canonical_json`] で
//! 正規化した UTF-8 のバイト列の SHA-256 を、小文字の 16 進 64 桁にしたもの。正規化は
//! RFC 8785（JSON Canonicalization Scheme）と同じ規則（設計 §6「P5a で決めたこと」）:
//!
//! - 空白を入れない。配列の並びはそのまま。
//! - オブジェクトの鍵は UTF-16 の符号単位の順に並べる（ASCII の鍵ならバイトの順と同じ）。
//! - 文字列は `"`・`\`・制御文字だけを逃がす（`\b`・`\f`・`\n`・`\r`・`\t`、ほかの
//!   U+0000〜U+001F は小文字の `\u00xx`）。それ以外（`/`・日本語など）はそのまま。
//! - 数は ECMAScript の `Number.prototype.toString`（JavaScript の `JSON.stringify` と同じ）:
//!   整数の値は小数点なし（`1.0` は `1`）、`-0` は `0`、指数は 1e21 以上・1e-6 未満だけで
//!   `1e+21`・`1e-7` の形。±(2^53−1) を超える整数は正確に持てないので断る。
//!
//! JavaScript では鍵を並べ替えて `JSON.stringify` すれば同じ列になる（数・文字列の形が
//! RFC 8785 と同じため）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use banto_alarm::{AckMode, ConditionSpec, Source, MAX_BIT_INDEX, MAX_DELAY_MS};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::store::{self, StoreError};

/// 1 回の適用で受ける定義の上限。利用側のアプリの見積もり 1,000〜4,000 件と通信異常の最大 32 件が
/// 収まる値（2026-12-23 オーナー決定。#1620 の 4 の計測による）。
pub const MAX_DEFINITIONS: usize = 4096;
/// 警報の id・Project の id の長さの上限（文字数）。
pub const MAX_ID_CHARS: usize = 200;
/// 1 つの定義の分類キー（`labels`）の数の上限。
pub const MAX_LABELS: usize = 16;
/// 分類キーのキーの長さの上限（ASCII なので文字数もバイト数も同じ）。
pub const MAX_LABEL_KEY_CHARS: usize = 32;
/// 分類キーの値の長さの上限（Unicode のスカラー値の数）。
pub const MAX_LABEL_VALUE_CHARS: usize = 64;

/// 分類キーのキーの形: 先頭が ASCII の英字、続きは英数字・`_`・`-`、1〜
/// [`MAX_LABEL_KEY_CHARS`] 文字。大文字と小文字は区別する。
pub fn is_label_key(key: &str) -> bool {
    key.len() <= MAX_LABEL_KEY_CHARS
        && key.starts_with(|c: char| c.is_ascii_alphabetic())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 分類キーの値の誤り（`code` と説明の後半）。正しければ `None`。
fn label_value_error(value: &str) -> Option<(&'static str, &'static str)> {
    if value.is_empty() {
        Some(("empty", "が空です"))
    } else if value.chars().count() > MAX_LABEL_VALUE_CHARS {
        Some(("too_long", "は 64 文字までです"))
    } else if value.chars().any(char::is_control) {
        Some(("invalid_value", "に制御文字は使えません"))
    } else if value.trim() != value {
        Some(("invalid_value", "の前後に空白は付けられません"))
    } else {
        None
    }
}

/// JavaScript の `Number.MAX_SAFE_INTEGER`（2^53 − 1）。
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// 優先度（temp-scada の `AlarmSeverity`）。警報サーバーは並べ替えに使わない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    High,
    Medium,
    Low,
}

/// 警報の表示の情報（判定には使わない。snapshot・配信の condition に添える）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DisplayInfo {
    /// 警報の名前（temp-scada の `name`）。
    pub name: String,
    /// 文言（`message`。無ければ `name`）。
    pub message: String,
    /// 優先度（`severity`）。
    pub severity: Severity,
    /// 分類キー（`labels`。無ければ空）。
    pub labels: BTreeMap<String, String>,
}

/// 検査を通った定義の 1 件。
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub id: String,
    /// `false` なら判定しない。
    pub enabled: bool,
    pub spec: ConditionSpec,
    pub display: DisplayInfo,
}

/// 定義の検査の誤り 1 つ（どの警報の何が悪いか）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// 定義の列の中の位置（0 から）。
    pub index: usize,
    /// 警報の id（読めれば）。
    pub id: Option<String>,
    /// 欄（`source.tag` のように点で区切る。定義そのものなら空）。
    pub field: String,
    /// 種類: `not_object`・`missing`・`invalid_type`・`empty`・`too_long`・`duplicate`・
    /// `unknown_field`・`invalid_value`・`out_of_range`・`unsupported`・`conflict`。
    pub code: &'static str,
    pub message: String,
}

/// 正規化できない値（±(2^53−1) を超える整数・有限でない数）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("正規化できない数があります: {0}")]
pub struct CanonicalError(pub String);

/// `value` を RFC 8785 と同じ規則で正規化した JSON の文字列（モジュール doc「版の hash」）。
pub fn canonical_json(value: &Value) -> Result<String, CanonicalError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

/// 定義の列の版の hash（小文字の 16 進 64 桁）。
pub fn definitions_hash(definitions: &[Value]) -> Result<String, CanonicalError> {
    let canonical = canonical_json(&Value::Array(definitions.to_vec()))?;
    Ok(hash_of(&canonical))
}

fn hash_of(canonical: &str) -> String {
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// hash の形（小文字の 16 進 64 桁）か。
pub fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn write_canonical(value: &Value, out: &mut String) -> Result<(), CanonicalError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&canonical_number(number)?),
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push('{');
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                write_canonical(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn canonical_number(number: &serde_json::Number) -> Result<String, CanonicalError> {
    if let Some(i) = number.as_i64() {
        if i.unsigned_abs() > MAX_SAFE_INTEGER {
            return Err(CanonicalError(number.to_string()));
        }
        return Ok(i.to_string());
    }
    if let Some(u) = number.as_u64() {
        if u > MAX_SAFE_INTEGER {
            return Err(CanonicalError(number.to_string()));
        }
        return Ok(u.to_string());
    }
    match number.as_f64() {
        Some(f) if f.is_finite() => Ok(js_number(f)),
        _ => Err(CanonicalError(number.to_string())),
    }
}

/// ECMAScript の `Number::toString(x)`（有限の値）。最短で戻せる桁は Rust の `{:e}` から取る。
fn js_number(f: f64) -> String {
    if f == 0.0 {
        return "0".to_owned();
    }
    let sign = if f < 0.0 { "-" } else { "" };
    let exp_form = format!("{:e}", f.abs());
    let (mantissa, exponent) = exp_form.split_once('e').expect("Rust の {:e} は指数を持つ");
    let exponent: i32 = exponent.parse().expect("指数は整数");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = i32::try_from(digits.len()).unwrap_or(i32::MAX);
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!(
            "{digits}{}",
            "0".repeat(usize::try_from(n - k).unwrap_or(0))
        )
    } else if 0 < n && n <= 21 {
        let at = usize::try_from(n).unwrap_or(0);
        format!("{}.{}", &digits[..at], &digits[at..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat(usize::try_from(-n).unwrap_or(0)))
    } else {
        let e = n - 1;
        let e = if e >= 0 {
            format!("+{e}")
        } else {
            e.to_string()
        };
        if k == 1 {
            format!("{digits}e{e}")
        } else {
            format!("{}.{}e{e}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// 定義の列を検査して読む。誤りがあれば全部の誤りを返す（1 つも当てない）。件数の上限は
/// 呼び手（[`crate::apply`]）が先に確かめる。
pub fn parse_definitions(values: &[Value]) -> Result<Vec<Definition>, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut definitions = Vec::new();
    let mut ids = BTreeSet::new();
    // `definitions` と同じ並びの、定義の列の中の位置。
    let mut indexes = Vec::new();
    for (index, value) in values.iter().enumerate() {
        let mut reader = Reader {
            index,
            id: None,
            problems: &mut problems,
        };
        if let Some(definition) = reader.definition(value) {
            if !ids.insert(definition.id.clone()) {
                reader.problem("id", "duplicate", "警報の id が重複しています");
            } else {
                definitions.push(definition);
                indexes.push(index);
            }
        }
    }
    check_mixed_bits(&definitions, &indexes, &mut problems);
    if problems.is_empty() {
        Ok(definitions)
    } else {
        Err(problems)
    }
}

/// 有効な定義どうしで、同じタグを `source.bit` ありとなしの両方で使っていたら、ある側の
/// 各定義に `conflict` を足す。件数が多いので、タグごとの map で 1 回ずつなめる。
fn check_mixed_bits(definitions: &[Definition], indexes: &[usize], problems: &mut Vec<Problem>) {
    // タグ → `bit` の無い最初の定義の id。
    let mut plain: BTreeMap<&str, &str> = BTreeMap::new();
    for definition in definitions.iter().filter(|d| d.enabled) {
        if let Source::Bit { tag, bit: None, .. } = &definition.spec.source {
            plain.entry(tag).or_insert(&definition.id);
        }
    }
    for (definition, &index) in definitions.iter().zip(indexes) {
        if !definition.enabled {
            continue;
        }
        let Source::Bit {
            tag, bit: Some(_), ..
        } = &definition.spec.source
        else {
            continue;
        };
        if let Some(other) = plain.get(tag.as_str()) {
            problems.push(Problem {
                index,
                id: Some(definition.id.clone()),
                field: "source.bit".into(),
                code: "conflict",
                message: format!(
                    "同じタグを bit の無い警報「{other}」でも使っています。同じタグではビット番号の指定をそろえてください（全部の定義に source.bit を指定するか、全部で省く）"
                ),
            });
        }
    }
}

const DEFINITION_FIELDS: &[&str] = &[
    "id",
    "name",
    "enabled",
    "source",
    "severity",
    "message",
    "onDelayMs",
    "offDelayMs",
    "ackMode",
    "labels",
];
const BIT_SOURCE_FIELDS: &[&str] = &["kind", "tag", "activeWhen", "bit"];

struct Reader<'p> {
    index: usize,
    id: Option<String>,
    problems: &'p mut Vec<Problem>,
}

impl Reader<'_> {
    fn problem(&mut self, field: &str, code: &'static str, message: impl Into<String>) {
        self.problems.push(Problem {
            index: self.index,
            id: self.id.clone(),
            field: field.to_owned(),
            code,
            message: message.into(),
        });
    }

    fn definition(&mut self, value: &Value) -> Option<Definition> {
        let Some(object) = value.as_object() else {
            self.problem("", "not_object", "定義はオブジェクトにしてください");
            return None;
        };
        let before = self.problems.len();
        // 先に id を読む（ほかの誤りにも id を添えるため）。
        let id = self.required_string(object, "id");
        if let Some(id) = &id {
            if id.chars().count() > MAX_ID_CHARS {
                self.problem(
                    "id",
                    "too_long",
                    format!("警報の id は {MAX_ID_CHARS} 文字までです"),
                );
            }
            self.id = Some(id.clone());
        }
        for key in object.keys() {
            if !DEFINITION_FIELDS.contains(&key.as_str()) {
                self.problem(key, "unknown_field", format!("知らない欄 {key} です"));
            }
        }
        let name = self.required_string(object, "name");
        let enabled = match object.get("enabled") {
            None => {
                self.problem("enabled", "missing", "enabled がありません");
                None
            }
            Some(Value::Bool(enabled)) => Some(*enabled),
            Some(_) => {
                self.problem("enabled", "invalid_type", "enabled は真偽値にしてください");
                None
            }
        };
        let source = self.source(object.get("source"));
        let severity = match object.get("severity") {
            None => {
                self.problem("severity", "missing", "severity がありません");
                None
            }
            Some(value) => match serde_json::from_value::<Severity>(value.clone()) {
                Ok(severity) => Some(severity),
                Err(_) => {
                    self.problem(
                        "severity",
                        "invalid_value",
                        "severity は high・medium・low のどれかにしてください",
                    );
                    None
                }
            },
        };
        let message = match object.get("message") {
            None => None,
            Some(Value::String(message)) => Some(message.clone()),
            Some(_) => {
                self.problem("message", "invalid_type", "message は文字列にしてください");
                None
            }
        };
        let on_delay_ms = self.delay(object, "onDelayMs");
        let off_delay_ms = self.delay(object, "offDelayMs");
        let ack_mode = match object.get("ackMode") {
            None => Some(AckMode::Manual),
            Some(value) => match serde_json::from_value::<AckMode>(value.clone()) {
                Ok(mode) => Some(mode),
                Err(_) => {
                    self.problem(
                        "ackMode",
                        "invalid_value",
                        "ackMode は manual・autoOnReturn・none・noneWithSound のどれかにしてください",
                    );
                    None
                }
            },
        };
        let labels = self.labels(object);
        if self.problems.len() > before {
            return None;
        }
        let (id, name, enabled, source, severity, on_delay_ms, off_delay_ms, ack_mode) = (
            id?,
            name?,
            enabled?,
            source?,
            severity?,
            on_delay_ms?,
            off_delay_ms?,
            ack_mode?,
        );
        let spec = ConditionSpec {
            source,
            on_delay_ms,
            off_delay_ms,
            ack_mode,
        };
        if let Err(err) = spec.validate() {
            self.problem("", "invalid_value", err.to_string());
            return None;
        }
        Some(Definition {
            id,
            enabled,
            spec,
            display: DisplayInfo {
                message: message.unwrap_or_else(|| name.clone()),
                name,
                severity,
                labels,
            },
        })
    }

    fn required_string(&mut self, object: &Map<String, Value>, key: &str) -> Option<String> {
        match object.get(key) {
            None => {
                self.problem(key, "missing", format!("{key} がありません"));
                None
            }
            Some(Value::String(text)) if text.is_empty() => {
                self.problem(key, "empty", format!("{key} が空です"));
                None
            }
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => {
                self.problem(key, "invalid_type", format!("{key} は文字列にしてください"));
                None
            }
        }
    }

    fn delay(&mut self, object: &Map<String, Value>, key: &str) -> Option<u64> {
        match object.get(key) {
            None => Some(0),
            Some(Value::Number(number)) => match number.as_u64() {
                Some(ms) if ms <= MAX_DELAY_MS => Some(ms),
                _ => {
                    self.problem(
                        key,
                        "out_of_range",
                        format!("{key} は 0〜{MAX_DELAY_MS} の整数（ミリ秒）にしてください"),
                    );
                    None
                }
            },
            Some(_) => {
                self.problem(key, "invalid_type", format!("{key} は数にしてください"));
                None
            }
        }
    }

    /// 分類キーを読む。誤りは全部積む（呼び手は誤りがあれば定義を捨てる）。形の違うキーは
    /// 欄の名前に入れず（長いキーで応答を膨らませないため）、説明には先頭だけを出す。
    fn labels(&mut self, object: &Map<String, Value>) -> BTreeMap<String, String> {
        let mut labels = BTreeMap::new();
        let entries = match object.get("labels") {
            None => return labels,
            Some(Value::Object(entries)) => entries,
            Some(_) => {
                self.problem(
                    "labels",
                    "invalid_type",
                    "labels はオブジェクトにしてください",
                );
                return labels;
            }
        };
        if entries.len() > MAX_LABELS {
            self.problem(
                "labels",
                "out_of_range",
                format!("labels は {MAX_LABELS} 個までです"),
            );
        }
        for (key, value) in entries {
            let (field, name) = if is_label_key(key) {
                (format!("labels.{key}"), format!("labels.{key}"))
            } else {
                let mut short: String = key.chars().take(MAX_LABEL_KEY_CHARS).collect();
                if short.len() < key.len() {
                    short.push('…');
                }
                self.problem(
                    "labels",
                    "invalid_value",
                    format!(
                        "labels のキー {short:?} は使えません。英字で始め、英数字・_・- で {MAX_LABEL_KEY_CHARS} 文字までにしてください"
                    ),
                );
                ("labels".to_owned(), format!("labels のキー {short:?} の値"))
            };
            match value {
                Value::String(value) => match label_value_error(value) {
                    Some((code, message)) => {
                        self.problem(&field, code, format!("{name} {message}"));
                    }
                    None => {
                        labels.insert(key.clone(), value.clone());
                    }
                },
                _ => self.problem(
                    &field,
                    "invalid_type",
                    format!("{name} は文字列にしてください"),
                ),
            }
        }
        labels
    }

    fn source(&mut self, value: Option<&Value>) -> Option<Source> {
        let Some(value) = value else {
            self.problem("source", "missing", "source がありません");
            return None;
        };
        let Some(object) = value.as_object() else {
            self.problem(
                "source",
                "invalid_type",
                "source はオブジェクトにしてください",
            );
            return None;
        };
        match object.get("kind").and_then(Value::as_str) {
            Some("bit") => {}
            Some("threshold") => {
                self.problem(
                    "source.kind",
                    "unsupported",
                    "上下限（threshold）は第 1 段階では受けません（警報ビットだけ）",
                );
                return None;
            }
            Some(_) => {
                self.problem(
                    "source.kind",
                    "invalid_value",
                    "source.kind は bit にしてください",
                );
                return None;
            }
            None => {
                self.problem("source.kind", "missing", "source.kind がありません");
                return None;
            }
        }
        let before = self.problems.len();
        for key in object.keys() {
            if !BIT_SOURCE_FIELDS.contains(&key.as_str()) {
                self.problem(
                    &format!("source.{key}"),
                    "unknown_field",
                    format!("知らない欄 source.{key} です"),
                );
            }
        }
        let tag = match object.get("tag") {
            None => {
                self.problem("source.tag", "missing", "source.tag がありません");
                None
            }
            Some(Value::String(tag)) if tag.is_empty() => {
                self.problem("source.tag", "empty", "source.tag が空です");
                None
            }
            Some(Value::String(tag)) => Some(tag.clone()),
            Some(_) => {
                self.problem(
                    "source.tag",
                    "invalid_type",
                    "source.tag は文字列にしてください",
                );
                None
            }
        };
        let active_when = match object.get("activeWhen") {
            None => {
                self.problem(
                    "source.activeWhen",
                    "missing",
                    "source.activeWhen がありません",
                );
                None
            }
            Some(Value::Bool(active_when)) => Some(*active_when),
            Some(_) => {
                self.problem(
                    "source.activeWhen",
                    "invalid_type",
                    "source.activeWhen は真偽値にしてください",
                );
                None
            }
        };
        let bit = match object.get("bit") {
            None => None,
            Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
                let bit = number
                    .as_u64()
                    .and_then(|bit| u8::try_from(bit).ok())
                    .filter(|bit| *bit <= MAX_BIT_INDEX);
                if bit.is_none() {
                    self.problem(
                        "source.bit",
                        "out_of_range",
                        format!("source.bit は 0〜{MAX_BIT_INDEX} にしてください"),
                    );
                }
                bit
            }
            Some(_) => {
                self.problem(
                    "source.bit",
                    "invalid_type",
                    "source.bit は整数にしてください",
                );
                None
            }
        };
        if self.problems.len() > before {
            return None;
        }
        Some(Source::Bit {
            tag: tag?,
            active_when: active_when?,
            bit,
        })
    }
}

/// 適用済みの版（Project の id・revision・hash）と、適用した時刻・人。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedVersion {
    pub project_id: String,
    pub revision: u64,
    pub hash: String,
    pub applied_at_ms: i64,
    /// 適用した人の利用者名（[`seed`] で書いた行は `None`）。
    pub applied_by: Option<String>,
    /// 適用の世代: 写しが変わるたびに 1 増える数（`unchanged` では変えない。最初の適用は 1）。
    /// 競合を見つける `ETag` はこの数から作る（[`AppliedVersion::etag`]）。
    pub generation: u64,
}

impl AppliedVersion {
    /// `ETag`（強い entity tag）: `"<履歴の id>-<適用の世代>-<hash の先頭 16 桁>"`。
    ///
    /// 競合の検出は適用の世代で行う（2026-12-09、PR #1490 のオーナーのレビュー）。hash だけ
    /// では、同じ定義で revision だけ進めた適用の後にも前の `ETag` が通り、前の版の内容に
    /// 戻すと前の `ETag` がまた通る。世代は適用ごとに必ず増えるので、適用のたびに `ETag` は
    /// 前のどれとも違う。ただし世代は DB の中の数なので、DB の復元（`restore`）の後には同じ
    /// 番号が別の適用に再び振られうる。復元で必ず新しくなる履歴の id（`history.history_id`）を
    /// 頭に付け、復元の前の `ETag` を通さない（ふつうの再起動では履歴の id は変わらない）。
    /// hash の先頭は読む人が中身の目印にするためだけに添える（内容の照合は本文の `hash`）。
    pub fn etag(&self, history_id: &str) -> String {
        let prefix: String = self.hash.chars().take(16).collect();
        format!("\"{history_id}-{}-{prefix}\"", self.generation)
    }
}

/// 適用済みの写し（`applied_definitions` の 1 行）。
#[derive(Debug, Clone, PartialEq)]
pub struct AppliedRecord {
    pub version: AppliedVersion,
    /// 定義の列（受けたときの JSON。正規化した形で保存している）。
    pub document: Vec<Value>,
    pub definitions: Vec<Definition>,
}

impl AppliedRecord {
    /// 判定する定義（`enabled` のもの）と表示の情報。
    pub fn evaluated(
        &self,
    ) -> (
        BTreeMap<String, ConditionSpec>,
        BTreeMap<String, DisplayInfo>,
    ) {
        evaluated(&self.definitions)
    }
}

/// 判定する定義（`enabled` のもの）と、その表示の情報。
pub fn evaluated(
    definitions: &[Definition],
) -> (
    BTreeMap<String, ConditionSpec>,
    BTreeMap<String, DisplayInfo>,
) {
    let mut specs = BTreeMap::new();
    let mut display = BTreeMap::new();
    for definition in definitions.iter().filter(|d| d.enabled) {
        specs.insert(definition.id.clone(), definition.spec.clone());
        display.insert(definition.id.clone(), definition.display.clone());
    }
    (specs, display)
}

/// 適用済みの写しを読めない。
#[derive(Debug, thiserror::Error)]
pub enum DefinitionsError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("適用済みの定義（hub_id {hub_id}）を読めません: {message}")]
    Corrupt { hub_id: String, message: String },
    #[error("定義が正しくありません: {0}")]
    Invalid(String),
}

/// `applied_definitions` の 1 行（project_id・revision・hash・body・applied_by・applied_at_ms・
/// apply_generation）。
type AppliedRow = (String, i64, String, String, Option<String>, i64, i64);

/// `hub_id` の適用済みの写しを読む（無ければ `None`＝未適用）。
pub async fn load_applied(
    pool: &SqlitePool,
    hub_id: &str,
) -> Result<Option<AppliedRecord>, DefinitionsError> {
    let row: Option<AppliedRow> = sqlx::query_as(
        "SELECT project_id, revision, definition_hash, body, applied_by, applied_at_ms, \
         apply_generation FROM applied_definitions WHERE hub_id = ?",
    )
    .bind(hub_id)
    .fetch_optional(pool)
    .await
    .map_err(StoreError::from)?;
    let Some((project_id, revision, hash, body, applied_by, applied_at_ms, generation)) = row
    else {
        return Ok(None);
    };
    let corrupt = |message: String| DefinitionsError::Corrupt {
        hub_id: hub_id.to_owned(),
        message,
    };
    let document: Vec<Value> =
        serde_json::from_str(&body).map_err(|err| corrupt(err.to_string()))?;
    let definitions =
        parse_definitions(&document).map_err(|problems| corrupt(format!("{problems:?}")))?;
    Ok(Some(AppliedRecord {
        version: AppliedVersion {
            project_id,
            revision: u64::try_from(revision).map_err(|err| corrupt(err.to_string()))?,
            hash,
            applied_at_ms,
            applied_by,
            generation: u64::try_from(generation).map_err(|err| corrupt(err.to_string()))?,
        },
        document,
        definitions,
    }))
}

/// 試験と手元の確かめ用: 警報サーバーを止めた状態で、データのフォルダの DB に適用済みの
/// 写しを直接書く（イベント・condition の終わりは書かない。動いている警報サーバーへの適用は
/// `PUT /api/v1/definitions/{hubId}`）。`definitions` は定義の列（JSON の配列）。
pub async fn seed(
    data_dir: &Path,
    hub_id: &str,
    project_id: &str,
    revision: u64,
    definitions: &Value,
) -> Result<AppliedVersion, DefinitionsError> {
    let Some(items) = definitions.as_array() else {
        return Err(DefinitionsError::Invalid(
            "定義の列は配列にしてください".into(),
        ));
    };
    parse_definitions(items)
        .map_err(|problems| DefinitionsError::Invalid(format!("{problems:?}")))?;
    let canonical =
        canonical_json(definitions).map_err(|err| DefinitionsError::Invalid(err.to_string()))?;
    let mut version = AppliedVersion {
        project_id: project_id.to_owned(),
        revision,
        hash: hash_of(&canonical),
        applied_at_ms: store::now_ms(),
        applied_by: None,
        generation: 1,
    };
    std::fs::create_dir_all(data_dir).map_err(|err| DefinitionsError::Invalid(err.to_string()))?;
    let pool = store::open(data_dir).await?;
    // 書き直すたびに適用の世代を進める（前の `ETag` を使い回さない）。
    let written: Result<i64, StoreError> = sqlx::query_scalar(
        "INSERT INTO applied_definitions \
         (hub_id, project_id, revision, definition_hash, body, applied_by, applied_at_ms, \
         apply_generation) \
         VALUES (?, ?, ?, ?, ?, NULL, ?, 1) \
         ON CONFLICT (hub_id) DO UPDATE SET project_id = excluded.project_id, \
         revision = excluded.revision, definition_hash = excluded.definition_hash, \
         body = excluded.body, applied_by = NULL, applied_by_account_id = NULL, \
         applied_by_account_uid = NULL, applied_at_ms = excluded.applied_at_ms, \
         apply_generation = applied_definitions.apply_generation + 1 \
         RETURNING apply_generation",
    )
    .bind(hub_id)
    .bind(project_id)
    .bind(i64::try_from(revision).map_err(|err| DefinitionsError::Invalid(err.to_string()))?)
    .bind(&version.hash)
    .bind(&canonical)
    .bind(version.applied_at_ms)
    .fetch_one(&pool)
    .await
    .map_err(StoreError::from);
    pool.close().await;
    version.generation =
        u64::try_from(written?).map_err(|err| DefinitionsError::Invalid(err.to_string()))?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bit(id: &str, tag: &str) -> Value {
        json!({
            "id": id,
            "name": format!("警報 {id}"),
            "enabled": true,
            "source": { "kind": "bit", "tag": tag, "activeWhen": true },
            "severity": "high",
        })
    }

    #[test]
    fn the_hash_does_not_depend_on_the_order_of_keys_or_the_spelling_of_numbers() {
        let a: Value = serde_json::from_str(
            r#"[{"id":"a1","name":"炉","enabled":true,"source":{"kind":"bit","tag":"T1","activeWhen":true},"severity":"high","onDelayMs":1000}]"#,
        )
        .unwrap();
        let b: Value = serde_json::from_str(
            r#"[ { "severity" : "high", "onDelayMs" : 1000.0, "source" : { "activeWhen" : true, "tag" : "T1", "kind" : "bit" }, "enabled" : true, "name" : "炉", "id" : "a1" } ]"#,
        )
        .unwrap();
        let ha = definitions_hash(a.as_array().unwrap()).unwrap();
        let hb = definitions_hash(b.as_array().unwrap()).unwrap();
        assert_eq!(ha, hb);
        assert!(is_hash(&ha));
        assert_eq!(
            canonical_json(&a).unwrap(),
            r#"[{"enabled":true,"id":"a1","name":"炉","onDelayMs":1000,"severity":"high","source":{"activeWhen":true,"kind":"bit","tag":"T1"}}]"#
        );
        // 別の実装（temp-scada）と突き合わせる見本: この正規化した列の SHA-256。
        assert_eq!(
            ha,
            "a49738f4fe953633a60d2ecf783e51a32b582c9897398070a71e9e2ae9affef7"
        );
        // 配列の並びは意味を持つ。
        let c = json!([bit("a1", "T1"), bit("a2", "T2")]);
        let d = json!([bit("a2", "T2"), bit("a1", "T1")]);
        assert_ne!(
            definitions_hash(c.as_array().unwrap()).unwrap(),
            definitions_hash(d.as_array().unwrap()).unwrap()
        );
    }

    #[test]
    fn numbers_and_strings_are_written_like_javascript() {
        let cases: &[(&str, &str)] = &[
            ("1.0", "1"),
            ("-0.0", "0"),
            ("0.5", "0.5"),
            ("123.456", "123.456"),
            ("1e21", "1e+21"),
            ("1.5e21", "1.5e+21"),
            ("1e20", "100000000000000000000"),
            ("0.000001", "0.000001"),
            ("1e-7", "1e-7"),
            ("-2.5e-8", "-2.5e-8"),
            ("9007199254740991", "9007199254740991"),
            ("-9007199254740991", "-9007199254740991"),
        ];
        for (input, expected) in cases {
            let value: Value = serde_json::from_str(input).unwrap();
            assert_eq!(&canonical_json(&value).unwrap(), expected, "{input}");
        }
        let too_big: Value = serde_json::from_str("9007199254740992").unwrap();
        assert!(canonical_json(&too_big).is_err());
        let text = json!("a\"b\\c\n\u{1}/日本\t\u{8}\u{c}\r");
        assert_eq!(
            canonical_json(&text).unwrap(),
            r#""a\"b\\c\n\u0001/日本\t\b\f\r""#
        );
        // 鍵は UTF-16 の順（"\u{e000}" は U+E000、"😀" はサロゲート U+D83D から始まるので先）。
        let keys = json!({ "\u{e000}": 1, "😀": 2, "b": 3, "a": 4 });
        assert_eq!(
            canonical_json(&keys).unwrap(),
            "{\"a\":4,\"b\":3,\"😀\":2,\"\u{e000}\":1}"
        );
    }

    #[test]
    fn a_valid_list_is_read_with_defaults() {
        let list = json!([
            bit("a1", "T1"),
            {
                "id": "a2", "name": "N2", "enabled": false, "severity": "low",
                "source": { "kind": "bit", "tag": "T2", "activeWhen": false },
                "message": "M2", "onDelayMs": 5, "offDelayMs": 600000, "ackMode": "autoOnReturn"
            }
        ]);
        let definitions = parse_definitions(list.as_array().unwrap()).unwrap();
        assert_eq!(
            definitions[0].display.message, "警報 a1",
            "message が無ければ name"
        );
        assert_eq!(definitions[0].spec.ack_mode, AckMode::Manual);
        assert_eq!(definitions[0].spec.on_delay_ms, 0);
        assert!(!definitions[1].enabled);
        assert_eq!(definitions[1].spec.ack_mode, AckMode::AutoOnReturn);
        assert_eq!(definitions[1].spec.off_delay_ms, 600_000);
        assert_eq!(definitions[1].display.severity, Severity::Low);
        let (specs, display) = evaluated(&definitions);
        assert_eq!(specs.keys().collect::<Vec<_>>(), ["a1"]);
        assert_eq!(display["a1"].name, "警報 a1");
    }

    #[test]
    fn labels_are_read_and_checked() {
        let with = |labels: Value| {
            let mut definition = bit("a", "T1");
            definition["labels"] = labels;
            definition
        };
        let read =
            |labels: Value| parse_definitions(&[with(labels)]).map(|d| d[0].display.labels.clone());
        let errors = |labels: Value| {
            read(labels)
                .unwrap_err()
                .into_iter()
                .map(|p| (p.field, p.code))
                .collect::<Vec<_>>()
        };
        let one = |field: &str, code: &'static str| vec![(field.to_owned(), code)];

        // 省略と {} は同じく空。
        let omitted = parse_definitions(&[bit("a", "T1")]).unwrap();
        assert!(omitted[0].display.labels.is_empty());
        assert!(read(json!({})).unwrap().is_empty());
        let labels = read(json!({ "process": "前 処理,1", "Process": "x", "a_b-1": "A-01" }));
        assert_eq!(labels.unwrap().len(), 3);

        for bad in [json!(null), json!([]), json!("x"), json!(1)] {
            assert_eq!(errors(bad), one("labels", "invalid_type"));
        }
        // キー。
        assert!(read(json!({ "k".repeat(32): "v" })).is_ok());
        for key in [
            "",
            "1a",
            "_a",
            "a.b",
            "a\"b",
            "a b",
            "工程",
            &"k".repeat(33),
        ] {
            assert_eq!(errors(json!({ key: "v" })), one("labels", "invalid_value"));
        }
        // 長いキーは説明で切り詰め、欄の名前にも入れない。
        let problems = read(json!({ "k".repeat(1000): 1 })).unwrap_err();
        assert_eq!(problems.len(), 2);
        assert!(problems
            .iter()
            .all(|p| p.field == "labels" && p.message.chars().count() < 120));
        // 値。
        assert!(read(json!({ "k": "あ".repeat(64) })).is_ok());
        for (value, code) in [
            (json!(""), "empty"),
            (json!("あ".repeat(65)), "too_long"),
            (json!("a\nb"), "invalid_value"),
            (json!(" a"), "invalid_value"),
            (json!("a\u{3000}"), "invalid_value"),
            (json!(1), "invalid_type"),
            (json!(null), "invalid_type"),
        ] {
            assert_eq!(errors(json!({ "k": value })), one("labels.k", code));
        }
        // 数。
        let many = |n: usize| {
            Value::Object(
                (0..n)
                    .map(|i| (format!("k{i:02}"), json!("v")))
                    .collect::<Map<_, _>>(),
            )
        };
        assert_eq!(read(many(16)).unwrap().len(), 16);
        assert_eq!(errors(many(17)), one("labels", "out_of_range"));
        // 1 件の定義の誤りは全部出す。
        let mut definition = with(json!({ "a": "", "b": 1 }));
        definition["name"] = json!("");
        let problems = parse_definitions(&[definition]).unwrap_err();
        assert_eq!(problems.len(), 3, "{problems:?}");

        // 版の hash は labels で変わる（無い定義の hash は欄を足す前と同じ。固定値の試験が見る）。
        let plain = definitions_hash(&[bit("a", "T1")]).unwrap();
        let labelled = definitions_hash(&[with(json!({ "k": "v" }))]).unwrap();
        assert_ne!(plain, labelled);
    }

    #[test]
    fn a_word_bit_is_read_and_checked() {
        let with_bit = |bit: Value| {
            json!([{
                "id": "a1", "name": "x", "enabled": true, "severity": "high",
                "source": { "kind": "bit", "tag": "W", "activeWhen": true, "bit": bit },
            }])
        };
        for bit in [0, 15, 31] {
            let definitions = parse_definitions(with_bit(json!(bit)).as_array().unwrap()).unwrap();
            assert_eq!(
                definitions[0].spec.source,
                Source::Bit {
                    tag: "W".into(),
                    active_when: true,
                    bit: Some(bit),
                }
            );
        }
        for (bit, code) in [
            (json!(32), "out_of_range"),
            (json!(256), "out_of_range"),
            (json!(-1), "out_of_range"),
            (json!(1.5), "invalid_type"),
            (json!(3.0), "invalid_type"),
            (json!("3"), "invalid_type"),
            (Value::Null, "invalid_type"),
        ] {
            let problems =
                parse_definitions(with_bit(bit.clone()).as_array().unwrap()).unwrap_err();
            let summary: Vec<(&str, &str)> = problems
                .iter()
                .map(|p| (p.field.as_str(), p.code))
                .collect();
            assert_eq!(summary, [("source.bit", code)], "{bit}");
        }
    }

    #[test]
    fn enabled_definitions_must_not_mix_a_tag_with_and_without_a_bit() {
        let definition = |id: &str, tag: &str, number: Option<u8>, enabled: bool| {
            let mut value = bit(id, tag);
            value["enabled"] = json!(enabled);
            if let Some(number) = number {
                value["source"]["bit"] = json!(number);
            }
            value
        };
        let parse = |list: Vec<Value>| parse_definitions(&list);

        let problems = parse(vec![
            definition("b0", "W", Some(0), true),
            definition("plain", "W", None, true),
            definition("b1", "W", Some(1), true),
        ])
        .unwrap_err();
        let summary: Vec<(usize, Option<&str>, &str, &str)> = problems
            .iter()
            .map(|p| (p.index, p.id.as_deref(), p.field.as_str(), p.code))
            .collect();
        assert_eq!(
            summary,
            [
                (0, Some("b0"), "source.bit", "conflict"),
                (2, Some("b1"), "source.bit", "conflict"),
            ]
        );
        assert!(problems.iter().all(|p| p.message.contains("「plain」")));

        // どちらかが無効なら通る。
        for (plain, with_bit) in [(false, true), (true, false)] {
            assert!(parse(vec![
                definition("plain", "W", None, plain),
                definition("b0", "W", Some(0), with_bit),
            ])
            .is_ok());
        }
        // 全部 bit ありなら通る。
        assert!(parse(vec![
            definition("b0", "W", Some(0), true),
            definition("b1", "W", Some(1), true),
        ])
        .is_ok());
        // 別のタグなら通る。
        assert!(parse(vec![
            definition("plain", "T", None, true),
            definition("b0", "W", Some(0), true),
        ])
        .is_ok());
    }

    #[test]
    fn every_problem_is_reported_with_the_alarm_and_the_field() {
        let list = json!([
            bit("a1", "T1"),
            bit("a1", "T2"),
            { "id": "", "name": "x", "enabled": true, "severity": "high",
              "source": { "kind": "bit", "tag": "T", "activeWhen": true } },
            { "id": "a3", "name": "x", "enabled": "yes", "severity": "urgent",
              "source": { "kind": "bit", "tag": "", "activeWhen": 1 },
              "onDelayMs": -1, "offDelayMs": 600001, "ackMode": "later", "priority": 2 },
            { "id": "a4", "name": "x", "enabled": true, "severity": "high",
              "source": { "kind": "threshold", "tag": "T", "limits": {} } },
            "not an object"
        ]);
        let problems = parse_definitions(list.as_array().unwrap()).unwrap_err();
        let summary: Vec<(usize, Option<&str>, &str, &str)> = problems
            .iter()
            .map(|p| (p.index, p.id.as_deref(), p.field.as_str(), p.code))
            .collect();
        assert_eq!(
            summary,
            [
                (1, Some("a1"), "id", "duplicate"),
                (2, None, "id", "empty"),
                (3, Some("a3"), "priority", "unknown_field"),
                (3, Some("a3"), "enabled", "invalid_type"),
                (3, Some("a3"), "source.tag", "empty"),
                (3, Some("a3"), "source.activeWhen", "invalid_type"),
                (3, Some("a3"), "severity", "invalid_value"),
                (3, Some("a3"), "onDelayMs", "out_of_range"),
                (3, Some("a3"), "offDelayMs", "out_of_range"),
                (3, Some("a3"), "ackMode", "invalid_value"),
                (4, Some("a4"), "source.kind", "unsupported"),
                (5, None, "", "not_object"),
            ]
        );
    }
}
