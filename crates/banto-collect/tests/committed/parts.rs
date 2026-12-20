//! #1209 日中の計画変更。区間ごとに正しい転記でも、一日分として成立するかを別に確かめる。
use super::*;
use banto_collect::committed::{day_part_dir, reopen_sealed_parts, verify_sealed_parts, DayPart};

#[derive(Clone)]
struct Part {
    config: StoreConfig,
    day: Day,
    window: SessionWindow,
}

impl Part {
    fn input(&self) -> DayPart<'_> {
        DayPart {
            config: &self.config,
            expected: &self.day,
            windows: std::slice::from_ref(&self.window),
        }
    }
}

fn plans() -> [Part; 3] {
    let (config, mut day) = fixture(&[("level", Source::Real, ValueType::Number)]);
    let midnight = day.from_ms;
    let noon = midnight + 12 * HOUR;
    // 前日から続く 1 秒周期の次回予定は .500。終了は .200 なので 0 件で正しい。
    day.to_ms = midnight + 200;
    day.session_members[0].session_id = "previous".into();
    let first = Part {
        config,
        window: window("previous", midnight - 500, day.to_ms),
        day,
    };

    let (config, mut day) = shared_gap_fixture();
    day.plan_version += 1;
    day.mapping_version += 1;
    day.from_ms = first.day.to_ms;
    day.to_ms = noon;
    let morning = Part {
        config,
        window: window("session-A", day.from_ms, noon),
        day,
    };

    // 正午で run を外し、level の区間・周期を変更。正午の観測は後の計画に入る。
    let (mut config, mut day) = fixture(&[("level", Source::Real, ValueType::Number)]);
    day.plan_id = "plan-B".into();
    day.plan_version += 2;
    day.mapping_version += 2;
    day.from_ms = noon;
    config.groups[0].period_ms = 2000;
    day.mappings[0].period_ms = 2000;
    day.mappings[0].segment_id = "new-level".into();
    day.session_members[0].segment_id = "new-level".into();
    day.session_members[0].session_id = "afternoon".into();
    day.observations.push(Observation {
        session_id: "afternoon".into(),
        commit_version: 3,
        sample_time_ms: noon,
        ingested_at_ms: noon,
        source_time_ms: Some(noon),
        ..point(&day, 0, 0, Value::Number(8.0))
    });
    let last = Part {
        config,
        window: window("afternoon", noon, day.to_ms + 1000),
        day,
    };
    [first, morning, last]
}

