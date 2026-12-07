//! 読んだ値の**保存時の単位**を、列（タグ）ごとの単位の区間（[`UnitSpan`]）にまとめる
//! （#1306 読み出し ③c、2026-12-07 オーナー決定）。
//!
//! 単位の変更はたいてい表示の付け直しで、後から付けた今のタグの単位が正しい。読みは単位が
//! 混ざっても断らず、値は換算せずにそのまま返し、どの時刻の値がどの単位で保存されたかを
//! 単位の区間で返す（呼ぶ側が今の単位と比べて注記する）。間引き（`read_decimated`）・生の値
//! （`read_range`）・統計（`read_binned_stats`・`read_binned_min_max`）で同じ形。
//!
//! 単位の比べ方: `Option<String>` をそのまま比べる（`None` どうしは同じ、`None` と `Some("")`
//! は違う。呼ぶ側は両方を「単位なし」として扱ってよい）。元に無いタグ・値を出さなかった元は
//! 数えない。値の無いタグの区間は空。

use crate::decimate::SumAccumulator;
use crate::types::UnitSpan;
use banto_tarchive::RawColumn;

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
/// 統計の区間にも使う）。比べ方はモジュール冒頭のとおり。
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

    /// 区間 `bin` のタグ `tag` に単位 `unit` の元が値を出した（断らず、その区間・タグにまだ無い
    /// 単位なら覚える）。
    pub(crate) fn observe(&mut self, bin: usize, tag: usize, unit: Option<&Option<String>>) {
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
            return;
        }
        if first == id {
            return;
        }
        let extra = self.extra.entry((bin, tag)).or_default();
        if !extra.contains(&id) {
            extra.push(id);
        }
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

    /// タグ `tag` の時刻 `t_ms` の値の点が単位 `unit` から（時刻の昇順に呼ぶ。昇順でなくても
    /// 落とさないが、区間が重なることがある）。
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

/// 値の点の時刻と単位を**どの順でも**受けて、時刻の昇順に並べ直してから単位の区間にまとめる
/// （置き場の無い `read_range`・間引きの素通し。ファイルの順に並べた行は時計の補正や連番の
/// ファイルの重なりで時刻が戻ることがあり、[`SpanBuilder`] にそのまま渡すと区間の外の値が
/// 出る。#1306 のオーナーのレビュー 2026-12-07）。返したすべての値の時刻が、その値の単位の
/// 区間に入る。同じ時刻の点は受けた順（ファイルの順）に並ぶ。
pub(crate) struct PointUnits {
    /// `[tag]`: (時刻, `names` の位置)。
    points: Vec<Vec<(i64, u32)>>,
    names: Vec<Option<String>>,
}

impl PointUnits {
    pub(crate) fn new(tag_count: usize) -> Self {
        Self {
            points: vec![Vec::new(); tag_count],
            names: Vec::new(),
        }
    }

    /// タグ `tag` の時刻 `t_ms` の値の点が単位 `unit` から。
    pub(crate) fn push(&mut self, tag: usize, t_ms: i64, unit: &Option<String>) {
        let id = match self.names.iter().position(|u| u == unit) {
            Some(i) => i as u32,
            None => {
                self.names.push(unit.clone());
                self.names.len() as u32 - 1
            }
        };
        self.points[tag].push((t_ms, id));
    }

    pub(crate) fn finish(mut self) -> Vec<Vec<UnitSpan>> {
        let mut spans = SpanBuilder::new(self.points.len());
        for (tag, points) in self.points.iter_mut().enumerate() {
            // 安定の並べ替え（ふつうは並んでいるので速い）。
            points.sort_by_key(|&(t_ms, _)| t_ms);
            for &(t_ms, id) in points.iter() {
                spans.push(tag, t_ms, &self.names[id as usize]);
            }
        }
        spans.finish()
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
        units.observe(0, 0, Some(&mpa));
        units.observe(1, 0, Some(&mpa));
        units.observe(1, 0, Some(&kpa));
        units.observe(1, 0, Some(&kpa));
        units.observe(1, 0, Some(&mpa));
        units.observe(3, 0, Some(&kpa));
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

    /// 返したすべての点の時刻が、その点の単位の区間に入るか。
    fn covered(spans: &[UnitSpan], t_ms: i64, unit: &Option<String>) -> bool {
        spans
            .iter()
            .any(|s| s.unit == *unit && s.from_ms <= t_ms && t_ms <= s.to_ms)
    }

    #[test]
    fn point_units_cover_points_given_out_of_order_and_overlapping() {
        let mpa = Some("MPa".to_string());
        let kpa = Some("kPa".to_string());
        // ファイルの順: 先のファイルが 20・30（MPa）、次が 10・20（kPa、20 は重なり）。
        let points = [(20, &mpa), (30, &mpa), (10, &kpa), (20, &kpa), (5, &None)];
        let mut units = PointUnits::new(1);
        for &(t_ms, unit) in &points {
            units.push(0, t_ms, unit);
        }
        let spans = units.finish();
        for &(t_ms, unit) in &points {
            assert!(covered(&spans[0], t_ms, unit), "{t_ms} {unit:?}: {spans:?}");
        }
        assert!(spans[0].windows(2).all(|w| w[0].from_ms <= w[1].from_ms));
        assert!(spans[0].iter().all(|s| s.from_ms <= s.to_ms));
    }

    #[test]
    fn span_builder_merges_runs_and_starts_a_new_span_on_a_change() {
        let mut spans = SpanBuilder::new(2);
        let mpa = Some("MPa".to_string());
        let kpa = Some("kPa".to_string());
        spans.push(0, 0, &mpa);
        spans.push(0, 5, &mpa);
        spans.push(0, 9, &kpa);
        spans.push(0, 12, &None);
        assert_eq!(
            spans.finish(),
            vec![
                vec![
                    UnitSpan {
                        from_ms: 0,
                        to_ms: 5,
                        unit: mpa
                    },
                    UnitSpan {
                        from_ms: 9,
                        to_ms: 9,
                        unit: kpa
                    },
                    UnitSpan {
                        from_ms: 12,
                        to_ms: 12,
                        unit: None
                    },
                ],
                vec![],
            ]
        );
    }
}
