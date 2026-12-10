//! The label address grammar `@name` (#1501 段 ②-a,
//! docs/hub/driver/native-slmp-label-design.md §2).
//!
//! A tag whose address starts with `@` is an iQ-R global label (read by the
//! 041C command from 段 ②-b on). The grammar follows the WASM driver's, so a
//! tag spelled for the WASM driver is accepted unchanged:
//!
//! - the name as written (case and non-ASCII kept), struct members with `.`,
//!   an element subscript `[i]` per segment (decimal; up to three dimensions,
//!   `,` separated: `@M[1,2]`);
//! - the canonical form drops the leading zeros of a subscript
//!   (`@Arr[03]` -> `@Arr[3]`); nothing else is rewritten;
//! - refused: `@` alone, whitespace / control characters / `*`, an empty
//!   segment (`@A..B`, `@A[]`, a leading or trailing `.`), four or more
//!   dimensions, a bit specification (an all-digit last segment, `@X.3`),
//!   and non-decimal or negative subscripts.
//!
//! This module only parses and moves subscripts. The device grammar
//! (`banto_plc::Address::parse_slmp`) is not involved: `base.rs` sends only
//! text that starts with `@` here. Comparing two labels for overlap uses
//! [`compare_key`] (design §2.3), never the canonical itself.

use std::fmt;

/// The prefix of a label address.
pub(crate) const PREFIX: char = '@';

/// Why a label tag is in no read step before 段 ②-b (041C) lands. Also the
/// reason `unplanned_reason` reports.
pub(crate) const NOT_READABLE_YET: &str = "ラベルの読出しは次の段で対応します";

/// The item error of a write to a label: label writes (141B) come in 段 ③.
pub(crate) const NOT_WRITABLE_YET: &str = "ラベルへの書込みはまだ対応していません（#1501 段 ③）";

/// Dimensions a subscript may have.
const MAX_DIMENSIONS: usize = 3;

/// One `name` or `name[i,j]` between two `.`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Segment {
    name: String,
    subscripts: Vec<u32>,
}

/// A parsed label; [`fmt::Display`] is the canonical form (with the `@`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Label {
    segments: Vec<Segment>,
}

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("@")?;
        for (i, segment) in self.segments.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            f.write_str(&segment.name)?;
            if !segment.subscripts.is_empty() {
                let list: Vec<String> = segment.subscripts.iter().map(u32::to_string).collect();
                write!(f, "[{}]", list.join(","))?;
            }
        }
        Ok(())
    }
}

/// Whether `text` is a label address (starts with `@`, outer blanks ignored).
pub(crate) fn is_label(text: &str) -> bool {
    text.trim().starts_with(PREFIX)
}

/// Parse `@name`. The error is a Japanese message for the person who typed it.
pub(crate) fn parse(text: &str) -> Result<Label, String> {
    let text = text.trim();
    let Some(body) = text.strip_prefix(PREFIX) else {
        return Err(format!("ラベルは「@名前」の形で書きます（{text:?}）"));
    };
    if body.is_empty() {
        return Err("「@」の後にラベル名を書いてください（例: @Tank1.Level）".to_owned());
    }
    if let Some(c) = body
        .chars()
        .find(|c| c.is_whitespace() || c.is_control() || *c == '*')
    {
        return Err(format!(
            "ラベル {text:?} に使えない文字 {c:?} があります（空白・制御文字・「*」は使えません）"
        ));
    }
    let mut segments = Vec::new();
    for part in body.split('.') {
        segments.push(parse_segment(text, part)?);
    }
    // 041C has no bit specification: `@X.3` would otherwise read like one.
    let last = segments.last().expect("split yields at least one part");
    if last.subscripts.is_empty() && last.name.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "ラベル {text:?} の最後が数字だけです。ビット指定（「.3」）はラベルでは使えません"
        ));
    }
    Ok(Label { segments })
}

fn parse_segment(text: &str, part: &str) -> Result<Segment, String> {
    if part.is_empty() {
        return Err(format!(
            "ラベル {text:?} に空の区切りがあります（「..」や先頭・末尾の「.」は使えません）"
        ));
    }
    let (name, subscripts) = match part.find('[') {
        None => (part, Vec::new()),
        Some(open) => {
            let Some(inner) = part[open + 1..].strip_suffix(']') else {
                return Err(format!(
                    "ラベル {text:?} の添字は「名前[添字]」の形で、「]」で終わらせてください"
                ));
            };
            (&part[..open], parse_subscripts(text, inner)?)
        }
    };
    if name.is_empty() {
        return Err(format!("ラベル {text:?} に名前の無い区切りがあります"));
    }
    if name.contains(['[', ']']) {
        return Err(format!(
            "ラベル {text:?} の「[」「]」の使い方が正しくありません（添字は 1 つの区切りに 1 組です）"
        ));
    }
    Ok(Segment {
        name: name.to_owned(),
        subscripts,
    })
}

