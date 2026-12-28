//! [`super`]（保存待ちの列と保存の処理）の試験。書き出しは、別の接続から日別ファイルに
//! `BEGIN IMMEDIATE` を持つと止まり、挿入のトリガを置くと失敗する。

use super::*;
use banto_tstore::{
    list_data_files, GroupConfig, ManualClock, StoreConfig, TagColumn, TsReader, WriterOptions,
};
use sqlx::{Connection, SqliteConnection};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::broadcast;

const OFFSET_MS: i64 = 9 * 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// 2026-07-12T00:00:00Z（日本時間 07-12 09:00）。
const T0_MS: i64 = 20_646 * DAY_MS;

fn day(offset: i64) -> LocalDate {
    LocalDate::from_epoch_ms(T0_MS + offset * DAY_MS, OFFSET_MS)
}

fn config() -> StoreConfig {
    StoreConfig {
        groups: vec![GroupConfig {
            key: "g".to_string(),
            name: "G".to_string(),
            period_ms: 100,
            tags: vec![TagColumn {
                key: "t".to_string(),
                name: "T".to_string(),
                data_type: "f64".to_string(),
                unit: None,
                decimals: 0,
            }],
        }],
    }
}

fn row(ptime_ms: i64, value: f64) -> SaveRow {
    SaveRow {
        conn_key: "conn:1".to_string(),
        group_key: "g".to_string(),
        ptime_ms,
        values: vec![Some(value)],
    }
}

struct Rig {
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    board: Arc<SaveBoard>,
    events: EventSink,
    live: broadcast::Receiver<CollectEvent>,
}

impl Rig {
    async fn new(max_cells: usize) -> Self {
        let pool = banto_storage::connect_sqlite_memory().await.expect("pool");
        crate::migrate(&pool).await.expect("collect_events");
        let events = EventSink::new(pool);
        let live = events.subscribe();
        Self {
            dir: tempfile::tempdir().expect("tempdir"),
            clock: Arc::new(ManualClock::new(T0_MS, OFFSET_MS)),
            board: SaveBoard::new(max_cells),
            events,
            live,
        }
    }

    /// 1 行ごとに書き出す書き手を開く。
    async fn writer(&self, clock: Arc<dyn Clock>) -> Arc<TsWriter> {
        let options = WriterOptions {
            max_buffered_rows: 1,
            flush_interval_ms: i64::MAX,
        };
        let writer = TsWriter::open_with_options(self.dir.path(), config(), clock, options)
            .await
            .expect("open")
            .with_held_dates(self.board.held_dates());
        Arc::new(writer)
    }

    async fn worker(&self) -> (SaveWorker, Arc<SaveInput>) {
        let writer = self.writer(self.clock.clone()).await;
        self.worker_on(writer)
    }

    fn worker_on(&self, writer: Arc<TsWriter>) -> (SaveWorker, Arc<SaveInput>) {
        SaveWorker::start(writer, &self.board, self.clock.clone(), self.events.clone())
    }

    async fn events(&mut self) -> Vec<(EventKind, String)> {
        assert!(self.events.wait_saved(Duration::from_secs(30)).await);
        let mut out = Vec::new();
        while let Ok(event) = self.live.try_recv() {
            // 遅い試験機では、遅れを試さない場面でも保存の遅れが出うる。
            if !is_late(event.kind) {
                out.push((event.kind, event.detail.unwrap_or_default()));
            }
        }
        out
    }

