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

use super::*;
use crate::reports::compute::FixedZone;
use crate::reports::tests::{fixture, report_payload};
use crate::reports::ReportPayload;
use crate::test_support::TempDir;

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
    }
}

struct Env {
    pool: SqlitePool,
    events: EventStore,
    query: TsQuery,
    data: PathBuf,
    payload: ReportPayload,
    key: FinalKey,
    _dir: TempDir,
}

impl Env {
    async fn setup(missing_hour: Option<i64>) -> Self {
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
        let dir = TempDir::new();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let place = DataPlace::Path(data.clone());
        let group_key = format!("grp:{group}");
        let groups = vec![GroupConfig {
            key: group_key.clone(),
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
        let writer = TsWriter::open(
            &data,
            StoreConfig { groups },
            Arc::new(ManualClock::new(start(), JST)),
        )
        .await
        .unwrap();
        // 各時間に 1 点だけ（50%）の一部欠け。指定した 1 時間だけは点そのものが無い。
        for h in 0..24 {
            if Some(h) != missing_hour {
                writer
                    .append(&group_key, start() + h * HOUR_MS, &[Some(h as f64)])
                    .await
                    .unwrap();
            }
        }
        writer.close().await.unwrap();
        let events = EventStore::open(
            &DataPlace::Path(dir.path().into()),
            Arc::new(ManualClock::new(due(), JST)),
            "test",
        )
        .await
        .unwrap();
        Self {
            pool: f.pool,
            events,
            query: TsQuery::with_place(place.clone()).with_archive(archive_root(&place)),
            data,
            payload,
            key: FinalKey {
                report_id: report.id,
                kind: report.kind,
                period: DAY.into(),
            },
            _dir: dir,
        }
    }

    fn service(&self) -> FinalService<'_> {
        FinalService {
            pool: &self.pool,
            query: &self.query,
            events: &self.events,
            zone: &ZONE,
        }
    }
    async fn auto(&self, now: i64) -> CompletionOutcome {
        self.service()
            .automatic(self.key.report_id, DAY, now)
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
        e.manual(editor(0)).await.unwrap(),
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
    assert!(e.manual(editor(1)).await.is_err());
    let pass = e.seal(due() + HOUR_MS).await;
    assert_eq!(pass.exported[0].1, 2);
    assert_eq!(
        e.manual(editor(1)).await.unwrap(),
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
    assert!(e.manual(editor(2)).await.is_err());
    assert_eq!(e.latest().await.revision, 2);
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
