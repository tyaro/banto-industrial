//! 実際の日別 SQLite を締めて、印・完成版・H2 の出来事の関係を確かめる。

use std::path::PathBuf;
use std::sync::Arc;

use banto_historian::archive::{archive_root, close_pass, PassReport, ARCHIVE_DIR};
use banto_historian::events::{EventCategory, EventFilter, EventOrder};
use banto_tsquery::{SourceVersion, UsedSource, UsedWindow};
use banto_tstore::{
    DataPlace, GroupConfig, LocalDate, ManualClock, StoreConfig, TagColumn, TsWriter,
};
use serde_json::json;
use sqlx::Connection;

mod day_start;

use super::*;
use crate::reports::compute::FixedZone;
use crate::reports::test_support::{fixture, report_payload, set_day_starts};
use crate::reports::ReportPayload;
use tempfile::TempDir;

const DAY: &str = "2026-12-01";
const JST: i64 = 9 * HOUR_MS;
const ZONE: FixedZone = FixedZone(JST);
fn start() -> i64 {
    LocalDate::new(2026, 12, 1).to_days_since_epoch() * DAY_MS - JST
}
fn due() -> i64 {
    start() + DAY_MS + HOUR_MS
}
fn editor(expected_revision: i64) -> ManualCompletion<'static> {
    ManualCompletion {
        actor: "account:editor-id",
        role: Role::Editor,
        reason: "保全記録を確認",
        expected_revision,
        expected_definition_revision: 1,
        kind: "daily",
        accept_missing: true,
        confirmation_id: "",
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xlsx_conflict_is_visible_and_does_not_block_another_revision() {
    let e = Env::setup(None).await;
    let place = DataPlace::Path(e.data.clone());
    e.seal(due()).await;
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Created { revision: 1 }
    );
    let dir = e.data.join("reports/daily/2026");
    std::fs::create_dir_all(&dir).unwrap();
    let stem = format!("最初の日報_id{}_20261201", e.key.report_id);
    let first = dir.join(format!("{stem}.xlsx"));
    std::fs::write(&first, b"existing").unwrap();
    let now = due() + 10 * DAY_MS;
    assert!(xlsx::next(&e.pool, &place, now).await.unwrap());
    let list = actions::list(&e.pool, Default::default()).await.unwrap();
    assert!(list[0].xlsx_path.is_none());
    assert!(list[0].xlsx_error.as_ref().unwrap().contains("上書き"));
    assert_eq!(std::fs::read(&first).unwrap(), b"existing");
    assert!(!xlsx::next(&e.pool, &place, now).await.unwrap());
    assert_eq!(
        e.manual(ManualCompletion {
            confirmation_id: &e.status().await.confirmation_id.unwrap(),
            ..editor(1)
        })
        .await
        .unwrap(),
        CompletionOutcome::Created { revision: 2 }
    );
    assert!(xlsx::next(&e.pool, &place, now).await.unwrap());
    assert_eq!(
        e.latest().await.xlsx_filename,
        Some(format!("reports/daily/2026/{stem}_r2.xlsx"))
    );
    std::fs::remove_file(&first).unwrap();
    assert!(xlsx::next(&e.pool, &place, now + 300_000).await.unwrap());
    assert!(!xlsx::next(&e.pool, &place, now + 600_000).await.unwrap());
    assert!(std::fs::read(&first).unwrap().starts_with(b"PK"));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let detail = actions::get(
        &e.pool,
        actions::FinalTarget {
            report_id: e.key.report_id,
            kind: "daily".into(),
            period: DAY.into(),
        },
        1,
    )
    .await
    .unwrap();
    assert!(detail.row.xlsx_error.is_none());
    assert_eq!(
        detail.row.xlsx_path,
        Some(format!("reports/daily/2026/{stem}.xlsx"))
    );
    e.close().await;
}

#[tokio::test]
async fn xlsx_rollback_and_restart_do_not_extend_retry_delay() {
    async fn elapse(seconds: u64) {
        // SQLx の接続取得中は時刻を止めず、単調時計だけを進める。
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(seconds)).await;
        tokio::time::resume();
    }

    let e = Env::setup(None).await;
    let place = DataPlace::Path(e.data.clone());
    e.seal(due()).await;
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Created { revision: 1 }
    );
    let dir = e.data.join("reports/daily/2026");
    std::fs::create_dir_all(&dir).unwrap();
    let first = dir.join(format!("最初の日報_id{}_20261201.xlsx", e.key.report_id));
    std::fs::write(&first, b"existing").unwrap();
    let wall = ManualClock::new(due() + 10 * DAY_MS, JST);
    let mut worker = xlsx::RetryClock::new(&wall);
    assert!(worker.next(&e.pool, &place).await.unwrap());
    wall.advance_ms(-DAY_MS);
    elapse(240).await;
    assert!(!worker.next(&e.pool, &place).await.unwrap());
    elapse(60).await;
    // まだ衝突中でも壁時計の巻き戻しによらず再試行する。
    assert!(worker.next(&e.pool, &place).await.unwrap());
    assert!(!worker.next(&e.pool, &place).await.unwrap());

    // 再起動時、最初の期限調整が失敗しても起動時点からの 5 分が上限。
    let mut restarted = xlsx::RetryClock::new(&wall);
    sqlx::query(
        "CREATE TRIGGER fail_cap BEFORE UPDATE OF xlsx_retry_at ON report_finals
        BEGIN SELECT RAISE(ABORT,'cap failed'); END",
    )
    .execute(&e.pool)
    .await
    .unwrap();
    assert!(restarted.next(&e.pool, &place).await.is_err());
    sqlx::query("DROP TRIGGER fail_cap")
        .execute(&e.pool)
        .await
        .unwrap();
    std::fs::remove_file(&first).unwrap();
    elapse(240).await;
    assert!(!restarted.next(&e.pool, &place).await.unwrap());
    elapse(60).await;
    assert!(restarted.next(&e.pool, &place).await.unwrap());
    assert!(std::fs::read(&first).unwrap().starts_with(b"PK"));
    e.close().await;
}