    /// 次の保存の遅れの出来事。
    async fn next_late(&mut self) -> (EventKind, String) {
        let next = async {
            loop {
                let event = self.live.recv().await.expect("live");
                if is_late(event.kind) {
                    return (event.kind, event.detail.unwrap_or_default());
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), next)
            .await
            .expect("保存の遅れの出来事が出ない")
    }

    async fn wait_status(&self, what: &str, done: impl Fn(&SaveStatus) -> bool) -> SaveStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.board.status();
            if done(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "{what}: {status:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// (ファイルの日付, ptime, 値)。日付・時刻の順。
    async fn stored(&self) -> Vec<(LocalDate, i64, f64)> {
        stored(self.dir.path()).await
    }
}

fn is_late(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::SaveLateEntered | EventKind::SaveLateCleared
    )
}

async fn stored(dir: &Path) -> Vec<(LocalDate, i64, f64)> {
    let mut rows = Vec::new();
    for file in list_data_files(dir).unwrap() {
        let reader = TsReader::open(&file.path).await.unwrap();
        for sample in reader.read_range("g", i64::MIN, i64::MAX).await.unwrap() {
            rows.push((file.date, sample.ptime_ms, sample.values[0].expect("value")));
        }
        reader.close().await;
    }
    rows
}

/// 日別ファイルへの別の接続。
async fn other_connection(dir: &Path) -> SqliteConnection {
    let path = list_data_files(dir).unwrap()[0].path.clone();
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(path);
    SqliteConnection::connect_with(&options).await.unwrap()
}

async fn sql(conn: &mut SqliteConnection, statement: &'static str) {
    sqlx::query(statement).execute(conn).await.expect(statement);
}

const BREAK: &str = "CREATE TRIGGER fail_insert BEFORE INSERT ON samples_1 \
                     BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END";
const REPAIR: &str = "DROP TRIGGER fail_insert";

/// 書き出しが止まっている間: 状態は待たずに読めて待ち時間が伸び、上限を超えた分は古い行から
/// 捨てて数が合う。解ければ残りが全部入る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_write_grows_the_wait_and_the_cap_drops_the_oldest_rows() {
    // 1 行 = 2 セルなので、列には 10 行まで。
    let mut rig = Rig::new(20).await;
    let (worker, queue) = rig.worker().await;
    let mut other = other_connection(rig.dir.path()).await;
    sql(&mut other, "BEGIN IMMEDIATE").await;

    queue.push(row(T0_MS, 0.0));
    // 1 行目は書き手へ移り、その書き出しで止まる。
    rig.wait_status("移る", |s| s.queued_rows == 0 && s.unsaved_rows == 1)
        .await;
    for i in 1..=15 {
        queue.push(row(T0_MS + i * 100, i as f64));
    }
    let first = rig.board.status();
    assert_eq!(first.queued_rows, 10);
    assert_eq!(first.unsaved_rows, 11);
    assert_eq!(first.dropped_rows, 5);
    let waited = first.oldest_wait().expect("未確定の行がある");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let later = rig.board.status();
    assert_eq!(later.oldest_queued_at, first.oldest_queued_at);
    assert!(later.oldest_wait().unwrap() >= waited + Duration::from_millis(100));

    sql(&mut other, "COMMIT").await;
    other.close().await.unwrap();
    let done = rig.wait_status("保存", |s| s.unsaved_rows == 0).await;
    assert_eq!(done.oldest_queued_at, None);
    assert_eq!(done.dropped_rows, 5);
    worker.close().await.expect("close");

    let values: Vec<f64> = rig.stored().await.iter().map(|(_, _, v)| *v).collect();
    let expected: Vec<f64> = std::iter::once(0.0)
        .chain((6..=15).map(f64::from))
        .collect();
    assert_eq!(values, expected);
    let events = rig.events().await;
    assert_eq!(
        events.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
        vec![EventKind::SaveDroppedEntered, EventKind::SaveDroppedCleared]
    );
    assert!(events[1].1.contains("捨てた行 5"), "{}", events[1].1);
    assert_eq!(rig.board.status().dropped_rows, 5, "書き手が替わっても残る");
}

/// 失敗し続けた後に回復すると全部入り、始まりと終わりは 1 件ずつ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_that_keep_failing_are_all_written_after_recovery() {
    let mut rig = Rig::new(MAX_QUEUED_CELLS).await;
    let (worker, queue) = rig.worker().await;
    let mut other = other_connection(rig.dir.path()).await;
    sql(&mut other, BREAK).await;
    for i in 0..3 {
        queue.push(row(T0_MS + i * 100, i as f64));
    }
    worker.wait_empty().await;
    let status = rig.board.status();
    assert_eq!((status.queued_rows, status.unsaved_rows), (0, 3));
    assert!(status.oldest_queued_at.is_some());

    sql(&mut other, REPAIR).await;
    other.close().await.unwrap();
    queue.push(row(T0_MS + 300, 3.0));
    rig.wait_status("回復", |s| s.unsaved_rows == 0).await;
    worker.close().await.expect("close");
    assert_eq!(rig.board.rows(), SaveStatus::default());
    let values: Vec<f64> = rig.stored().await.iter().map(|(_, _, v)| *v).collect();
    assert_eq!(values, vec![0.0, 1.0, 2.0, 3.0]);
    let events = rig.events().await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].0, EventKind::AppendFailureEntered);
    assert_eq!(events[1].0, EventKind::AppendFailureCleared);
    assert!(events[1].1.contains("3回の失敗から復旧"));
}

