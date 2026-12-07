//! 集計の読み分け（設計書 §6 の「時刻が重なる元」・§7。段 3 ③a、#1306）。
//!
//! ある元・グループ・時刻の区間について、集計をどこから読むかを**桶の単位**で返す純関数
//! [`route_aggregate`]（[`crate::route`] の読み分けの後、2 段目から読むと決まった元に使う）:
//!
//! - [`AggTier::PerSource`][]: その元の元ごとの集計（印の `agg_1m`・`agg_1h`）を使う。その元が
//!   どの重なりの組にも入らないとき、または組の補正の桶（[`crate::covered_buckets`]）の外。
//! - [`AggTier::Correction`][]: 補正の桶の中で、有効な補正の印があるとき。その桶ではその元の
//!   元ごとの集計を使わず、補正の集計を使う。**同じ補正を指す組のほかの元とは、補正の集計を
//!   1 度だけ読む**（呼ぶ側が印で重複を除く）。
//! - [`AggTier::FromRaw`][]: 補正の桶の中で、有効な補正の印が無いとき（まだ作っていない・無効・
//!   一覧が欠けている・単位や周期や型が混ざって作らなかった）。組の元（`sources`）の生の値を
//!   [`crate::merge_rows`] で突き合わせて、その桶を集計し直す（読み手はまだ無い。約束は
//!   [`AggTier::FromRaw`] の doc）。
//!
//! ## 組の外の元（2026-12-07 に確かめた）
//!
//! 補正の桶（まるごと補正の側にした 1 分・1 時間の桶）に、組に入らない同じ鍵の元 C の行が
//! あってもよい（例: A 00:00〜00:10、B 00:05〜00:15、C 00:20〜00:30 の 1 時間の桶 00:00〜01:00）。
//! C はどの組にも入らないので、C には桶に関係なく [`AggTier::PerSource`] を返し、呼ぶ側は
//! その桶で補正（または組の生の値の集計し直し）と C の元ごとの集計を**並べて** [`crate::roll_up`]
//! に渡す。重なりでつながった組の範囲は 1 つの続いた区間で、C の範囲はその外にある（重なれば
//! 組に入る）ので、補正の行と C の行は時刻が重ならず、`roll_up` の重なりの拒否に当たらない。
//! 補正の集計は組の元の行だけで作るので、C の行は落ちも二重にもならない。桶を `FromRaw` に
//! 広げたり組を「同じ桶に行を持つ元」まで広げたりはしない（補正の組と印を範囲の重なりだけで
//! 決める今の形を保つ）。
//!
//! **単位の約束**（#1444 のオーナーのレビュー 2026-12-07）: 補正を作るときの `MixedUnit` の
//! 確かめは組の中だけで、[`crate::AggPiece`] は単位を持たず、`roll_up` は和・最小・最大をその
//! まま合わせる。なので呼ぶ側は、補正・元ごと・生の値から、の**どの経路でも**、最後の集計の
//! 区間で合わせる前に、各片の列の単位（`AggFileRead.column` などの列のメタデータ）を、単位を
//! 落とす前に確かめ、違えば換算の契約が決まるまで合わせずに分けるか、はっきり断る（例: 補正の
//! 側が 1 MPa、同じ桶の C が 2000 kPa を合わせて 2001 にしない）。配線のときに「同じ桶の C だけ
//! 単位が違う」場合を回帰試験に入れる。また、[`AggTier::Correction`] も [`AggTier::FromRaw`] も
//! 組の元それぞれに返るので、呼ぶ側は組・グループ・桶ごとに 1 度だけ集計する（元の版が変わって
//! 生の値へ切り替わっても件数を二重にしない）。
//!
//! 読み出し（`banto-tsquery`）の側は、単位の扱いの決め直し（#1306、オーナー 2026-12-07: 単位の
//! 変更はたいてい表示の付け直しで、後から付けた今のタグの単位が正しい）で、単位の違う片も換算
//! せずにそのまま合わせ、断らずに単位の区間（`UnitSpan`）で呼ぶ側へ知らせる形にした（画面が
//! 今の単位と違う期間を注記する）。補正を作るときの `MixedUnit`（組を作らない）は変えない。
//!
//! 組と補正の桶は、渡された今の元（[`KnownSource`]）の範囲から [`crate::plan_corrections`] で
//! 毎回決める（補正の印の区間ではなく、今の元の姿が正）。補正の印は、[`correction_validity`] が
//! 通り、組の元をちょうど全部記録し、一覧がそろっている（[`CheckedCorrection::is_complete`]）もの
//! だけを使い、複数あれば世代の大きい方。
//!
//! 返す区間は `[from_ms, to_ms)` を切れ目なく覆い、隣どうしは種類が違う（続く同じ種類はまとめる）。

