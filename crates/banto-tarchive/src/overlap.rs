//! 時刻の重なりの検出（設計書 §7「時刻の重なり」、§5）。
//!
//! 渡された元どうしで、**同じグループ（鍵が同じ）**の `ptime` の範囲が重なるものを列挙する。
//! 重なりがあると、元ごとの集計をそのまま合わせられない（上書きされた古い値も数えてしまう）
//! ので、重なる区間だけの補正の集計を作る（集計そのものは段 2）。
//!
//! **範囲は閉区間**: `ptime_min_ms`・`ptime_max_ms` はどちらも実際にある行の時刻なので、
//! 一方の最大ともう一方の最小が**ちょうど同じ**なら、同じ時刻の行が両方にあり、重なりとする
//! （重なる区間は 1 点）。1 ms でも離れていれば重ならない。
//!
//! **日付では絞らない**: `TsWriter::append` は書き先の日付を `ptime` ではなく書く時の時計で選び、
//! 読む側（`banto-tstore` の `findable.rs`）は「ファイルの日の 0 時 − 24 時間 ≦ `ptime` <
//! 日の 0 時 + 48 時間」の `ptime` を許すので、同じ `ptime` が日付の違うファイルに入りうる
//! （真夜中をまたぐ・時計の変化）。呼ぶ側は、ファイル名の日付 ±1 日と決めず、各組の実際の
//! `ptime` の範囲に、上の窓（日の 0 時 − 24 時間 ≦ `ptime` < 日の 0 時 + 48 時間）が重なる
//! ファイルを全部渡す（締めるファイル自身が前後の日の `ptime` を持ちうるため）。
//!
//! 範囲の重なりは「同じ時刻の行がある」ことの必要条件で、十分条件ではない（範囲が重なっても
//! 同じ時刻の行が 1 つも無いことはある）。突き合わせて確かめるのは補正の集計の側。

use std::cmp::Ordering;

use crate::manifest::GroupSpan;
use crate::source::{cmp_write_order, SourceRef};

/// 元 1 つの、グループごとの時刻の範囲。印のある元は [`crate::manifest::Manifest::groups`]、
/// まだ印の無い tstore のファイルは呼ぶ側が読んだ最小・最大から作る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceSpans<'a> {
    pub source: &'a SourceRef,
    pub groups: &'a [GroupSpan],
}

/// 重なり 1 つ（元の組 × グループ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overlap<'a> {
    pub group_key: &'a str,
    /// 先に書かれた方（[`cmp_write_order`]）。
    pub earlier: &'a SourceRef,
    /// 後から書かれた方。同じ時刻の値はこちらを残す。
    pub later: &'a SourceRef,
    /// 重なる区間（閉区間、UTC の epoch ms）。
    pub start_ms: i64,
    pub end_ms: i64,
}