/// 最後の書き出しに失敗したら、書けなかった行の数と理由が残る。書き手をほかに握る者がいて
/// 閉じられないときも同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_final_write_counts_every_lost_row() {
    for shared in [false, true] {
        let mut rig = Rig::new(MAX_QUEUED_CELLS).await;
        let writer = rig.writer(rig.clock.clone()).await;
        let held = shared.then(|| writer.clone());
        let (worker, queue) = rig.worker_on(writer);
        let mut other = other_connection(rig.dir.path()).await;
        sql(&mut other, BREAK).await;
        other.close().await.unwrap();
        for i in 0..3 {
            queue.push(row(T0_MS + i * 100, i as f64));
        }
        worker.close().await.expect_err("最後の書き出しの失敗");
        let status = rig.board.status();
        assert_eq!(status.dropped_rows, 3, "shared={shared}");
        assert_eq!(status.unsaved_rows, 0);
        let events = rig.events().await;
        let (kind, detail) = events.last().expect("events");
        assert_eq!(*kind, EventKind::SaveDroppedCleared);
        assert!(detail.contains("捨てた行 3"), "{detail}");
        assert!(detail.contains("simulated write failure"), "{detail}");
        drop(held);
    }
}

/// 行の日付は列に入れた時点で決まる。日をまたいで溜まっても、時計が戻っても、それぞれの
/// 日付のファイルに入る。溜まっている間は、その日付のファイルを別の書き手からも消せない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_rows_keep_their_date_and_hold_it_against_pruning() {
    let rig = Rig::new(MAX_QUEUED_CELLS).await;
    let (old, queue) = rig.worker().await;
    let mut other = other_connection(rig.dir.path()).await;
    sql(&mut other, "BEGIN IMMEDIATE").await;
    // 0 日目 → 1 日目 → 2 日目 → 時計が戻って 0 日目。
    for (i, offset) in [0, 1, 2, 0].into_iter().enumerate() {
        rig.clock
            .set_now_ms(T0_MS + offset * DAY_MS + i as i64 * 100);
        queue.push(row(rig.clock.now_ms(), i as f64));
    }

    // 設定の反映で替わった後の書き手。前の書き手は止まったまま。
    rig.clock.set_now_ms(T0_MS + 3 * DAY_MS);
    let mut changed = config();
    changed.groups[0].name = "G2".to_string();
    let next = TsWriter::open(rig.dir.path(), changed, rig.clock.clone())
        .await
        .unwrap()
        .with_held_dates(rig.board.held_dates());
    let mut pinned = next.pinned_dates().await;
    pinned.sort();
    assert_eq!(pinned, vec![day(0), day(1), day(2), day(3)]);
    let plan = next.plan_prune(0, day(3)).await.unwrap();
    assert!(plan.deleted.is_empty(), "予行も同じ");
    let report = next.prune_files(0, day(3)).await.unwrap();
    assert!(report.deleted.is_empty());

    sql(&mut other, "COMMIT").await;
    other.close().await.unwrap();
    old.close().await.expect("close");
    assert_eq!(
        rig.stored().await,
        vec![
            (day(0), T0_MS, 0.0),
            (day(0), T0_MS + 300, 3.0),
            (day(1), T0_MS + DAY_MS + 100, 1.0),
            (day(2), T0_MS + 2 * DAY_MS + 200, 2.0),
        ]
    );
    // 保存し終えたら離す。
    assert_eq!(next.pinned_dates().await, vec![day(3)]);
    let report = next.prune_files(0, day(3)).await.unwrap();
    assert_eq!(report.deleted.len(), 3);
    next.close().await.unwrap();
}

/// 読むと、仕掛けた回数だけ panic する時計。
struct PanicClock {
    inner: Arc<ManualClock>,
    panics: AtomicUsize,
}

impl Clock for PanicClock {
    fn now_ms(&self) -> i64 {
        let armed = self
            .panics
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        assert!(armed.is_err(), "simulated panic");
        self.inner.now_ms()
    }

    fn utc_offset_ms(&self) -> i64 {
        self.inner.utc_offset_ms()
    }
}

