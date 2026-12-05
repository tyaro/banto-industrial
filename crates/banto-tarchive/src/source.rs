//! 元（tstore のデータファイル 1 つ）の指し方と、「後から書かれた方」の順序。
//!
//! 元は**ファイル名とファイルの id の組**で見分ける（設計書 §4.3・§7）。tstore の書き手は、
//! 保持の期限で消えた日付へ後から書き込まれると同じ名前でファイルを作り直すので、名前だけでは
//! 前の元と取り違える。id は tstore がファイルを作るときに `tstore_meta` に書く乱数で
//! （`TsReader::file_id`）、id を持たない古いファイルは `None`。`None` と `Some` は別の元。

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};

/// tstore のデータファイルの拡張子（`banto-tstore` の `schema.rs` の `FILE_EXTENSION` と同じ）。
const TSTORE_EXTENSION: &str = "sqlite3";

/// 元のファイル名に入っている日付（tstore の「ローカルの暦日」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl fmt::Display for SourceDate {
    /// `YYYYMMDD`。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}{:02}{:02}", self.year, self.month, self.day)
    }
}

/// 元の指し方が受け付けられない理由。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceRefError {
    /// `YYYYMMDD-NNN.sqlite3` の形でない。
    #[error("tstore のファイル名の形（YYYYMMDD-NNN.sqlite3）ではありません: {0}")]
    FileName(String),
    /// id が 1〜64 桁の小文字の 16 進でない（成果物のファイル名に入れるので形を絞る）。
    #[error("ファイルの id が小文字の 16 進（1〜64 桁）ではありません: {0}")]
    FileId(String),
}

/// `YYYYMMDD-NNN.sqlite3` を日付と連番に分ける。tstore の `parse_data_file_name` と同じ形だけを
/// 受ける（連番はちょうど 3 桁）。
pub fn parse_source_file_name(file_name: &str) -> Option<(SourceDate, u32)> {
    let stem = file_name
        .strip_suffix(TSTORE_EXTENSION)?
        .strip_suffix('.')?;
    let (date, seq) = stem.split_once('-')?;
    let digits = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(date, 8) || !digits(seq, 3) {
        return None;
    }
    let date = SourceDate {
        year: date[0..4].parse().ok()?,
        month: date[4..6].parse().ok()?,
        day: date[6..8].parse().ok()?,
    };
    if !(1..=12).contains(&date.month) || !(1..=31).contains(&date.day) {
        return None;
    }
    Some((date, seq.parse().ok()?))
}