/// 毎正時の、0 時からの分。
fn hours(range: std::ops::Range<i64>) -> impl Iterator<Item = i64> {
    range.map(|h| h * 60)
}

struct Env {
    pool: SqlitePool,
    events: EventStore,
    query: TsQuery,
    data: PathBuf,
    groups: Vec<GroupConfig>,
    payload: ReportPayload,
    key: FinalKey,
    _dir: TempDir,
}

impl Env {
    async fn setup(missing_hour: Option<i64>) -> Self {
        Self::setup_days(missing_hour, &[0]).await
    }

    async fn setup_days(missing_hour: Option<i64>, day_offsets: &[i64]) -> Self {
        let f = fixture().await;
        let group = f.tags.get(f.numeric).await.unwrap().collection_group_id;
        let payload = report_payload(
            "最初の日報",
            "daily",
            vec![vec![json!({"tagId":f.numeric,"aggregation":"average"})]],
        );
        let report = ReportService::new(f.pool.clone())
            .create(&payload)
            .await
            .unwrap();
        sqlx::query("UPDATE reports SET created_at = '2026-11-30 15:00:00' WHERE id=?")
            .bind(report.id)
            .execute(&f.pool)
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let place = DataPlace::Path(data.clone());
        let groups = vec![GroupConfig {
            key: format!("grp:{group}"),
            name: "設備".into(),
            period_ms: 1_800_000,
            tags: vec![TagColumn {
                key: format!("tag:{}", f.numeric),
                name: "温度".into(),
                unit: None,
                data_type: "u16".into(),
                decimals: 0,
            }],
        }];
        let events = EventStore::open(
            &DataPlace::Path(dir.path().into()),
            Arc::new(ManualClock::new(due(), JST)),
            "test",
        )
        .await
        .unwrap();
        let e = Self {
            pool: f.pool,
            events,
            query: TsQuery::with_place(place.clone()).with_archive(archive_root(&place)),
            data,
            groups,
            payload,
            key: FinalKey {
                report_id: report.id,
                kind: report.kind,
                period: DAY.into(),
            },
            _dir: dir,
        };
        for &offset in day_offsets {
            // 各時間に 1 点だけ（50%）の一部欠け。指定した 1 時間だけは点そのものが無い。
            e.write(
                offset,
                hours(0..24).filter(|&m| Some(m / 60) != missing_hour),
            )
            .await;
        }
        e
    }

    /// 12/1 から `offset` 日後の元に、0 時から `minutes` 分後の 1 点ずつ（値は時）を書く。
    async fn write(&self, offset: i64, minutes: impl Iterator<Item = i64>) {
        let midnight = start() + offset * DAY_MS;
        let config = StoreConfig {
            groups: self.groups.clone(),
        };
        let clock = Arc::new(ManualClock::new(midnight, JST));
        let writer = TsWriter::open(&self.data, config, clock).await.unwrap();
        for m in minutes {
            writer
                .append(
                    &self.groups[0].key,
                    midnight + m * 60_000,
                    &vec![Some((m / 60) as f64); self.groups[0].tags.len()],
                )
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
    }

    fn service(&self) -> FinalService<'_> {
        FinalService {
            pool: &self.pool,
            query: &self.query,
            events: Some(&self.events),
            zone: &ZONE,
        }
    }
    async fn auto(&self, now: i64) -> CompletionOutcome {
        self.service()
            .automatic(self.key.report_id, DAY, now)
            .await
            .unwrap()
    }
    async fn status(&self) -> actions::FinalStatus {
        self.service()
            .status(
                actions::FinalTarget {
                    report_id: self.key.report_id,
                    kind: "daily".into(),
                    period: DAY.into(),
                },
                due() + 9 * DAY_MS,
            )
            .await
            .unwrap()
    }

