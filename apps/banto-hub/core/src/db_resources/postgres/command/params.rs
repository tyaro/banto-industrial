//! JSON 型を暗黙変換せず検査し、列と同じ順のバインド値に変換する。
use super::{Column, Definition, Value};
use chrono::{DateTime, Datelike, Timelike};
use std::borrow::Cow;

pub(super) type Params<'a> = Vec<Option<Cow<'a, str>>>;

pub(super) fn parse<'a>(d: &Definition, body: &'a Value) -> Option<Params<'a>> {
    let values = body.get("values")?.as_object()?;
    if values.len() != d.columns.iter().filter(|c| c.role == "value").count()
        || body.get("recordName")?.as_str()? != d.record_name.as_deref()?
    {
        return None;
    }
    let mut result = Vec::with_capacity(d.columns.len());
    for c in &d.columns {
        let value = if c.role == "value" {
            values.get(&c.name)?
        } else {
            body.get(&c.role)?
        };
        if value.is_null() && c.nullable {
            result.push(None);
        } else {
            result.push(Some(parameter(c, value)?));
        }
    }
    Some(result)
}

fn parameter<'a>(c: &Column, v: &'a Value) -> Option<Cow<'a, str>> {
    Some(match c.data_type.as_str() {
        "bool" => Cow::Borrowed(if v.as_bool()? { "true" } else { "false" }),
        "int16" => Cow::Owned(i16::try_from(v.as_i64()?).ok()?.to_string()),
        "int32" => Cow::Owned(i32::try_from(v.as_i64()?).ok()?.to_string()),
        "int64" => {
            let s = v.as_str()?;
            if s.parse::<i64>().ok()?.to_string() != s {
                return None;
            }
            Cow::Borrowed(s)
        }
        "string" => {
            let s = v.as_str()?;
            if s.contains('\0')
                || s.len() > c.max_bytes? as usize
                || (c.role == "batchId" && s.is_empty())
            {
                return None;
            }
            Cow::Borrowed(s)
        }
        "timestamp" => {
            let s = v.as_str()?;
            if !timestamp(s) {
                return None;
            }
            Cow::Borrowed(s)
        }
        "decimal" => {
            let s = v.as_str()?;
            if !decimal(s, c.precision?, c.scale?) {
                return None;
            }
            Cow::Borrowed(s)
        }
        "float32" => {
            let n = v.as_f64()?;
            let f = n as f32;
            if !f.is_finite() || (n != 0.0 && f == 0.0) {
                return None;
            }
            Cow::Owned(f.to_string())
        }
        "float64" => Cow::Owned(v.as_f64()?.to_string()),
        _ => return None,
    })
}

// PostgreSQL 側で丸めやタイムゾーン変換が発生する表記を通さない。
// chrono が受理するうるう秒と西暦 0 年も PostgreSQL では同じ値を保持できない。
fn timestamp(s: &str) -> bool {
    let Some(raw) = s.strip_suffix('Z') else {
        return false;
    };
    let b = raw.as_bytes();
    if !(19..=26).contains(&b.len())
        || b[10] != b'T'
        || (b.len() != 19
            && (b.len() == 20 || b[19] != b'.' || !b[20..].iter().all(u8::is_ascii_digit)))
    {
        return false;
    }
    DateTime::parse_from_rfc3339(s)
        .is_ok_and(|t| t.year() > 0 && t.second() < 60 && t.nanosecond() < 1_000_000_000)
}

fn decimal(s: &str, precision: u32, scale: u32) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (whole, frac) = match s.split_once('.') {
        Some((_, "")) => return false,
        Some(parts) => parts,
        None => (s, ""),
    };
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
        && whole.trim_start_matches('0').len() <= precision.saturating_sub(scale) as usize
        && frac.len() <= scale as usize
}
