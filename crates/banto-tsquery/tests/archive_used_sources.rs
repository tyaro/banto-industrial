//! [`RowsSession::used_sources`]・[`TsQuery::check_used_sources`]（#1232 段 4a）: 帳票の読みが
//! 実際に使った元の記録（締める前・締めた後・混ざった日、リングカウンタのさかのぼりの窓）と、
//! 記録と今の読み分けの比べ直し（そのまま・SQLite を消した後・古い世代の掃除の後は違い 0、
//! 時計の戻りの書き足し・作り直し・新しい元・成果物の欠け・壊れた印は違い）。

mod common;

use std::path::Path;

use banto_tarchive::PathDir;
use banto_tsquery::{
    ChangeReason, Integration, RowRange, RowTag, SourceRead, SourceVersion, TsQuery, UsedSources,
};
use common::archive::*;
use common::*;

const H: i64 = 3_600_000;
const LOOKBACK_MS: i64 = 31 * DAY_MS;

fn with_archive(dir: &Path) -> TsQuery {
    TsQuery::new(dir).with_archive(PathDir::shared(dir))
}

fn plain(key: &str) -> RowTag {
    RowTag {
        tag_key: key.to_string(),
        integration: Integration::None,
    }
}

fn hours(start_ms: i64, n: i64) -> Vec<RowRange> {
    (0..n)
        .map(|i| RowRange {
            start_ms: start_ms + i * H,
            end_ms: start_ms + (i + 1) * H,
        })
        .collect()
}

fn stem(name: &str) -> String {
    name.trim_end_matches(".sqlite3").to_string()
}

/// 1 つのセッションで `rows` を読み、使った元の記録を返す（JSON の往復でも同じこと）。
async fn record(dir: &Path, groups: &[&str], tags: &[RowTag], rows: &[RowRange]) -> UsedSources {
    let groups: Vec<String> = groups.iter().map(|g| g.to_string()).collect();
    let query = with_archive(dir);
    let session = query.rows_session();
    session
        .read_rows(&groups, tags, rows, LOOKBACK_MS)
        .await
        .unwrap();
    let used = session.used_sources();
    let json = serde_json::to_string(&used).unwrap();
    let back: UsedSources = serde_json::from_str(&json).unwrap();
    assert_eq!(back, used, "{json}");
    used
}

/// 記録の全部の窓の元の（名前, 読み先）。
fn reads(used: &UsedSources) -> Vec<(String, SourceRead)> {
    used.windows
        .iter()
        .flat_map(|w| w.sources.iter().map(|s| (s.name.clone(), s.read.clone())))
        .collect()
}

/// 締めた後の読みの記録は 2 段目の元だけで、締めた全部の元が入る。締める前・片方だけ締めた
/// 日を含む読みでは tstore の元が入り「全部 2 段目」が偽。
#[tokio::test]
async fn closed_reads_record_every_source_from_the_archive_and_open_days_from_tstore() {
    let tmp = TempDir::new("used-closed");
    let names = write_hours(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let mut rows = hours(S, 3);
    rows.extend(hours(S + DAY_MS, 2));
    let tags = [plain("t1"), plain("t2")];

    let before = record(tmp.path(), &["g1"], &tags, &rows).await;
    assert_eq!(before.windows.len(), 1);
    assert_eq!(before.windows[0].start_ms, S);
    assert_eq!(before.windows[0].end_ms, S + DAY_MS + 2 * H);
    assert_eq!(before.windows[0].group_keys, ["g1"]);
    let got = reads(&before);
    assert_eq!(got.len(), 2, "{got:?}");
    for (i, (name, read)) in got.iter().enumerate() {
        assert_eq!(name, &stem(&names[i]));
        assert!(
            matches!(
                read,
                SourceRead::Tstore {
                    data_version: Some(_)
                }
            ),
            "{read:?}"
        );
    }
    for source in &before.windows[0].sources {
        assert_eq!(source.group_keys, ["g1"]);
        assert!(source.created_at_ms.is_some());
        assert!(source.file_id.is_some());
    }
    assert!(!before.all_from_archive());

    // 1 日目だけ締める: 2 日目は tstore のまま。
    let first = export(tmp.path(), &names[0], 1).await;
    let mixed = record(tmp.path(), &["g1"], &tags, &rows).await;
    let got = reads(&mixed);
    assert_eq!(
        got[0].1,
        SourceRead::Archive {
            source_version: first.source_version.clone(),
            generation: 1,
        }
    );
    assert!(matches!(got[1].1, SourceRead::Tstore { .. }));
    assert!(!mixed.all_from_archive());

    export(tmp.path(), &names[1], 1).await;
    let closed = record(tmp.path(), &["g1"], &tags, &rows).await;
    let got = reads(&closed);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].0, stem(&names[0]));
    assert_eq!(got[1].0, stem(&names[1]));
    assert!(got
        .iter()
        .all(|(_, r)| matches!(r, SourceRead::Archive { generation: 1, .. })));
    assert!(closed.all_from_archive());
    // 1 日目だけの読みは 2 日目の元を使わない（候補の日付の窓に入っても、読みに掛からない）。
    let day1 = record(tmp.path(), &["g1"], &tags, &hours(S, 3)).await;
    assert_eq!(reads(&day1).len(), 1, "{day1:?}");
    assert!(!UsedSources::default().all_from_archive());
}