async fn stage(root: &Path, parts: &[DayPart<'_>]) {
    std::fs::create_dir(root).unwrap();
    for (i, part) in parts.iter().enumerate() {
        stage_day(&day_part_dir(root, i), date(), part.config, part.expected)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn one_seal_binds_all_plans_including_display_metadata_and_empty_parts() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    let day = plans();
    let parts = day.each_ref().map(Part::input);
    stage(&original, &parts).await;
    let seal = verify_sealed_parts(&original, date(), &parts)
        .await
        .unwrap();
    let restored: DaySeal = serde_json::from_slice(&serde_json::to_vec(&seal).unwrap()).unwrap();
    assert_eq!(restored.commit_limit(), day[0].day.commit_limit);
    reopen_sealed_parts(&original, date(), &parts, &restored)
        .await
        .unwrap();
    for (i, part) in parts.iter().enumerate() {
        let reread = read_day(&day_part_dir(&original, i), date()).await.unwrap();
        assert_eq!(&reread, part.expected);
    }

    // 転記と期待値を揃えて入れ替える。新しい証明は作れても元の証明で再開できない。
    for (index, change) in [
        |p: &mut [Part; 3]| p[2].day.observations[0].value = Some(Value::Number(9.0)),
        |p: &mut [Part; 3]| p[1].config.groups[0].name = "表示名の変更".into(),
        |p: &mut [Part; 3]| p[0].window.start_ms -= 1,
    ]
    .into_iter()
    .enumerate()
    {
        let mut replacement = day.clone();
        change(&mut replacement);
        let other = replacement.each_ref().map(Part::input);
        let root = dir.path().join(format!("replacement-{index}"));
        stage(&root, &other).await;
        verify_sealed_parts(&root, date(), &other).await.unwrap();
        assert!(
            reopen_sealed_parts(&root, date(), &other, &restored)
                .await
                .is_err(),
            "case {index}"
        );
    }

    let extra = day_part_dir(&original, parts.len());
    stage_day(&extra, date(), parts[1].config, parts[1].expected)
        .await
        .unwrap();
    assert!(verify_sealed_parts(&original, date(), &parts)
        .await
        .is_err());
    assert!(reopen_sealed_parts(&original, date(), &parts, &restored)
        .await
        .is_err());
}

#[tokio::test]
async fn part_directories_must_be_complete_and_contain_only_the_day_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(verify_sealed_parts(root, date(), &[]).await.is_err());

    let (config, day) = shared_gap_fixture();
    let windows = [window("session-A", day.from_ms, day.to_ms)];
    let parts = [DayPart {
        config: &config,
        expected: &day,
        windows: &windows,
    }];
    assert!(verify_sealed_parts(root, date(), &parts).await.is_err());
    let child = day_part_dir(root, 0);
    stage_day(&child, date(), &config, &day).await.unwrap();
    let seal = verify_sealed_parts(root, date(), &parts).await.unwrap();
    let extra = child.join("unexpected");
    std::fs::write(&extra, b"extra").unwrap();
    assert!(reopen_sealed_parts(root, date(), &parts, &seal)
        .await
        .is_err());
    std::fs::remove_file(&extra).unwrap();
    std::fs::create_dir(extra).unwrap();
    assert!(reopen_sealed_parts(root, date(), &parts, &seal)
        .await
        .is_err());
}

#[tokio::test]
async fn consistent_individual_parts_must_form_one_complete_ordered_day() {
    let dir = tempfile::tempdir().unwrap();
    for (index, change) in [
        |p: &mut Vec<Part>| {
            p.remove(1);
        },
        |p: &mut Vec<Part>| p.insert(1, p[1].clone()),
        |p: &mut Vec<Part>| p.swap(1, 2),
        |p: &mut Vec<Part>| p[1].day.deployment_id = "other".into(),
        |p: &mut Vec<Part>| p[1].day.store_id = "other".into(),
        |p: &mut Vec<Part>| p[1].day.utc_offset_ms += HOUR,
        |p: &mut Vec<Part>| p[1].day.owner_generation += 1,
        |p: &mut Vec<Part>| p[1].day.commit_limit += 1,
        // 午前の観測 (1) と明示欠測 (2) のどちらも午後の確定位置に使えない。
        |p: &mut Vec<Part>| p[2].day.observations[0].commit_version = 1,
        |p: &mut Vec<Part>| p[2].day.observations[0].commit_version = 2,
        // 日界に 0 件の区間も含め、系列と Hub 上の個体は双方向で一意。
        |p: &mut Vec<Part>| p[0].day.mappings[0].incarnation_id = "other".into(),
        |p: &mut Vec<Part>| {
            p[0].day.mappings[0].series_id = "other".into();
            p[0].day.session_members[0].series_id = "other".into();
        },
        |p: &mut Vec<Part>| p[1].day.unknown_coverage.push("series-level".into()),
        |p: &mut Vec<Part>| p[0].window.end_ms += 1,
        |p: &mut Vec<Part>| p[2].window.start_ms -= 1,
        |p: &mut Vec<Part>| {
            p[2].day.to_ms -= 1;
            p[2].window.end_ms = p[2].day.to_ms;
        },
        |p: &mut Vec<Part>| {
            // 両区間の境界を .600 に揃えると、前日開始の .500 の予定に証拠が要る。
            let boundary = p[0].day.from_ms + 600;
            p[0].day.to_ms = boundary;
            p[0].window.end_ms = boundary;
            p[1].day.from_ms = boundary;
            p[1].window.start_ms = boundary;
        },
        |p: &mut Vec<Part>| {
            p[0].window.session_id = "session-A".into();
            p[0].day.session_members[0].session_id = "session-A".into();
        },
    ]
    .into_iter()
    .enumerate()
    {
        let mut day = Vec::from(plans());
        change(&mut day);
        let parts: Vec<_> = day.iter().map(Part::input).collect();
        let root = dir.path().join(format!("invalid-{index}"));
        stage(&root, &parts).await;
        assert!(
            verify_sealed_parts(&root, date(), &parts).await.is_err(),
            "case {index}"
        );
    }
}

#[tokio::test]
async fn single_part_does_not_accept_legacy_day_seals_or_vice_versa() {
    let (config, day) = shared_gap_fixture();
    let windows = [window("session-A", day.from_ms, day.to_ms)];
    let parts = [DayPart {
        config: &config,
        expected: &day,
        windows: &windows,
    }];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("single");
    stage(&root, &parts).await;
    let child = day_part_dir(&root, 0);
    let new = verify_sealed_parts(&root, date(), &parts).await.unwrap();
    let old = verify_sealed_day(&child, date(), &config, &day)
        .await
        .unwrap();
    let bound = roundtrip_windows(&child, &config, &day, &windows).await;
    for legacy in [old, bound] {
        assert!(reopen_sealed_parts(&root, date(), &parts, &legacy)
            .await
            .is_err());
    }
    assert!(reopen_sealed_day(&child, date(), &config, &new)
        .await
        .is_err());
    assert!(
        reopen_sealed_day_with_windows(&child, date(), &config, &new, &windows)
            .await
            .is_err()
    );
}
