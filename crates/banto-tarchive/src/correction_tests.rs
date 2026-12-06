//! [`crate::correction`]・[`crate::correction_manifest`]・[`crate::agg_route`] の試験。

use std::sync::Arc;

use super::*;
use crate::agg_read::read_agg_pieces;
use crate::agg_route::{route_aggregate, AggRouteError, AggSegment, AggTier};
use crate::correction_manifest::{
    correction_validity, CorrectionInvalid, CurrentVersion, KnownSource,
};
use crate::dir::{ArchiveFile, PathDir};
use crate::manifest::testing::source;
use crate::publish::{
    ensure_archive_dir, next_correction_generation, publish_correction, read_correction,
    PublishError,
};
use crate::rollup::AggPiece;
use crate::route::TstoreFile;
use crate::verify::{CheckedCorrection, DirProbe};

/// 正時にそろった時刻。
const T0: i64 = 1_800_000_000_000;
const S: i64 = 1000;

fn column(tag: &str, data_type: &str) -> RawColumn {
    RawColumn {
        tstore_column: format!("x-{tag}"),
        tag_key: tag.to_string(),
        tag_name: format!("{tag} の名前"),
        data_type: data_type.to_string(),
        unit: None,
        decimals: 1,
    }
}

fn group(period_ms: u32, table_index: u32, columns: &[(&str, &str)]) -> RawGroup {
    RawGroup {
        key: "g".to_string(),
        name: format!("表 {table_index}"),
        period_ms,
        table_index,
        columns: columns.iter().map(|&(t, d)| column(t, d)).collect(),
    }
}

fn row(ptime_ms: i64, values: &[Option<f64>]) -> RawRow {
    RawRow {
        ptime_ms,
        values: values.to_vec(),
    }
}

fn span(rows: &[RawRow]) -> GroupSpan {
    GroupSpan {
        key: "g".to_string(),
        table_index: 1,
        ptime_min_ms: rows.first().unwrap().ptime_ms,
        ptime_max_ms: rows.last().unwrap().ptime_ms,
    }
}

fn src(seq: u32) -> SourceRef {
    source(
        &format!("20261205-{seq:03}.sqlite3"),
        Some(&format!("a{seq}")),
        i64::from(seq) * 10,
    )
}

fn version(v: i64) -> SourceVersion {
    SourceVersion::DataVersion(v)
}

/// 試験の元 1 つ（元・版・グループ・範囲・行）。
struct Case {
    source: SourceRef,
    version: SourceVersion,
    group: RawGroup,
    span: GroupSpan,
    rows: Vec<RawRow>,
}

impl Case {
    fn new(seq: u32, group: RawGroup, rows: Vec<RawRow>) -> Self {
        Self {
            source: src(seq),
            version: version(i64::from(seq)),
            span: span(&rows),
            group,
            rows,
        }
    }

    fn input(&self) -> CorrectionInput<'_> {
        CorrectionInput {
            source: &self.source,
            version: &self.version,
            group: &self.group,
            span: &self.span,
            rows: &self.rows,
        }
    }
}

/// 補正の集計を書いて公開し、置き場のフォルダと印を返す。
fn write_and_publish(
    root: &std::path::Path,
    cases: &[&Case],
) -> (Arc<dyn ArchiveDir>, CorrectionManifest) {
    let inputs: Vec<CorrectionInput<'_>> = cases.iter().map(|c| c.input()).collect();
    let name_source = cases
        .iter()
        .map(|c| &c.source)
        .max_by(|a, b| cmp_write_order(a, b))
        .unwrap();
    let dir = ensure_archive_dir(&PathDir::new(root), name_source).unwrap();
    let manifest = write_correction(&dir, &inputs, 1, T0 + 99).unwrap();
    publish_correction(&*dir, &manifest).unwrap();
    (dir, manifest)
}

fn pieces(
    dir: &Arc<dyn ArchiveDir>,
    m: &CorrectionManifest,
    kind: ArtifactKind,
    tag: &str,
) -> Vec<AggPiece> {
    let file = ArchiveFile::new(Arc::clone(dir), m.file(kind).unwrap().path.clone());
    read_agg_pieces(&file, tag, T0 - 10 * HOUR_MS, T0 + 10 * HOUR_MS)
        .unwrap()
        .pieces
}

