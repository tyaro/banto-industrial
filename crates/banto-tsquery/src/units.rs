//! 読んだ範囲で、列（タグ）ごとに**実際に値を出した元の保存時の単位**を集める
//! （#1306 読み出し ③b-3 のオーナーのレビュー、2026-12-07）。
//!
//! 期間 CSV の見出しの単位を、今のタグ情報でなく保存したときの単位から付けるため。範囲の中で
//! 同じタグに値を出した元の単位が 2 つ以上あれば [`TsQueryError::MixedUnit`]（区間の中だけで
//! なく範囲全体で。`1 MPa → 2000 kPa` と変わった列に `1, 2000` を 1 つの単位で並べない）。
//!
//! 単位の比べ方は `archive_decimate` の区間の確かめ（`Grid::check_unit`）と同じ: `Option<String>`
//! をそのまま比べる（`None` どうしは同じ、`None` と `Some("")` は違う）。元に無いタグ・値を
//! 出さなかった元は比べない。値の無いタグの単位は `None`（単位なしと区別しない）。

use crate::error::TsQueryError;
use crate::types::RawRow;
use banto_tarchive::RawColumn;

/// タグごとの、値を出した元の単位（まだ値が無ければ `None`）。
pub(crate) struct UnitTally {
    seen: Vec<Option<Option<String>>>,
}

impl UnitTally {
    pub(crate) fn new(tag_count: usize) -> Self {
        Self {
            seen: vec![None; tag_count],
        }
    }

    /// タグ `tag` に単位 `unit` の元が値を出した（`unit` が `None` = その元に列が無い = 単位なし
    /// と同じに扱う。列が無ければ値も無いので、ふつうは来ない）。
    pub(crate) fn observe(
        &mut self,
        tag: usize,
        unit: Option<&Option<String>>,
        tag_keys: &[String],
    ) -> Result<(), TsQueryError> {
        let unit = unit.cloned().flatten();
        match &self.seen[tag] {
            None => self.seen[tag] = Some(unit),
            Some(have) if *have == unit => {}
            Some(have) => {
                return Err(TsQueryError::MixedUnit {
                    tag_key: tag_keys[tag].clone(),
                    units: vec![have.clone(), unit],
                })
            }
        }
        Ok(())
    }

    /// 1 つの元の行（`rows`）のうち値のあるタグを、その元の単位（`units`、`tag_keys` の順）で数える。
    pub(crate) fn observe_rows(
        &mut self,
        rows: &[RawRow],
        units: &[Option<String>],
        tag_keys: &[String],
    ) -> Result<(), TsQueryError> {
        for tag in 0..self.seen.len() {
            if rows
                .iter()
                .any(|row| row.values.get(tag).is_some_and(Option::is_some))
            {
                self.observe(tag, units.get(tag), tag_keys)?;
            }
        }
        Ok(())
    }

    /// タグごとの単位（`tag_keys` の順。値が無いタグ・単位なしは `None`）。
    pub(crate) fn into_units(self) -> Vec<Option<String>> {
        self.seen.into_iter().map(Option::flatten).collect()
    }
}

/// 求めたタグ（`tag_keys` の順）の、Parquet のメタデータの列の単位（`tag_key` の最初の列。
/// 無いタグは `None`）。
pub(crate) fn units_of(tag_keys: &[String], columns: &[RawColumn]) -> Vec<Option<String>> {
    tag_keys
        .iter()
        .map(|key| {
            columns
                .iter()
                .find(|c| &c.tag_key == key)
                .and_then(|c| c.unit.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Vec<String> {
        vec!["a".to_string(), "b".to_string()]
    }

    #[test]
    fn the_same_unit_twice_is_kept_and_a_tag_without_values_is_none() {
        let mut tally = UnitTally::new(2);
        let unit = Some("kPa".to_string());
        tally.observe(0, Some(&unit), &keys()).unwrap();
        tally.observe(0, Some(&unit), &keys()).unwrap();
        assert_eq!(tally.into_units(), vec![unit, None]);
    }

    #[test]
    fn two_units_of_one_tag_are_mixed_also_none_against_empty() {
        let mut tally = UnitTally::new(2);
        tally
            .observe(1, Some(&Some("MPa".to_string())), &keys())
            .unwrap();
        let err = tally
            .observe(1, Some(&Some("kPa".to_string())), &keys())
            .unwrap_err();
        assert!(
            matches!(&err, TsQueryError::MixedUnit { tag_key, units }
                if tag_key == "b" && units == &vec![Some("MPa".to_string()), Some("kPa".to_string())]),
            "{err:?}"
        );

        let mut tally = UnitTally::new(1);
        tally.observe(0, Some(&None), &keys()).unwrap();
        assert!(tally
            .observe(0, Some(&Some(String::new())), &keys())
            .is_err());
    }

    #[test]
    fn rows_count_only_the_tags_with_a_value() {
        let mut tally = UnitTally::new(2);
        let rows = vec![RawRow {
            ptime_ms: 0,
            values: vec![Some(1.0), None],
        }];
        tally
            .observe_rows(&rows, &[Some("MPa".into()), Some("kPa".into())], &keys())
            .unwrap();
        // b had no value in the first source: another unit for b is fine.
        tally
            .observe_rows(
                &[RawRow {
                    ptime_ms: 1,
                    values: vec![None, Some(2.0)],
                }],
                &[Some("Pa".into()), Some("bar".into())],
                &keys(),
            )
            .unwrap();
        assert_eq!(
            tally.into_units(),
            vec![Some("MPa".to_string()), Some("bar".to_string())]
        );
    }
}