/// 保存の処理の途中で panic しても、次の行から続く。行を失うのは、書き手へ移る前に続けて
/// 2 回落ちたときだけで、そのときは数える。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_while_saving_does_not_stop_the_saver() {
    // (日付を切り替える行か, panic の回数, 失う行)
    for (rotating, panics, lost) in [(false, 1, 0), (true, 1, 0), (true, 2, 1)] {
        let rig = Rig::new(MAX_QUEUED_CELLS).await;
        let clock = Arc::new(PanicClock {
            inner: rig.clock.clone(),
            panics: AtomicUsize::new(0),
        });
        let (worker, queue) = rig.worker_on(rig.writer(clock.clone()).await);
        queue.push(row(T0_MS, 0.0));
        rig.wait_status("1 行目", |s| s.unsaved_rows == 0).await;

        if rotating {
            rig.clock.advance_ms(DAY_MS);
        }
        let at = rig.clock.now_ms() + 100;
        clock.panics.store(panics, Ordering::SeqCst);
        queue.push(row(at, 1.0));
        worker.wait_empty().await;
        queue.push(row(at + 100, 2.0));
        worker.close().await.expect("close");

        let values: Vec<f64> = rig.stored().await.iter().map(|(_, _, v)| *v).collect();
        let expected = if lost == 0 {
            vec![0.0, 1.0, 2.0]
        } else {
            vec![0.0, 2.0]
        };
        assert_eq!(values, expected, "rotating={rotating} panics={panics}");
        assert_eq!(rig.board.status().dropped_rows, lost);
    }
}

/// 止めずに手放しても、入れる側が残っている間の行まで書いて書き手を閉じ、処理は残らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_worker_saves_what_is_queued_and_ends() {
    let rig = Rig::new(MAX_QUEUED_CELLS).await;
    let writer = rig.writer(rig.clock.clone()).await;
    let weak = Arc::downgrade(&writer);
    let (worker, queue) = rig.worker_on(writer);
    for i in 0..50 {
        queue.push(row(T0_MS + i * 100, i as f64));
    }
    drop(worker);
    rig.wait_status("溜まった行", |s| s.unsaved_rows == 0).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    queue.push(row(T0_MS + 5000, 50.0));
    drop(queue);
    let deadline = Instant::now() + Duration::from_secs(20);
    while weak.strong_count() > 0 || !lock(&rig.board.state).live.is_empty() {
        assert!(Instant::now() < deadline, "保存の処理が残っている");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(rig.stored().await.len(), 51);
    assert_eq!(rig.board.rows(), SaveStatus::default());
}

/// 空と 1 行を行き来しても、行が残り続けない（通知の取りこぼし）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_pushed_right_after_the_queue_emptied_is_never_left_behind() {
    let rig = Rig::new(MAX_QUEUED_CELLS).await;
    let (worker, queue) = rig.worker().await;
    for i in 0..300 {
        queue.push(row(T0_MS + i * 100, i as f64));
        tokio::time::timeout(Duration::from_secs(10), worker.wait_empty())
            .await
            .expect("行が残った");
    }
    worker.close().await.expect("close");
    assert_eq!(rig.stored().await.len(), 300);
}

/// 保存の処理が終わる時点で列に残っていた行は、捨てた行に数える。1 スレッドのランタイムで
/// 待たずに進めるので、保存の処理は行を取り出さない。
#[tokio::test]
async fn rows_left_in_the_queue_at_retire_are_counted_as_dropped() {
    let rig = Rig::new(MAX_QUEUED_CELLS).await;
    let (worker, queue) = rig.worker().await;
    for i in 0..3 {
        queue.push(row(T0_MS + i * 100, i as f64));
    }
    rig.board.retire(&worker.queue);
    let status = rig.board.status();
    assert_eq!(status.dropped_rows, 3);
    assert_eq!(status.unsaved_rows, 0);
}

// --- 保存の遅れ ---------------------------------------------------------

/// 書き出しの間隔が来るまで溜める書き手（時計は進めないので、閉じるまで書き出さない）。
async fn buffering_writer(rig: &Rig) -> Arc<TsWriter> {
    let options = WriterOptions {
        max_buffered_rows: 1_000,
        flush_interval_ms: i64::MAX,
    };
    let writer = TsWriter::open_with_options(rig.dir.path(), config(), rig.clock.clone(), options)
        .await
        .expect("open")
        .with_held_dates(rig.board.held_dates());
    Arc::new(writer)
}