#[test]
fn the_design_example_counts_only_the_value_that_overwrote() {
    // 古い元: 100・0。新しい元: 同じ時刻の 100 を 2 に上書き → 件数 2・最大 2（3・100 ではない）。
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(100.0)]), row(T0 + S, &[Some(0.0)])],
    );
    let new = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(2.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&new, &old]);
    assert_eq!(
        m.intervals,
        [TimeInterval {
            start_ms: T0,
            end_ms: T0
        }]
    );
    assert_eq!(m.sources.len(), 2);
    assert!(m.sources[1].source.same_source(&new.source));
    for kind in [ArtifactKind::Agg1m, ArtifactKind::Agg1h] {
        let got = pieces(&dir, &m, kind, "t");
        assert_eq!(got.len(), 1, "{kind:?}");
        let p = &got[0];
        assert_eq!((p.count, p.min, p.max, p.sum), (2, 0.0, 2.0, 2.0));
        assert_eq!((p.first_value, p.last_value), (2.0, 0.0));
        assert_eq!(p.period_ms, 1000);
    }
    // 読み戻し: 名前が中身と合い、一覧がそろっている。
    let read = read_correction(&*dir, &m.file_name()).unwrap();
    assert_eq!(read, m);
    let checked = CheckedCorrection::check(read, &DirProbe::new(&*dir), None).unwrap();
    assert!(checked.is_complete());
    // 書き終えた世代へは書かない。
    assert!(matches!(
        publish_correction(&*dir, &m),
        Err(PublishError::GenerationExists { .. })
    ));
}

#[test]
fn bool_and_counter_columns_follow_the_merged_sequence() {
    let cols = [("b", "bit"), ("c", "f64")];
    // 古い: b 0,1,0、c 10,20,30。新しい: 真ん中の時刻だけ b 0・c 5（1 の値と増加を上書き）。
    let old = Case::new(
        1,
        group(1000, 1, &cols),
        vec![
            row(T0, &[Some(0.0), Some(10.0)]),
            row(T0 + S, &[Some(1.0), Some(20.0)]),
            row(T0 + 2 * S, &[Some(0.0), Some(30.0)]),
        ],
    );
    let new = Case::new(
        2,
        group(1000, 1, &cols),
        vec![row(T0 + S, &[Some(0.0), Some(5.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    let b = &pieces(&dir, &m, ArtifactKind::Agg1m, "b")[0];
    // 0, 0, 0: 1 の数も切り替わりも 0。
    assert_eq!((b.count, b.ones, b.transitions), (3, Some(0), Some(0)));
    let c = &pieces(&dir, &m, ArtifactKind::Agg1m, "c")[0];
    // 10 → 5 → 30: 減り 1 回（5）、増え 25。
    assert_eq!(
        (c.rise, c.falls, c.fall_sum),
        (Some(25.0), Some(1), Some(5.0))
    );
    assert_eq!((c.count, c.sum), (3, 45.0));
}

#[test]
fn buckets_touched_by_the_overlap_are_corrected_whole_and_others_are_left_out() {
    // 重なる区間は 1 時間目の 10 分 30 秒〜11 分 10 秒。1 分の補正は 10 分と 11 分の桶をまるごと、
    // 1 時間の補正はその時間の桶をまるごと（区間の外の行も）持ち、ほかの時間の行は持たない。
    let m10 = T0 + 10 * MINUTE_MS;
    let old_rows = vec![
        row(T0 + S, &[Some(1.0)]),
        row(m10 + 5 * S, &[Some(2.0)]),
        row(m10 + 30 * S, &[Some(3.0)]),
        row(m10 + 70 * S, &[Some(4.0)]),
    ];
    let new_rows = vec![
        row(m10 + 30 * S, &[Some(30.0)]),
        row(m10 + 90 * S, &[Some(50.0)]),
        row(T0 + HOUR_MS + S, &[Some(60.0)]),
    ];
    let old = Case::new(1, group(1000, 1, &[("t", "f64")]), old_rows);
    let new = Case::new(2, group(1000, 1, &[("t", "f64")]), new_rows);
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    assert_eq!(
        m.intervals,
        [TimeInterval {
            start_ms: m10 + 30 * S,
            end_ms: m10 + 70 * S
        }]
    );
    assert_eq!(m.covered(MINUTE_MS), [(m10, m10 + 2 * MINUTE_MS)]);
    assert_eq!(m.covered(HOUR_MS), [(T0, T0 + HOUR_MS)]);
    let minute: Vec<(i64, u64, f64)> = pieces(&dir, &m, ArtifactKind::Agg1m, "t")
        .iter()
        .map(|p| (p.bucket_start_ms, p.count, p.sum))
        .collect();
    // 10 分: 2・30（3 は上書き）。11 分: 4・50。0 分の 1 は 1 分の補正に入らない。
    assert_eq!(minute, [(m10, 2, 32.0), (m10 + MINUTE_MS, 2, 54.0)]);
    let hour: Vec<(i64, u64, f64)> = pieces(&dir, &m, ArtifactKind::Agg1h, "t")
        .iter()
        .map(|p| (p.bucket_start_ms, p.count, p.sum))
        .collect();
    // 1 時間: 1・2・30・4・50。次の時間の 60 は入らない。
    assert_eq!(hour, [(T0, 5, 87.0)]);
}

#[test]
fn a_single_point_overlap_of_closed_ranges_is_corrected() {
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(1.0)]), row(T0 + MINUTE_MS, &[Some(2.0)])],
    );
    let new = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![
            row(T0 + MINUTE_MS, &[Some(7.0)]),
            row(T0 + MINUTE_MS + S, &[Some(8.0)]),
        ],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    assert_eq!(
        m.intervals,
        [TimeInterval {
            start_ms: T0 + MINUTE_MS,
            end_ms: T0 + MINUTE_MS
        }]
    );
    let minute: Vec<(i64, u64, f64)> = pieces(&dir, &m, ArtifactKind::Agg1m, "t")
        .iter()
        .map(|p| (p.bucket_start_ms, p.count, p.max))
        .collect();
    assert_eq!(minute, [(T0 + MINUTE_MS, 2, 8.0)]);
    // 1 ms 離れていれば組にならない。
    let apart = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + MINUTE_MS + 1, &[Some(7.0)])],
    );
    let d = PathDir::shared(tmp.path());
    assert!(matches!(
        write_correction(&d, &[old.input(), apart.input()], 1, 0),
        Err(CorrectionError::NotOneComponent)
    ));
}

