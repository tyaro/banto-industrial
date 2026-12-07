//! [`super`]（古い世代の掃除の判定）の試験。名前の一覧と印の要約だけで書く。

use super::*;

const ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER_ID: &str = "fedcba9876543210fedcba9876543210";
const STEM: &str = "20260712-001";
const NOW: i64 = 1_800_000_000_000;
/// ちょうど 30 日前。
const OLD: i64 = NOW - OLD_GENERATION_RETENTION_MS;

fn manifest(id: &str, g: u32) -> String {
    format!("{STEM}.{id}.g{g:04}.manifest.json")
}

fn artifact(id: &str, g: u32, kind: &str, s: u32) -> String {
    format!("{STEM}.{id}.g{g:04}.{kind}.s{s}.parquet")
}

/// 世代 `g` の印と成果物 2 つ。
fn generation(id: &str, g: u32) -> Vec<String> {
    vec![
        manifest(id, g),
        artifact(id, g, "raw", 1),
        artifact(id, g, "agg1h", 1),
    ]
}

fn correction(id: &str, s: u32, c: u32) -> String {
    format!("{STEM}.{id}.s{s}.c{c:04}.correction.json")
}

fn correction_artifact(id: &str, s: u32, c: u32, kind: &str) -> String {
    format!("{STEM}.{id}.s{s}.c{c:04}.{kind}.parquet")
}

fn summary(file_name: String, written_at_ms: i64, complete: bool) -> MarkerSummary {
    MarkerSummary {
        file_name,
        written_at_ms,
        complete,
        monotone_version: true,
    }
}

fn removed_names(plan: &[GenerationRemoval]) -> Vec<String> {
    let mut out: Vec<String> = plan
        .iter()
        .flat_map(|r| r.marker.iter().chain(r.files.iter()).cloned())
        .collect();
    out.sort();
    out
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[test]
fn names_parse_only_in_the_exact_form() {
    let p = parse_generation_file_name(&manifest(ID, 3)).unwrap();
    assert_eq!(p.generation, 3);
    assert!(p.is_marker);
    assert_eq!(p.key.file_id.as_deref(), Some(ID));
    assert_eq!(p.key.correction_table, None);

    let tmp = parse_generation_file_name(&format!("{}.tmp", manifest(ID, 3))).unwrap();
    assert!(!tmp.is_marker);
    assert_eq!(tmp.generation, 3);

    let c = parse_generation_file_name(&correction_artifact(ID, 2, 5, "agg1m")).unwrap();
    assert_eq!(
        (c.key.correction_table, c.generation, c.is_marker),
        (Some(2), 5, false)
    );
    let cm = parse_generation_file_name(&correction(ID, 2, 5)).unwrap();
    assert!(cm.is_marker);
    assert_eq!(cm.key, c.key);

    let noid = parse_generation_file_name(&manifest(NO_ID, 1)).unwrap();
    assert_eq!(noid.key.file_id, None);

    for bad in [
        format!("{STEM}.{ID}.g1.manifest.json"),       // 0 埋めが違う
        format!("{STEM}.{ID}.g0001.weird.s1.parquet"), // 知らない種類
        format!("{STEM}.{ID}.g0001.raw.s01.parquet"),  // 表の番号の 0 埋め
        format!("{STEM}.{ID}.g0001.manifest.json.bak"), // 知らない終わり
        format!("{STEM}.{ID}.s1.c0001.raw.json"),
        "20260712-001.sqlite3".to_string(),
        "notes.txt".to_string(),
    ] {
        assert_eq!(parse_generation_file_name(&bad), None, "{bad}");
    }
}

#[test]
fn an_old_generation_goes_exactly_30_days_after_the_newer_complete_one() {
    let names: Vec<String> = [generation(ID, 1), generation(ID, 2)].concat();
    let markers = [summary(manifest(ID, 2), OLD, true)];
    let plan = plan_generation_cleanup(&names, &markers, NOW);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].generation, 1);
    assert_eq!(plan[0].marker.as_deref(), Some(manifest(ID, 1).as_str()));
    assert_eq!(
        plan[0].files,
        sorted(vec![artifact(ID, 1, "agg1h", 1), artifact(ID, 1, "raw", 1)])
    );

    // 1 ms 足りない。
    let markers = [summary(manifest(ID, 2), OLD + 1, true)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
}

