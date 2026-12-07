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

use crate::decimate::SumAccumulator;
use crate::error::TsQueryError;
use crate::types::{RawRow, UnitSpan};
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

/// 区間ごと・タグごとの、値を寄せた元の単位（間引きの単位の区間、#1306 読み出し ③c-2a。
/// `archive_decimate` の範囲全体の確かめにも使う）。比べ方は [`UnitTally`] と同じ。
///
/// 1 つの区間に同じタグの違う単位の値が寄っても値は落とさない（#1306 読み出し ③c-2 の
/// オーナーの再レビュー、2026-12-07: 単位の変更はたいてい表示の付け直しで、値はそのまま
/// 出して注記する）。区間の単位は寄せた順にすべて覚え、単位の区間には両方を出す。
pub(crate) struct BinUnits {
    /// `[bin][tag]`: 0 = まだ値が無い、`k` = 最初に寄せた単位 `names[k - 1]`。
    ids: Vec<Vec<u32>>,
    /// 2 つ目以降の単位（寄せた順。混ざった区間・タグだけなので、ふつうは空）。
    extra: std::collections::BTreeMap<(usize, usize), Vec<u32>>,
    names: Vec<Option<String>>,
}

impl BinUnits {
    pub(crate) fn new(num_bins: usize, tag_count: usize) -> Self {
        Self {
            ids: vec![vec![0; tag_count]; num_bins],
            extra: std::collections::BTreeMap::new(),
            names: Vec::new(),
        }
    }

    /// 区間 `bin` のタグ `tag` に単位 `unit` の元が値を出した。その区間・タグにまだ無い単位で、
    /// 先に寄せた値があれば、2 つの単位（最初・今度）を返す（範囲全体の確かめはこれで断る。
    /// 間引きは断らず、両方の単位を覚える）。
    pub(crate) fn observe(
        &mut self,
        bin: usize,
        tag: usize,
        unit: Option<&Option<String>>,
    ) -> Option<[Option<String>; 2]> {
        let unit = unit.cloned().flatten();
        let id = match self.names.iter().position(|u| *u == unit) {
            Some(i) => i as u32 + 1,
            None => {
                self.names.push(unit.clone());
                self.names.len() as u32
            }
        };
        let first = self.ids[bin][tag];
        if first == 0 {
            self.ids[bin][tag] = id;
            return None;
        }
        if first == id {
            return None;
        }
        let extra = self.extra.entry((bin, tag)).or_default();
        if extra.contains(&id) {
            return None;
        }
        extra.push(id);
        Some([self.names[first as usize - 1].clone(), unit])
    }

    /// 区間 `bin` のタグごとの最初に寄せた単位（値が無いタグは `None`。範囲全体の確かめで
    /// 使い、そこでは混ざれば先に断っている）。
    pub(crate) fn units_of_bin(&self, bin: usize) -> Vec<Option<String>> {
        self.ids[bin]
            .iter()
            .map(|&id| match id {
                0 => None,
                id => self.names[id as usize - 1].clone(),
            })
            .collect()
    }

    /// 値の点の時刻（`starts`、`acc` と同じ並び）からタグごとの単位の区間を作る。単位の
    /// 混ざった区間の点は、寄せた順に各単位の区間に入る（値は落とさない）。
    pub(crate) fn finish(self, starts: &[i64], acc: &[Vec<SumAccumulator>]) -> Vec<Vec<UnitSpan>> {
        let tag_count = self.ids.first().map_or(0, Vec::len);
        let mut spans = SpanBuilder::new(tag_count);
        for (bin, (&t_ms, slots)) in starts.iter().zip(acc.iter()).enumerate() {
            for (tag, slot) in slots.iter().enumerate() {
                let first = self.ids[bin][tag];
                // 値はあるのに単位を数えていない区間は無いはず（寄せるたびに数える）。
                if first == 0 || slot.is_none() {
                    continue;
                }
                spans.push(tag, t_ms, &self.names[first as usize - 1]);
                for &id in self.extra.get(&(bin, tag)).into_iter().flatten() {
                    spans.push(tag, t_ms, &self.names[id as usize - 1]);
                }
            }
        }
        spans.finish()
    }
}

/// 値の点の時刻と単位を時刻の昇順に受けて、タグごとの単位の区間（[`UnitSpan`]）にまとめる。
pub(crate) struct SpanBuilder {
    spans: Vec<Vec<UnitSpan>>,
}

impl SpanBuilder {
    pub(crate) fn new(tag_count: usize) -> Self {
        Self {
            spans: vec![Vec::new(); tag_count],
        }
    }

    /// タグ `tag` の時刻 `t_ms` の値の点が単位 `unit` から（時刻の昇順に呼ぶ）。
    pub(crate) fn push(&mut self, tag: usize, t_ms: i64, unit: &Option<String>) {
        let spans = &mut self.spans[tag];
        match spans.last_mut() {
            Some(last) if last.unit == *unit => last.to_ms = last.to_ms.max(t_ms),
            _ => spans.push(UnitSpan {
                from_ms: t_ms,
                to_ms: t_ms,
                unit: unit.clone(),
            }),
        }
    }

    pub(crate) fn finish(self) -> Vec<Vec<UnitSpan>> {
        self.spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_units_keep_a_mixed_bin_and_give_both_units_a_span() {
        let mut units = BinUnits::new(4, 1);
        let mpa = Some("MPa".to_string());
        let kpa = Some("kPa".to_string());
        assert!(units.observe(0, 0, Some(&mpa)).is_none());
        assert!(units.observe(1, 0, Some(&mpa)).is_none());
        assert!(units.observe(1, 0, Some(&kpa)).is_some());
        assert!(units.observe(1, 0, Some(&kpa)).is_none(), "既に覚えた");
        assert!(units.observe(1, 0, Some(&mpa)).is_none(), "最初の単位");
        assert!(units.observe(3, 0, Some(&kpa)).is_none());
        let acc: Vec<Vec<SumAccumulator>> = vec![
            vec![Some((1.0, 1.0, 1, Default::default()))],
            vec![Some((1.0, 2.0, 2, Default::default()))],
            vec![None],
            vec![Some((3.0, 3.0, 1, Default::default()))],
        ];
        let spans = units.finish(&[0, 10, 20, 30], &acc);
        assert_eq!(
            spans,
            vec![vec![
                UnitSpan {
                    from_ms: 0,
                    to_ms: 10,
                    unit: mpa
                },
                UnitSpan {
                    from_ms: 10,
                    to_ms: 30,
                    unit: kpa
                },
            ]]
        );
    }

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