#[test]
fn three_sources_chained_by_overlaps_form_one_group_and_the_latest_wins() {
    let g = || group(1000, 1, &[("t", "f64")]);
    // A: 0〜4、B: 3〜6、C: 6〜8（A と C は重ならないが B を通してつながる）。
    let a = Case::new(
        1,
        g(),
        (0..=4).map(|i| row(T0 + i * S, &[Some(1.0)])).collect(),
    );
    let b = Case::new(
        2,
        g(),
        (3..=6).map(|i| row(T0 + i * S, &[Some(2.0)])).collect(),
    );
    let c = Case::new(
        3,
        g(),
        (6..=8).map(|i| row(T0 + i * S, &[Some(3.0)])).collect(),
    );
    let spans = [
        SourceSpans {
            source: &c.source,
            groups: std::slice::from_ref(&c.span),
        },
        SourceSpans {
            source: &a.source,
            groups: std::slice::from_ref(&a.span),
        },
        SourceSpans {
            source: &b.source,
            groups: std::slice::from_ref(&b.span),
        },
    ];
    let plans = plan_corrections(&spans);
    assert_eq!(plans.len(), 1);
    assert_eq!(
        plans[0].sources.iter().map(|s| s.seq()).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(
        plans[0].intervals,
        [
            TimeInterval {
                start_ms: T0 + 3 * S,
                end_ms: T0 + 4 * S
            },
            TimeInterval {
                start_ms: T0 + 6 * S,
                end_ms: T0 + 6 * S
            }
        ]
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&b, &c, &a]);
    assert!(m.name_source().same_source(&c.source));
    let p = &pieces(&dir, &m, ArtifactKind::Agg1m, "t")[0];
    // 0〜2 は A（1）、3〜5 は B（2）、6〜8 は C（3）: 3 + 6 + 9。
    assert_eq!((p.count, p.sum), (9, 18.0));
}

#[test]
fn merge_replaces_whole_rows_and_unions_columns_by_tag_key() {
    let old_group = group(1000, 1, &[("a", "f64"), ("b", "f64")]);
    let new_group = group(1000, 2, &[("c", "f64"), ("a", "f64")]);
    let old_src = src(1);
    let new_src = src(2);
    let old_rows = [
        row(T0, &[Some(1.0), Some(2.0)]),
        row(T0 + S, &[Some(3.0), Some(4.0)]),
    ];
    let new_rows = [row(T0 + S, &[Some(9.0), None])];
    let merged = merge_rows(&[
        SourceRows {
            source: &old_src,
            group: &old_group,
            rows: &old_rows,
        },
        SourceRows {
            source: &new_src,
            group: &new_group,
            rows: &new_rows,
        },
    ])
    .unwrap();
    // 列は新しい元の順（c・a）、続けて古い元にだけある b。名前は並びの番号。
    let tags: Vec<(&str, &str)> = merged
        .columns
        .iter()
        .map(|c| (c.tag_key.as_str(), c.tstore_column.as_str()))
        .collect();
    assert_eq!(tags, [("c", "c1"), ("a", "c2"), ("b", "c3")]);
    assert_eq!(
        merged.rows,
        [
            row(T0, &[None, Some(1.0), Some(2.0)]),
            // 新しい行をまるごと: a の NULL も b の無いことも、古い値で埋めない。
            row(T0 + S, &[Some(9.0), None, None]),
        ]
    );
    assert_eq!(merged.from, [0, 1]);
    // 同じ元を 2 度、並びの乱れは断る。
    let bad = [row(T0 + S, &[None, None]), row(T0, &[None, None])];
    for inputs in [
        vec![
            SourceRows {
                source: &old_src,
                group: &old_group,
                rows: &old_rows,
            },
            SourceRows {
                source: &old_src,
                group: &old_group,
                rows: &old_rows,
            },
        ],
        vec![SourceRows {
            source: &old_src,
            group: &old_group,
            rows: &bad,
        }],
    ] {
        assert!(matches!(
            merge_rows(&inputs),
            Err(CorrectionError::Invalid(_))
        ));
    }
}