/// 次の書き出しを待ってバッファにあるだけの行（遅い周期のグループ）は、何秒残っても遅れに
/// しない。最後の書き出しが止まれば、終わる前に始まりが出る。測るのは書き出しを始めた時から。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_buffered_row_is_not_late_but_a_stuck_final_write_is() {
    let mut rig = Rig::new(MAX_QUEUED_CELLS).await;
    let (worker, queue) = rig.worker_on(buffering_writer(&rig).await);
    queue.push(row(T0_MS, 1.0));
    rig.wait_status("移る", |s| {
        s.queued_rows == 0 && s.current_wait().is_none()
    })
    .await;
    let before = rig.board.status();
    tokio::time::sleep(LATE_LIMIT + 3 * LATE_CHECK).await;
    let status = rig.board.status();
    assert!(status.oldest_wait().unwrap() > LATE_LIMIT);
    assert_eq!(status.current_wait(), None);
    assert_eq!(status.late_count, before.late_count);
    assert_eq!(status.max_save, before.max_save);

    let mut other = other_connection(rig.dir.path()).await;
    sql(&mut other, "BEGIN IMMEDIATE").await;
    let closing = Instant::now();
    let close = tokio::spawn(worker.close());
    let (kind, detail) = rig.next_late().await;
    assert_eq!(kind, EventKind::SaveLateEntered);
    assert!(!close.is_finished(), "終わる前に始まりが出る");
    assert!(detail.contains("保存待ち 1 行"), "{detail}");
    let status = rig.board.status();
    let wait = status.current_wait().expect("待っている");
    assert!(wait > LATE_LIMIT && wait <= closing.elapsed(), "{status:?}");
    assert!(status.max_save > LATE_LIMIT);
    sql(&mut other, "COMMIT").await;
    close.await.unwrap().expect("close");

    let (kind, detail) = rig.next_late().await;
    assert_eq!(kind, EventKind::SaveLateCleared);
    assert!(detail.contains("が続いたまま収集を止めました"), "{detail}");
    assert!(
        detail.ends_with("ms、保存待ちの最大 1 行、捨てた行 0）"),
        "{detail}"
    );
    let status = rig.board.status();
    assert_eq!(status.late_count, before.late_count + 1);
    assert_eq!(status.last_save, Some(status.max_save));
    assert_eq!(status.current_wait(), None);
}

/// 書き手が替わっても 1 組のまま続き、最後の書き手が終わるまで終わりは出ない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_episode_spans_the_writers() {
    let mut rig = Rig::new(MAX_QUEUED_CELLS).await;
    let (old, old_input) = rig.worker_on(rig.writer(rig.clock.clone()).await);
    let mut other = other_connection(rig.dir.path()).await;
    sql(&mut other, "BEGIN IMMEDIATE").await;
    old_input.push(row(T0_MS, 1.0));
    let next_dir = tempfile::tempdir().unwrap();
    let writer = TsWriter::open(next_dir.path(), config(), rig.clock.clone())
        .await
        .unwrap()
        .with_held_dates(rig.board.held_dates());
    let (new, _new_input) = rig.worker_on(Arc::new(writer));
    let closing = tokio::spawn(old.close());
    assert_eq!(rig.next_late().await.0, EventKind::SaveLateEntered);
    sql(&mut other, "COMMIT").await;
    closing.await.unwrap().expect("old");
    assert!(lock(&rig.board.late).episode.is_some(), "まだ続いている");
    new.close().await.expect("new");
    assert_eq!(rig.next_late().await.0, EventKind::SaveLateCleared);
    assert_eq!(rig.board.status().late_count, 1);
}

fn waiting(since: Option<Instant>, unsaved_rows: usize, dropped_rows: u64) -> SaveStatus {
    SaveStatus {
        waiting_since: since,
        unsaved_rows,
        dropped_rows,
        ..SaveStatus::default()
    }
}

