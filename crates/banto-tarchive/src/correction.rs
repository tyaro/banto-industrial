//! 時刻の重なる区間の補正の集計（設計書 §7「時刻の重なり」・§5。段 3 ③a、#1306）。
//!
//! 時計の巻き戻りなどで、別の元（tstore のファイル）どうしが同じグループの同じ時間帯を持つと、
//! 元ごとの集計（[`crate::aggregate`]）をそのまま合わせられない（上書きされた古い値も数える）。
//! 元ごとの成果物と印は重なりがあっても**変えず**、重なる区間だけ、生の値を時刻で突き合わせて
//! 「後から書かれた方」を残した**補正の集計**を別に作る。印は [`crate::correction_manifest`]、
//! 集計の読み分けは段 3 ③a の続き（`agg_route`）で足す。
//!
//! ## 組と区間（[`plan_corrections`]）
//!
//! - 重なりは [`crate::find_overlaps`]（同じ鍵のグループの `ptime` の閉区間）で見つけ、重なりで
//!   **つながった元**を 1 つの組（[`CorrectionPlan`]）にまとめる（A と B、B と C が重なれば A・B・C
//!   で 1 組。3 つ以上の元の重なりも 1 組で突き合わせる）。補正の集計と印は組ごとに 1 つ。
//! - 組の**重なる区間**は、組の中の重なりの区間（2 つの元の範囲の共通部分、閉区間）を合わせた
//!   もの（重なる・端が同じ区間は 1 つにまとめる）。1 点の重なり（一方の最大 = 他方の最小）も区間。
//!
//! ## 区間の端（桶の単位に広げる。2026-12-06 に決めた）
//!
//! 補正の集計は、重なる区間に**少しでも掛かる集計の桶**（1 分・1 時間それぞれ、
//! [`crate::bucket_start`] の区間）を**まるごと**持つ（[`covered_buckets`]）。その桶では、組の全部の
//! 元の行（重なる区間の外の行も）を突き合わせて集計し、読む側はその桶について組の元の元ごとの
//! 集計を使わず補正の側だけを使う。桶の外は元ごとの集計のまま。こうすると読む側は**桶の単位**で
//! 切り替えるだけで、桶の中で元ごとの集計と補正を混ぜない（[`crate::roll_up`] は同じタグの時刻の
//! 重なる行を断るので、混ぜられない）。
//!
//! 2 つの元が同じ桶に行を持つなら、その桶は必ず 2 つの範囲の共通部分に掛かる（両方の行の時刻の
//! 間に共通部分の点がある）ので、補正の桶の外では、組の元どうしの行が同じ桶に混ざらない。組の外の
//! 元（範囲が組のどの元とも重ならない）は組の全体の範囲の外にあるので、補正の桶に行があっても
//! 補正の行と時刻が重ならない（その元の元ごとの集計をそのまま並べてよい）。
//!
//! ## 突き合わせ（[`merge_rows`]）
//!
//! - 時刻（`ptime`）ごとに 1 行。同じ時刻の行が複数の元にあれば、**後から書かれた元**
//!   （[`crate::cmp_write_order`]。この順は変えない、オーナー決定 2026-12-06）の**行をまるごと**
//!   使う（tstore の upsert が行を置き換えるのと同じ）。後の行の NULL（欠測）や、後の元のグループに
//!   無いタグは、前の元の値で埋めない。
//! - 列は `tag_key` で合わせる。並びは後から書かれた元の列の順、続けてそれより前の元にだけある
//!   タグ（後の元から順に）。タグの名前・単位・桁は、そのタグを持つ一番後の元のもの。補正の
//!   ファイルの `tstore_column` は並びの番号（`c1`, `c2`, …）で、tstore の列名ではない
//!   （読む側は `tag_key` で引く。[`crate::agg_read`]）。
//! - 行ごとにどの元の行かを持つ（[`MergedRows::from`]）。生の値から集計し直す読み手（§6）が、
//!   行ごとの元の周期・型で積算するのに使う。
//!
//! ## 補正の集計の書き出し（[`write_correction`]）
//!
//! - 形は元ごとの集計と同じ Parquet（[`crate::AggFileMetadata`]、形式の版
//!   [`crate::AGG_FORMAT_VERSION`]）なので、読み込みは [`crate::read_agg_pieces`] がそのまま使える。
//!   メタデータの `source` は名前の元（組の中で一番後から書かれた元）、`group` の名前と表の番号も
//!   名前の元のもの。どの元から作ったかは補正の印が持つ。
//! - 1 時間の補正は 1 時間の桶の全部の行から、1 分の補正は 1 分の桶の行だけから作る（どちらも
//!   生の値から直接。元ごとの集計と同じ）。
//! - **周期・型が混ざる組は作らない**: 突き合わせの後に行が残った元どうしで、グループの周期が違う、
//!   または同じタグの型が違うときは、1 つのファイルのメタデータ（周期 1 つ・列ごとの型 1 つ）で
//!   表せないので [`CorrectionError::MixedPeriod`]・[`CorrectionError::MixedDataType`] で断る。
//!   同じタグの**単位**が違う組も、値を換算せずに集計すると別の単位の値が混ざるので
//!   [`CorrectionError::MixedUnit`] で断る（読む側は生の値から集計し直す）。出力の列の単位は
//!   寄与した元の単位（名前の元の単位ではない）。
//!   補正の集計が無い区間は、読む側が生の値から集計し直す（§6。[`MergedRows::from`] で行ごとの
//!   元の周期・型を使う）。構成の変更（連番が替わる）で周期や型が替わり、その後に時計が戻ると
//!   起きうる。
//! - **書かないもの**: 同じタグが別の鍵のグループへ移った後の、グループをまたぐ時刻の重なり
//!   （#1437 の宿題）。重なりの検出（[`crate::find_overlaps`]）が同じ鍵のグループどうしだけを
//!   比べるので、ここでも扱わない（段 3 ③b 以降）。
//!
//! 呼ぶ側の約束: 組の全部の元について、補正の 1 時間の桶（[`CorrectionPlan::covered`] に
//! [`crate::HOUR_MS`]）に入る行を**全部**渡す（桶の外の行は捨てる）。元の範囲（`span`）は、
//! 行の範囲ではなく、そのグループの全体の範囲（印の [`GroupSpan`] か tstore の最小・最大）。

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::aggregate::{AggregateWriter, HOUR_MS, MINUTE_MS};
use crate::correction_manifest::{
    CorrectionManifest, CorrectionSource, TimeInterval, CORRECTION_FORMAT_VERSION,
};
use crate::dir::ArchiveDir;
use crate::manifest::{ArtifactEntry, ArtifactKind, GroupSpan, ManifestError, SourceVersion};
use crate::naming;
use crate::overlap::{find_overlaps, SourceSpans};
use crate::raw_parquet::{RawColumn, RawGroup, RawParquetError, RawRow};
use crate::source::{cmp_write_order, SourceRef};