#[test]
fn mixed_periods_or_types_among_contributing_sources_are_not_corrected() {
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(1.0)]), row(T0 + S, &[Some(2.0)])],
    );
    let slow = Case::new(
        2,
        group(5000, 1, &[("t", "f64")]),
        vec![row(T0 + S, &[Some(3.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let dir = PathDir::shared(tmp.path());
    assert!(matches!(
        write_correction(&dir, &[old.input(), slow.input()], 1, 0),
        Err(CorrectionError::MixedPeriod { periods }) if periods == [1000, 5000]
    ));
    let retyped = Case::new(
        2,
        group(1000, 1, &[("t", "bit")]),
        vec![row(T0 + S, &[Some(1.0)])],
    );
    assert!(matches!(
        write_correction(&dir, &[old.input(), retyped.input()], 1, 0),
        Err(CorrectionError::MixedDataType { tag_key }) if tag_key == "t"
    ));
    // 単位の違うタグも作らない（値を換算しない）。
    let with_unit = |unit: &str| {
        let mut g = group(1000, 1, &[("t", "f64")]);
        g.columns[0].unit = Some(unit.to_string());
        g
    };
    let mpa = Case::new(
        1,
        with_unit("MPa"),
        vec![row(T0, &[Some(1.0)]), row(T0 + S, &[Some(2.0)])],
    );
    let kpa = Case::new(2, with_unit("kPa"), vec![row(T0 + S, &[Some(2000.0)])]);
    assert!(matches!(
        write_correction(&dir, &[mpa.input(), kpa.input()], 1, 0),
        Err(CorrectionError::MixedUnit { tag_key }) if tag_key == "t"
    ));
    // 書きかけの一時のファイルは残さない。
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    // 単位の違う元でも、その行が全部上書きされて残らなければ作る。
    let older_mpa = Case {
        source: source("20261204-009.sqlite3", Some("b1"), 1),
        ..Case::new(9, with_unit("MPa"), vec![row(T0 + S, &[Some(9.0)])])
    };
    let tmp2 = tempfile::tempdir().unwrap();
    let (dir2, m2) = write_and_publish(tmp2.path(), &[&older_mpa, &kpa]);
    let p = &pieces(&dir2, &m2, ArtifactKind::Agg1m, "t")[0];
    assert_eq!((p.count, p.sum), (1, 2000.0));
    // 周期の違う元でも、その行が全部上書きされて残らなければ作る（行の残った元だけを比べる）。
    let earlier_slow = Case {
        source: source("20261204-009.sqlite3", Some("b1"), 1),
        ..Case::new(
            9,
            group(5000, 1, &[("t", "f64")]),
            vec![row(T0 + S, &[Some(9.0)])],
        )
    };
    let later = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + S, &[Some(7.0)])],
    );
    let (dir, m) = write_and_publish(tmp.path(), &[&earlier_slow, &later]);
    let p = &pieces(&dir, &m, ArtifactKind::Agg1m, "t")[0];
    assert_eq!((p.count, p.sum, p.period_ms), (1, 7.0, 1000));
}

#[test]
fn the_output_column_unit_is_that_of_the_contributing_source() {
    // 古い元 MPa は 01:00 の 1 件だけ、新しい元 kPa は 00:00 と 02:00。
    // 補正の桶（01:00〜02:00）に寄与するのは古い元だけなので、単位は MPa（kPa ではない）。
    let with_unit = |unit: &str| {
        let mut g = group(1000, 1, &[("t", "f64")]);
        g.columns[0].unit = Some(unit.to_string());
        g
    };
    let old_mpa = Case::new(1, with_unit("MPa"), vec![row(T0 + HOUR_MS, &[Some(5.0)])]);
    let new_kpa = Case::new(
        2,
        with_unit("kPa"),
        vec![row(T0, &[Some(1.0)]), row(T0 + 2 * HOUR_MS, &[Some(2.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&old_mpa, &new_kpa]);
    let file = ArchiveFile::new(
        Arc::clone(&dir),
        m.file(ArtifactKind::Agg1h).unwrap().path.clone(),
    );
    let reader = file.dir.open_read(&file.name).unwrap().unwrap();
    let builder =
        parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(reader).unwrap();
    let json = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .unwrap()
        .iter()
        .find(|kv| kv.key == crate::aggregate::AGG_METADATA_KEY)
        .and_then(|kv| kv.value.clone())
        .unwrap();
    let metadata = crate::aggregate::AggFileMetadata::from_json(&json).unwrap();
    assert_eq!(metadata.columns[0].unit.as_deref(), Some("MPa"));
}

/// 読み先の短い表し（試験の比べやすさのため）。
fn describe(tier: &AggTier<'_>) -> String {
    match tier {
        AggTier::PerSource => "per-source".to_string(),
        AggTier::Correction(checked) => format!("correction {}", checked.manifest().generation),
        AggTier::FromRaw { sources } => format!(
            "raw {}",
            sources
                .iter()
                .map(|s| s.seq().to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

fn known<'a>(case: &'a Case, current: &'a SourceVersion) -> KnownSource<'a> {
    KnownSource {
        source: &case.source,
        version: CurrentVersion::Archived(current),
        span: Some(&case.span),
    }
}

#[test]
fn a_correction_is_invalid_when_a_version_changes_a_source_is_gone_or_a_new_one_overlaps() {
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(1.0)]), row(T0 + 10 * S, &[Some(2.0)])],
    );
    let new = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + 5 * S, &[Some(3.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (_dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    let (v1, v2) = (old.version.clone(), new.version.clone());
    assert_eq!(
        correction_validity(&m, &[known(&old, &v1), known(&new, &v2)]),
        Ok(())
    );
    // tstore のファイルが残っていれば、その版で比べる。
    let tstore = TstoreFile {
        source: new.source.clone(),
        data_version: Some(2),
        content_hash: None,
    };
    let from_tstore = KnownSource {
        source: &new.source,
        version: CurrentVersion::Tstore(&tstore),
        span: Some(&new.span),
    };
    assert_eq!(
        correction_validity(&m, &[known(&old, &v1), from_tstore]),
        Ok(())
    );
    let changed = version(99);
    assert_eq!(
        correction_validity(&m, &[known(&old, &v1), known(&new, &changed)]),
        Err(CorrectionInvalid::VersionChanged {
            file_name: new.source.file_name().to_string()
        })
    );
    let unknown = KnownSource {
        source: &new.source,
        version: CurrentVersion::Unknown,
        span: Some(&new.span),
    };
    assert!(matches!(
        correction_validity(&m, &[known(&old, &v1), unknown]),
        Err(CorrectionInvalid::VersionChanged { .. })
    ));
    assert_eq!(
        correction_validity(&m, &[known(&old, &v1)]),
        Err(CorrectionInvalid::SourceGone {
            file_name: new.source.file_name().to_string()
        })
    );
    // 記録に無い元: 範囲が重なれば無効、離れていれば有効のまま。
    let third = Case::new(
        3,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + 10 * S, &[Some(4.0)])],
    );
    let v3 = third.version.clone();
    assert_eq!(
        correction_validity(
            &m,
            &[known(&old, &v1), known(&new, &v2), known(&third, &v3)]
        ),
        Err(CorrectionInvalid::NewSource {
            file_name: third.source.file_name().to_string()
        })
    );
    let apart = Case::new(
        3,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + 11 * S, &[Some(4.0)])],
    );
    assert_eq!(
        correction_validity(
            &m,
            &[known(&old, &v1), known(&new, &v2), known(&apart, &v3)]
        ),
        Ok(())
    );
    // 同じ名前で作り直された元（id が違う）も新しい元。
    let recreated = Case {
        source: source("20261205-002.sqlite3", Some("ff"), 500),
        ..Case::new(
            2,
            group(1000, 1, &[("t", "f64")]),
            vec![row(T0 + 5 * S, &[Some(5.0)])],
        )
    };
    assert!(matches!(
        correction_validity(
            &m,
            &[known(&old, &v1), known(&new, &v2), known(&recreated, &v2)]
        ),
        Err(CorrectionInvalid::NewSource { .. })
    ));
}

#[test]
fn the_manifest_rejects_intervals_that_do_not_follow_from_the_sources() {
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(1.0)]), row(T0 + 10 * S, &[Some(2.0)])],
    );
    let new = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + 5 * S, &[Some(3.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (_dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    let json = m.to_json().unwrap();
    assert_eq!(CorrectionManifest::from_json(&json).unwrap(), m);
    let mut wrong = m.clone();
    wrong.intervals[0].end_ms += 1;
    assert!(wrong.validate().is_err());
    let mut reversed = m.clone();
    reversed.sources.reverse();
    assert!(reversed.validate().is_err());
    let mut one = m.clone();
    one.sources.pop();
    assert!(one.validate().is_err());
    let mut apart = m.clone();
    apart.sources[1].ptime_min_ms = T0 + 11 * S;
    apart.sources[1].ptime_max_ms = T0 + 11 * S;
    assert!(apart.validate().is_err());
    let mut renamed = m.clone();
    renamed.files[0].path = "x.parquet".to_string();
    assert!(renamed.validate().is_err());
    let mut text: serde_json::Value = serde_json::from_slice(&json).unwrap();
    text["format_version"] = 2.into();
    assert!(CorrectionManifest::from_json(text.to_string().as_bytes()).is_err());
    text["format_version"] = 1.into();
    text["extra"] = 1.into();
    assert!(CorrectionManifest::from_json(text.to_string().as_bytes()).is_err());
    // 次の世代は名前の元・表の番号ごと。
    assert_eq!(next_correction_generation(&new.source, 1, [&m], &[]), 2);
    assert_eq!(next_correction_generation(&new.source, 2, [&m], &[]), 1);
    assert_eq!(next_correction_generation(&old.source, 1, [&m], &[]), 1);
}

#[test]
fn a_manifest_with_times_whose_bucket_edges_overflow_is_rejected() {
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(1.0)]), row(T0 + 10 * S, &[Some(2.0)])],
    );
    let new = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0 + 5 * S, &[Some(3.0)])],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (_dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    for (start, end) in [
        (i64::MIN, i64::MIN + 5),
        (i64::MIN + 1, T0),
        (T0, i64::MAX),
        (i64::MAX - 5, i64::MAX),
    ] {
        let mut bad = m.clone();
        bad.intervals = vec![TimeInterval {
            start_ms: start,
            end_ms: end,
        }];
        assert!(bad.validate().is_err(), "{start}..{end}");
        // 飛ばすだけで panic しない。
        let buckets = covered_buckets(&bad.intervals, HOUR_MS);
        assert!(buckets.is_empty(), "{start}..{end}");
        let _ = bad.covered(MINUTE_MS);
    }
    assert!(covered_buckets(&m.intervals, HOUR_MS).len() == 1);
}

