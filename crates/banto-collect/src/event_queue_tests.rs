use super::*;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

struct Db {
    dir: tempfile::TempDir,
    pool: SqlitePool,
}

impl Db {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = banto_storage::connect_sqlite(dir.path().join("settings.sqlite3"))
            .await
            .unwrap();
        crate::migrate(&pool).await.unwrap();
        Self { dir, pool }
    }

    /// Another writer holds the write lock until the returned connection goes.
    async fn lock(&self) -> SqliteConnection {
        let options =
            SqliteConnectOptions::new().filename(self.dir.path().join("settings.sqlite3"));
        let mut conn = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut conn)
            .await
            .unwrap();
        conn
    }

    /// (ts, kind, detail) by id.
    async fn rows(&self) -> Vec<(i64, String, Option<String>)> {
        sqlx::query_as("SELECT ts, kind, detail FROM collect_events ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    async fn rename(&self, from: &str, to: &str) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {from} RENAME TO {to}"
        )))
        .execute(&self.pool)
        .await
        .unwrap();
    }
}

async fn release(mut conn: SqliteConnection) {
    sqlx::query("COMMIT").execute(&mut conn).await.unwrap();
    conn.close().await.unwrap();
}

fn event(ts_ms: i64) -> CollectEvent {
    CollectEvent::lifecycle(ts_ms, EventKind::PlcConnected)
}

fn saved(ts_ms: i64) -> (i64, String, Option<String>) {
    (ts_ms, "plc_connected".into(), None)
}

fn dropped(count: u64, from_ms: i64, to_ms: i64) -> (i64, String, Option<String>) {
    (
        to_ms,
        "events_dropped".into(),
        Some(format!(
            "保存できなかった出来事があります（件数 {count}、最初 {from_ms}ms、最後 {to_ms}ms）"
        )),
    )
}

/// The timestamps broadcast so far.
fn seen(live: &mut broadcast::Receiver<CollectEvent>) -> Vec<i64> {
    std::iter::from_fn(|| live.try_recv().ok())
        .map(|event| event.ts_ms)
        .collect()
}

async fn next(live: &mut broadcast::Receiver<CollectEvent>) -> i64 {
    tokio::time::timeout(Duration::from_secs(20), live.recv())
        .await
        .expect("nothing broadcast")
        .unwrap()
        .ts_ms
}

const LONG: Duration = Duration::from_secs(30);