/// 1 つのグループの、重なりでつながった元の組（補正の単位。モジュール冒頭の「組と区間」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionPlan<'a> {
    pub group_key: &'a str,
    /// 組の元（2 つ以上）。先に書かれた方が前（[`cmp_write_order`]）。
    pub sources: Vec<&'a SourceRef>,
    /// 重なる区間（閉区間。昇順で、重ならず端も共有しない）。
    pub intervals: Vec<TimeInterval>,
}

impl<'a> CorrectionPlan<'a> {
    /// 名前の元（組の中で一番後から書かれた元）。
    pub fn name_source(&self) -> &'a SourceRef {
        self.sources[self.sources.len() - 1]
    }

    /// 補正の集計が持つ桶（[`covered_buckets`]）。
    pub fn covered(&self, bucket_ms: i64) -> Vec<(i64, i64)> {
        covered_buckets(&self.intervals, bucket_ms)
    }

    /// `source` がこの組の元か。
    pub fn contains(&self, source: &SourceRef) -> bool {
        self.sources.iter().any(|s| s.same_source(source))
    }
}

/// 1 つの鍵の元と、重なり（元の添字 2 つと区間）。
type KeyEdges<'a> = (Vec<&'a SourceRef>, Vec<(usize, usize, TimeInterval)>);

