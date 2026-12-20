//! #1209 記録停止を挟む正本の断面と、明示欠測を持つ別の断面を区別する。
use super::*;
use banto_collect::committed::Error;

#[tokio::test]
async fn recorder_restart_preserves_commits_but_cannot_inherit_a_gap_seal() {
    let (config, mut day) = fixture(&[
        ("level", Source::Real, ValueType::Number),
        ("run", Source::Real, ValueType::Bool),
    ]);
    let stop = day.from_ms + 2000;
    let restart = day.to_ms - 2000;
    let windows = [
        window("session-A", day.from_ms, stop),
        window("session-B", restart, day.to_ms),
    ];
    let members = std::mem::take(&mut day.session_members);
    for w in &windows {
        for member in &members {
            day.session_members.push(SessionMember {
                session_id: w.session_id.clone(),
                ..member.clone()
            });
        }
    }
    // 確定位置はストア全体で前進し、連番だけが新セッションで 1 に戻る。
    let ticks = [
        (day.from_ms, 10.0, false, 1, 1),
        (stop - 1000, 11.0, true, 2, 2),
        (restart, 20.0, false, 1, 4),
        (restart + 1000, 21.0, true, 2, 5),
    ];
    day.commit_limit = 5;
    for (time, level, run, sequence, commit_version) in ticks {
        let session = if time < stop {
            "session-A"
        } else {
            "session-B"
        };
        for (column, value) in [Value::Number(level), Value::Bool(run)]
            .into_iter()
            .enumerate()
        {
            day.observations.push(Observation {
                session_id: session.into(),
                sequence,
                commit_version,
                sample_time_ms: time,
                source_time_ms: Some(time),
                ingested_at_ms: time,
                ..point(&day, column, 0, value)
            });
        }
    }
    // 対照は A が停止せず、正本に共通の samplingMissed が確定した別ケース。
    let mut known = day.clone();
    for member in members {
        day.unknown_coverage.push(member.series_id.clone());
        known.gaps.push(Gap {
            session_id: member.session_id,
            series_id: member.series_id,
            segment_id: member.segment_id,
            gap_id: "missed-1".into(),
            commit_version: 3,
            clock_epoch: "clock-A".into(),
            from_ms: stop,
            to_ms: restart,
            observed_at_ms: restart,
            reason: "samplingMissed".into(),
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let partial = dir.path().join("interrupted");
    let complete = dir.path().join("known");
    for (path, expected) in [(&partial, &day), (&complete, &known)] {
        stage_day(path, date(), &config, expected).await.unwrap();
        verify_day(path, date(), &config, expected).await.unwrap();
        assert_eq!(read_day(path, date()).await.unwrap(), *expected);
        let rows = read_samples(path, &config).await;
        assert_eq!(rows.len(), ticks.len());
        for (row, (time, level, run, _, _)) in rows.iter().zip(ticks) {
            assert_eq!(row.ptime_ms, time);
            assert_eq!(row.values, [Some(level), Some(if run { 1.0 } else { 0.0 })]);
        }
    }
    assert!(verify_sealed_day(&partial, date(), &config, &day)
        .await
        .is_err());
    assert!(
        verify_sealed_day_with_windows(&partial, date(), &config, &day, &windows)
            .await
            .is_err()
    );
    // 不明範囲の申告が抜けても、正本のセッション窓の断絶だけで締めを拒否する。
    let unmarked = dir.path().join("unmarked");
    let mut omitted = day.clone();
    omitted.unknown_coverage.clear();
    stage_day(&unmarked, date(), &config, &omitted)
        .await
        .unwrap();
    verify_day(&unmarked, date(), &config, &omitted)
        .await
        .unwrap();
    assert!(
        verify_sealed_day_with_windows(&unmarked, date(), &config, &omitted, &windows)
            .await
            .is_err()
    );
    let mut continuous = windows.clone();
    continuous[0].end_ms = restart;
    assert!(
        verify_sealed_day_with_windows(&complete, date(), &config, &known, &windows)
            .await
            .is_err()
    );
    let seal = roundtrip_windows(&complete, &config, &known, &continuous).await;
    // 停止を挟む断面は照合結果を比較する前に範囲不明で拒否される。
    assert!(verify_day(&partial, date(), &config, &known).await.is_err());
    assert!(matches!(
        reopen_sealed_day_with_windows(&partial, date(), &config, &seal, &continuous).await,
        Err(Error::Invalid(
            "現地日全体の対象範囲を確定する必要があります"
        ))
    ));

    // 締め可能な断面同士で、共通欠測の ID だけを変えて照合結果を交換する。
    let other = dir.path().join("other-gap");
    let mut alternative = known.clone();
    for gap in &mut alternative.gaps {
        gap.gap_id = "missed-2".into();
    }
    stage_day(&other, date(), &config, &alternative)
        .await
        .unwrap();
    let other_seal = roundtrip_windows(&other, &config, &alternative, &continuous).await;
    for (path, foreign) in [(&complete, &other_seal), (&other, &seal)] {
        assert!(matches!(
            reopen_sealed_day_with_windows(path, date(), &config, foreign, &continuous).await,
            Err(Error::Invalid("公開時の照合結果と一致しません"))
        ));
    }
}