fn parse_subscripts(text: &str, inner: &str) -> Result<Vec<u32>, String> {
    if inner.is_empty() {
        return Err(format!("ラベル {text:?} の添字が空です（[]）"));
    }
    let mut values = Vec::new();
    for item in inner.split(',') {
        if item.is_empty() || !item.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!(
                "ラベル {text:?} の添字 {item:?} は 10 進の 0 以上の整数で書いてください"
            ));
        }
        let value: u32 = item
            .parse()
            .map_err(|_| format!("ラベル {text:?} の添字 {item:?} が大きすぎます"))?;
        values.push(value);
    }
    if values.len() > MAX_DIMENSIONS {
        return Err(format!(
            "ラベル {text:?} の添字は {MAX_DIMENSIONS} 次元までです（{} 次元）",
            values.len()
        ));
    }
    Ok(values)
}

/// The label with the **last subscript anywhere in the name** moved by `n`
/// elements (`@Arr[2].x` +1 -> `@Arr[3].x`, `@M[1,2]` +3 -> `@M[1,5]`;
/// design §2.4). Names without a subscript and results below zero (or above
/// `u32::MAX`) are refused.
pub(crate) fn offset(canonical: &str, n: i64) -> Result<String, String> {
    let mut label = parse(canonical)?;
    let Some(segment) = label
        .segments
        .iter_mut()
        .rev()
        .find(|s| !s.subscripts.is_empty())
    else {
        return Err(format!(
            "ラベル {canonical:?} には添字（[i]）が無いので、{n} 要素先のラベルを算出できません"
        ));
    };
    let last = segment
        .subscripts
        .last_mut()
        .expect("a segment with subscripts has a last one");
    let moved = i64::from(*last).checked_add(n);
    *last = moved.and_then(|m| u32::try_from(m).ok()).ok_or_else(|| {
        format!("ラベル {canonical:?} から {n} 要素先の添字を算出できません（範囲外です）")
    })?;
    Ok(label.to_string())
}

/// The key two labels are compared by for overlap (design §2.3): the
/// canonical with its ASCII letters upper-cased (full-width letters and
/// Japanese are left alone). The tag keeps its own spelling.
#[allow(dead_code)] // the Hub's overlap check does not call into drivers yet
pub(crate) fn compare_key(canonical: &str) -> String {
    canonical.to_ascii_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canon(text: &str) -> String {
        parse(text).unwrap().to_string()
    }

    #[test]
    fn canonical_keeps_the_name_and_drops_leading_zeros() {
        for (text, want) in [
            ("@タンク1.水位", "@タンク1.水位"),
            ("@Tank1.Level", "@Tank1.Level"),
            ("@tank1.level", "@tank1.level"),
            ("@Arr[03]", "@Arr[3]"),
            ("@Arr[0]", "@Arr[0]"),
            ("@Arr[000]", "@Arr[0]"),
            ("@M[01,002]", "@M[1,2]"),
            ("@M[1,2,3]", "@M[1,2,3]"),
            ("@St.Arr[2].x", "@St.Arr[2].x"),
            ("@St[2].Sub.Arr[1]", "@St[2].Sub.Arr[1]"),
            ("  @名前  ", "@名前"),
            ("@A.3.b", "@A.3.b"),
        ] {
            assert_eq!(canon(text), want, "{text}");
        }
    }

    #[test]
    fn malformed_labels_are_refused() {
        for text in [
            "@",
            "@ ",
            "@A B",
            "@A\tB",
            "@A\u{0}B",
            "@A*",
            "@A..B",
            "@.A",
            "@A.",
            "@A[]",
            "@[1]",
            "@A[1",
            "@A1]",
            "@A[1,]",
            "@A[,1]",
            "@A[1,2,3,4]",
            "@A[1][2]",
            "@X.3",
            "@3",
            "@Arr[1].3",
            "@A[-1]",
            "@A[0x1]",
            "@A[1.5]",
            "@A[ 1]",
            "@A[99999999999]",
            "@A[１]",
        ] {
            let message = parse(text).expect_err(text);
            assert!(!message.is_empty(), "{text}");
        }
    }

    #[test]
    fn offset_moves_the_last_subscript_anywhere() {
        assert_eq!(offset("@Arr[2].x", 1).unwrap(), "@Arr[3].x");
        assert_eq!(offset("@M[1,2]", 3).unwrap(), "@M[1,5]");
        assert_eq!(offset("@St[1].Arr[2].x", -2).unwrap(), "@St[1].Arr[0].x");
        assert_eq!(offset("@St[1].Sub.x", 4).unwrap(), "@St[5].Sub.x");
        assert_eq!(offset("@Arr[03]", 1).unwrap(), "@Arr[4]");
        assert_eq!(offset("@Arr[3]", 0).unwrap(), "@Arr[3]");
    }

    #[test]
    fn offset_refuses_no_subscript_and_below_zero() {
        assert!(offset("@Tank1.Level", 1).is_err());
        assert!(offset("@Arr[1]", -2).is_err());
        assert!(offset("@Arr[1,0]", -1).is_err());
        assert!(offset("@Arr[1]", i64::MAX).is_err());
        assert!(offset("@Arr[1]", i64::MIN).is_err());
        assert!(offset("D100", 1).is_err());
    }

    #[test]
    fn compare_key_uppercases_ascii_only() {
        assert_eq!(compare_key("@tank1.level"), compare_key("@Tank1.Level"));
        assert_ne!(compare_key("@ａｂｃ"), compare_key("@ABC"));
        assert_eq!(compare_key("@名前[1]"), "@名前[1]");
    }
}