#[test]
fn route_switches_by_bucket_between_per_source_correction_and_raw() {
    let m10 = T0 + 10 * MINUTE_MS;
    let old = Case::new(
        1,
        group(1000, 1, &[("t", "f64")]),
        vec![row(T0, &[Some(1.0)]), row(m10 + 30 * S, &[Some(2.0)])],
    );
    let new = Case::new(
        2,
        group(1000, 1, &[("t", "f64")]),
        vec![
            row(m10 + 20 * S, &[Some(3.0)]),
            row(T0 + HOUR_MS, &[Some(4.0)]),
        ],
    );
    let alone = Case {
        source: source("20261206-001.sqlite3", Some("cc"), 900),
        ..Case::new(
            3,
            group(1000, 1, &[("t", "f64")]),
            vec![row(T0 + 3 * HOUR_MS, &[Some(5.0)])],
        )
    };
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&old, &new]);
    let checked = [CheckedCorrection::check(m, &DirProbe::new(&*dir), None).unwrap()];
    let (v1, v2, v3) = (
        old.version.clone(),
        new.version.clone(),
        alone.version.clone(),
    );
    let all = [known(&old, &v1), known(&new, &v2), known(&alone, &v3)];
    let (from, to) = (T0, T0 + HOUR_MS);
    let route =
        |source: &SourceRef, known: &[KnownSource<'_>], corrections: &[CheckedCorrection]| {
            route_aggregate(source, "g", MINUTE_MS, from, to, known, corrections)
                .unwrap()
                .into_iter()
                .map(|seg| (seg.from_ms, seg.to_ms, describe(&seg.tier)))
                .collect::<Vec<_>>()
        };
    let expect = |tier: &str| {
        vec![
            (from, m10, "per-source".to_string()),
            (m10, m10 + MINUTE_MS, tier.to_string()),
            (m10 + MINUTE_MS, to, "per-source".to_string()),
        ]
    };
    let corrected = expect("correction 1");
    assert_eq!(route(&old.source, &all, &checked), corrected);
    assert_eq!(route(&new.source, &all, &checked), corrected);
    // 重なりの無い元は全部が元ごとの集計。
    assert_eq!(
        route(&alone.source, &all, &checked),
        [(from, to, "per-source".to_string())]
    );
    // 補正が無い・無効（版の変化）なら、補正の桶は生の値から。
    let raw = expect("raw 1,2");
    assert_eq!(route(&old.source, &all, &[]), raw);
    let changed = version(77);
    let moved = [known(&old, &v1), known(&new, &changed), known(&alone, &v3)];
    assert_eq!(route(&old.source, &moved, &checked), raw);
    // 一覧の欠けた補正は使わない。
    let incomplete = [CheckedCorrection::check(
        checked[0].manifest().clone(),
        &crate::verify::testing::MapProbe::default(),
        None,
    )
    .unwrap()];
    assert_eq!(route(&old.source, &all, &incomplete), raw);
    // 1 時間の桶でも同じ。
    assert_eq!(
        route_aggregate(
            &old.source,
            "g",
            HOUR_MS,
            T0,
            T0 + 2 * HOUR_MS,
            &all,
            &checked
        )
        .unwrap(),
        [
            AggSegment {
                from_ms: T0,
                to_ms: T0 + HOUR_MS,
                tier: AggTier::Correction(&checked[0]),
            },
            AggSegment {
                from_ms: T0 + HOUR_MS,
                to_ms: T0 + 2 * HOUR_MS,
                tier: AggTier::PerSource,
            },
        ]
    );
    assert_eq!(
        route_aggregate(
            &old.source,
            "g",
            MINUTE_MS,
            T0 + 1,
            T0 + HOUR_MS,
            &all,
            &checked
        ),
        Err(AggRouteError::Misaligned {
            bucket_ms: MINUTE_MS,
            from_ms: T0 + 1,
            to_ms: T0 + HOUR_MS
        })
    );
}