/// 元（tstore のデータファイル 1 つ）を指す。
///
/// 同じ元かどうかは**ファイル名と id** で決まる（[`SourceRef::same_source`]）。
/// `created_at_ms` は tstore の `tstore_meta.created_at_ms`（UTC の epoch ms）で、同じ名前の
/// 元どうしの「後から作られた方」を決めるためだけに持つ（[`cmp_write_order`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawSourceRef", into = "RawSourceRef")]
pub struct SourceRef {
    file_name: String,
    file_id: Option<String>,
    created_at_ms: i64,
    date: SourceDate,
    seq: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSourceRef {
    file_name: String,
    #[serde(deserialize_with = "crate::manifest::required_option")]
    file_id: Option<String>,
    created_at_ms: i64,
}

impl TryFrom<RawSourceRef> for SourceRef {
    type Error = SourceRefError;
    fn try_from(raw: RawSourceRef) -> Result<Self, Self::Error> {
        SourceRef::new(raw.file_name, raw.file_id, raw.created_at_ms)
    }
}

impl From<SourceRef> for RawSourceRef {
    fn from(source: SourceRef) -> Self {
        RawSourceRef {
            file_name: source.file_name,
            file_id: source.file_id,
            created_at_ms: source.created_at_ms,
        }
    }
}

impl SourceRef {
    /// `file_name` は `YYYYMMDD-NNN.sqlite3`、`file_id` は tstore の `TsReader::file_id`
    /// （古いファイルは `None`）、`created_at_ms` は `tstore_meta.created_at_ms`。
    pub fn new(
        file_name: impl Into<String>,
        file_id: Option<String>,
        created_at_ms: i64,
    ) -> Result<Self, SourceRefError> {
        let file_name = file_name.into();
        let Some((date, seq)) = parse_source_file_name(&file_name) else {
            return Err(SourceRefError::FileName(file_name));
        };
        if let Some(id) = &file_id {
            let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
            if id.is_empty() || id.len() > 64 || !id.bytes().all(hex) {
                return Err(SourceRefError::FileId(id.clone()));
            }
        }
        Ok(Self {
            file_name,
            file_id,
            created_at_ms,
            date,
            seq,
        })
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn file_id(&self) -> Option<&str> {
        self.file_id.as_deref()
    }

    pub fn created_at_ms(&self) -> i64 {
        self.created_at_ms
    }

    /// ファイル名の日付。
    pub fn date(&self) -> SourceDate {
        self.date
    }

    /// ファイル名の連番（同じ日の中で、構成の変更のたびに 1 ずつ増える）。
    pub fn seq(&self) -> u32 {
        self.seq
    }

    /// ファイル名から拡張子を除いた部分（`YYYYMMDD-NNN`）。
    pub fn stem(&self) -> &str {
        &self.file_name[..self.file_name.len() - TSTORE_EXTENSION.len() - 1]
    }

    /// 同じ元か。名前が同じでも id が違えば別の元（設計書 §7）。`created_at_ms` は見ない。
    pub fn same_source(&self, other: &SourceRef) -> bool {
        self.file_name == other.file_name && self.file_id == other.file_id
    }
}

/// 「後から書かれた方」の順序（設計書 §7「連番の大きい方・後から作られた方」）。
/// `Greater` なら `a` の方が後で、同じ時刻の値は `a` のものを使う。
///
/// 比べる順: 日付 → 連番 → `created_at_ms` → id（`None` が先）。最後の id は、順序を入力の
/// 並びに左右させないためだけの決め手。同じ元（[`SourceRef::same_source`]）で
/// `created_at_ms` も同じときだけ `Equal`。
///
/// 連番を先に見るのは、tstore の書き手がいつも一番大きい連番のファイルへ書くから。同じ名前で
/// 作り直された元どうしは `created_at_ms` で決める。
pub fn cmp_write_order(a: &SourceRef, b: &SourceRef) -> Ordering {
    (a.date, a.seq, a.created_at_ms, &a.file_id).cmp(&(b.date, b.seq, b.created_at_ms, &b.file_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(name: &str, id: Option<&str>, created: i64) -> SourceRef {
        SourceRef::new(name, id.map(str::to_string), created).unwrap()
    }

    #[test]
    fn parses_the_tstore_file_name_shape_only() {
        let date = SourceDate {
            year: 2026,
            month: 12,
            day: 5,
        };
        assert_eq!(
            parse_source_file_name("20261205-001.sqlite3"),
            Some((date, 1))
        );
        assert_eq!(
            parse_source_file_name("20261205-042.sqlite3"),
            Some((date, 42))
        );
        for bad in [
            "20261205-01.sqlite3",
            "20261205-0001.sqlite3",
            "20261205001.sqlite3",
            "20261205-001.db",
            "20261205-001sqlite3",
            "20261305-001.sqlite3",
            "20261200-001.sqlite3",
            "2026120a-001.sqlite3",
            "+0261205-001.sqlite3",
            "",
        ] {
            assert_eq!(parse_source_file_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn source_ref_exposes_date_seq_and_stem() {
        let s = src("20261205-007.sqlite3", Some("0a1b"), 10);
        assert_eq!(s.date().to_string(), "20261205");
        assert_eq!(s.seq(), 7);
        assert_eq!(s.stem(), "20261205-007");
    }

    #[test]
    fn rejects_ids_that_are_not_lowercase_hex() {
        for bad in ["", "ABCD", "noid", "12/34", &"a".repeat(65)] {
            assert_eq!(
                SourceRef::new("20261205-001.sqlite3", Some(bad.to_string()), 0),
                Err(SourceRefError::FileId(bad.to_string())),
            );
        }
        assert!(SourceRef::new("20261205-001.sqlite3", Some("a".repeat(64)), 0).is_ok());
    }

    #[test]
    fn same_name_with_another_id_is_another_source() {
        let old = src("20261205-001.sqlite3", Some("aa"), 1);
        let recreated = src("20261205-001.sqlite3", Some("bb"), 2);
        let legacy = src("20261205-001.sqlite3", None, 1);
        assert!(!old.same_source(&recreated));
        assert!(!old.same_source(&legacy));
        // created_at_ms は元の見分けに使わない。
        assert!(old.same_source(&src("20261205-001.sqlite3", Some("aa"), 99)));
    }

    #[test]
    fn write_order_is_seq_then_created_then_id() {
        let seq1 = src("20261205-001.sqlite3", Some("ff"), 500);
        let seq2 = src("20261205-002.sqlite3", Some("aa"), 100);
        // 連番が大きい方が後（created_at_ms が小さくても）。
        assert_eq!(cmp_write_order(&seq2, &seq1), Ordering::Greater);
        // 同じ名前なら後から作られた方が後。
        let recreated = src("20261205-001.sqlite3", Some("00"), 501);
        assert_eq!(cmp_write_order(&recreated, &seq1), Ordering::Greater);
        // 作られた時刻まで同じなら id で決める（None が先）。入力の並びに左右されない。
        let legacy = src("20261205-001.sqlite3", None, 500);
        assert_eq!(cmp_write_order(&legacy, &seq1), Ordering::Less);
        assert_eq!(cmp_write_order(&seq1, &seq1.clone()), Ordering::Equal);
        // 日付が先。
        let next_day = src("20261206-001.sqlite3", None, 0);
        assert_eq!(cmp_write_order(&next_day, &seq2), Ordering::Greater);
    }
}