/// 終わる前に始まりが出て、1 分超えなければ終わる。その間の超過は同じ 1 組に入る。
#[test]
fn save_lateness_is_one_pair_until_a_quiet_minute() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let took = Duration::from_millis;
    let mut late = SaveLateness::default();
    let idle = waiting(None, 0, 4);

    assert_eq!(
        late.saved(took(1_500), at(0), &idle),
        None,
        "境界は含まない"
    );
    assert_eq!(late.check(at(100), &idle), None);
    assert_eq!(late.check(at(2_500), &waiting(Some(at(1_000)), 3, 4)), None);
    assert_eq!(
        late.check(at(2_750), &waiting(Some(at(1_000)), 3, 4)),
        Some(LateReport::Entered {
            wait: took(1_750),
            unsaved_rows: 3
        })
    );
    assert_eq!(late.check(at(4_000), &waiting(Some(at(1_000)), 9, 6)), None);
    assert_eq!(
        late.saved(took(3_200), at(4_200), &waiting(None, 2, 6)),
        None
    );
    assert_eq!((late.last, late.max), (Some(took(3_200)), took(3_200)));
    // 1 分たつ前にまた超える。
    assert_eq!(late.saved(took(1_501), at(60_000), &idle), None);
    assert_eq!(late.saved(took(5), at(60_100), &idle), None);
    assert_eq!(late.check(at(119_999), &waiting(None, 0, 6)), None);
    assert_eq!(
        late.check(at(120_000), &waiting(None, 0, 6)),
        Some(LateReport::Cleared {
            max: took(3_200),
            max_unsaved_rows: 9,
            dropped: 2,
            stopping: false
        })
    );
    assert_eq!(late.check(at(500_000), &idle), None);
    assert_eq!(late.close(&idle, true), None);
    assert_eq!((late.last, late.count), (Some(took(5)), 1));
    // 見回りの間に終わった遅れも数える。
    assert!(late.saved(took(1_600), at(600_000), &idle).is_some());
    assert_eq!(late.count, 2);
}

/// 詳細文は集計と回収が全文一致で読む。
#[test]
fn the_text_of_the_save_late_events_is_fixed() {
    let entered = LateReport::Entered {
        wait: Duration::from_micros(1_600_900),
        unsaved_rows: 3,
    }
    .event(7);
    assert_eq!((entered.ts_ms, entered.connection_key), (7, None));
    assert_eq!(
        entered.detail.as_deref(),
        Some("値の保存が遅れ始めました（待ち 1600ms、境界 1500ms、保存待ち 3 行）")
    );
    let cleared = |stopping| {
        LateReport::Cleared {
            max: Duration::from_millis(3_100),
            max_unsaved_rows: 4,
            dropped: 5,
            stopping,
        }
        .event(8)
        .detail
        .unwrap()
    };
    assert_eq!(
        cleared(false),
        "値の保存の遅れが収まりました（最大 3100ms、保存待ちの最大 4 行、捨てた行 5）"
    );
    assert_eq!(
        cleared(true),
        "値の保存の遅れが続いたまま収集を止めました（最大 3100ms、保存待ちの最大 4 行、捨てた行 5）"
    );
}

// --- H4: append-failure tracker (pure logic) ---------------------------

#[test]
fn append_health_success_while_healthy_is_never_a_transition() {
    let mut health = AppendHealth::default();
    assert_eq!(health.record(true), None);
    assert_eq!(health.record(true), None);
}

#[test]
fn append_health_reports_entered_once_then_stays_silent_while_still_failing() {
    let mut health = AppendHealth::default();
    assert_eq!(
        health.record(false),
        Some(AppendTransition::Entered { streak: 1 })
    );
    assert_eq!(
        health.record(false),
        None,
        "still failing - no repeat event"
    );
    assert_eq!(health.record(false), None);
    assert_eq!(
        health.streak, 3,
        "the streak keeps counting even while silent"
    );
}

#[test]
fn append_health_reports_recovered_with_the_streak_length_that_just_ended() {
    let mut health = AppendHealth::default();
    health.record(false);
    health.record(false);
    health.record(false);
    assert_eq!(
        health.record(true),
        Some(AppendTransition::Recovered { streak: 3 })
    );
    assert_eq!(health.streak, 0, "the streak resets once recovered");
    assert_eq!(
        health.record(true),
        None,
        "back to healthy - no repeat event"
    );
}

#[test]
fn append_health_detects_a_second_independent_failure_streak() {
    let mut health = AppendHealth::default();
    health.record(false);
    assert_eq!(
        health.record(true),
        Some(AppendTransition::Recovered { streak: 1 })
    );
    assert_eq!(
        health.record(false),
        Some(AppendTransition::Entered { streak: 1 }),
        "a fresh streak must be detected again, not suppressed by the earlier one"
    );
}