/// 元ごとの集計（1 分・1 時間）を書いて、タグ `t` の行を読む。
fn per_source_pieces(dir: &Arc<dyn ArchiveDir>, case: &Case, kind: ArtifactKind) -> Vec<AggPiece> {
    let name = |suffix: &str| format!("per-source-{}-{suffix}.parquet", case.source.seq());
    let (minute, hour) = (name("m"), name("h"));
    let mut writer =
        crate::aggregate::AggregateWriter::create(dir, &minute, &hour, &case.source, &case.group)
            .unwrap();
    writer.write_rows(&case.rows).unwrap();
    writer.finish().unwrap();
    let file = match kind {
        ArtifactKind::Agg1m => minute,
        _ => hour,
    };
    read_agg_pieces(
        &ArchiveFile::new(Arc::clone(dir), file),
        "t",
        T0 - 10 * HOUR_MS,
        T0 + 10 * HOUR_MS,
    )
    .unwrap()
    .pieces
}

/// 区間 `[from_ms, to_ms)` を 1 区間に合わせる。
fn roll_one(pieces: &[AggPiece], from_ms: i64, to_ms: i64) -> crate::rollup::RolledBucket {
    let spec = crate::rollup::RollupSpec {
        width_ms: to_ms - from_ms,
        offset_ms: 0,
        from_ms,
        to_ms,
        integration: crate::rollup::Integration::None,
    };
    let mut rolled = crate::rollup::roll_up(pieces, None, &spec).unwrap();
    assert_eq!(rolled.len(), 1);
    rolled.remove(0)
}

