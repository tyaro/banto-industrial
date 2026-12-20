//! #1209 SCADA Host 受入計画②。正本から取り出した断面を未公開の世代へ書き、
//! 既存の TsReader が読む実績と付随記録の両方を照合する。
use banto_collect::committed::{
    read_day, reopen_sealed_day, reopen_sealed_day_with_windows, stage_day, verify_day,
    verify_sealed_day, verify_sealed_day_with_windows, Day, DaySeal, Gap, Mapping, Observation,
    Quality, Reason, SessionMember, SessionWindow, Source, SourceEpoch, Value, ValueType,
};
use banto_tstore::{
    list_data_files, GroupConfig, LocalDate, Sample, StoreConfig, TagColumn, TsReader,
};
use std::path::Path;

#[path = "committed/load.rs"]
mod load;
#[path = "committed/parts.rs"]
mod parts;
#[path = "committed/recovery.rs"]
mod recovery;

const HOUR: i64 = 3_600_000;
const JST: i64 = 9 * HOUR;

fn date() -> LocalDate {
    LocalDate::new(2026, 12, 1)
}

fn fixture(columns: &[(&str, Source, ValueType)]) -> (StoreConfig, Day) {
    let midnight = date().to_days_since_epoch() * 24 * HOUR - JST;
    let mappings: Vec<_> = columns
        .iter()
        .map(|&(key, source, value_type)| Mapping {
            series_id: format!("series-{key}"),
            segment_id: format!("segment-{key}"),
            hub_instance_id: "hub-A".into(),
            incarnation_id: format!("incarnation-{key}"),
            external_name: format!("line1.fast.{key}"),
            source,
            value_type,
            period_ms: 1000,
            unit: None,
            group_key: "fast".into(),
            tag_key: key.into(),
        })
        .collect();
    let tags = mappings
        .iter()
        .map(|m| TagColumn {
            key: m.tag_key.clone(),
            name: m.external_name.clone(),
            data_type: match m.value_type {
                ValueType::Number => "f64",
                ValueType::Bool => "bit",
            }
            .into(),
            unit: m.unit.clone(),
            decimals: 0,
        })
        .collect();
    let config = StoreConfig {
        groups: vec![GroupConfig {
            key: "fast".into(),
            name: "fast".into(),
            period_ms: 1000,
            tags,
        }],
    };
    let day = Day {
        deployment_id: "site-A".into(),
        store_id: "history-A".into(),
        plan_id: "plan-A".into(),
        plan_version: 5,
        mapping_version: 3,
        owner_generation: 2,
        commit_limit: 3600,
        utc_offset_ms: JST,
        from_ms: midnight,
        to_ms: midnight + 24 * HOUR,
        session_members: mappings
            .iter()
            .map(|m| SessionMember {
                session_id: "session-A".into(),
                series_id: m.series_id.clone(),
                segment_id: m.segment_id.clone(),
            })
            .collect(),
        mappings,
        observations: Vec::new(),
        gaps: Vec::new(),
        unknown_coverage: Vec::new(),
    };
    (config, day)
}

fn point(day: &Day, column: usize, second: u32, value: Value) -> Observation {
    let m = &day.mappings[column];
    let sample = day.from_ms + 10 * HOUR + i64::from(second) * 1000;
    let sequence = u64::from(second) + 1;
    Observation {
        series_id: m.series_id.clone(),
        segment_id: m.segment_id.clone(),
        session_id: "session-A".into(),
        sequence,
        commit_version: sequence,
        clock_epoch: "clock-A".into(),
        sample_time_ms: sample,
        ingested_at_ms: sample,
        source_time_ms: Some(if second == 0 { sample - 1000 } else { sample }),
        source_epoch: Some(SourceEpoch {
            hub_instance_id: m.hub_instance_id.clone(),
            run_id: Some(8),
            catalog_revision: 4,
            sdk_generation: 2,
        }),
        quality: Some(Quality::Good),
        source: Some(m.source),
        value: Some(value),
        reason: None,
    }
}

async fn read_samples(dir: &Path, config: &StoreConfig) -> Vec<Sample> {
    let files = list_data_files(dir).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].date, date());
    let reader = TsReader::open(&files[0].path).await.unwrap();
    let group = reader.group("fast").unwrap();
    assert_eq!(group.period_ms, 1000);
    assert_eq!(group.columns.len(), config.groups[0].tags.len());
    for (column, tag) in group.columns.iter().zip(&config.groups[0].tags) {
        assert_eq!(column.tag_key, tag.key);
        assert_eq!(column.data_type, tag.data_type);
    }
    let rows = reader.read_range("fast", 0, i64::MAX).await.unwrap();
    reader.close().await;
    rows
}