/// 渡された元どうしの重なりを全部返す。
///
/// 日付（元のファイル名の日付）の違う元どうしも比べる（日をまたいで同じ `ptime` が入りうる。
/// モジュールの doc）。渡す範囲は呼ぶ側の責任。同じ元（[`SourceRef::same_source`]）を 2 度渡しても、自分自身
/// とは比べない。結果は、先に書かれた方 → 後から書かれた方 → グループの鍵、の順。
pub fn find_overlaps<'a>(sources: &[SourceSpans<'a>]) -> Vec<Overlap<'a>> {
    let mut ordered: Vec<SourceSpans<'a>> = sources.to_vec();
    ordered.sort_by(|a, b| cmp_write_order(a.source, b.source));
    let mut overlaps = Vec::new();
    for (i, earlier) in ordered.iter().enumerate() {
        for later in &ordered[i + 1..] {
            if earlier.source.same_source(later.source) {
                continue;
            }
            let mut found: Vec<Overlap<'a>> = earlier
                .groups
                .iter()
                .filter_map(|a| {
                    let b = later.groups.iter().find(|b| b.key == a.key)?;
                    let start_ms = a.ptime_min_ms.max(b.ptime_min_ms);
                    let end_ms = a.ptime_max_ms.min(b.ptime_max_ms);
                    (start_ms <= end_ms).then_some(Overlap {
                        group_key: a.key.as_str(),
                        earlier: earlier.source,
                        later: later.source,
                        start_ms,
                        end_ms,
                    })
                })
                .collect();
            found.sort_by(|a, b| a.group_key.cmp(b.group_key));
            overlaps.extend(found);
        }
    }
    debug_assert!(overlaps
        .iter()
        .all(|o| cmp_write_order(o.earlier, o.later) != Ordering::Greater));
    overlaps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::testing::source;

    fn span(key: &str, min: i64, max: i64) -> GroupSpan {
        GroupSpan {
            key: key.to_string(),
            table_index: 1,
            ptime_min_ms: min,
            ptime_max_ms: max,
        }
    }

    fn overlaps_of(a: &[GroupSpan], b: &[GroupSpan]) -> Vec<(String, i64, i64)> {
        let s1 = source("20261205-001.sqlite3", Some("a1"), 10);
        let s2 = source("20261205-002.sqlite3", Some("a2"), 20);
        let sources = [
            SourceSpans {
                source: &s1,
                groups: a,
            },
            SourceSpans {
                source: &s2,
                groups: b,
            },
        ];
        find_overlaps(&sources)
            .into_iter()
            .map(|o| {
                assert_eq!((o.earlier, o.later), (&s1, &s2));
                (o.group_key.to_string(), o.start_ms, o.end_ms)
            })
            .collect()
    }

    #[test]
    fn touching_endpoints_overlap_because_ranges_are_closed() {
        // 前の最大と後の最小がちょうど同じ → 1 点の重なり。
        assert_eq!(
            overlaps_of(&[span("g", 0, 100)], &[span("g", 100, 200)]),
            [("g".to_string(), 100, 100)]
        );
        // 向きが逆でも同じ（時計が戻って、後の元の方が前の時刻を持つ）。
        assert_eq!(
            overlaps_of(&[span("g", 100, 200)], &[span("g", 0, 100)]),
            [("g".to_string(), 100, 100)]
        );
        // 1 ms 離れていれば重ならない。
        assert_eq!(overlaps_of(&[span("g", 0, 99)], &[span("g", 100, 200)]), []);
        assert_eq!(
            overlaps_of(&[span("g", 101, 200)], &[span("g", 0, 100)]),
            []
        );
        // 行が 1 つだけの範囲どうし。
        assert_eq!(
            overlaps_of(&[span("g", 5, 5)], &[span("g", 5, 5)]),
            [("g".to_string(), 5, 5)]
        );
    }

    #[test]
    fn the_overlap_is_the_intersection() {
        assert_eq!(
            overlaps_of(&[span("g", 0, 150)], &[span("g", 100, 200)]),
            [("g".to_string(), 100, 150)]
        );
        // 包まれる。
        assert_eq!(
            overlaps_of(&[span("g", 0, 300)], &[span("g", 100, 200)]),
            [("g".to_string(), 100, 200)]
        );
    }

    #[test]
    fn only_the_same_group_key_is_compared() {
        assert_eq!(overlaps_of(&[span("a", 0, 100)], &[span("b", 0, 100)]), []);
        // 複数のグループのうち重なるものだけ、鍵の順で。
        assert_eq!(
            overlaps_of(
                &[span("z", 0, 10), span("a", 0, 10), span("m", 0, 10)],
                &[span("a", 10, 20), span("m", 11, 20), span("z", 5, 6)],
            ),
            [("a".to_string(), 10, 10), ("z".to_string(), 5, 6)]
        );
    }

    #[test]
    fn sources_of_different_dates_are_compared_by_range() {
        let today = source("20261205-001.sqlite3", Some("a1"), 10);
        let next = source("20261206-001.sqlite3", Some("a2"), 20);
        let run = |a: GroupSpan, b: GroupSpan| {
            let (ga, gb) = ([a], [b]);
            let sources = [
                SourceSpans {
                    source: &next,
                    groups: &gb,
                },
                SourceSpans {
                    source: &today,
                    groups: &ga,
                },
            ];
            find_overlaps(&sources)
                .into_iter()
                .map(|o| {
                    assert_eq!((o.earlier, o.later), (&today, &next));
                    (o.group_key.to_string(), o.start_ms, o.end_ms)
                })
                .collect::<Vec<_>>()
        };
        // 日付が違っても範囲が重なれば重なり（真夜中をまたいだ同じ ptime）。
        assert_eq!(
            run(span("g", 0, 100), span("g", 50, 200)),
            [("g".to_string(), 50, 100)]
        );
        // 範囲が離れていれば返らない。
        assert_eq!(run(span("g", 0, 100), span("g", 101, 200)), []);
    }

    #[test]
    fn a_recreated_file_overlapping_the_archived_one_is_reported_as_later() {
        // 同じ名前で id が違う: 別の元として比べ、後から作られた方が later。入力の並びは逆。
        let old = source("20261205-001.sqlite3", Some("aa"), 100);
        let recreated = source("20261205-001.sqlite3", Some("bb"), 200);
        let old_groups = [span("g", 0, 100)];
        let new_groups = [span("g", 50, 60)];
        let sources = [
            SourceSpans {
                source: &recreated,
                groups: &new_groups,
            },
            SourceSpans {
                source: &old,
                groups: &old_groups,
            },
        ];
        assert_eq!(
            find_overlaps(&sources),
            [Overlap {
                group_key: "g",
                earlier: &old,
                later: &recreated,
                start_ms: 50,
                end_ms: 60,
            }]
        );
    }

    #[test]
    fn every_pair_of_three_sources_is_checked_and_a_source_is_not_compared_with_itself() {
        let s1 = source("20261205-001.sqlite3", Some("a1"), 10);
        let s2 = source("20261205-002.sqlite3", Some("a2"), 20);
        let s3 = source("20261205-003.sqlite3", Some("a3"), 30);
        let g1 = [span("g", 0, 10)];
        let g2 = [span("g", 20, 30)];
        let g3 = [span("g", 5, 25)];
        let sources = [
            SourceSpans {
                source: &s3,
                groups: &g3,
            },
            SourceSpans {
                source: &s1,
                groups: &g1,
            },
            SourceSpans {
                source: &s2,
                groups: &g2,
            },
            // 同じ元をもう 1 度（tstore の側と印の側の両方から渡した形）。
            SourceSpans {
                source: &s1,
                groups: &g1,
            },
        ];
        let got: Vec<_> = find_overlaps(&sources)
            .into_iter()
            .map(|o| (o.earlier.seq(), o.later.seq(), o.start_ms, o.end_ms))
            .collect();
        // s1 は 2 度渡したので s3 との重なりが 2 度出るが、s1 どうしは比べない。
        assert_eq!(got, [(1, 3, 5, 10), (1, 3, 5, 10), (2, 3, 20, 25)]);
    }
}
