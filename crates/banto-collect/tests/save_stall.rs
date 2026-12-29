//! 値や出来事の保存が止まっても、採取が続くこと
//! （docs/crates/banto-collect-save-queue-design.md §6）。
//!
//! 保存は、別の接続が日別ファイルに `BEGIN IMMEDIATE` を持つことで止める（SQLite の
//! 書き込みの待ち）。出来事の保存は、設定 DB に同じことをして止める。採取は、読むたびに 1 ずつ増える値を返す模擬の接続で行う。保存した行が
//! 「刻みがすべて連続し、値も返した順にすべてそろう」ことを確かめるので、1 刻みの欠測も
//! 分かる。周期は 1 秒にして、試験機の一時的な遅れで刻みが欠けないようにしている。
//!
//! この試験は、読取りと保存を分ける前からある公開の口だけを使う（分ける前のコードでは
//! 落ちることを確かめてある）。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use banto_collect::{
    build_config, build_config_lenient_with_thresholds, ClientFactory, CollectClient, Collector,
    CollectorConfig, CollectorOptions, EventSink, ReadBatch, RegistrySnapshot, Thresholds,
};
use banto_driver_api::{FatalError, TagSpec, Value};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService,
};
use banto_tstore::{
    list_data_files, Clock, GroupConfig, LocalDate, ManualClock, StoreConfig, SystemClock,
    TagColumn, TsReader, TsWriter, TstoreError, WriterOptions,
};
use sqlx::{Connection, SqliteConnection, SqlitePool};

const PERIOD_MS: i64 = 1_000;
const STALL: Duration = Duration::from_secs(3);

/// 重いランタイムを同時に 1 つにする（`integration.rs` の `TEST_SERIAL` と同じ理由）。
static TEST_SERIAL: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

/// 読むたびに 0, 1, 2, … を返す接続。数えた回数は試験と共有する。
struct CountingClient(Arc<AtomicU32>);