/// そのままなら違い 0。tstore の SQLite を消しても（同じ版の 2 段目が残る）違い 0。
#[tokio::test]
async fn nothing_changes_when_the_sqlite_files_are_removed() {
    let tmp = TempDir::new("used-same");
    let names = write_hours(tmp.path()).await;
    for name in &names {
        export(tmp.path(), name, 1).await;
    }
    let rows = hours(DAY1_START_MS, 3);
    let used = record(tmp.path(), &["g1"], &[plain("t1")], &rows).await;
    let query = with_archive(tmp.path());
    assert_eq!(query.check_used_sources(&used).await.unwrap(), []);
    for name in &names {
        remove_tstore_file(tmp.path(), name);
    }
    assert_eq!(query.check_used_sources(&used).await.unwrap(), []);
    // 置き場の無い読みは断る。
    assert!(TsQuery::new(tmp.path())
        .check_used_sources(&used)
        .await
        .is_err());
}

/// 時計の戻りで締めた日の SQLite に書き足す → 2 段目から tstore へ（印が無効）。作り直して
/// 世代 2 になる → 版が違う。世代 2 で作った記録は、古い世代 1 の印・成果物と SQLite を消しても
/// 違い 0。同じ版のまま世代だけ進めば世代が違う。
#[tokio::test]
async fn a_write_into_a_closed_day_and_its_regeneration_are_changes_but_old_generation_cleanup_is_not(
) {
    let tmp = TempDir::new("used-clock-back");
    const S: i64 = DAY1_START_MS;
    let config = store_config(vec![group("g1", 1_000, vec![tag("t1", None, 1)])]);
    let writer = open_writer(tmp.path(), config.clone(), clock_at(S)).await;
    for i in 0..5 {
        writer.append("g1", t(i), &[Some(i as f64)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(tmp.path());
    let g1 = export(tmp.path(), &names[0], 1).await;
    let rows = hours(S, 1);
    let tags = [plain("t1")];
    let used = record(tmp.path(), &["g1"], &tags, &rows).await;
    assert!(used.all_from_archive());
    let query = with_archive(tmp.path());

    let writer = open_writer(tmp.path(), config, clock_at(S)).await;
    writer.append("g1", t(10), &[Some(10.0)]).await.unwrap();
    writer.close().await.unwrap();
    assert_eq!(tstore_names(tmp.path()), names, "同じファイルへ書き足す");
    let changes = query.check_used_sources(&used).await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].name, stem(&names[0]));
    assert_eq!((changes[0].start_ms, changes[0].end_ms), (S, S + H));
    match &changes[0].reason {
        ChangeReason::NowTstore { recorded, current } => {
            assert!(matches!(
                recorded,
                SourceRead::Archive { generation: 1, .. }
            ));
            assert!(matches!(current, SourceRead::Tstore { .. }));
        }
        other => panic!("{other:?}"),
    }

    let g2 = export(tmp.path(), &names[0], 2).await;
    assert_ne!(g1.source_version, g2.source_version);
    let changes = query.check_used_sources(&used).await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(
        matches!(&changes[0].reason, ChangeReason::VersionChanged { .. }),
        "{changes:?}"
    );

    // 世代 2 で作り直した記録: 古い世代の掃除（印と成果物）と SQLite の削除では違い 0。
    let regenerated = record(tmp.path(), &["g1"], &tags, &rows).await;
    assert!(matches!(
        reads(&regenerated)[0].1,
        SourceRead::Archive { generation: 2, .. }
    ));
    let month = month_path(tmp.path(), &g1);
    for entry in &g1.files {
        assert!(g2.files.iter().all(|e| e.path != entry.path));
        std::fs::remove_file(month.join(&entry.path)).unwrap();
    }
    std::fs::remove_file(month.join(g1.file_name())).unwrap();
    remove_tstore_file(tmp.path(), &names[0]);
    assert_eq!(query.check_used_sources(&regenerated).await.unwrap(), []);

    // 同じ版で世代 3 を書き出す（中身の同じ作り直し）→ 世代が違う。
    // SQLite が無いので、世代 2 の版のまま印だけを写して世代 3 にする。
    let mut g3 = g2.clone();
    g3.generation = 3;
    let g3_month = PathDir::shared(&month);
    for entry in &mut g3.files {
        let to = entry.path.replace(".g0002.", ".g0003.");
        assert_ne!(to, entry.path, "成果物の名前に世代が入る: {}", entry.path);
        // 書き出しと同じく一時の名前に置き、`publish_generation` が最終の名前へ改名する。
        std::fs::copy(month.join(&entry.path), month.join(format!("{to}.tmp"))).unwrap();
        entry.path = to;
    }
    banto_tarchive::publish_generation(&*g3_month, &g3).unwrap();
    let changes = query.check_used_sources(&regenerated).await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(
        changes[0].reason,
        ChangeReason::GenerationChanged {
            recorded: 2,
            current: 3
        }
    );
    assert!(matches!(g3.source_version, SourceVersion::DataVersion(_)));
}

/// 同じ期間に掛かる新しい元（設定を変えて作り直したファイル）が加わる → 加わった。
#[tokio::test]
async fn a_new_source_over_the_period_is_added() {
    let tmp = TempDir::new("used-added");
    const S: i64 = DAY1_START_MS;
    let first = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", None, 1)],
    )]);
    let writer = open_writer(tmp.path(), first, clock_at(S)).await;
    for i in 0..5 {
        writer
            .append("g1", t(i), &[Some(i as f64), Some(1.0)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(tmp.path());
    export(tmp.path(), &names[0], 1).await;
    let rows = hours(S, 1);
    let used = record(tmp.path(), &["g1"], &[plain("t1")], &rows).await;
    let query = with_archive(tmp.path());
    assert_eq!(query.check_used_sources(&used).await.unwrap(), []);

    let second = store_config(vec![group(
        "g1",
        1_000,
        vec![tag("t1", None, 1), tag("t2", None, 1), tag("t3", None, 1)],
    )]);
    let writer = open_writer(tmp.path(), second, clock_at(S + 60_000)).await;
    for i in 2..7 {
        writer
            .append("g1", t(i), &[Some(100.0), None, Some(1.0)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let all = tstore_names(tmp.path());
    assert_eq!(all.len(), 2, "{all:?}");
    let changes = query.check_used_sources(&used).await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].name, stem(&all[1]));
    assert!(
        matches!(
            &changes[0].reason,
            ChangeReason::Added {
                current: SourceRead::Tstore { .. }
            }
        ),
        "{changes:?}"
    );
}

/// 成果物を消す（印がそろわない）・印を壊す（読めない印だけになる）→ 読めない。
#[tokio::test]
async fn a_lost_artifact_or_a_broken_marker_is_unreadable() {
    let tmp = TempDir::new("used-unreadable");
    let names = write_two_days(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let manifests = [
        export(tmp.path(), &names[0], 1).await,
        export(tmp.path(), &names[1], 1).await,
    ];
    for name in &names {
        remove_tstore_file(tmp.path(), name);
    }
    let rows = [
        RowRange {
            start_ms: S,
            end_ms: S + H,
        },
        RowRange {
            start_ms: S + DAY_MS,
            end_ms: S + DAY_MS + H,
        },
    ];
    let used = record(tmp.path(), &["g1"], &[plain("t1")], &rows).await;
    assert!(used.all_from_archive());
    let query = with_archive(tmp.path());
    assert_eq!(query.check_used_sources(&used).await.unwrap(), []);

    std::fs::remove_file(raw_entry_path(tmp.path(), &manifests[0])).unwrap();
    let marker = month_path(tmp.path(), &manifests[1]).join(manifests[1].file_name());
    std::fs::write(&marker, b"{ broken").unwrap();
    let changes = query.check_used_sources(&used).await.unwrap();
    assert_eq!(changes.len(), 2, "{changes:?}");
    for (change, name) in changes.iter().zip(&names) {
        assert_eq!(change.name, stem(name));
        assert!(
            matches!(
                &change.reason,
                ChangeReason::Unreadable {
                    recorded: SourceRead::Archive { .. }
                }
            ),
            "{changes:?}"
        );
    }
    // 読めない元のある読みの記録は、読めない元として入り「全部 2 段目」が偽。
    let query = with_archive(tmp.path());
    let session = query.rows_session();
    let _ = session
        .read_rows(&["g1".to_string()], &[plain("t1")], &rows, 0)
        .await;
    let broken = session.used_sources();
    assert!(
        reads(&broken)
            .iter()
            .any(|(_, r)| *r == SourceRead::Unreadable),
        "{broken:?}"
    );
    assert!(!broken.all_from_archive());
    let unknown = broken.windows[0]
        .sources
        .iter()
        .find(|s| s.name == stem(&names[1]))
        .unwrap();
    assert_eq!(unknown.created_at_ms, None, "読めない印だけで知った元");
}

/// リングカウンタのさかのぼりの窓の元も記録に入り、比べ直しも窓ごとに行う。
#[tokio::test]
async fn the_ring_counter_lookback_windows_are_recorded() {
    let tmp = TempDir::new("used-ring");
    const B: i64 = DAY1_START_MS;
    let clock = clock_at(B - 2 * DAY_MS);
    let config = store_config(vec![group("g1", 60_000, vec![tag("c", None, 0)])]);
    let writer = open_writer(tmp.path(), config, clock.clone()).await;
    writer
        .append("g1", B - 36 * H, &[Some(10.0)])
        .await
        .unwrap();
    writer.flush().await.unwrap();
    clock.advance_ms(2 * DAY_MS);
    for i in 0..10 {
        writer
            .append("g1", B + i * 60_000, &[Some(20.0 + i as f64)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(tmp.path());
    assert_eq!(names.len(), 2, "{names:?}");
    for name in &names {
        export(tmp.path(), name, 1).await;
    }

    let tags = [RowTag {
        tag_key: "c".to_string(),
        integration: Integration::RingCounter { ring_size: 1000.0 },
    }];
    let used = record(tmp.path(), &["g1"], &tags, &hours(B, 2)).await;
    let windows: Vec<(i64, i64)> = used
        .windows
        .iter()
        .map(|w| (w.start_ms, w.end_ms))
        .collect();
    // 主の窓と、前の値を見つけるまでの 1 日ずつのさかのぼりの窓 2 つ。
    assert_eq!(
        windows,
        [
            (B - 2 * DAY_MS, B - DAY_MS),
            (B - DAY_MS, B),
            (B, B + 2 * H)
        ]
    );
    let old = &used.windows[0].sources;
    assert_eq!(old.len(), 1, "{old:?}");
    assert_eq!(old[0].name, stem(&names[0]));
    assert!(used.windows[1].sources.is_empty());
    assert_eq!(used.windows[2].sources[0].name, stem(&names[1]));
    assert!(used.all_from_archive());

    let query = with_archive(tmp.path());
    assert_eq!(query.check_used_sources(&used).await.unwrap(), []);
    // さかのぼりの窓の元を作り直すと、その窓の違いになる。
    let writer = open_writer(
        tmp.path(),
        store_config(vec![group("g1", 60_000, vec![tag("c", None, 0)])]),
        clock_at(B - 2 * DAY_MS),
    )
    .await;
    writer
        .append("g1", B - 30 * H, &[Some(11.0)])
        .await
        .unwrap();
    writer.close().await.unwrap();
    assert_eq!(tstore_names(tmp.path()), names);
    let changes = query.check_used_sources(&used).await.unwrap();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(
        (changes[0].start_ms, changes[0].end_ms),
        (B - 2 * DAY_MS, B - DAY_MS)
    );
    assert!(matches!(changes[0].reason, ChangeReason::NowTstore { .. }));
}

/// #1628: 境が正時でない窓（主の窓・さかのぼりの窓）の記録も、締めた後・SQLite を消した後の
/// 比べ直しで違いが無い。境のちょうど前で終わる元は主の窓に入らず、書き足せば違いになる。
#[tokio::test]
async fn windows_with_minute_boundaries_are_recorded_and_compared() {
    let tmp = TempDir::new("used-minute");
    const MIN: i64 = 60_000;
    const OPEN: i64 = DAY1_START_MS + 30 * MIN;
    let config = |keys: &[&str]| {
        let tags = keys.iter().map(|k| tag(k, None, 0)).collect();
        store_config(vec![group("g1", 1_000, tags)])
    };
    // 1 つ目の元は境の 1 ms 前まで、2 つ目は境ちょうどから。
    let writer = open_writer(tmp.path(), config(&["t1"]), clock_at(DAY1_START_MS)).await;
    for t in [OPEN - 1_000, OPEN - 1] {
        writer.append("g1", t, &[Some(1.0)]).await.unwrap();
    }
    writer.close().await.unwrap();
    let old = tstore_names(tmp.path());
    let writer = open_writer(tmp.path(), config(&["t1", "x"]), clock_at(OPEN)).await;
    for t in [OPEN, OPEN + H] {
        writer.append("g1", t, &[Some(2.0), None]).await.unwrap();
    }
    writer.close().await.unwrap();
    let names = tstore_names(tmp.path());
    let new = names.iter().find(|n| **n != old[0]).unwrap();
    for name in &names {
        export(tmp.path(), name, 1).await;
    }

    let tags = [RowTag {
        tag_key: "t1".to_string(),
        integration: Integration::RingCounter { ring_size: 10.0 },
    }];
    let used = record(tmp.path(), &["g1"], &tags, &hours(OPEN, 2)).await;
    assert!(used.all_from_archive());
    let windows: Vec<(i64, i64, Vec<String>)> = used
        .windows
        .iter()
        .map(|w| {
            let names = w.sources.iter().map(|s| s.name.clone()).collect();
            (w.start_ms, w.end_ms, names)
        })
        .collect();
    assert_eq!(
        windows,
        [
            (DAY1_START_MS - DAY_MS, OPEN, vec![stem(&old[0])]),
            (OPEN, OPEN + 2 * H, vec![stem(new)]),
        ]
    );
    let check = || async {
        with_archive(tmp.path())
            .check_used_sources(&used)
            .await
            .unwrap()
    };
    assert_eq!(check().await, []);
    remove_tstore_file(tmp.path(), &old[0]);
    assert_eq!(check().await, []);

    // 2 つ目の元へ書き足すと版が変わり、主の窓の違いになる。
    let writer = open_writer(tmp.path(), config(&["t1", "x"]), clock_at(OPEN)).await;
    writer
        .append("g1", OPEN + H + 1_000, &[Some(3.0), None])
        .await
        .unwrap();
    writer.close().await.unwrap();
    let changes = check().await;
    assert!(
        changes
            .iter()
            .any(|c| c.start_ms == OPEN && c.name == stem(new)),
        "{changes:?}"
    );
}

/// 値を読まない記録（#1628）は、同じ窓を読んだときと同じ元になり、比べ直しも同じに働く。
#[tokio::test]
async fn sources_recorded_without_reading_match_a_read_of_the_same_window() {
    let tmp = TempDir::new("used-only");
    let names = write_hours(tmp.path()).await;
    const S: i64 = DAY1_START_MS;
    let groups = ["g1".to_string(), "none".to_string()];
    let only = || async {
        let query = with_archive(tmp.path());
        let session = query.rows_session();
        session.record_sources(&groups, S, S + 3 * H).await.unwrap();
        session.used_sources()
    };
    // 1 日目の記録は 3 時間。後ろの空の 1 時間も含めて、締める前と後。
    for closed in [false, true] {
        if closed {
            export(tmp.path(), &names[0], 1).await;
        }
        let read = record(tmp.path(), &["g1", "none"], &[plain("t1")], &hours(S, 3)).await;
        let used = only().await;
        assert_eq!(used, read);
        assert_eq!(used.all_from_archive(), closed);
        assert_eq!(used.windows[0].sources.len(), 1);
    }
    let used = only().await;
    let query = with_archive(tmp.path());
    assert_eq!(query.check_used_sources(&used).await.unwrap(), []);
    export(tmp.path(), &names[0], 2).await;
    let changes = query.check_used_sources(&used).await.unwrap();
    assert!(
        matches!(
            changes[..],
            [banto_tsquery::SourceChange {
                reason: ChangeReason::GenerationChanged { .. },
                ..
            }]
        ),
        "{changes:?}"
    );

    let session = query.rows_session();
    for (groups, start, end) in [
        (&groups[..0], S, S + H),
        (&groups[..], S, S),
        (&groups[..], S, S + 1),
    ] {
        assert!(session.record_sources(groups, start, end).await.is_err());
    }
    assert!(session.used_sources().windows.is_empty());
}