#[test]
fn an_incomplete_or_unreadable_newer_generation_does_not_count() {
    let names: Vec<String> = [generation(ID, 1), generation(ID, 2)].concat();
    // 成果物が欠けた H。
    let markers = [summary(manifest(ID, 2), OLD, false)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
    // 読めない H（要約が無い）。
    assert!(plan_generation_cleanup(&names, &[], NOW).is_empty());
    // 版が単調でない H。
    let mut hashed = summary(manifest(ID, 2), OLD, true);
    hashed.monotone_version = false;
    assert!(plan_generation_cleanup(&names, &[hashed], NOW).is_empty());
    // 一覧に無い印の要約。
    let names_without_h: Vec<String> = generation(ID, 1);
    let markers = [summary(manifest(ID, 2), OLD, true)];
    assert!(plan_generation_cleanup(&names_without_h, &markers, NOW).is_empty());
}

#[test]
fn a_future_written_at_does_not_count() {
    let names: Vec<String> = [generation(ID, 1), generation(ID, 2)].concat();
    let markers = [summary(manifest(ID, 2), NOW + 1, true)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
    let markers = [summary(manifest(ID, 2), i64::MAX, true)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
}

#[test]
fn the_newest_complete_and_newer_incomplete_generations_stay() {
    // 1, 2（そろった・30 日以上前）, 3（そろった・新しい）, 4（そろっていない）, 5（読めない）。
    let names: Vec<String> = [
        generation(ID, 1),
        generation(ID, 2),
        generation(ID, 3),
        generation(ID, 4),
        generation(ID, 5),
    ]
    .concat();
    let markers = [
        summary(manifest(ID, 1), OLD - 10, true),
        summary(manifest(ID, 2), OLD, true),
        summary(manifest(ID, 3), NOW - 1, true),
        summary(manifest(ID, 4), OLD, false),
    ];
    let plan = plan_generation_cleanup(&names, &markers, NOW);
    assert_eq!(removed_names(&plan), sorted(generation(ID, 1)));
    // 根拠は数えてよい H の一番大きいもの（世代 2）。呼ぶ側はこれだけをハッシュまで照合する。
    assert!(plan.iter().all(|r| r.justified_by == manifest(ID, 2)));
}

#[test]
fn noid_sources_are_never_touched() {
    let names: Vec<String> = [generation(NO_ID, 1), generation(NO_ID, 2)].concat();
    let markers = [summary(manifest(NO_ID, 2), OLD, true)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
    assert!(markers_to_read(&names).is_empty());

    let names = vec![
        correction(NO_ID, 1, 1),
        correction(NO_ID, 1, 2),
        correction_artifact(NO_ID, 1, 1, "agg1m"),
    ];
    let markers = [summary(correction(NO_ID, 1, 2), OLD, true)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
}

#[test]
fn leftovers_without_a_marker_and_temp_files_of_old_generations_go_too() {
    let names = vec![
        // 印の無い世代 1 の残り（成果物と一時の名前）。
        artifact(ID, 1, "raw", 1),
        format!("{}.tmp", artifact(ID, 1, "agg1m", 1)),
        format!("{}.tmp", manifest(ID, 1)),
        // 印が読めない世代 2（要約が無い）。
        manifest(ID, 2),
        artifact(ID, 2, "raw", 1),
        // そろった世代 3。
        manifest(ID, 3),
        artifact(ID, 3, "raw", 1),
        // 世代 4 の一時の名前（書いている途中）。
        format!("{}.tmp", artifact(ID, 4, "raw", 1)),
    ];
    let markers = [summary(manifest(ID, 3), OLD, true)];
    let plan = plan_generation_cleanup(&names, &markers, NOW);
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].generation, 1);
    assert_eq!(plan[0].marker, None);
    assert_eq!(
        plan[0].files,
        sorted(vec![
            artifact(ID, 1, "raw", 1),
            format!("{}.tmp", artifact(ID, 1, "agg1m", 1)),
            format!("{}.tmp", manifest(ID, 1)),
        ])
    );
    assert_eq!(plan[1].generation, 2);
    assert_eq!(plan[1].marker.as_deref(), Some(manifest(ID, 2).as_str()));
    assert_eq!(plan[1].files, vec![artifact(ID, 2, "raw", 1)]);
}

#[test]
fn other_sources_corrections_and_foreign_names_are_left_alone() {
    let names: Vec<String> = [
        generation(ID, 1),
        generation(ID, 2),
        generation(OTHER_ID, 1),
        vec![
            correction(ID, 1, 1),
            correction_artifact(ID, 1, 1, "agg1m"),
            format!("{STEM}.{ID}.g1.raw.s1.parquet"),
            "readme.txt".to_string(),
        ],
    ]
    .concat();
    let markers = [summary(manifest(ID, 2), OLD, true)];
    let plan = plan_generation_cleanup(&names, &markers, NOW);
    assert_eq!(removed_names(&plan), sorted(generation(ID, 1)));
    assert!(plan.iter().all(|r| r.key.correction_table.is_none()));
}

#[test]
fn correction_generations_follow_the_same_rule_per_group() {
    let names = vec![
        correction(ID, 1, 1),
        correction_artifact(ID, 1, 1, "agg1m"),
        correction_artifact(ID, 1, 1, "agg1h"),
        correction(ID, 1, 2),
        correction_artifact(ID, 1, 2, "agg1m"),
        correction_artifact(ID, 1, 2, "agg1h"),
        // 別の組（表の番号が違う）は世代 1 だけ。
        correction(ID, 2, 1),
        correction_artifact(ID, 2, 1, "agg1m"),
        // 元の世代 1 は印の無い残り（元の世代には H が無いので残る）。
        artifact(ID, 1, "raw", 1),
    ];
    let markers = [
        summary(correction(ID, 1, 2), OLD, true),
        summary(correction(ID, 2, 1), OLD, true),
    ];
    let plan = plan_generation_cleanup(&names, &markers, NOW);
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].key.correction_table, Some(1));
    assert_eq!(plan[0].justified_by, correction(ID, 1, 2));
    assert_eq!(
        plan[0].marker.as_deref(),
        Some(correction(ID, 1, 1).as_str())
    );
    assert_eq!(
        plan[0].files,
        sorted(vec![
            correction_artifact(ID, 1, 1, "agg1h"),
            correction_artifact(ID, 1, 1, "agg1m"),
        ])
    );

    // そろっていない補正の H は数えない。
    let markers = [summary(correction(ID, 1, 2), OLD, false)];
    assert!(plan_generation_cleanup(&names, &markers, NOW).is_empty());
    // 元の印の H は補正の組の H にならない（逆も）。
    let mixed: Vec<String> = [names.clone(), generation(ID, 2)].concat();
    let markers = [summary(manifest(ID, 2), OLD, true)];
    let plan = plan_generation_cleanup(&mixed, &markers, NOW);
    assert_eq!(removed_names(&plan), vec![artifact(ID, 1, "raw", 1)]);
}

#[test]
fn markers_come_separately_so_they_can_go_first() {
    let names: Vec<String> = [generation(ID, 1), generation(ID, 2), generation(ID, 3)].concat();
    let markers = [summary(manifest(ID, 3), OLD, true)];
    let plan = plan_generation_cleanup(&names, &markers, NOW);
    assert_eq!(plan.len(), 2);
    for (removal, g) in plan.iter().zip([1, 2]) {
        assert_eq!(removal.generation, g);
        assert_eq!(removal.marker, Some(manifest(ID, g)));
        assert!(removal.files.iter().all(|f| !f.ends_with(".manifest.json")));
        assert_eq!(removal.files.len(), 2);
        assert_eq!(removal.justified_by, manifest(ID, 3));
    }
}

#[test]
fn only_markers_of_sources_with_several_generations_are_read() {
    let names: Vec<String> = [
        generation(ID, 1),
        generation(OTHER_ID, 1),
        vec![
            format!("{}.tmp", artifact(ID, 2, "raw", 1)),
            correction(ID, 1, 1),
            correction(ID, 1, 2),
            format!("{}.tmp", correction(ID, 1, 3)),
        ],
    ]
    .concat();
    assert_eq!(
        markers_to_read(&names),
        sorted(vec![
            manifest(ID, 1),
            correction(ID, 1, 1),
            correction(ID, 1, 2)
        ])
    );
}