impl CollectClient for CountingClient {
    fn connect(&mut self) -> Pin<Box<dyn Future<Output = Result<(), FatalError>> + Send + '_>> {
        Box::pin(async { Ok(()) })
    }

    fn read_batch<'a>(
        &'a mut self,
        specs: &'a [TagSpec],
    ) -> Pin<Box<dyn Future<Output = ReadBatch> + Send + 'a>> {
        let value = f64::from(self.0.fetch_add(1, Ordering::SeqCst));
        Box::pin(async move { Ok(specs.iter().map(|_| Ok(Value::F64(value))).collect()) })
    }

    fn disconnect(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

struct Env {
    dir: tempfile::TempDir,
    pool: SqlitePool,
    /// 最初の接続が返した回数。
    reads: Arc<AtomicU32>,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = banto_storage::connect_sqlite(dir.path().join("registry.sqlite3"))
            .await
            .expect("registry");
        banto_tags::migrate(&pool).await.expect("tags migrate");
        banto_collect::migrate(&pool)
            .await
            .expect("collect migrate");
        let env = Self {
            dir,
            pool,
            reads: Arc::default(),
        };
        env.add_connection("PLC1", 1).await;
        env
    }

    async fn add_connection(&self, name: &str, port: i64) {
        let conn = PlcConnectionService::new(self.pool.clone())
            .create(PlcConnectionInput {
                name: name.to_string(),
                protocol: "modbus-tcp".to_string(),
                host: "127.0.0.1".to_string(),
                port,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("connection");
        let group = CollectionGroupService::new(self.pool.clone())
            .create(CollectionGroupInput {
                name: format!("{name}-G"),
                plc_connection_id: conn.id,
                period_ms: PERIOD_MS,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("group");
        TagService::new(self.pool.clone())
            .create(TagInput {
                comment: None,
                name: format!("{name}-t"),
                collection_group_id: group.id,
                address: "40001".to_string(),
                data_type: "i16".to_string(),
                string_length: None,
                string_encoding: "utf8".to_string(),
                raw_lo: None,
                raw_hi: None,
                eng_lo: None,
                eng_hi: None,
                unit: None,
                decimals: 0,
                enabled: true,
                writable: false,
                write_kind: None,
                tag_kind: "plc".to_string(),
                expression: None,
                retain: false,
                expected_revision: None,
            })
            .await
            .expect("tag");
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    async fn config(&self) -> CollectorConfig {
        build_config(&self.pool, &banto_drivers::builtin().registry)
            .await
            .expect("config")
    }

    /// `conn:1` だけが数えた回数を共有する。
    fn factory(&self) -> ClientFactory {
        let reads = self.reads.clone();
        Arc::new(move |key: &str| {
            let counter = if key == "conn:1" {
                reads.clone()
            } else {
                Arc::default()
            };
            Box::new(CountingClient(counter)) as Box<dyn CollectClient>
        })
    }

    async fn start(&self) -> Collector {
        self.start_with(self.config().await).await
    }

    async fn start_with(&self, config: CollectorConfig) -> Collector {
        Collector::start_with_client_factory(
            config,
            &self.data_dir(),
            Arc::new(SystemClock),
            EventSink::new(self.pool.clone()),
            CollectorOptions {
                // 1 行ごとに書き出す。既定（1 秒おき）だと、停止がどの刻みに当たるかで、
                // 分ける前のコードでも欠けないことがある。
                writer_options: WriterOptions {
                    max_buffered_rows: 1,
                    flush_interval_ms: 0,
                },
                ..CollectorOptions::default()
            },
            self.factory(),
        )
        .await
        .expect("start")
    }

    fn reads(&self) -> u32 {
        self.reads.load(Ordering::SeqCst)
    }

    async fn wait_reads(&self, at_least: u32) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.reads() < at_least {
            assert!(
                Instant::now() < deadline,
                "採取が進まない: {}",
                self.reads()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// `path` のファイルの (ptime, 値)。`grp:1` だけ。
async fn try_rows_in(path: &Path) -> Result<Vec<(i64, f64)>, TstoreError> {
    let reader = TsReader::open(path).await?;
    let samples = reader.read_range("grp:1", 0, i64::MAX).await;
    reader.close().await;
    Ok(samples?
        .into_iter()
        .map(|sample| (sample.ptime_ms, sample.values[0].expect("欠測の行")))
        .collect())
}

/// 書き手が閉じた後のファイルを読む。
async fn rows_in(path: &Path) -> Vec<(i64, f64)> {
    try_rows_in(path).await.expect("read")
}

/// 書き手がファイルを作っている・書いている間だけ起きうる読取りの失敗か（表がまだ無い、
/// ファイルをまだ開けない、busy）。待ちのループの中だけで「まだ」として扱う。
fn is_not_yet(error: &TstoreError) -> bool {
    match error {
        TstoreError::Uninitialized(_) => true,
        TstoreError::Storage(message) => ["unable to open database file", "is locked"]
            .iter()
            .any(|text| message.contains(text)),
        _ => false,
    }
}

/// 保存した行が、1 刻みも欠けず、返した値と全部合うこと。
async fn assert_nothing_missing(env: &Env) {
    let mut rows = Vec::new();
    for file in list_data_files(&env.data_dir()).expect("list") {
        rows.extend(rows_in(&file.path).await);
    }
    rows.sort_by_key(|(ptime, _)| *ptime);
    let values: Vec<f64> = rows.iter().map(|(_, value)| *value).collect();
    let expected: Vec<f64> = (0..env.reads()).map(f64::from).collect();
    assert_eq!(values, expected, "返した値がすべて順に保存されている");
    for pair in rows.windows(2) {
        assert_eq!(pair[1].0 - pair[0].0, PERIOD_MS, "刻みが欠けた: {rows:?}");
    }
}

/// 日別ファイルの書き込みロックを握る（ほかの書き込みはすべて待たされる）。
async fn hold_write_lock(data_dir: &Path) -> SqliteConnection {
    lock_file(&list_data_files(data_dir).expect("list")[0].path).await
}

async fn lock_file(path: &Path) -> SqliteConnection {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .busy_timeout(Duration::from_secs(5));
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .expect("connect");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut conn)
        .await
        .expect("BEGIN IMMEDIATE");
    conn
}

async fn release(mut conn: SqliteConnection) {
    sqlx::query("COMMIT")
        .execute(&mut conn)
        .await
        .expect("COMMIT");
    conn.close().await.expect("close");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_stalled_for_three_seconds_costs_no_tick() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    let collector = env.start().await;
    env.wait_reads(2).await;

    let lock = hold_write_lock(&env.data_dir()).await;
    let before = env.reads();
    tokio::time::sleep(STALL).await;
    let during = env.reads() - before;
    release(lock).await;

    env.wait_reads(before + during + 2).await;
    collector.stop().await.expect("stop");
    assert_nothing_missing(&env).await;
    assert!(during >= 2, "ロックの間も読む: {during}");
}

/// 保存が止まると、終わる前に `save_late_entered` が出る。読取りは遅れないので、
/// `collection_late_*` は出ない（出たら、試験機そのものが止まっていた印が付いている）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_write_is_reported_as_late_before_it_ends() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    let collector = env.start().await;
    let mut live = collector.subscribe_events();
    env.wait_reads(2).await;
    let status = collector.save_status_handle();

    let lock = hold_write_lock(&env.data_dir()).await;
    // SQLite の待ち（5 秒）より前に出る。
    let entered = tokio::time::timeout(Duration::from_millis(4_500), async {
        loop {
            let event = live.recv().await.expect("live");
            if event.kind.as_str() == "save_late_entered" {
                return event;
            }
        }
    })
    .await
    .expect("止まっている間に始まりが出ない");
    assert_eq!(entered.connection_key, None);
    let during = status.snapshot();
    assert!(during
        .current_wait()
        .is_some_and(|wait| wait > Duration::from_millis(1_500)));
    assert_eq!(during.late_count, 1);
    release(lock).await;

    env.wait_reads(env.reads() + 1).await;
    let timing = collector.timing()["grp:1"].clone();
    collector.stop().await.expect("stop");
    assert_nothing_missing(&env).await;
    assert_eq!(status.snapshot().current_wait(), None);
    let after: Vec<&str> = std::iter::from_fn(|| live.try_recv().ok())
        .map(|event| event.kind.as_str())
        .collect();
    assert_eq!(
        after
            .iter()
            .filter(|k| k.starts_with("save_"))
            .collect::<Vec<_>>(),
        vec![&"save_late_cleared"]
    );
    if timing.over_count > 0 {
        let why = timing.max_late_breakdown.expect("内訳");
        assert!(
            why.pc_stall_ms.unwrap_or(0).max(why.runtime_stall_ms) > 100,
            "{timing:?}"
        );
    }
}

/// 保存が止まっている間に止めても、読んだ行は全部入ってから返る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_during_a_stall_saves_every_row_before_returning() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    let collector = env.start().await;
    env.wait_reads(2).await;
    let lock = hold_write_lock(&env.data_dir()).await;
    env.wait_reads(env.reads() + 2).await;

    let stopping = tokio::spawn(collector.stop());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!stopping.is_finished(), "保存を待たずに返った");
    release(lock).await;
    stopping.await.expect("join").expect("stop");
    assert_nothing_missing(&env).await;
}

/// 前の書き手の保存が止まっている間に設定を反映しても、続ける接続は 1 刻みも欠けず、
/// 新しい書き手の保存も進む。`apply_config` は前の書き手を閉じ終えるまで返らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn applying_a_config_during_a_stall_keeps_reading_and_saving_to_the_new_file() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    let mut collector = env.start().await;
    env.wait_reads(2).await;
    let lock = hold_write_lock(&env.data_dir()).await;
    env.wait_reads(env.reads() + 1).await;

    env.add_connection("PLC2", 2).await;
    let config = env.config().await;
    let factory = env.factory();
    let applying = tokio::spawn(async move {
        let report = collector.apply_config(config, factory).await;
        (collector, report)
    });

    // 新しいファイルに、続ける接続の行が入る。
    let deadline = Instant::now() + Duration::from_millis(4_500);
    let mut last_error = None;
    loop {
        let files = list_data_files(&env.data_dir()).expect("list");
        if files.len() == 2 {
            match try_rows_in(&files[1].path).await {
                Ok(rows) if !rows.is_empty() => break,
                Ok(_) => last_error = None,
                Err(error) if is_not_yet(&error) => last_error = Some(error),
                Err(error) => panic!("新しいファイルを読めない: {error:?}"),
            }
        }
        assert!(
            Instant::now() < deadline,
            "新しい書き手の保存が進まない（最後の読取りの失敗: {last_error:?}）"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!applying.is_finished(), "前の書き手を閉じる前に返った");
    release(lock).await;
    let (collector, report) = applying.await.expect("join");
    report.expect("apply_config");
    env.wait_reads(env.reads() + 1).await;
    collector.stop().await.expect("stop");
    assert_nothing_missing(&env).await;
}

fn old_config() -> StoreConfig {
    StoreConfig {
        groups: vec![GroupConfig {
            key: "old".to_string(),
            name: "old".to_string(),
            period_ms: 1_000,
            tags: vec![TagColumn {
                key: "t".to_string(),
                name: "t".to_string(),
                data_type: "i16".to_string(),
                unit: None,
                decimals: 0,
            }],
        }],
    }
}

/// 保持の削除が書き手のロックを長く持っても、採取は続く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_prune_holding_the_writer_costs_no_tick() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    // 3 日前の、消す候補になる空のファイル。
    let old_ms = SystemClock.now_ms() - 3 * 86_400_000;
    let old_clock = Arc::new(ManualClock::new(old_ms, SystemClock.utc_offset_ms()));
    TsWriter::open(&env.data_dir(), old_config(), old_clock)
        .await
        .expect("old file")
        .close()
        .await
        .expect("close");

    let collector = env.start().await;
    env.wait_reads(2).await;
    let writer = collector.writer_handle().borrow().clone();
    let today = LocalDate::from_epoch_ms(SystemClock.now_ms(), SystemClock.utc_offset_ms());
    let before = env.reads();
    let report = writer
        .prune_files_checked(1, today, |_| async {
            tokio::time::sleep(STALL).await;
            true
        })
        .await
        .expect("prune");
    let during = env.reads() - before;
    drop(writer);
    assert_eq!(report.deleted.len(), 1);

    env.wait_reads(before + during + 2).await;
    collector.stop().await.expect("stop");
    assert_nothing_missing(&env).await;
    assert!(during >= 2, "削除の間も読む: {during}");
}

/// 設定 DB が別の書き手に 3 秒ロックされても、しきい値の出来事が出る刻みで採取は止まらず、
/// 出来事はロックが外れた後に起きた順で保存される。`stop` は、その全部と停止の記録が
/// 保存されてから返る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_db_locked_for_three_seconds_costs_no_tick_and_no_event() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    // 値は読むたびに 1 増えるので、値 2・3 の刻み（ロックを取った次とその次）で出来事が出る。
    // 最初の 1 件から 2 秒ほど待たされるので、読取りが待つ作りなら次の刻みが欠ける。
    let snapshot = RegistrySnapshot::load(&env.pool).await.expect("snapshot");
    let limits = Thresholds {
        h: Some(2.0),
        hh: Some(3.0),
        ..Thresholds::default()
    };
    let limits = snapshot.tags.iter().map(|tag| (tag.id, limits)).collect();
    let (config, _) = build_config_lenient_with_thresholds(
        &snapshot,
        &limits,
        &banto_drivers::builtin().registry,
    );
    let collector = env.start_with(config).await;
    env.wait_reads(2).await;

    let lock = lock_file(&env.dir.path().join("registry.sqlite3")).await;
    let before = env.reads();
    tokio::time::sleep(STALL).await;
    let during = env.reads() - before;
    release(lock).await;

    env.wait_reads(before + during + 1).await;
    collector.stop().await.expect("stop");
    assert_nothing_missing(&env).await;
    assert!(during >= 2, "ロックの間も読む: {during}");
    let kinds: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT kind, level FROM collect_events ORDER BY id")
            .fetch_all(&env.pool)
            .await
            .expect("events");
    let expected = [
        ("collection_started", None),
        ("plc_connected", None),
        ("threshold_entered", Some("H")),
        ("threshold_cleared", Some("H")),
        ("threshold_entered", Some("HH")),
        ("collection_stopped", None),
    ]
    .map(|(kind, level)| (kind.to_string(), level.map(str::to_string)));
    assert_eq!(kinds, expected);
}

/// 設定 DB のロックが続くとき、`stop` は上限で返る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_with_a_locked_settings_db_returns_at_the_limit() {
    let _serial = TEST_SERIAL.lock().await;
    let env = Env::new().await;
    let collector = env.start().await;
    env.wait_reads(1).await;
    let lock = lock_file(&env.dir.path().join("registry.sqlite3")).await;
    let started = Instant::now();
    collector.stop().await.expect("stop");
    let took = started.elapsed();
    assert!(
        took >= banto_collect::LIFECYCLE_SAVE_WAIT && took < Duration::from_millis(4_500),
        "{took:?}"
    );
    release(lock).await;
    // 保存は裏で続く。
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let last: Option<String> =
            sqlx::query_scalar("SELECT kind FROM collect_events ORDER BY id DESC LIMIT 1")
                .fetch_optional(&env.pool)
                .await
                .expect("events");
        if last.as_deref() == Some("collection_stopped") {
            break;
        }
        assert!(Instant::now() < deadline, "停止が保存されない: {last:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_nothing_missing(&env).await;
}