    async fn manual(&self, request: ManualCompletion<'_>) -> Result<CompletionOutcome, BantoError> {
        self.service()
            .manual(self.key.report_id, DAY, due() + 9 * DAY_MS, request)
            .await
    }
    async fn seal(&self, now: i64) -> PassReport {
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let result = close_pass(
            &DataPlace::Path(self.data.clone()),
            &ManualClock::new(now, JST),
            &[],
            &stop,
        )
        .await;
        assert!(result.failed.is_empty(), "{result:?}");
        result
    }
    async fn reports(&self) -> Vec<String> {
        let filter = EventFilter {
            categories: vec![EventCategory::Report],
            ..Default::default()
        };
        self.events
            .read_events(&filter, EventOrder::OldestFirst, 10, None)
            .await
            .unwrap()
            .events
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }
    async fn latest(&self) -> FinalSnapshot {
        storage::latest(&self.pool, &self.key)
            .await
            .unwrap()
            .unwrap()
    }
    fn sqlite(&self) -> PathBuf {
        std::fs::read_dir(&self.data)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|ext| ext == "sqlite3"))
            .unwrap()
    }
    async fn close(self) {
        self.events.close().await.unwrap();
        self.pool.close().await;
    }
}

#[test]
fn reaching_an_empty_window_or_only_the_previous_day_is_not_proof_of_closure() {
    let mut used = UsedSources {
        windows: vec![UsedWindow {
            start_ms: 0,
            end_ms: 2 * DAY_MS,
            group_keys: vec!["grp:1".into()],
            sources: vec![],
        }],
    };
    let days = vec!["20261201".to_string(), "20261202".to_string()];
    assert!(used.all_from_archive());
    assert_eq!(
        archive_gate(&used, &days, 0, 2 * DAY_MS),
        Err(PendingReason::MissingDay)
    );
    let mut source = UsedSource {
        name: "20261201-001".into(),
        file_id: None,
        created_at_ms: None,
        group_keys: vec!["grp:1".into()],
        read: SourceRead::Archive {
            source_version: SourceVersion::DataVersion(1),
            generation: 1,
        },
    };
    used.windows[0].sources.push(source.clone());
    assert_eq!(
        archive_gate(&used, &days, 0, 2 * DAY_MS),
        Err(PendingReason::MissingDay)
    );
    source.name = "20261202-001".into();
    used.windows[0].sources.push(source);
    assert_eq!(archive_gate(&used, &days, 0, 2 * DAY_MS), Ok(()));
    used.windows[0].sources[0].read = SourceRead::Unreadable;
    assert_eq!(
        archive_gate(&used, &days, 0, 2 * DAY_MS),
        Err(PendingReason::Unreadable)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_hour_requires_audited_manual_acceptance_and_notifies_once() {
    let e = Env::setup(Some(5)).await;
    e.seal(due()).await;
    let overdue = due() + 7 * DAY_MS;
    for now in [overdue - 1, overdue, overdue + HOUR_MS] {
        assert_eq!(
            e.auto(now).await,
            CompletionOutcome::Pending(PendingReason::NoRecord)
        );
        assert_eq!(e.reports().await.len(), usize::from(now >= overdue));
    }
    assert_eq!(e.reports().await, ["report_overdue"]);
    assert!(matches!(
        e.manual(ManualCompletion {
            role: Role::Viewer,
            ..editor(0)
        })
        .await,
        Err(BantoError::Forbidden)
    ));
    assert!(matches!(
        e.manual(ManualCompletion {
            reason: " ",
            ..editor(0)
        })
        .await,
        Err(BantoError::Validation { .. })
    ));
    assert_eq!(
        e.manual(ManualCompletion {
            confirmation_id: &e.status().await.confirmation_id.unwrap(),
            ..editor(0)
        })
        .await
        .unwrap(),
        CompletionOutcome::Created { revision: 1 }
    );
    let first = e.latest().await;
    assert!(first.missing && !first.automatic);
    assert_eq!(first.actor, editor(0).actor);
    assert_eq!(first.reason.as_deref(), Some(editor(0).reason));
    assert_eq!(
        e.auto(overdue + 2 * DAY_MS).await,
        CompletionOutcome::AlreadyComplete
    );
    assert!(e.manual(editor(0)).await.is_err());
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_retries_after_sealing_and_rechecks_even_after_definition_deletion() {
    use crate::reports::sweep::{listen, sweep};
    let e = Env::setup(None).await;
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    let service = e.service();
    let offline = FinalService {
        events: None,
        ..e.service()
    };
    let now = due() + 2 * DAY_MS;
    let clock = ManualClock::new(now, JST);
    sweep(&offline, &clock, &stop).await;
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    e.seal(now).await;
    sqlx::query("UPDATE reports SET enabled=0")
        .execute(&e.pool)
        .await
        .unwrap();
    sweep(&offline, &clock, &stop).await;
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    sqlx::query("UPDATE reports SET enabled=1")
        .execute(&e.pool)
        .await
        .unwrap();

    // 起動直後の締め通知が待ち受けより先でも、止まっていた間の日を拾う。
    let (tx, passes) = tokio::sync::watch::channel(());
    tx.send(()).unwrap();
    tx.send(()).unwrap();
    drop(tx);
    listen(&offline, &clock, passes, stop.clone()).await;
    assert_eq!(e.latest().await.revision, 1);
    sweep(&offline, &clock, &stop).await;
    assert_eq!(e.latest().await.revision, 1);

    ReportService::new(e.pool.clone())
        .delete(e.key.report_id)
        .await
        .unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(e.sqlite());
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("UPDATE samples_1 SET c1=99 WHERE ptime=?")
        .bind(start() + HOUR_MS)
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    clock.set_now_ms(now + 1);
    sweep(&offline, &clock, &stop).await;
    assert_eq!(e.latest().await.changed_at_ms, Some(now + 1));
    assert!(e.reports().await.is_empty());
    // 定義が 0 件でも、起動時の再送は最初の締めを待たない。
    let (tx, passes) = tokio::sync::watch::channel(());
    drop(tx);
    listen(&service, &clock, passes, stop.clone()).await;
    assert_eq!(e.reports().await, ["report_source_changed"]);
    clock.set_now_ms(now + 2);
    sweep(&service, &clock, &stop).await;
    assert_eq!(e.reports().await, ["report_source_changed"]);
    assert_eq!(e.latest().await.changed_at_ms, Some(now + 1));
    drop(stop_tx);
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clock_rollback_keeps_older_due_days_without_false_overdue_notices() {
    use std::sync::atomic::{AtomicI64, Ordering};
    struct Rollback(AtomicI64);
    impl banto_tstore::Clock for Rollback {
        fn now_ms(&self) -> i64 {
            self.0.swap(due() + DAY_MS, Ordering::SeqCst)
        }
        fn utc_offset_ms(&self) -> i64 {
            JST
        }
    }
    // 巡回開始時だけ時計が進み、最初の計算前に戻る。12/2 は記録なしで期限前。
    let e = Env::setup(None).await;
    e.seal(due() + DAY_MS).await;
    let clock = Rollback(AtomicI64::new(due() + 9 * DAY_MS));
    let (_tx, stop) = tokio::sync::watch::channel(false);
    crate::reports::sweep::sweep(&e.service(), &clock, &stop).await;
    assert_eq!(e.latest().await.created_at_ms, due() + DAY_MS);
    assert!(e.reports().await.is_empty());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM report_final_notices")
            .fetch_one(&e.pool)
            .await
            .unwrap(),
        0
    );
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_isolates_broken_definition_and_catches_up_across_a_gap_once() {
    use crate::reports::sweep::sweep;
    let mut e = Env::setup_days(None, &[0, 2]).await;
    let now = due() + 2 * DAY_MS;
    assert_eq!(e.seal(now).await.exported.len(), 2);

    // 先に巡回する帳票を壊す。後続の帳票は 12/1 と 12/3 だけに締めの根拠がある。
    let reports = ReportService::new(e.pool.clone());
    e.payload.name = "次の日報".into();
    let valid = reports.create(&e.payload).await.unwrap();
    assert!(valid.id > e.key.report_id);
    sqlx::query("UPDATE reports SET created_at='2026-11-30 15:00:00' WHERE id=?")
        .bind(valid.id)
        .execute(&e.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE reports SET stamp_labels='{' WHERE id=?")
        .bind(e.key.report_id)
        .execute(&e.pool)
        .await
        .unwrap();
    assert!(reports.get(e.key.report_id).await.is_err());
    let (_tx, stop) = tokio::sync::watch::channel(false);
    for at in [now, now + HOUR_MS] {
        sweep(&e.service(), &ManualClock::new(at, JST), &stop).await;
        let saved: Vec<(i64, String, i64, i64)> = sqlx::query_as(
            "SELECT report_id,period,revision,created_at_ms FROM report_finals ORDER BY period",
        )
        .fetch_all(&e.pool)
        .await
        .unwrap();
        assert_eq!(
            saved,
            [
                (valid.id, DAY.to_owned(), 1, now),
                (valid.id, "2026-12-03".to_owned(), 1, now)
            ]
        );
    }
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_delivers_before_old_backlog_and_stops_during_cooldown() {
    use crate::reports::sweep::sweep_with_pause;
    use tokio::time::{sleep, timeout, Duration};

    // 直近 8 日と過去 16 日は未完成。25 件目だけは完成できる。過去分の最初の休止で停止する。
    let e = Env::setup(None).await;
    let now = due() + 24 * DAY_MS;
    e.seal(now).await;
    let clock = ManualClock::new(now, JST);
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    let service = e.service();
    timeout(Duration::from_secs(10), async {
        tokio::join!(
            sweep_with_pause(&service, &clock, &stop, Duration::from_secs(60)),
            async {
                loop {
                    let sent = sqlx::query_scalar::<_, i64>(
                        "SELECT count(*) FROM report_final_notices WHERE sent=1",
                    )
                    .fetch_one(&e.pool)
                    .await
                    .unwrap();
                    if sent == 17 {
                        stop_tx.send(true).unwrap();
                        break;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            }
        );
    })
    .await
    .unwrap();
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    assert!(!e.reports().await.is_empty());
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_prioritizes_next_report_and_its_seven_day_notice_before_backlog_pause() {
    use crate::reports::sweep::sweep_with_pause;
    use tokio::time::{sleep, timeout, Duration};
    let mut e = Env::setup(None).await;
    let now = due();
    e.seal(now).await;
    // 先頭は 1000 日分、2 番目は 8 日分。12/1 だけに締めた記録がある。
    e.payload.name = "次の日報".into();
    let second = ReportService::new(e.pool.clone())
        .create(&e.payload)
        .await
        .unwrap();
    for (id, days) in [(e.key.report_id, 999), (second.id, 7)] {
        sqlx::query("UPDATE reports SET created_at=datetime(?, 'unixepoch') WHERE id=?")
            .bind((start() - days * DAY_MS) / 1000)
            .bind(id)
            .execute(&e.pool)
            .await
            .unwrap();
    }
    let clock = ManualClock::new(now, JST);
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    let service = e.service();
    timeout(Duration::from_secs(10), async {
        tokio::join!(
            sweep_with_pause(&service, &clock, &stop, Duration::from_secs(60)),
            async {
                loop {
                    let sent = sqlx::query_scalar::<_, i64>(
                        "SELECT count(*) FROM report_final_notices WHERE report_id=? AND sent=1",
                    )
                    .bind(e.key.report_id)
                    .fetch_one(&e.pool)
                    .await
                    .unwrap();
                    if sent >= 17 {
                        stop_tx.send(true).unwrap();
                        break;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            }
        );
    })
    .await
    .unwrap();
    let second_key = FinalKey {
        report_id: second.id,
        ..e.key.clone()
    };
    assert_eq!(
        storage::latest(&e.pool, &second_key)
            .await
            .unwrap()
            .unwrap()
            .revision,
        1
    );
    let periods: Vec<String> = sqlx::query_scalar(
        "SELECT period FROM report_final_notices WHERE report_id=? AND revision=0 AND sent=1",
    )
    .bind(second.id)
    .fetch_all(&e.pool)
    .await
    .unwrap();
    assert_eq!(periods, ["2026-11-24"]);
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_resumes_at_next_candidate_and_retries_old_day_after_sealing() {
    use crate::reports::sweep::sweep_with_pause;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::{timeout, Duration};
    struct Count(AtomicUsize);
    impl banto_tstore::Clock for Count {
        fn now_ms(&self) -> i64 {
            self.0.fetch_add(1, Ordering::SeqCst);
            due() + 25 * DAY_MS
        }
        fn utc_offset_ms(&self) -> i64 {
            JST
        }
    }
    let e = Env::setup(None).await;
    let (_tx, stop) = tokio::sync::watch::channel(false);
    for sealed in [false, true] {
        if sealed {
            e.seal(due() + 25 * DAY_MS).await;
        }
        let clock = Count(AtomicUsize::new(0));
        timeout(
            Duration::from_secs(10),
            sweep_with_pause(&e.service(), &clock, &stop, Duration::from_millis(1)),
        )
        .await
        .unwrap();
        // 締めの境の取得 1 回と 26 期間。再開で直近 8 日と過去 16 日をやり直さない。
        assert_eq!(clock.0.load(Ordering::SeqCst), 27);
        assert_eq!(
            storage::latest(&e.pool, &e.key).await.unwrap().is_some(),
            sealed
        );
    }
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_retries_unchanged_no_record_then_completes_only_the_resealed_old_day() {
    use crate::reports::sweep::sweep_with_pause;
    use tokio::time::Duration;

    let offsets: Vec<_> = (0..18).collect();
    let e = Env::setup_days(Some(5), &offsets).await;
    let now = due() + 17 * DAY_MS;
    assert_eq!(e.seal(now).await.exported.len(), 18);
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Pending(PendingReason::NoRecord)
    );
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let clock = ManualClock::new(now, JST);
    for _ in 0..2 {
        sweep_with_pause(&e.service(), &clock, &stop, Duration::from_millis(1)).await;
        // どの日も 5 時台の記録が欠けている。期限を過ぎた 11 日は各 1 回だけ通知。
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM report_finals")
                .fetch_one(&e.pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM report_final_notices WHERE revision=0 AND sent=1"
            )
            .fetch_one(&e.pool)
            .await
            .unwrap(),
            11
        );
    }

    // 2 巡目の後に最古の日だけを補い、元の版が変わった状態で締め直す。
    let options =
        sqlx::sqlite::SqliteConnectOptions::new().filename(e.data.join("20261201-001.sqlite3"));
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("INSERT INTO samples_1 (ptime,c1) VALUES (?, 5)")
        .bind(start() + 5 * HOUR_MS)
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    let pass = e.seal(now + HOUR_MS).await;
    assert_eq!(pass.exported.len(), 1);
    assert_eq!(pass.exported[0].1, 2);
    clock.set_now_ms(now + HOUR_MS);
    sweep_with_pause(&e.service(), &clock, &stop, Duration::from_millis(1)).await;
    let saved = storage::list(&e.pool, e.key.report_id, 100, 0)
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].key, e.key);
    assert!(!saved[0].missing);
    assert_eq!(
        e.latest().await.table["pages"][0]["items"][0]["cells"][5]["value"],
        5.0
    );
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sweep_waits_for_pass_and_honors_shutdown_with_queued_pass() {
    use crate::reports::sweep::listen;
    let e = Env::setup(None).await;
    e.seal(due()).await;
    let clock = ManualClock::new(due(), JST);
    let (stop_tx, stop) = tokio::sync::watch::channel(false);
    let (tx, passes) = tokio::sync::watch::channel(());
    drop(tx);
    listen(&e.service(), &clock, passes, stop.clone()).await;
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    let (tx, passes) = tokio::sync::watch::channel(());
    tx.send(()).unwrap();
    stop_tx.send(true).unwrap();
    listen(&e.service(), &clock, passes, stop).await;
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_automatic_completion_creates_once_without_a_revision_conflict() {
    use CompletionOutcome::{AlreadyComplete, Created};
    let e = Env::setup(None).await;
    e.seal(due()).await;
    let results = tokio::join!(e.auto(due()), e.auto(due()));
    assert!(matches!(
        results,
        (Created { revision: 1 }, AlreadyComplete) | (AlreadyComplete, Created { revision: 1 })
    ));
    assert!(crate::revision::is_revision_conflict(
        &e.manual(editor(0)).await.unwrap_err()
    ));
    assert_eq!(e.latest().await.revision, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM report_finals")
            .fetch_one(&e.pool)
            .await
            .unwrap(),
        1
    );
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_or_deleted_while_computing_is_ineligible_at_automatic_save() {
    let mut e = Env::setup(None).await;
    e.seal(due()).await;
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Created { revision: 1 }
    );
    // もう一方の巡回が持つ計算済みの内容。書き込むまでに定義が変わる。
    let pending = e.latest().await;
    let reports = ReportService::new(e.pool.clone());
    e.payload.expected_revision = Some(pending.definition_revision);
    e.payload.enabled = Some(false);
    reports.update(e.key.report_id, &e.payload).await.unwrap();
    assert_eq!(
        e.service().save(&pending, 0).await.unwrap(),
        CompletionOutcome::Ineligible
    );
    reports.delete(e.key.report_id).await.unwrap();
    assert_eq!(
        e.service().save(&pending, 0).await.unwrap(),
        CompletionOutcome::Ineligible
    );
    assert_eq!(e.latest().await, pending);
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_checks_eligibility_and_waits_for_real_archive_even_for_manual() {
    let e = Env::setup(None).await;
    assert_eq!(
        e.auto(due() - 1).await,
        CompletionOutcome::Pending(PendingReason::BeforeClose)
    );
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Pending(PendingReason::Unsealed)
    );
    assert!(e.manual(editor(0)).await.is_err());
    e.seal(due()).await;
    sqlx::query("UPDATE reports SET enabled=0")
        .execute(&e.pool)
        .await
        .unwrap();
    assert_eq!(e.auto(due()).await, CompletionOutcome::Ineligible);
    sqlx::query("UPDATE reports SET enabled=1,created_at='2026-12-01 15:00:00'")
        .execute(&e.pool)
        .await
        .unwrap();
    assert_eq!(e.auto(due()).await, CompletionOutcome::Ineligible);
    sqlx::query("UPDATE reports SET created_at='2026-12-01 14:59:59'")
        .execute(&e.pool)
        .await
        .unwrap();
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Created { revision: 1 }
    );
    let first = e.latest().await;
    assert!(first.automatic && !first.missing);
    assert_eq!(
        first.table["pages"][0]["items"][0]["cells"][1]["value"],
        1.0
    );
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_version_marks_once_rebuild_keeps_v1_and_cleanup_does_not_mark_v2() {
    let mut e = Env::setup(None).await;
    e.seal(due()).await;
    assert_eq!(
        e.auto(due()).await,
        CompletionOutcome::Created { revision: 1 }
    );
    let first = e.latest().await;
    e.payload.expected_revision = Some(1);
    e.payload.name = "変更後".into();
    ReportService::new(e.pool.clone())
        .update(e.key.report_id, &e.payload)
        .await
        .unwrap();
    assert!(!e.service().recheck(&e.key, 1, due()).await.unwrap());
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(e.sqlite());
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("UPDATE samples_1 SET c1=99 WHERE ptime=?")
        .bind(start() + HOUR_MS)
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    assert!(e.service().recheck(&e.key, 1, due() + 1).await.unwrap());
    assert!(!e.service().recheck(&e.key, 1, due() + 2).await.unwrap());
    assert_eq!(e.reports().await, ["report_source_changed"]);
    assert!(is_revision_conflict(
        &e.manual(editor(1)).await.unwrap_err()
    ));
    let updated = |revision| ManualCompletion {
        expected_definition_revision: 2,
        ..editor(revision)
    };
    assert!(e.manual(updated(1)).await.is_err());
    let target = actions::FinalTarget {
        report_id: e.key.report_id,
        kind: "daily".into(),
        period: DAY.into(),
    };
    let changed = actions::get(&e.pool, target.clone(), 1).await.unwrap();
    assert!(!changed.changes.is_empty());
    assert!(changed.row.changed_at_ms.is_some());
    let pass = e.seal(due() + HOUR_MS).await;
    assert_eq!(pass.exported[0].1, 2);
    assert_eq!(
        e.manual(ManualCompletion {
            confirmation_id: &e.status().await.confirmation_id.unwrap(),
            ..updated(1)
        })
        .await
        .unwrap(),
        CompletionOutcome::Created { revision: 2 }
    );
    let second = e.latest().await;
    assert_ne!(first.table, second.table);
    assert_eq!(second.definition["name"], "変更後");
    assert_eq!(
        second.table["pages"][0]["items"][0]["cells"][1]["value"],
        99.0
    );
    let old = storage::get(&e.pool, &e.key, 1).await.unwrap().unwrap();
    assert_eq!(old.table, first.table);
    assert_eq!(old.definition, first.definition);
    assert!(!old.changes.is_empty());
    let later = due() + 31 * DAY_MS;
    assert!(!e.seal(later).await.old_generations_removed.is_empty());
    assert!(!e.service().recheck(&e.key, 2, later).await.unwrap());
    std::fs::remove_file(e.sqlite()).unwrap();
    assert!(!e.service().recheck(&e.key, 2, later).await.unwrap());
    // 保持期限でアーカイブも無くなったときは作り直せない。
    std::fs::rename(e.data.join(ARCHIVE_DIR), e.data.join("retired")).unwrap();
    assert!(e.manual(updated(2)).await.is_err());
    assert_eq!(e.latest().await.revision, 2);
    let blocked = e.service().status(target.clone(), later).await.unwrap();
    assert!(!blocked.can_complete);
    ReportService::new(e.pool.clone())
        .delete(e.key.report_id)
        .await
        .unwrap();
    let rows = actions::list(&e.pool, actions::FinalFilter::default())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].revision, 2);
    assert_eq!(rows[0].name, "変更後");
    assert_eq!(
        actions::get(&e.pool, target, 1).await.unwrap().table,
        first.table
    );
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirming_a_missing_hour_does_not_accept_another_missing_hour_after_reseal() {
    let e = Env::setup(Some(5)).await;
    e.seal(due()).await;
    let first = e.status().await;
    assert!(first.missing_fields[0].contains("5時"));
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(e.sqlite());
    let mut conn = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::query("DELETE FROM samples_1 WHERE ptime=?")
        .bind(start() + HOUR_MS)
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    e.seal(due() + HOUR_MS).await;
    let second = e.status().await;
    assert!(second.missing_fields[0].contains("1時"));
    assert_ne!(first.confirmation_id, second.confirmation_id);
    assert!(is_revision_conflict(
        &e.manual(ManualCompletion {
            confirmation_id: &first.confirmation_id.unwrap(),
            ..editor(0)
        })
        .await
        .unwrap_err()
    ));
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    assert_eq!(
        e.manual(ManualCompletion {
            confirmation_id: &second.confirmation_id.unwrap(),
            ..editor(0)
        })
        .await
        .unwrap(),
        CompletionOutcome::Created { revision: 1 }
    );
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_status_is_read_only_and_requires_explicit_missing_confirmation() {
    let e = Env::setup(Some(5)).await;
    let target = actions::FinalTarget {
        report_id: e.key.report_id,
        kind: "daily".into(),
        period: DAY.into(),
    };
    let now = due() + 8 * DAY_MS;
    let waiting = e.service().status(target.clone(), now).await.unwrap();
    assert!(!waiting.can_complete);
    e.seal(now).await;
    let status = e.service().status(target.clone(), now).await.unwrap();
    assert!(status.can_complete && status.missing);
    assert_eq!(status.revision, 0);
    assert_eq!(status.definition_revision, 1);
    assert!(actions::list(&e.pool, actions::FinalFilter::default())
        .await
        .unwrap()
        .is_empty());
    e.auto(now).await;
    let filter = actions::FinalFilter {
        report_id: Some(e.key.report_id),
        ..Default::default()
    };
    let rows = actions::list(&e.pool, filter.clone()).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].revision, 0);
    assert!(rows[0].message.is_some());
    let confirmation_id = status.confirmation_id.unwrap();
    let no_ack = |n| ManualCompletion {
        confirmation_id: &confirmation_id,
        accept_missing: false,
        ..editor(n)
    };
    assert!(e.manual(no_ack(0)).await.is_err());
    assert!(is_revision_conflict(
        &e.manual(ManualCompletion {
            kind: "monthly",
            ..editor(0)
        })
        .await
        .unwrap_err()
    ));
    let draft = e
        .service()
        .manual_snapshot(
            e.key.report_id,
            DAY,
            now,
            ManualCompletion {
                confirmation_id: &confirmation_id,
                ..editor(0)
            },
        )
        .await
        .unwrap();
    let row = actions::commit(&e.pool, draft).await.unwrap();
    assert!(row.missing && !row.automatic);
    assert!(e.manual(no_ack(1)).await.is_err());
    let rows = actions::list(&e.pool, filter).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].revision, 1);
    let detail = actions::get(&e.pool, target, 1).await.unwrap();
    assert_eq!(detail.reason.as_deref(), Some(editor(0).reason));
    let body = serde_json::to_string(&detail).unwrap();
    assert!(!body.contains(editor(0).actor));
    assert!(!body.contains(".sqlite3"));
    e.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_archive_artifact_blocks_both_paths_until_restored() {
    let e = Env::setup(None).await;
    e.seal(due()).await;
    std::fs::remove_file(e.sqlite()).unwrap();
    let artifact = std::fs::read_dir(e.data.join(ARCHIVE_DIR).join("2026").join("12"))
        .unwrap()
        .map(|r| r.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "parquet"))
        .unwrap();
    let backup = e.data.join("backup.parquet");
    std::fs::rename(&artifact, &backup).unwrap();
    let at = due() + 8 * DAY_MS;
    for now in [at, at + HOUR_MS] {
        assert_eq!(
            e.auto(now).await,
            CompletionOutcome::Pending(PendingReason::Unreadable)
        );
    }
    assert_eq!(e.reports().await, ["report_overdue"]);
    assert!(e.manual(editor(0)).await.is_err());
    assert!(storage::latest(&e.pool, &e.key).await.unwrap().is_none());
    std::fs::rename(backup, artifact).unwrap();
    assert_eq!(
        e.auto(at + 2 * HOUR_MS).await,
        CompletionOutcome::Created { revision: 1 }
    );
    e.close().await;
}

/// #1628: 08:30 始まりの D 日は、D+1 日の元が無い・締まっていない・読めない間は完成しない。
/// 締めた後に完成した版は、新しい欄ごと画面・Excel の口で読める。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_day_starting_at_half_past_waits_for_the_next_days_source() {
    let now = due() + DAY_MS;
    let half_past = [("2026-01-01", 510)];

    let e = Env::setup(None).await;
    set_day_starts(&e.pool, &half_past).await;
    e.seal(now).await;
    assert_eq!(
        e.auto(now).await,
        CompletionOutcome::Pending(PendingReason::MissingDay),
        "D+1 日の元が無い"
    );
    assert!(!e.status().await.can_complete, "手でも完成できない");
    // 対照: 0 時始まりなら同じ元で完成する。
    set_day_starts(&e.pool, &[]).await;
    assert_eq!(
        e.auto(now).await,
        CompletionOutcome::Created { revision: 1 }
    );
    e.close().await;

    let e = Env::setup_days(None, &[0, 1]).await;
    set_day_starts(&e.pool, &half_past).await;
    e.seal(due()).await;
    assert_eq!(
        e.auto(now).await,
        CompletionOutcome::Pending(PendingReason::Unsealed),
        "D+1 日の元が締まっていない"
    );
    assert!(!e.status().await.can_complete);
    e.seal(now).await;
    assert_eq!(
        e.auto(now).await,
        CompletionOutcome::Created { revision: 1 }
    );
    let saved = e.latest().await;
    assert_eq!(
        (saved.from_ms, saved.to_ms),
        (
            start() + 17 * HOUR_MS / 2,
            start() + DAY_MS + 17 * HOUR_MS / 2
        )
    );
    assert_eq!(saved.table["dayStart"], "08:30");
    assert_eq!(saved.table["sourcesSealed"], true);
    assert_eq!(saved.table["rows"][16]["localTime"], "00:30");
    assert_eq!(saved.table["rows"][16]["localDate"], "2026-12-02");
    let target = || actions::FinalTarget {
        report_id: e.key.report_id,
        kind: "daily".into(),
        period: DAY.into(),
    };
    let detail = actions::get(&e.pool, target(), 1).await.unwrap();
    assert_eq!(detail.table, saved.table);
    let xlsx = xlsx::download(&e.pool, target(), 1).await.unwrap();
    assert!(xlsx.starts_with(b"PK"));
    e.close().await;

    let e = Env::setup_days(None, &[0, 1]).await;
    set_day_starts(&e.pool, &half_past).await;
    e.seal(now).await;
    let mut dirs = vec![e.data.clone()];
    let mut removed = 0;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                dirs.push(path);
            } else if name.starts_with("20261202") && !name.ends_with(".json") {
                std::fs::remove_file(path).unwrap();
                removed += 1;
            }
        }
    }
    assert!(removed > 1, "SQLite と 2 段目の成果物を消す");
    assert_eq!(
        e.auto(now).await,
        CompletionOutcome::Pending(PendingReason::Unreadable),
        "D+1 日の元が読めない"
    );
    e.close().await;
}

/// 壊れた設定を 00:00 とみなして完成させない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_day_start_setting_never_completes() {
    let e = Env::setup(None).await;
    e.seal(due()).await;
    sqlx::query("DELETE FROM report_day_start_version")
        .execute(&e.pool)
        .await
        .unwrap();
    let result = e.service().automatic(e.key.report_id, DAY, due()).await;
    assert!(matches!(result, Err(BantoError::Storage(_))), "{result:?}");
    assert_eq!(storage::latest(&e.pool, &e.key).await.unwrap(), None);
    e.close().await;
}