#[tokio::test]
async fn hour_is_bucketed_by_sample_time_and_replay_keeps_one_copy() {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    for second in 0..3600 {
        let (number, quality) = match second {
            0..1800 => (10.0, None),
            1800..2700 => (40.0, None),
            2700..3000 => (999.0, Some((Quality::Bad, Reason::Bad))),
            3000..3300 => (999.0, Some((Quality::Stale, Reason::Stale))),
            _ => (999.0, Some((Quality::Unknown, Reason::UnknownQuality))),
        };
        for (column, value) in [
            Value::Number(number),
            Value::Bool(!(1800..2700).contains(&second)),
        ]
        .into_iter()
        .enumerate()
        {
            let mut observation = point(&day, column, second, value);
            if let Some((q, r)) = quality {
                observation.quality = Some(q);
                observation.reason = Some(r);
            }
            day.observations.push(observation);
        }
    }
    let mut replay = day.clone();
    replay
        .observations
        .extend_from_slice(&day.observations[..2]);
    let dir = tempfile::tempdir().unwrap();
    let generation = dir.path().join("generation");
    stage_day(&generation, date(), &config, &replay)
        .await
        .unwrap();
    let restored = read_day(&generation, date()).await.unwrap();
    assert_eq!(restored, day);
    let start = day.from_ms + 10 * HOUR;
    assert_eq!(restored.observations[0].source_time_ms, Some(start - 1000));
    let rows = read_samples(&generation, &config).await;
    assert_eq!(rows.len(), 3600);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row.ptime_ms, start + i64::try_from(index).unwrap() * 1000);
        let expected = match index {
            0..1800 => [Some(10.0), Some(1.0)],
            1800..2700 => [Some(40.0), Some(0.0)],
            _ => [None, None],
        };
        assert_eq!(row.values, expected);
    }
    let numbers: Vec<_> = rows.iter().filter_map(|row| row.values[0]).collect();
    assert_eq!(numbers.len(), 2700);
    assert_eq!(numbers.len() * 100 / rows.len(), 75);
    assert_eq!(numbers.iter().copied().reduce(f64::min), Some(10.0));
    assert_eq!(numbers.iter().copied().reduce(f64::max), Some(40.0));
    assert_eq!(numbers.iter().sum::<f64>() / 2700.0, 20.0);
    let bits: Vec<_> = rows.iter().filter_map(|row| row.values[1]).collect();
    assert_eq!(bits.len(), 2700);
    assert_eq!(bits.iter().sum::<f64>(), 30.0 * 60.0);
}

#[tokio::test]
async fn excluded_values_require_a_reason_before_staging() {
    let dir = tempfile::tempdir().unwrap();
    for (quality, source) in [
        (Some(Quality::Bad), Some(Source::Real)),
        (Some(Quality::Stale), Some(Source::Real)),
        (Some(Quality::Unknown), Some(Source::Real)),
        (None, Some(Source::Real)),
        (Some(Quality::Good), Some(Source::Simulation)),
        (Some(Quality::Good), Some(Source::DerivedSimulation)),
        (Some(Quality::Good), Some(Source::Unknown)),
        (Some(Quality::Good), None),
        (None, None),
    ] {
        let (config, mut day) =
            fixture(&[("level", source.unwrap_or(Source::Real), ValueType::Number)]);
        let mut obs = point(&day, 0, 0, Value::Number(999.0));
        obs.quality = quality;
        obs.source = source;
        day.observations.push(obs);
        let path = dir.path().join("rejected");
        assert!(
            stage_day(&path, date(), &config, &day).await.is_err(),
            "除外理由なしで保存されました: {quality:?}, {source:?}"
        );
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn simulated_and_unknown_sources_never_become_actuals() {
    let (config, mut day) = fixture(&[
        ("sim", Source::Simulation, ValueType::Number),
        ("derived", Source::DerivedSimulation, ValueType::Number),
        ("unknown", Source::Unknown, ValueType::Number),
        ("calc", Source::Computed, ValueType::Number),
        ("mem", Source::Internal, ValueType::Number),
        ("db", Source::Db, ValueType::Number),
    ]);
    for column in 0..day.mappings.len() {
        let mut obs = point(&day, column, 0, Value::Number(99.0));
        obs.reason = match column {
            0 | 1 => Some(Reason::SimulationExcluded),
            2 => Some(Reason::UnknownSource),
            _ => None,
        };
        day.observations.push(obs);
    }
    let dir = tempfile::tempdir().unwrap();
    let generation = dir.path().join("generation");
    stage_day(&generation, date(), &config, &day).await.unwrap();
    assert_eq!(read_day(&generation, date()).await.unwrap(), day);
    let rows = read_samples(&generation, &config).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].values,
        [None, None, None, Some(99.0), Some(99.0), Some(99.0)]
    );
}