/// 渡された元の範囲から、補正の組を全部返す（純関数）。並びはグループの鍵 → 最初の区間の頭。
/// 同じ元を 2 度渡しても 1 つに数える。重なりの無い元は、どの組にも入らない。
pub fn plan_corrections<'a>(spans: &[SourceSpans<'a>]) -> Vec<CorrectionPlan<'a>> {
    // 鍵ごとに、元（同じ元は 1 つ）と重なりの区間をつなぐ。
    let mut by_key: BTreeMap<&'a str, KeyEdges<'a>> = BTreeMap::new();
    for overlap in find_overlaps(spans) {
        let (sources, edges) = by_key.entry(overlap.group_key).or_default();
        let mut index_of = |source: &'a SourceRef| {
            sources
                .iter()
                .position(|s| s.same_source(source))
                .unwrap_or_else(|| {
                    sources.push(source);
                    sources.len() - 1
                })
        };
        let (a, b) = (index_of(overlap.earlier), index_of(overlap.later));
        edges.push((
            a,
            b,
            TimeInterval {
                start_ms: overlap.start_ms,
                end_ms: overlap.end_ms,
            },
        ));
    }
    let mut plans = Vec::new();
    for (key, (sources, edges)) in by_key {
        // つながりを union-find でまとめる。
        let mut parent: Vec<usize> = (0..sources.len()).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        for &(a, b, _) in &edges {
            let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
            parent[ra] = rb;
        }
        let mut components: BTreeMap<usize, (Vec<&'a SourceRef>, Vec<TimeInterval>)> =
            BTreeMap::new();
        for (i, source) in sources.iter().enumerate() {
            let r = root(&mut parent, i);
            components.entry(r).or_default().0.push(source);
        }
        for &(a, _, interval) in &edges {
            let r = root(&mut parent, a);
            components.entry(r).or_default().1.push(interval);
        }
        let mut found: Vec<CorrectionPlan<'a>> = components
            .into_values()
            .map(|(mut sources, intervals)| {
                sources.sort_by(|a, b| cmp_write_order(a, b));
                CorrectionPlan {
                    group_key: key,
                    sources,
                    intervals: merge_intervals(intervals),
                }
            })
            .collect();
        found.sort_by_key(|plan| plan.intervals[0].start_ms);
        plans.extend(found);
    }
    plans
}

/// 閉区間を昇順に並べ、重なる・端が同じものを 1 つにまとめる。
fn merge_intervals(mut intervals: Vec<TimeInterval>) -> Vec<TimeInterval> {
    intervals.sort_by_key(|i| (i.start_ms, i.end_ms));
    let mut merged: Vec<TimeInterval> = Vec::with_capacity(intervals.len());
    for interval in intervals {
        match merged.last_mut() {
            Some(last) if interval.start_ms <= last.end_ms => {
                last.end_ms = last.end_ms.max(interval.end_ms);
            }
            _ => merged.push(interval),
        }
    }
    merged
}

/// 区間 `i` が覆う桶の半開区間 `[頭, 終わり)`。境目の計算が `i64` に収まらない（`bucket_ms` が 0 以下を
/// 含む）ときは `None`。[`crate::bucket_start`] と同じ切り捨てを checked な算術で行う。
pub fn checked_bucket_range(i: &TimeInterval, bucket_ms: i64) -> Option<(i64, i64)> {
    if bucket_ms <= 0 {
        return None;
    }
    let start = i.start_ms.div_euclid(bucket_ms).checked_mul(bucket_ms)?;
    let end = i
        .end_ms
        .div_euclid(bucket_ms)
        .checked_mul(bucket_ms)?
        .checked_add(bucket_ms)?;
    Some((start, end))
}

/// 重なる区間に掛かる桶を、半開区間 `[頭, 終わり)` の昇順の列で返す（続く桶は 1 つにまとめる）。
/// 区間 `[s, e]`（閉区間）は `[bucket_start(s), bucket_start(e) + bucket_ms)` を覆う。
///
/// 桶の境目が `i64` で表せない区間（[`checked_bucket_range`] が `None`）は**飛ばす**（panic も
/// あふれた値も返さない）。そういう区間を持つ補正の印は [`CorrectionManifest::validate`] が断るので、
/// 有効な印の桶は飛ばされない。
pub fn covered_buckets(intervals: &[TimeInterval], bucket_ms: i64) -> Vec<(i64, i64)> {
    let mut ranges: Vec<(i64, i64)> = intervals
        .iter()
        .filter_map(|i| checked_bucket_range(i, bucket_ms))
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

fn in_ranges(ranges: &[(i64, i64)], t: i64) -> bool {
    ranges.iter().any(|&(start, end)| start <= t && t < end)
}

/// 突き合わせる元 1 つの行（[`merge_rows`]）。
#[derive(Debug, Clone, Copy)]
pub struct SourceRows<'a> {
    pub source: &'a SourceRef,
    /// その元のグループ（列・周期）。鍵はどの元も同じ。
    pub group: &'a RawGroup,
    /// `ptime` の昇順（重なりなし）、値は `group.columns` の順。
    pub rows: &'a [RawRow],
}