#[test]
fn a_source_outside_the_group_keeps_its_rows_in_a_corrected_bucket() {
    // A 00:00〜00:10、B 00:05〜00:15 が重なり、C 00:20〜00:30 は組の外（同じ鍵）。
    // 1 時間の桶 00:00〜01:00 は補正の側だが、補正の集計は A・B の行だけ。
    let g = || group(1000, 1, &[("t", "f64")]);
    let a = Case::new(
        1,
        g(),
        vec![
            row(T0, &[Some(1.0)]),
            row(T0 + 10 * MINUTE_MS, &[Some(2.0)]),
        ],
    );
    let b = Case::new(
        2,
        g(),
        vec![
            row(T0 + 5 * MINUTE_MS, &[Some(3.0)]),
            row(T0 + 15 * MINUTE_MS, &[Some(4.0)]),
        ],
    );
    let c = Case::new(
        3,
        g(),
        vec![
            row(T0 + 20 * MINUTE_MS, &[Some(5.0)]),
            row(T0 + 30 * MINUTE_MS, &[Some(6.0)]),
        ],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&a, &b]);
    let checked = [CheckedCorrection::check(m.clone(), &DirProbe::new(&*dir), None).unwrap()];
    let (va, vb, vc) = (a.version.clone(), b.version.clone(), c.version.clone());
    let all = [known(&a, &va), known(&b, &vb), known(&c, &vc)];
    let (from, to) = (T0, T0 + HOUR_MS);
    let route = |s: &SourceRef, corrections: &[CheckedCorrection]| {
        route_aggregate(s, "g", HOUR_MS, from, to, &all, corrections)
            .unwrap()
            .into_iter()
            .map(|seg| (seg.from_ms, seg.to_ms, describe(&seg.tier)))
            .collect::<Vec<_>>()
    };
    let whole = |tier: &str| vec![(from, to, tier.to_string())];
    assert_eq!(route(&a.source, &checked), whole("correction 1"));
    assert_eq!(route(&b.source, &checked), whole("correction 1"));
    // C は組に入らないので、同じ桶でも元ごとの集計（補正にも生の値の組にも入らない）。
    assert_eq!(route(&c.source, &checked), whole("per-source"));
    assert_eq!(route(&a.source, &[]), whole("raw 1,2"));
    assert_eq!(route(&c.source, &[]), whole("per-source"));
    // 補正（A・B）と C の元ごとの集計は同じ桶でも時刻が重ならず、合わせても落ちず二重にもならない。
    let mut used = pieces(&dir, &m, ArtifactKind::Agg1h, "t");
    used.extend(per_source_pieces(&dir, &c, ArtifactKind::Agg1h));
    let rolled = roll_one(&used, from, to);
    assert_eq!((rolled.count, rolled.min, rolled.max), (6, 1.0, 6.0));
    assert_eq!(rolled.mean, 21.0 / 6.0);
    assert_eq!(
        (rolled.first_ptime_ms, rolled.last_ptime_ms),
        (T0, T0 + 30 * MINUTE_MS)
    );
}