use crate::correction::plan_corrections;
use crate::correction_manifest::{correction_validity, KnownSource};
use crate::overlap::SourceSpans;
use crate::source::SourceRef;
use crate::verify::CheckedCorrection;

/// 桶の区間の集計の読み先（モジュール冒頭）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AggTier<'a> {
    PerSource,
    Correction(&'a CheckedCorrection),
    /// 組の元（先に書かれた方が前）の生の値から集計し直す。
    ///
    /// **読み手の約束**: 補正を作らなかった理由が「単位・周期・型が元ごとに違う」ことがあるので、
    /// 組の元の同じタグの列は単位・周期・型が元ごとに違いうる。合算する前に
    /// 行ごとの元（[`crate::MergedRows`] の `from` → 渡した元の `group` の列）の単位・周期・型で
    /// 確かめ、違えば合算せずに区別する
    /// （換算の契約が決まるまで。単純に合算すると補正を作らなかった意味が無くなる）。
    FromRaw {
        sources: Vec<&'a SourceRef>,
    },
}

/// 読み先の決まった区間（`[from_ms, to_ms)`、桶にそろう）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggSegment<'a> {
    pub from_ms: i64,
    pub to_ms: i64,
    pub tier: AggTier<'a>,
}

/// 読み分けに渡した区間が約束に合わない。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AggRouteError {
    #[error("区間 [{from_ms}, {to_ms}) が桶の幅 {bucket_ms} にそろっていません")]
    Misaligned {
        bucket_ms: i64,
        from_ms: i64,
        to_ms: i64,
    },
}

/// 元 `source` のグループ `group_key` の、`[from_ms, to_ms)`（幅 `bucket_ms` の桶にそろえる）の
/// 集計の読み先（モジュール冒頭）。`known` は今ある元の全部（範囲は `group_key` のもの。ほかの鍵の
/// 範囲は無視する）、`corrections` は読めた補正の印（どの組・世代でもよい）。
pub fn route_aggregate<'a>(
    source: &SourceRef,
    group_key: &str,
    bucket_ms: i64,
    from_ms: i64,
    to_ms: i64,
    known: &[KnownSource<'a>],
    corrections: &'a [CheckedCorrection],
) -> Result<Vec<AggSegment<'a>>, AggRouteError> {
    if bucket_ms <= 0
        || from_ms > to_ms
        || from_ms.rem_euclid(bucket_ms) != 0
        || to_ms.rem_euclid(bucket_ms) != 0
    {
        return Err(AggRouteError::Misaligned {
            bucket_ms,
            from_ms,
            to_ms,
        });
    }
    let spans: Vec<SourceSpans<'a>> = known
        .iter()
        .filter_map(|k| {
            let span = k.span.filter(|span| span.key == group_key)?;
            Some(SourceSpans {
                source: k.source,
                groups: std::slice::from_ref(span),
            })
        })
        .collect();
    let plans = plan_corrections(&spans);
    let Some(plan) = plans.into_iter().find(|plan| plan.contains(source)) else {
        return Ok(whole(from_ms, to_ms, AggTier::PerSource));
    };
    let correction = corrections
        .iter()
        .filter(|checked| {
            let m = checked.manifest();
            checked.is_complete()
                && m.group_key == group_key
                && m.sources.len() == plan.sources.len()
                && plan.sources.iter().all(|s| m.records(s).is_some())
                && correction_validity(m, known).is_ok()
        })
        .max_by_key(|checked| checked.manifest().generation);
    let covered_tier = match correction {
        Some(checked) => AggTier::Correction(checked),
        None => AggTier::FromRaw {
            sources: plan.sources.clone(),
        },
    };
    let mut segments = Vec::new();
    let mut cursor = from_ms;
    for (start, end) in plan.covered(bucket_ms) {
        let (start, end) = (start.max(from_ms), end.min(to_ms));
        if start >= end {
            continue;
        }
        if cursor < start {
            segments.push(AggSegment {
                from_ms: cursor,
                to_ms: start,
                tier: AggTier::PerSource,
            });
        }
        segments.push(AggSegment {
            from_ms: start,
            to_ms: end,
            tier: covered_tier.clone(),
        });
        cursor = end;
    }
    if cursor < to_ms {
        segments.push(AggSegment {
            from_ms: cursor,
            to_ms,
            tier: AggTier::PerSource,
        });
    }
    Ok(segments)
}

fn whole<'a>(from_ms: i64, to_ms: i64, tier: AggTier<'a>) -> Vec<AggSegment<'a>> {
    if from_ms < to_ms {
        vec![AggSegment {
            from_ms,
            to_ms,
            tier,
        }]
    } else {
        Vec::new()
    }
}