#[tokio::test]
async fn skipped_periods_unknown_coverage_and_individual_null_are_distinct() {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    let first = point(&day, 0, 0, Value::Number(5.0));
    let mut last = point(&day, 0, 3, Value::Number(8.0));
    last.value = None;
    last.reason = Some(Reason::MissingValue);
    day.gaps.push(Gap {
        series_id: first.series_id.clone(),
        segment_id: first.segment_id.clone(),
        session_id: first.session_id.clone(),
        gap_id: "missed-1".into(),
        commit_version: 2,
        clock_epoch: first.clock_epoch.clone(),
        from_ms: first.sample_time_ms + 1000,
        to_ms: last.sample_time_ms,
        observed_at_ms: last.sample_time_ms,
        reason: "missed_periods".into(),
    });
    // run はこのセッションの転記対象外であり、欠測範囲も不明。
    day.session_members.remove(1);
    day.unknown_coverage.push(day.mappings[1].series_id.clone());
    day.observations = vec![first, last];
    let dir = tempfile::tempdir().unwrap();
    let generation = dir.path().join("generation");
    stage_day(&generation, date(), &config, &day).await.unwrap();
    assert_eq!(read_day(&generation, date()).await.unwrap(), day);
    let rows = read_samples(&generation, &config).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].ptime_ms - rows[0].ptime_ms, 3000);
    assert_eq!(rows[0].values, [Some(5.0), None]);
    assert_eq!(rows[1].values, [None, None]);
    day.gaps[0].to_ms += 1;
    day.gaps[0].observed_at_ms += 1;
    assert!(
        stage_day(&dir.path().join("overlap"), date(), &config, &day)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn shared_gap_missing_a_member_is_rejected_before_staging() {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    for (column, value) in [Value::Number(5.0), Value::Bool(true)]
        .into_iter()
        .enumerate()
    {
        let before = point(&day, column, 0, value);
        let mut after = point(&day, column, 3, value);
        after.sequence = 2;
        after.commit_version = 3;
        if column == 0 {
            // 同じセッションの run にも及ぶ欠測なのに level の行しかない。
            day.gaps.push(Gap {
                session_id: before.session_id.clone(),
                gap_id: "missed-1".into(),
                commit_version: 2,
                series_id: before.series_id.clone(),
                segment_id: before.segment_id.clone(),
                clock_epoch: before.clock_epoch.clone(),
                from_ms: before.sample_time_ms + 1000,
                to_ms: after.sample_time_ms,
                observed_at_ms: after.sample_time_ms,
                reason: "samplingMissed".into(),
            });
        }
        day.observations.extend([before, after]);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("incomplete");
    assert!(stage_day(&path, date(), &config, &day).await.is_err());
    assert!(!path.exists());

    // 観測がない系列の欠落も明示した対象一覧から検出する。
    day.observations.retain(|o| o.series_id == "series-level");
    assert!(stage_day(&path, date(), &config, &day).await.is_err());
    assert!(!path.exists());

    // 同じ欠測 ID でも別セッションならそのセッションの対象だけを照合する。
    day.session_members[1].session_id = "session-B".into();
    day.gaps.push(Gap {
        session_id: "session-B".into(),
        series_id: "series-run".into(),
        segment_id: "segment-run".into(),
        commit_version: 4,
        ..day.gaps[0].clone()
    });
    let separate = dir.path().join("separate");
    stage_day(&separate, date(), &config, &day).await.unwrap();
    assert_eq!(read_day(&separate, date()).await.unwrap(), day);
}

fn shared_gap_fixture() -> (StoreConfig, Day) {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    let sample = point(&day, 0, 0, Value::Number(5.0));
    for member in &day.mappings {
        day.gaps.push(Gap {
            session_id: sample.session_id.clone(),
            gap_id: "missed-1".into(),
            commit_version: 2,
            series_id: member.series_id.clone(),
            segment_id: member.segment_id.clone(),
            clock_epoch: sample.clock_epoch.clone(),
            from_ms: sample.sample_time_ms + 1000,
            to_ms: sample.sample_time_ms + 3000,
            observed_at_ms: sample.sample_time_ms + 3100,
            reason: "samplingMissed".into(),
        });
    }
    day.observations.push(sample);
    (config, day)
}

#[tokio::test]
async fn one_gap_can_cover_multiple_members_only_with_consistent_committed_evidence() {
    let (config, day) = shared_gap_fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared");
    stage_day(&path, date(), &config, &day).await.unwrap();
    assert_eq!(read_day(&path, date()).await.unwrap(), day);

    for (index, change) in [
        |d: &mut Day| d.session_members.clear(),
        |d: &mut Day| d.session_members.push(d.session_members[0].clone()),
        |d: &mut Day| d.session_members[0].segment_id = "not-mapped".into(),
        |d: &mut Day| d.observations[0].session_id = "undeclared".into(),
        |d: &mut Day| d.gaps[1].session_id = "undeclared".into(),
        |d: &mut Day| {
            // 1 件目の欠測が全員分あっても、別の欠測 ID に転用できない。
            let mut next = d.gaps[0].clone();
            next.gap_id = "missed-2".into();
            next.commit_version = 3;
            next.from_ms += 5000;
            next.to_ms += 5000;
            next.observed_at_ms += 5000;
            d.gaps.push(next);
        },
        |d: &mut Day| d.plan_id.clear(),
        |d: &mut Day| d.plan_version = 0,
        |d: &mut Day| d.commit_limit = 1,
        |d: &mut Day| d.observations[0].commit_version = 2,
        |d: &mut Day| d.gaps[1].reason = "storageLoss".into(),
        |d: &mut Day| d.gaps[1].commit_version = 3,
        |d: &mut Day| d.gaps[1].observed_at_ms += 1,
        |d: &mut Day| d.gaps[1].from_ms += 1,
        |d: &mut Day| d.gaps[1].clock_epoch = "clock-B".into(),
        |d: &mut Day| d.gaps[1].gap_id = "missed-2".into(),
        |d: &mut Day| {
            let mut segment = d.mappings[0].clone();
            segment.segment_id = "segment-next".into();
            d.gaps[0].segment_id = segment.segment_id.clone();
            d.mappings.push(segment);
        },
        |d: &mut Day| {
            d.observations[0].sample_time_ms = d.gaps[0].from_ms;
        },
        |d: &mut Day| {
            for gap in &mut d.gaps {
                gap.observed_at_ms = gap.to_ms - 1;
            }
        },
    ]
    .into_iter()
    .enumerate()
    {
        let mut invalid = day.clone();
        change(&mut invalid);
        let rejected = dir.path().join("rejected");
        assert!(
            stage_day(&rejected, date(), &config, &invalid)
                .await
                .is_err(),
            "case {index}"
        );
        assert!(!rejected.exists());
    }
}

#[tokio::test]
async fn persisted_seal_binds_two_sessions_and_shared_gaps_to_one_generation() {
    let (config, mut day) = shared_gap_fixture();
    // A の run には明示欠測だけがあり、B は level の観測から再開する。
    day.session_members.push(SessionMember {
        session_id: "session-B".into(),
        ..day.session_members[0].clone()
    });
    let mut next = point(&day, 0, 4, Value::Number(6.0));
    next.session_id = "session-B".into();
    next.sequence = 1;
    day.observations.push(next);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sealed");
    stage_day(&path, date(), &config, &day).await.unwrap();
    let seal = verify_sealed_day(&path, date(), &config, &day)
        .await
        .unwrap();
    let saved = serde_json::to_vec(&seal).unwrap();
    let restored: DaySeal = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored.commit_limit(), day.commit_limit);
    assert_eq!(
        reopen_sealed_day(&path, date(), &config, &restored)
            .await
            .unwrap(),
        day
    );

    for (index, change) in [
        |d: &mut Day| d.observations[1].value = Some(Value::Number(7.0)),
        |d: &mut Day| d.owner_generation += 1,
        |d: &mut Day| d.observations[0].source_time_ms = Some(d.from_ms),
    ]
    .into_iter()
    .enumerate()
    {
        let mut other = day.clone();
        change(&mut other);
        let candidate = dir.path().join(format!("other-{index}"));
        stage_day(&candidate, date(), &config, &other)
            .await
            .unwrap();
        // 確定位置が同じでも、正本と違えば日締めできず、旧世代の証明でも再開できない。
        verify_sealed_day(&candidate, date(), &config, &other)
            .await
            .unwrap();
        assert!(
            verify_sealed_day(&candidate, date(), &config, &day)
                .await
                .is_err(),
            "case {index}"
        );
        assert!(
            reopen_sealed_day(&candidate, date(), &config, &restored)
                .await
                .is_err(),
            "case {index}"
        );
    }
}

fn window(id: &str, start_ms: i64, end_ms: i64) -> SessionWindow {
    SessionWindow {
        session_id: id.into(),
        start_ms,
        end_ms,
    }
}

async fn roundtrip_windows(
    path: &Path,
    config: &StoreConfig,
    day: &Day,
    windows: &[SessionWindow],
) -> DaySeal {
    let seal = verify_sealed_day_with_windows(path, date(), config, day, windows)
        .await
        .unwrap();
    let saved = serde_json::to_vec(&seal).unwrap();
    let restored = serde_json::from_slice(&saved).unwrap();
    let reopened = reopen_sealed_day_with_windows(path, date(), config, &restored, windows)
        .await
        .unwrap();
    assert_eq!(&reopened, day);
    restored
}

#[tokio::test]
async fn previous_session_ending_before_its_first_tick_today_can_be_sealed() {
    let (config, mut day) = shared_gap_fixture();
    let midnight = day.from_ms;
    let mut previous = day.session_members.clone();
    for member in &mut previous {
        member.session_id = "previous".into();
    }
    day.session_members.splice(..0, previous);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("midnight");
    stage_day(&path, date(), &config, &day).await.unwrap();
    verify_day(&path, date(), &config, &day).await.unwrap();
    assert!(verify_sealed_day(&path, date(), &config, &day)
        .await
        .is_err());
    // 前日 23:59:59.500 開始。半開区間なので最初の予定 .500 で終了しても 0 件。
    let windows = |end| {
        [
            window("previous", midnight - 500, midnight + end),
            window("session-A", midnight + end, day.to_ms),
        ]
    };
    let early = roundtrip_windows(&path, &config, &day, &windows(200)).await;
    roundtrip_windows(&path, &config, &day, &windows(500)).await;
    assert!(
        reopen_sealed_day_with_windows(&path, date(), &config, &early, &windows(500))
            .await
            .is_err()
    );
    assert!(
        verify_sealed_day_with_windows(&path, date(), &config, &day, &windows(600))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn seals_with_and_without_windows_are_not_interchangeable() {
    let (config, day) = shared_gap_fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("complete");
    stage_day(&path, date(), &config, &day).await.unwrap();
    let windows = [window("session-A", day.from_ms, day.to_ms)];
    let original = verify_sealed_day(&path, date(), &config, &day)
        .await
        .unwrap();
    let bound = roundtrip_windows(&path, &config, &day, &windows).await;
    assert!(reopen_sealed_day(&path, date(), &config, &bound)
        .await
        .is_err());
    assert!(
        reopen_sealed_day_with_windows(&path, date(), &config, &original, &windows)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn three_sessions_partition_the_day_and_contain_their_own_samples_and_gaps() {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    let midnight = day.from_ms;
    let noon = midnight + 12 * HOUR;
    let windows = [
        window("previous", midnight - 500, midnight + 200),
        window("morning", midnight + 200, noon),
        window("afternoon", noon, day.to_ms),
    ];
    // temp-scada と同じく全 6 所属を残し、当日開始の 2 セッションだけに
    // 開始時の観測と残りの明示欠測を各系列 1 件ずつ保存する。
    let members = std::mem::take(&mut day.session_members);
    for (i, w) in windows.iter().enumerate() {
        for (column, member) in members.iter().enumerate() {
            day.session_members.push(SessionMember {
                session_id: w.session_id.clone(),
                ..member.clone()
            });
            if i == 0 {
                continue;
            }
            let value = [Value::Number(5.0), Value::Bool(true)][column];
            let sample = Observation {
                session_id: w.session_id.clone(),
                sample_time_ms: w.start_ms,
                source_time_ms: Some(w.start_ms),
                ingested_at_ms: w.start_ms,
                commit_version: i as u64 * 2 - 1,
                ..point(&day, column, 0, value)
            };
            day.gaps.push(Gap {
                session_id: w.session_id.clone(),
                gap_id: format!("missed-{i}"),
                commit_version: sample.commit_version + 1,
                series_id: member.series_id.clone(),
                segment_id: member.segment_id.clone(),
                clock_epoch: sample.clock_epoch.clone(),
                from_ms: w.start_ms + 1000,
                to_ms: w.end_ms,
                observed_at_ms: w.end_ms,
                reason: "samplingMissed".into(),
            });
            day.observations.push(sample);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partition");
    stage_day(&path, date(), &config, &day).await.unwrap();
    roundtrip_windows(&path, &config, &day, &windows).await;
    for (i, change) in [
        |w: &mut [SessionWindow]| w.swap(0, 1),
        |w: &mut [SessionWindow]| w[0].session_id = "other".into(),
        |w: &mut [SessionWindow]| w[0].session_id = "morning".into(),
        |w: &mut [SessionWindow]| w[0].end_ms -= 1,
        |w: &mut [SessionWindow]| w[0].end_ms += 1,
        |w: &mut [SessionWindow]| {
            w[0].end_ms += 1;
            w[1].start_ms += 1;
        }, // 午前の観測が外れる
        |w: &mut [SessionWindow]| {
            w[1].end_ms -= 1;
            w[2].start_ms -= 1;
        }, // 午前の欠測がはみ出す
    ]
    .into_iter()
    .enumerate()
    {
        let mut invalid = windows.clone();
        change(&mut invalid);
        assert!(
            verify_sealed_day_with_windows(&path, date(), &config, &day, &invalid)
                .await
                .is_err(),
            "case {i}"
        );
    }
}

#[tokio::test]
async fn staging_can_verify_incomplete_days_but_cannot_seal_them() {
    let (config, day) = shared_gap_fixture();
    let dir = tempfile::tempdir().unwrap();
    for (index, change) in [
        |d: &mut Day| d.from_ms += HOUR,
        |d: &mut Day| d.to_ms -= HOUR,
        |d: &mut Day| d.unknown_coverage.push(d.mappings[0].series_id.clone()),
        |d: &mut Day| {
            d.session_members.push(SessionMember {
                session_id: "session-B".into(),
                ..d.session_members[0].clone()
            })
        },
        |d: &mut Day| {
            d.gaps.clear();
            d.session_members.truncate(1); // run は対応だけあり、所属と証拠がない。
        },
    ]
    .into_iter()
    .enumerate()
    {
        let mut partial = day.clone();
        change(&mut partial);
        let path = dir.path().join(format!("partial-{index}"));
        stage_day(&path, date(), &config, &partial).await.unwrap();
        verify_day(&path, date(), &config, &partial).await.unwrap();
        assert!(
            verify_sealed_day(&path, date(), &config, &partial)
                .await
                .is_err(),
            "case {index}"
        );
        assert_eq!(read_day(&path, date()).await.unwrap(), partial);
    }
}

#[tokio::test]
async fn verification_normalizes_replays_but_preserves_evidence_order() {
    let (config, day) = shared_gap_fixture();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared");
    stage_day(&path, date(), &config, &day).await.unwrap();
    verify_day(&path, date(), &config, &day).await.unwrap();

    let mut replay = day.clone();
    replay.observations.push(day.observations[0].clone());
    verify_day(&path, date(), &config, &replay).await.unwrap();
    replay.observations[1].source_time_ms = Some(replay.from_ms);
    assert!(verify_day(&path, date(), &config, &replay).await.is_err());
    let mut reordered = day.clone();
    reordered.gaps.reverse();
    assert!(verify_day(&path, date(), &config, &reordered)
        .await
        .is_err());
    assert_eq!(read_day(&path, date()).await.unwrap(), day);
}

#[tokio::test]
async fn independent_snapshot_detects_omissions_and_changes_even_with_identical_samples() {
    let (config, mut expected) = shared_gap_fixture();
    // この観測を落としても実績列は NULL のまま。付随記録で区別する。
    let mut invalid = point(&expected, 1, 0, Value::Bool(true));
    invalid.quality = Some(Quality::Bad);
    invalid.reason = Some(Reason::Bad);
    expected.observations.push(invalid);
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    stage_day(&original, date(), &config, &expected)
        .await
        .unwrap();
    let samples = read_samples(&original, &config).await;
    for (index, change) in [
        |d: &mut Day| d.gaps.clear(),
        |d: &mut Day| d.observations.truncate(1),
        |d: &mut Day| d.commit_limit += 1,
        |d: &mut Day| d.owner_generation += 1,
        |d: &mut Day| d.to_ms -= HOUR,
        |d: &mut Day| {
            d.mappings[0].source = Source::Computed;
            d.observations[0].source = Some(Source::Computed);
        },
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = expected.clone();
        change(&mut input);
        let path = dir.path().join(format!("generation-{index}"));
        // 転記単独では整合する。独立に取得した正本との差を検出できること。
        stage_day(&path, date(), &config, &input).await.unwrap();
        verify_day(&path, date(), &config, &input).await.unwrap();
        assert_eq!(read_samples(&path, &config).await, samples);
        assert!(
            verify_day(&path, date(), &config, &expected).await.is_err(),
            "case {index}"
        );
    }
}

#[tokio::test]
async fn rejects_conflicting_replays_and_out_of_snapshot_points_before_staging() {
    let (config, mut day) = fixture(&[("level", Source::Real, ValueType::Number)]);
    let first = point(&day, 0, 0, Value::Number(5.0));
    day.observations.push(first.clone());
    let mut other_session = first.clone();
    other_session.session_id = "session-B".into();
    day.session_members.push(SessionMember {
        session_id: other_session.session_id.clone(),
        ..day.session_members[0].clone()
    });
    other_session.commit_version = 2;
    let mut content = first.clone();
    content.value = Some(Value::Number(6.0));
    // 実績の REAL 列が同じでも、正本の元時刻が違えば再送ではない。
    let mut metadata = first;
    metadata.source_time_ms = Some(metadata.sample_time_ms);
    let mut conflicts = vec![other_session, content, metadata];
    for change in [
        |o: &mut Observation| o.clock_epoch.clear(),
        |o: &mut Observation| o.commit_version = 3601,
        |o: &mut Observation| o.value = Some(Value::Number(f64::NAN)),
        |o: &mut Observation| o.value = Some(Value::Bool(true)),
        |o: &mut Observation| o.segment_id = "unmapped".into(),
        |o: &mut Observation| o.source_time_ms = None,
        |o: &mut Observation| o.source = Some(Source::Computed),
        |o: &mut Observation| o.source_epoch = None,
    ] {
        let mut next = point(&day, 0, 1, Value::Number(6.0));
        change(&mut next);
        conflicts.push(next);
    }
    let mut exclusive_end = point(&day, 0, 1, Value::Number(6.0));
    exclusive_end.sample_time_ms = day.to_ms;
    exclusive_end.ingested_at_ms = day.to_ms;
    conflicts.push(exclusive_end);
    let dir = tempfile::tempdir().unwrap();
    for (index, conflict) in conflicts.into_iter().enumerate() {
        let path = dir.path().join(format!("invalid-{index}"));
        day.observations.push(conflict);
        assert!(
            stage_day(&path, date(), &config, &day).await.is_err(),
            "case {index}"
        );
        assert!(read_day(&path, date()).await.is_err());
        day.observations.pop();
    }
}

#[tokio::test]
async fn historical_local_midnight_survives_reread_and_a_new_generation() {
    let (config, mut day) = fixture(&[("level", Source::Real, ValueType::Number)]);
    let mut sample = point(&day, 0, 0, Value::Number(2.5));
    sample.sample_time_ms = day.from_ms;
    sample.ingested_at_ms = day.from_ms;
    sample.source_time_ms = Some(day.from_ms - 1000);
    day.observations.push(sample);
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("first");
    let rebuilt = temp.path().join("rebuilt");
    stage_day(&old, date(), &config, &day).await.unwrap();
    let original = read_samples(&old, &config).await;
    assert_eq!(original.len(), 1);
    assert_eq!(original[0].ptime_ms, day.from_ms);
    assert!(stage_day(&old, date(), &config, &day).await.is_err());
    assert!(read_day(&old, LocalDate::new(2026, 11, 30)).await.is_err());
    let restored = read_day(&old, date()).await.unwrap();
    assert_eq!(restored, day);
    stage_day(&rebuilt, date(), &config, &restored)
        .await
        .unwrap();
    assert_eq!(read_day(&rebuilt, date()).await.unwrap(), day);
    assert_eq!(read_samples(&rebuilt, &config).await, original);
}