#[test]
fn a_source_outside_the_group_keeps_its_rows_in_a_corrected_minute_bucket() {
    // A 00:00:00〜00:10:00 と B 00:10:00 の 1 点の重なり → 1 分の桶 00:10 が補正の側。
    // C 00:10:30〜00:20:00 は B の最大より後で組の外だが、同じ 1 分の桶に行がある。
    let g = || group(1000, 1, &[("t", "f64")]);
    let m10 = T0 + 10 * MINUTE_MS;
    let a = Case::new(1, g(), vec![row(T0, &[Some(1.0)]), row(m10, &[Some(2.0)])]);
    let b = Case::new(2, g(), vec![row(m10, &[Some(9.0)])]);
    let c = Case::new(
        3,
        g(),
        vec![
            row(m10 + 30 * S, &[Some(5.0)]),
            row(T0 + 20 * MINUTE_MS, &[Some(6.0)]),
        ],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (dir, m) = write_and_publish(tmp.path(), &[&a, &b]);
    let checked = [CheckedCorrection::check(m.clone(), &DirProbe::new(&*dir), None).unwrap()];
    let (va, vb, vc) = (a.version.clone(), b.version.clone(), c.version.clone());
    let all = [known(&a, &va), known(&b, &vb), known(&c, &vc)];
    let route = |s: &SourceRef| {
        route_aggregate(s, "g", MINUTE_MS, T0, T0 + HOUR_MS, &all, &checked)
            .unwrap()
            .into_iter()
            .map(|seg| (seg.from_ms, seg.to_ms, describe(&seg.tier)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        route(&a.source),
        [
            (T0, m10, "per-source".to_string()),
            (m10, m10 + MINUTE_MS, "correction 1".to_string()),
            (m10 + MINUTE_MS, T0 + HOUR_MS, "per-source".to_string()),
        ]
    );
    assert_eq!(
        route(&c.source),
        [(T0, T0 + HOUR_MS, "per-source".to_string())]
    );
    // 桶 00:10: 補正（後から書かれた B の 9）と C の 00:10:30 の 5。
    let mut used = pieces(&dir, &m, ArtifactKind::Agg1m, "t");
    used.extend(per_source_pieces(&dir, &c, ArtifactKind::Agg1m));
    let rolled = roll_one(&used, m10, m10 + MINUTE_MS);
    assert_eq!(
        (rolled.count, rolled.first_value, rolled.last_value),
        (2, 9.0, 5.0)
    );
    assert_eq!(
        (rolled.first_ptime_ms, rolled.last_ptime_ms),
        (m10, m10 + 30 * S)
    );
}