#[tokio::test]
async fn an_event_is_broadcast_once_after_its_row_is_saved() {
    let db = Db::new().await;
    let (tx, mut live) = broadcast::channel(16);
    let queue = EventQueue::new(db.pool.clone(), tx);
    for ts in 1..=3 {
        queue.push(event(ts));
        assert_eq!(next(&mut live).await, ts);
        assert_eq!(db.rows().await.len() as i64, ts, "saved before broadcast");
    }
    assert!(queue.wait_settled(LONG).await);
    assert_eq!(db.rows().await, [saved(1), saved(2), saved(3)]);
    assert!(seen(&mut live).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locked_database_delays_the_rows_but_neither_the_emitter_nor_the_live_feed() {
    let db = Db::new().await;
    let (tx, mut live) = broadcast::channel(16);
    let queue = EventQueue::new(db.pool.clone(), tx);
    let lock = db.lock().await;

    let started = Instant::now();
    queue.push(event(1));
    // Behind the insert that is stuck: must not wait for it either.
    tokio::time::sleep(Duration::from_millis(100)).await;
    queue.push(event(2));
    assert_eq!([next(&mut live).await, next(&mut live).await], [1, 2]);
    assert!(started.elapsed() >= PUBLISH_AFTER);
    assert!(!queue.wait_settled(Duration::from_millis(50)).await);
    assert!(db.rows().await.is_empty());

    release(lock).await;
    assert!(queue.wait_settled(LONG).await);
    assert_eq!(db.rows().await, [saved(1), saved(2)]);
    assert!(seen(&mut live).is_empty(), "broadcast twice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_overflow_loses_the_oldest_and_records_how_many() {
    let db = Db::new().await;
    let (tx, mut live) = broadcast::channel(16);
    let queue = EventQueue::with_limit(db.pool.clone(), tx, 4);
    let lock = db.lock().await;
    queue.push(event(1));
    // Once broadcast, the worker is known to be stuck inserting it.
    assert_eq!(next(&mut live).await, 1);
    for ts in 2..=9 {
        queue.push(event(ts));
    }
    release(lock).await;
    assert!(queue.wait_settled(LONG).await);

    // 1 was being inserted, 7..=9 fill the queue.
    assert_eq!(
        db.rows().await,
        [saved(1), dropped(5, 2, 6), saved(7), saved(8), saved(9)]
    );
    assert_eq!(seen(&mut live), (2..=9).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lasting_failure_loses_events_and_leaves_one_record_once_saving_works() {
    let db = Db::new().await;
    let (tx, mut live) = broadcast::channel(16);
    let queue = EventQueue::new(db.pool.clone(), tx);
    db.rename("collect_events", "away").await;
    for ts in 1..=2 {
        queue.push(event(ts));
        assert!(queue.wait_settled(LONG).await);
        assert_eq!(seen(&mut live), [ts], "the live feed goes on");
    }
    db.rename("away", "collect_events").await;
    queue.push(event(3));
    assert!(queue.wait_settled(LONG).await);
    queue.push(event(4));
    assert!(queue.wait_settled(LONG).await);
    assert_eq!(db.rows().await, [dropped(2, 1, 2), saved(3), saved(4)]);
    assert_eq!(seen(&mut live), [3, 4]);
}

/// The first failed attempt broadcasts, a later one saves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_database_is_retried_without_a_second_broadcast() {
    let db = Db::new().await;
    // Every attempt fails at once instead of waiting for the lock.
    let options = SqliteConnectOptions::new()
        .filename(db.dir.path().join("settings.sqlite3"))
        .busy_timeout(Duration::ZERO);
    let pool = SqlitePool::connect_with(options).await.unwrap();
    let (tx, mut live) = broadcast::channel(16);
    let queue = EventQueue::new(pool, tx);
    let lock = db.lock().await;
    queue.push(event(1));
    assert_eq!(next(&mut live).await, 1);
    // More attempts than another kind of error gets.
    assert!(!queue.wait_settled(RETRY_DELAY * (ATTEMPTS + 2)).await);
    release(lock).await;
    assert!(queue.wait_settled(LONG).await);
    assert_eq!(db.rows().await, [saved(1)]);
    assert!(seen(&mut live).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_queue_saves_the_rest_and_ends_the_worker() {
    let db = Db::new().await;
    let (tx, mut live) = broadcast::channel(1024);
    let queue = EventQueue::new(db.pool.clone(), tx);
    let lock = db.lock().await;
    for ts in 0..300 {
        queue.push(event(ts));
    }
    drop(queue);
    release(lock).await;
    // The channel closes with the worker, the only sender left.
    let mut got = Vec::new();
    while let Ok(event) = tokio::time::timeout(LONG, live.recv()).await.unwrap() {
        got.push(event.ts_ms);
    }
    assert_eq!(got, (0..300).collect::<Vec<_>>());
    assert_eq!(db.rows().await, (0..300).map(saved).collect::<Vec<_>>());
}

#[test]
fn a_worker_cancelled_with_its_runtime_is_replaced_by_the_next_event() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let second = runtime();
    let db = second.block_on(Db::new());
    let (tx, _live) = broadcast::channel(16);
    // Outside any runtime.
    let queue = EventQueue::new(db.pool.clone(), tx);
    queue.push(event(1));
    let first = runtime();
    first.block_on(async { queue.push(event(2)) });
    drop(first);
    second.block_on(async {
        queue.push(event(3));
        assert!(queue.wait_settled(LONG).await);
        assert_eq!(db.rows().await, [saved(1), saved(2), saved(3)]);
    });
}