/// 突き合わせた行（[`merge_rows`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct MergedRows {
    /// `tag_key` で合わせた列（モジュール冒頭の「突き合わせ」）。`tstore_column` は `c1`, `c2`, …。
    pub columns: Vec<RawColumn>,
    /// `ptime` の昇順。値は `columns` の順。
    pub rows: Vec<RawRow>,
    /// 行ごとに、どの元の行か（[`merge_rows`] に渡した `inputs` の添字）。
    pub from: Vec<usize>,
}

/// 補正の集計を作れない・作らない理由。
#[derive(Debug, thiserror::Error)]
pub enum CorrectionError {
    /// 渡したものが約束に合わない（鍵の食い違い・同じ元・行の並び・値の数）。
    #[error("補正の集計の入力が正しくありません: {0}")]
    Invalid(String),
    /// 渡した元が、重なりでつながった 1 つの組になっていない。
    #[error("補正の集計に渡した元が 1 つの重なりの組になっていません")]
    NotOneComponent,
    /// 行の残った元どうしでグループの周期が違う（生の値から集計し直す）。
    #[error("周期の違う元が混ざるので補正の集計を作りません: {periods:?} ms")]
    MixedPeriod { periods: Vec<u32> },
    /// 行の残った元どうしで同じタグの型が違う（生の値から集計し直す）。
    #[error("タグ {tag_key} の型が元によって違うので補正の集計を作りません")]
    MixedDataType { tag_key: String },
    /// 行の残った元どうしで同じタグの単位が違う（値を換算せず混ぜないので、生の値から集計し直す）。
    /// 揃っているときの出力の列の単位は、寄与した元の単位（名前の元の単位ではない）。
    #[error("タグ {tag_key} の単位が元によって違うので補正の集計を作りません")]
    MixedUnit { tag_key: String },
    #[error(transparent)]
    Write(#[from] RawParquetError),
    #[error(transparent)]
    Manifest(#[from] ManifestError),
}

fn invalid<T>(message: impl Into<String>) -> Result<T, CorrectionError> {
    Err(CorrectionError::Invalid(message.into()))
}

/// 複数の元の同じグループの行を時刻で突き合わせ、同じ時刻は後から書かれた元の行を残す（純関数。
/// モジュール冒頭の「突き合わせ」）。
pub fn merge_rows(inputs: &[SourceRows<'_>]) -> Result<MergedRows, CorrectionError> {
    let Some(first) = inputs.first() else {
        return invalid("元が 1 つもありません");
    };
    for (i, input) in inputs.iter().enumerate() {
        if input.group.key != first.group.key {
            return invalid(format!(
                "グループの鍵が違います: {} と {}",
                first.group.key, input.group.key
            ));
        }
        if inputs[..i]
            .iter()
            .any(|o| o.source.same_source(input.source))
        {
            return invalid(format!(
                "同じ元 {} が 2 度あります",
                input.source.file_name()
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        if !input.group.columns.iter().all(|c| seen.insert(&c.tag_key)) {
            return invalid(format!(
                "元 {} のグループに同じタグが 2 度あります",
                input.source.file_name()
            ));
        }
        let width = input.group.columns.len();
        for (j, row) in input.rows.iter().enumerate() {
            if row.values.len() != width {
                return invalid(format!(
                    "元 {} の時刻 {} の行の値が {} 個です（列は {width} 個）",
                    input.source.file_name(),
                    row.ptime_ms,
                    row.values.len()
                ));
            }
            if j > 0 && input.rows[j - 1].ptime_ms >= row.ptime_ms {
                return invalid(format!(
                    "元 {} の行が時刻の昇順ではありません（{}）",
                    input.source.file_name(),
                    row.ptime_ms
                ));
            }
        }
    }
    // 後から書かれた順の位（大きいほど後）。
    let mut order: Vec<usize> = (0..inputs.len()).collect();
    order.sort_by(|&a, &b| cmp_write_order(inputs[a].source, inputs[b].source));
    let mut rank = vec![0usize; inputs.len()];
    for (r, &i) in order.iter().enumerate() {
        rank[i] = r;
    }
    // 列: 後の元から順に、まだ無い tag_key を足す。
    let mut columns: Vec<RawColumn> = Vec::new();
    for &i in order.iter().rev() {
        for column in &inputs[i].group.columns {
            if !columns.iter().any(|c| c.tag_key == column.tag_key) {
                columns.push(column.clone());
            }
        }
    }
    for (n, column) in columns.iter_mut().enumerate() {
        column.tstore_column = format!("c{}", n + 1);
    }
    let maps: Vec<Vec<usize>> = inputs
        .iter()
        .map(|input| {
            input
                .group
                .columns
                .iter()
                .map(|c| {
                    columns
                        .iter()
                        .position(|u| u.tag_key == c.tag_key)
                        .expect("列は全部足した")
                })
                .collect()
        })
        .collect();
    // 時刻の昇順、同じ時刻は後の元が先。各時刻の先頭だけを残す。
    let mut all: Vec<(i64, std::cmp::Reverse<usize>, usize, usize)> = inputs
        .iter()
        .enumerate()
        .flat_map(|(i, input)| {
            let r = rank[i];
            input
                .rows
                .iter()
                .enumerate()
                .map(move |(j, row)| (row.ptime_ms, std::cmp::Reverse(r), i, j))
        })
        .collect();
    all.sort_unstable();
    all.dedup_by_key(|entry| entry.0);
    let mut rows = Vec::with_capacity(all.len());
    let mut from = Vec::with_capacity(all.len());
    for (ptime_ms, _, i, j) in all {
        let mut values = vec![None; columns.len()];
        for (k, value) in inputs[i].rows[j].values.iter().enumerate() {
            values[maps[i][k]] = *value;
        }
        rows.push(RawRow { ptime_ms, values });
        from.push(i);
    }
    Ok(MergedRows {
        columns,
        rows,
        from,
    })
}

/// 補正の組の元 1 つ（[`write_correction`]）。
#[derive(Debug, Clone, Copy)]
pub struct CorrectionInput<'a> {
    pub source: &'a SourceRef,
    /// 行を読んだときの元の版（補正の印に記録する。行と同じスナップショットで読む）。
    pub version: &'a SourceVersion,
    /// その元のグループ（列・周期・表の番号）。
    pub group: &'a RawGroup,
    /// そのグループの全体の `ptime` の範囲（鍵は `group.key` と同じ）。
    pub span: &'a GroupSpan,
    /// 補正の 1 時間の桶に入る行を全部（モジュール冒頭の「呼ぶ側の約束」。外の行は捨てる）。
    pub rows: &'a [RawRow],
}

/// 1 つの組の補正の集計（1 分・1 時間）を一時の名前で `dir`（名前の元のフォルダ。
/// [`crate::ensure_archive_dir`]）に書き、補正の印を返す（公開はまだ。呼ぶ側が
/// [`crate::publish_correction`] する）。`inputs` は組の全部の元（並びは問わない）で、
/// 重なりでつながった 1 つの組でなければ [`CorrectionError::NotOneComponent`]。
/// `generation` は [`crate::next_correction_generation`]。失敗したら一時のファイルを消す。
pub fn write_correction(
    dir: &Arc<dyn ArchiveDir>,
    inputs: &[CorrectionInput<'_>],
    generation: u32,
    written_at_ms: i64,
) -> Result<CorrectionManifest, CorrectionError> {
    if generation == 0 {
        return invalid("世代は 1 からです");
    }
    let Some(first) = inputs.first() else {
        return Err(CorrectionError::NotOneComponent);
    };
    let key = first.group.key.as_str();
    if inputs
        .iter()
        .any(|input| input.group.key != key || input.span.key != key)
    {
        return invalid("グループの鍵が元によって違います");
    }
    let spans: Vec<SourceSpans<'_>> = inputs
        .iter()
        .map(|input| SourceSpans {
            source: input.source,
            groups: std::slice::from_ref(input.span),
        })
        .collect();
    let plans = plan_corrections(&spans);
    let [plan] = plans.as_slice() else {
        return Err(CorrectionError::NotOneComponent);
    };
    if plan.sources.len() != inputs.len() {
        return Err(CorrectionError::NotOneComponent);
    }
    let hours = plan.covered(HOUR_MS);
    let minutes = plan.covered(MINUTE_MS);
    let kept: Vec<Vec<RawRow>> = inputs
        .iter()
        .map(|input| {
            input
                .rows
                .iter()
                .filter(|row| in_ranges(&hours, row.ptime_ms))
                .cloned()
                .collect()
        })
        .collect();
    let source_rows: Vec<SourceRows<'_>> = inputs
        .iter()
        .zip(&kept)
        .map(|(input, rows)| SourceRows {
            source: input.source,
            group: input.group,
            rows,
        })
        .collect();
    let mut merged = merge_rows(&source_rows)?;
    // 行の残った元どうしで、周期とタグの型がそろうこと（モジュール冒頭）。
    let mut contributing: Vec<usize> = merged.from.clone();
    contributing.sort_unstable();
    contributing.dedup();
    let mut periods: Vec<u32> = contributing
        .iter()
        .map(|&i| inputs[i].group.period_ms)
        .collect();
    periods.sort_unstable();
    periods.dedup();
    if periods.len() > 1 {
        return Err(CorrectionError::MixedPeriod { periods });
    }
    for column in &mut merged.columns {
        let mut types = contributing.iter().filter_map(|&i| {
            inputs[i]
                .group
                .columns
                .iter()
                .find(|c| c.tag_key == column.tag_key)
                .map(|c| c.data_type.as_str())
        });
        if let Some(data_type) = types.next() {
            if types.any(|t| t != data_type) {
                return Err(CorrectionError::MixedDataType {
                    tag_key: column.tag_key.clone(),
                });
            }
            column.data_type = data_type.to_string();
        }
        let mut units = contributing.iter().filter_map(|&i| {
            inputs[i]
                .group
                .columns
                .iter()
                .find(|c| c.tag_key == column.tag_key)
                .map(|c| &c.unit)
        });
        if let Some(unit) = units.next() {
            if units.any(|u| u != unit) {
                return Err(CorrectionError::MixedUnit {
                    tag_key: column.tag_key.clone(),
                });
            }
            column.unit = unit.clone();
        }
    }
    let name_index = (0..inputs.len())
        .max_by(|&a, &b| cmp_write_order(inputs[a].source, inputs[b].source))
        .expect("元は 2 つ以上");
    let name = &inputs[name_index];
    let group = RawGroup {
        key: key.to_string(),
        name: name.group.name.clone(),
        period_ms: periods.first().copied().unwrap_or(name.group.period_ms),
        table_index: name.group.table_index,
        columns: merged.columns,
    };
    let temp = |kind| {
        naming::temp_file_name(&naming::correction_artifact_file_name(
            name.source,
            group.table_index,
            generation,
            kind,
        ))
    };
    let mut writer = AggregateWriter::create(
        dir,
        &temp(ArtifactKind::Agg1m),
        &temp(ArtifactKind::Agg1h),
        name.source,
        &group,
    )?;
    if let Err(error) = writer.write_rows_where(&merged.rows, &|t| in_ranges(&minutes, t)) {
        writer.abandon();
        return Err(error.into());
    }
    let written = writer.finish()?;
    let entry = |artifact: &crate::raw_parquet::WrittenArtifact| ArtifactEntry {
        path: naming::correction_artifact_file_name(
            name.source,
            group.table_index,
            generation,
            artifact.kind,
        ),
        size: artifact.size,
        hash: artifact.hash.clone(),
        group_key: key.to_string(),
        kind: artifact.kind,
    };
    let mut sources: Vec<CorrectionSource> = inputs
        .iter()
        .map(|input| CorrectionSource {
            source: input.source.clone(),
            source_version: input.version.clone(),
            ptime_min_ms: input.span.ptime_min_ms,
            ptime_max_ms: input.span.ptime_max_ms,
        })
        .collect();
    sources.sort_by(|a, b| cmp_write_order(&a.source, &b.source));
    let manifest = CorrectionManifest {
        format_version: CORRECTION_FORMAT_VERSION,
        group_key: key.to_string(),
        table_index: group.table_index,
        generation,
        sources,
        intervals: plan.intervals.clone(),
        files: vec![entry(&written.agg_1m), entry(&written.agg_1h)],
        written_at_ms,
    };
    if let Err(error) = manifest.validate() {
        for file in &manifest.files {
            let _ = dir.remove(&naming::temp_file_name(&file.path));
        }
        return Err(error.into());
    }
    Ok(manifest)
}

#[cfg(test)]
#[path = "correction_tests.rs"]
mod tests;
