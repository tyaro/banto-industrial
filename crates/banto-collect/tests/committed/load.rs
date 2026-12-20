//! #1209 実時間を待たず、1 秒周期の 24 時間分を実ファイルに転記・照合する。
use super::*;
use banto_collect::committed::{day_part_dir, reopen_sealed_parts, verify_sealed_parts, DayPart};
use std::time::{Duration, Instant};

const SECONDS: u32 = 86_400;

fn interval(start: u32, end: u32) -> (StoreConfig, Day, SessionWindow) {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    let midnight = day.from_ms;
    day.from_ms = midnight + i64::from(start) * 1000;
    day.to_ms = midnight + i64::from(end) * 1000;
    day.commit_limit = u64::from(SECONDS);
    if start != 0 {
        day.plan_version += 1;
        day.mapping_version += 1;
        for member in &mut day.session_members {
            member.session_id = "session-B".into();
        }
    }
    let session = window(&day.session_members[0].session_id, day.from_ms, day.to_ms);
    for second in start..end {
        let sample = midnight + i64::from(second) * 1000;
        let values = [
            Value::Number(f64::from(second)),
            Value::Bool(second.is_multiple_of(2)),
        ];
        for (column, value) in values.into_iter().enumerate() {
            day.observations.push(Observation {
                session_id: session.session_id.clone(),
                sequence: u64::from(second - start) + 1,
                commit_version: u64::from(second) + 1,
                sample_time_ms: sample,
                ingested_at_ms: sample,
                source_time_ms: Some(sample),
                ..point(&day, column, second, value)
            });
        }
    }
    (config, day, session)
}

async fn measure(count: u32) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let width = SECONDS / count;
    let mut stage = Duration::ZERO;
    let mut bytes = 0;
    let mut expected = Vec::new();
    for i in 0..count {
        let path = if count == 1 {
            root.join("generation")
        } else {
            day_part_dir(root, i as usize)
        };
        let start = i * width;
        let end = start + width;
        {
            let (config, day, _) = interval(start, end);
            let timer = Instant::now();
            stage_day(&path, date(), &config, &day).await.unwrap();
            stage += timer.elapsed();
        }
        // 期待値は転記先を読まずに再生成する。
        let (config, day, session) = interval(start, end);
        let files = list_data_files(&path).unwrap();
        assert_eq!(files.len(), 1);
        bytes += std::fs::metadata(&files[0].path).unwrap().len();
        expected.push((path, config, day, session));
    }
    let parts: Vec<_> = expected
        .iter()
        .map(|(_, config, day, session)| DayPart {
            config,
            expected: day,
            windows: std::slice::from_ref(session),
        })
        .collect();
    let timer = Instant::now();
    let seal = if let [part] = parts.as_slice() {
        verify_sealed_day_with_windows(
            &expected[0].0,
            date(),
            part.config,
            part.expected,
            part.windows,
        )
        .await
        .unwrap()
    } else {
        verify_sealed_parts(root, date(), &parts).await.unwrap()
    };
    let verify = timer.elapsed();
    let saved = serde_json::to_vec(&seal).unwrap();
    let restored: DaySeal = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored.commit_limit(), u64::from(SECONDS));
    let timer = Instant::now();
    if let [part] = parts.as_slice() {
        let reopened = reopen_sealed_day_with_windows(
            &expected[0].0,
            date(),
            part.config,
            &restored,
            part.windows,
        )
        .await
        .unwrap();
        assert!(&reopened == part.expected);
    } else {
        reopen_sealed_parts(root, date(), &parts, &restored)
            .await
            .unwrap();
    }
    let reopen = timer.elapsed();
    // 区間をまたいで通算し、正午の重複・抜けも検出する。
    let midnight = expected[0].2.from_ms;
    let mut second = 0_u32;
    for (path, config, _, _) in &expected {
        let rows = read_samples(path, config).await;
        assert_eq!(rows.len(), width as usize);
        for row in rows {
            assert_eq!(row.ptime_ms, midnight + i64::from(second) * 1000);
            let bit = if second.is_multiple_of(2) { 1.0 } else { 0.0 };
            assert_eq!(row.values, [Some(f64::from(second)), Some(bit)]);
            second += 1;
        }
    }
    assert_eq!(second, SECONDS);
    println!("parts={count} rows={second} bytes={bytes} stage={stage:?} verify={verify:?} reopen={reopen:?}");
}

#[tokio::test]
#[ignore = "1 秒周期 2 系列の 24 時間分を一括計測"]
async fn single_day() {
    measure(1).await;
}

#[tokio::test]
#[ignore = "正午の版変更を含む 24 時間分を一括計測"]
async fn two_parts() {
    measure(2).await;
}
