//! ネイティブ SLMP の時計合わせ「回路とのやりとり」（`clock_method=handshake`）の、hub を通した
//! 一巡（#1501 段 ①-d2、docs/hub/driver/native-slmp-clock-design.md §4.1・§5）。
//!
//! 相手は `Simulator`（読み書きできる SLMP の模擬 PLC）に**回路役のタスク**を添えたもの。
//! tyaro/gx3-scan-monitor#18 の `samples/plc-clock-handshake.gx3` の 3 本の回路を写す:
//! `SM400 → DATERD D3010`（毎スキャン、模擬の時計を D3010〜D3016 に出す）、
//! `M1000 の立ち上がり → DATEWRP D3000`（D3000〜D3006 を模擬の時計へ。暦に無い値は写さずエラーの
//! ビット M1002 を ON）、`M1000 → OUT M1001`（完了は依頼に追従）。ドライバの単体の試験では
//! 見えない、hub の `ClockSync::run` → broker → ドライバ → 回路 → 前後の読取り・監査の継ぎ目を確かめる。

mod common;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use banto_hub_core::audit::AuditLogService;
use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_hub_core::clock_sync::{ClockResult, ClockSync, ClockTrigger};
use banto_hub_core::db::Db;
use banto_plc::SlmpDevice;
use banto_plc_write::slmp::simulator::Simulator;
use banto_tags::PlcConnection;
use chrono::{Datelike, Duration as ChronoDuration, NaiveDate, NaiveDateTime, Timelike};
use sqlx::Row;

const SET: u32 = 3000;
const READ: u32 = 3010;
const REQUEST: u32 = 1000;
const DONE: u32 = 1001;
const ERROR: u32 = 1002;
const TICK: Duration = Duration::from_millis(30);

/// 回路役のふるまい（試験が途中で切り替える）。
#[derive(Clone, Copy)]
#[repr(u8)]
enum Mode {
    /// 3 本の回路どおり。
    Normal = 0,
    /// 依頼の立ち上がりを、時刻に関わらずエラーにする（回路が断る）。
    ForceError = 1,
    /// 回路が止まっている（時計は進むが、依頼にも完了にも触らない）。
    Stalled = 2,
    /// 依頼には完了を返すが、時刻を写さない（DATEWRP が効いていない回路。ドライバは
    /// `ok` と言うが、後の読取りでずれが見える）。
    IgnoreSet = 3,
}

/// 模擬の時計（実時間どおりに進む）と 3 本の回路を動かすタスク。時計の進みを実時間に
/// 近くしてあるのは、Hub が合わせた後の読取りのずれ（PC の時刻との差）を許容の 5 秒で
/// 見るため（以前の 1 スキャンごとに 1 秒は、30 ms で 1 秒進み許容を超える）。
struct Circuit {
    mode: Arc<AtomicU8>,
    clock: Arc<Mutex<NaiveDateTime>>,
    task: tokio::task::JoinHandle<()>,
}

impl Circuit {
    fn spawn(sim: Arc<Simulator>, initial: NaiveDateTime) -> Self {
        let mode = Arc::new(AtomicU8::new(Mode::Normal as u8));
        let clock = Arc::new(Mutex::new(initial));
        let (m, c) = (mode.clone(), clock.clone());
        let task = tokio::spawn(async move {
            let mut previous = false;
            let mut error = false;
            let mut interval = tokio::time::interval(TICK);
            let mut last = tokio::time::Instant::now();
            let mut carry_ms: u128 = 0;
            loop {
                interval.tick().await;
                // 実時間の経過を秒に直して時計を進める（端数は次の回へ）。
                let t = tokio::time::Instant::now();
                carry_ms += t.duration_since(last).as_millis();
                last = t;
                let secs = (carry_ms / 1000) as i64;
                carry_ms %= 1000;
                // SM400 → DATERD D3010: 毎スキャン、模擬の時計を出す（その後、経過の秒だけ進める）。
                let now = {
                    let mut guard = c.lock().unwrap();
                    let now = *guard;
                    *guard = now + ChronoDuration::seconds(secs);
                    now
                };
                let weekday = now.weekday().num_days_from_sunday() as u16;
                let fields = [
                    now.year() as u16,
                    now.month() as u16,
                    now.day() as u16,
                    now.hour() as u16,
                    now.minute() as u16,
                    now.second() as u16,
                    weekday,
                ];
                for (i, value) in fields.iter().enumerate() {
                    sim.set_word(SlmpDevice::D, READ + i as u32, *value);
                }
                if m.load(Ordering::SeqCst) == Mode::Stalled as u8 {
                    continue;
                }
                let request = sim.get_bit(SlmpDevice::M, REQUEST);
                if request && !previous {
                    // M1000 の立ち上がり → DATEWRP D3000: 暦に無ければ写さずエラー。
                    let word = |i: u32| u32::from(sim.get_word(SlmpDevice::D, SET + i));
                    let parsed = NaiveDate::from_ymd_opt(word(0) as i32, word(1), word(2))
                        .and_then(|d| d.and_hms_opt(word(3), word(4), word(5)));
                    match parsed {
                        Some(_) if m.load(Ordering::SeqCst) == Mode::IgnoreSet as u8 => {}
                        Some(time) if m.load(Ordering::SeqCst) != Mode::ForceError as u8 => {
                            *c.lock().unwrap() = time;
                            carry_ms = 0;
                        }
                        _ => error = true,
                    }
                }
                if !request {
                    error = false;
                }
                previous = request;
                // M1000 → OUT M1001（完了は依頼に追従）。エラーのときは完了にしない。
                sim.set_bit(SlmpDevice::M, DONE, request && !error);
                sim.set_bit(SlmpDevice::M, ERROR, error);
            }
        });
        Circuit { mode, clock, task }
    }

    fn set_mode(&self, mode: Mode) {
        self.mode.store(mode as u8, Ordering::SeqCst);
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, mo, d)
        .unwrap()
        .and_hms_opt(h, mi, s)
        .unwrap()
}

fn clock_conn(host: &str, port: u16, error_bit: bool) -> PlcConnection {
    let mut settings = serde_json::json!({
        "host": host, "port": port, "word_order": "low_high", "cpu_type": "R",
        "clock_method": "handshake", "clock_set_words": "D3000",
        "clock_request_bit": "M1000", "clock_done_bit": "M1001",
        "clock_read_words": "D3010", "clock_timeout_ms": 1000,
    });
    if error_bit {
        settings["clock_error_bit"] = "M1002".into();
    }
    let serde_json::Value::Object(settings) = settings else {
        unreachable!()
    };
    PlcConnection::from_settings(
        1,
        "clock-line".to_string(),
        "slmp".to_string(),
        true,
        false,
        settings,
        1,
    )
}

struct Rig {
    sessions: HubSessions,
    clock: ClockSync,
    audit: AuditLogService,
    pool: sqlx::SqlitePool,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn start(conn: &PlcConnection, now: NaiveDateTime) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let pool = banto_hub_core::db::init_db(dir.path().join("registry.sqlite3"))
            .await
            .unwrap();
        let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
        let clock = ClockSync::new(pool.clone());
        clock.set_local_now(Arc::new(move || now));
        let sessions = HubSessions::new(
            banto_broker::BackoffConfig::default(),
            common::hub_drivers(),
        );
        let registry = BrokerSimRegistry::new();
        let drivers = sessions.drivers().registry.clone();
        let (settings, _) = registry.resolve(conn, &drivers).await;
        sessions
            .ensure_connection_with_settings(conn, settings.settings().clone())
            .expect("session");
        wait_connected(&sessions, conn.id).await;
        Rig {
            sessions,
            clock,
            audit,
            pool,
            _dir: dir,
        }
    }

    async fn run(&self) -> banto_hub_core::clock_sync::ClockSyncRecord {
        self.clock
            .run(&self.sessions, &self.audit, 1, ClockTrigger::Manual, None)
            .await
    }

    /// 時計合わせの監査（古い順）の `(result, detail の result)`。
    async fn audit(&self) -> Vec<(String, serde_json::Value)> {
        sqlx::query(
            "SELECT result, detail FROM audit_log \
             WHERE resource = 'plc_connection_clock_sync' ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.get("result"),
                serde_json::from_str(&row.get::<String, _>("detail")).unwrap(),
            )
        })
        .collect()
    }
}

fn parse(text: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").unwrap()
}

/// 場面 1 の確かめ（模擬 PLC にも gx3sim にも共通）: `ok`、前後の読取り、合わせた時刻。
fn assert_synced(record: &banto_hub_core::clock_sync::ClockSyncRecord, target: NaiveDateTime) {
    assert_eq!(record.result, ClockResult::Ok, "{record:?}");
    assert_eq!(
        record.time.as_deref(),
        Some(target.format("%Y-%m-%dT%H:%M:%S").to_string().as_str())
    );
    let before = record.before.as_ref().expect("before");
    let after = record.after.as_ref().expect("after");
    let (b, a) = (
        parse(before.plc_time.as_deref().expect("before time")),
        parse(after.plc_time.as_deref().expect("after time")),
    );
    assert!(b < target - ChronoDuration::days(1), "before {b}");
    // 回路が写した後は 1 スキャンごとに進むので、合わせた時刻から少し先。
    assert!(
        a >= target && a < target + ChronoDuration::minutes(2),
        "after {a} vs {target}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clock_sync_through_the_circuit_sets_the_plc_clock_and_is_audited() {
    let sim = Arc::new(Simulator::start().await);
    let circuit = Circuit::spawn(sim.clone(), at(2020, 1, 1, 0, 0, 0));
    let target = at(2026, 12, 10, 13, 45, 10);
    let rig = Rig::start(&clock_conn("127.0.0.1", sim.addr.port(), true), target).await;

    let record = rig.run().await;
    assert_synced(&record, target);
    // 依頼は OFF に戻り、書いた時刻のワードは合わせた時刻。
    assert!(!sim.get_bit(SlmpDevice::M, REQUEST));
    assert_eq!(sim.get_word(SlmpDevice::D, SET), 2026);
    assert_eq!(sim.get_word(SlmpDevice::D, SET + 3), 13);
    // その後も D3010〜D3016 が合わせた時刻から進み続ける。
    let sec_now = || *circuit.clock.lock().unwrap();
    let first = sec_now();
    wait_until(|| sec_now() > first + ChronoDuration::seconds(2)).await;
    assert!(first >= target);
    assert_eq!(sim.get_word(SlmpDevice::D, READ), 2026);

    let audit = rig.audit().await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0].0, "ok");
    assert_eq!(audit[0].1["result"], "ok");

    rig.sessions.shutdown().await;
    circuit.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_circuit_error_is_reported_and_the_request_goes_back_off() {
    let sim = Arc::new(Simulator::start().await);
    let circuit = Circuit::spawn(sim.clone(), at(2020, 1, 1, 0, 0, 0));
    circuit.set_mode(Mode::ForceError);
    let rig = Rig::start(
        &clock_conn("127.0.0.1", sim.addr.port(), true),
        at(2026, 12, 10, 13, 45, 10),
    )
    .await;

    let record = rig.run().await;
    assert_eq!(record.result, ClockResult::CircuitError, "{record:?}");
    assert!(!sim.get_bit(SlmpDevice::M, REQUEST), "依頼は OFF に戻る");
    // 回路は時計を写さなかった（2020 年のまま）。
    assert!(circuit.clock.lock().unwrap().year() == 2020);
    let audit = rig.audit().await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0].0, "failed");
    assert_eq!(audit[0].1["result"], "circuitError");

    rig.sessions.shutdown().await;
    circuit.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_circuit_that_never_completes_times_out_and_the_request_goes_back_off() {
    let sim = Arc::new(Simulator::start().await);
    let circuit = Circuit::spawn(sim.clone(), at(2020, 1, 1, 0, 0, 0));
    circuit.set_mode(Mode::Stalled);
    let mut conn = clock_conn("127.0.0.1", sim.addr.port(), false);
    // 本物の 1 秒待ちを下限の 0.5 秒にする。
    conn.settings
        .insert("clock_timeout_ms".into(), serde_json::json!(500));
    let rig = Rig::start(&conn, at(2026, 12, 10, 13, 45, 10)).await;

    let record = rig.run().await;
    assert_eq!(record.result, ClockResult::Timeout, "{record:?}");
    assert!(!sim.get_bit(SlmpDevice::M, REQUEST), "依頼は OFF に戻る");
    let audit = rig.audit().await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0].1["result"], "timeout");

    rig.sessions.shutdown().await;
    circuit.stop().await;
}

/// 実機 R08 の不具合（2026-12-17、#1162）: ドライバが `ok` と言っても、直後の読取りで PLC の
/// 時計が大きくずれていれば、Hub は `verificationFailed`・監査は `failed` にする。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ok_from_the_driver_with_a_far_off_clock_afterwards_is_verification_failed() {
    let sim = Arc::new(Simulator::start().await);
    let circuit = Circuit::spawn(sim.clone(), at(2020, 1, 1, 0, 0, 0));
    circuit.set_mode(Mode::IgnoreSet);
    let rig = Rig::start(
        &clock_conn("127.0.0.1", sim.addr.port(), true),
        at(2026, 12, 10, 13, 45, 10),
    )
    .await;

    let record = rig.run().await;
    assert_eq!(record.result, ClockResult::VerificationFailed, "{record:?}");
    assert!(record.message.contains("ずれ"), "{}", record.message);
    // 回路は時計を写さなかった。
    assert_eq!(circuit.clock.lock().unwrap().year(), 2020);
    let after = record.after.as_ref().expect("after");
    assert!(after.offset_seconds.expect("offset") < -5);
    let audit = rig.audit().await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0].0, "failed");
    assert_eq!(audit[0].1["result"], "verificationFailed");

    rig.sessions.shutdown().await;
    circuit.stop().await;
}

/// #1506 のオーナーのレビューの受入: 前の回の応答を失って依頼が ON のまま残った状態では、
/// 手動の時計合わせは時刻のワードに書かずに `rejected`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_left_on_rejects_without_writing_the_time_words() {
    let sim = Arc::new(Simulator::start().await);
    // 回路は動かさない（動かすと残った依頼を拾って完了にしてしまうため）。
    for i in 0..7 {
        sim.set_word(SlmpDevice::D, SET + i, 100 + i as u16);
    }
    sim.set_bit(SlmpDevice::M, REQUEST, true);
    let rig = Rig::start(
        &clock_conn("127.0.0.1", sim.addr.port(), true),
        at(2026, 12, 10, 13, 45, 10),
    )
    .await;

    let writes = sim.write_command_count();
    let record = rig.run().await;
    assert_eq!(record.result, ClockResult::Rejected, "{record:?}");
    assert_eq!(sim.write_command_count(), writes, "何も書かない");
    for i in 0..7 {
        assert_eq!(sim.get_word(SlmpDevice::D, SET + i), 100 + i as u16);
    }
    assert!(sim.get_bit(SlmpDevice::M, REQUEST), "残った依頼はそのまま");
    let audit = rig.audit().await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0].1["result"], "rejected");

    rig.sessions.shutdown().await;
}

// gx3sim の起動・待ち合わせは `gx3sim_support`（ラベルの試験と共有、#1501 段 ②-c）。
#[path = "gx3sim_support/mod.rs"]
mod gx3sim_support;
use gx3sim_support::Gx3sim;

// `--scan-ms 20`: 試験用の短いスキャン周期（既定の周期だと回路の往復が遅い）。
const GX3SIM_WRITE_ARGS: [&str; 6] = [
    "--slmp-write",
    "D3000-D3006",
    "--slmp-write",
    "M1000",
    "--scan-ms",
    "20",
];

/// 実機に近い確かめ: 試験が自分で gx3sim を `127.0.0.1` に起動し、その相手だけに場面 1 を走らせる。
/// 外から向け先は渡せない（実 PLC に書かないため）。`BANTO_GX3SIM_EXE`（実行ファイル）と
/// `BANTO_GX3SIM_SAMPLE`（`samples/plc-clock-handshake.gx3`）のどちらかが無ければ panic する。
/// 子の監視の `slmp_address` が自分のポートになるまで書かず、書く直前にも子が生きていることを確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_SAMPLE"]
async fn a_clock_sync_against_gx3sim_sets_the_clock() {
    let (exe, sample) = gx3sim_support::env_or_panic("BANTO_GX3SIM_SAMPLE");
    let host = "127.0.0.1";
    let port = {
        let l = std::net::TcpListener::bind((host, 0)).expect("free port");
        l.local_addr().expect("addr").port()
    };
    let mut gx3sim = Gx3sim::spawn(&exe, &sample, port, &GX3SIM_WRITE_ARGS);
    if let Err(msg) = gx3sim.wait_ready(port).await {
        panic!("{msg}");
    }
    // `--monitor` の gx3sim は停止（paused）で始まりラダーが回らない。監視の API で実行にして、
    // スキャンが進むのを見てから時計合わせを走らせる。
    if let Err(msg) = gx3sim.start_running().await {
        panic!("{msg}");
    }
    gx3sim.ensure_alive().expect("gx3sim alive before writing");
    let target = chrono::Local::now()
        .naive_local()
        .with_nanosecond(0)
        .unwrap();
    let rig = Rig::start(&clock_conn(host, port, false), target).await;

    let record = rig.run().await;
    assert_eq!(record.result, ClockResult::Ok, "{record:?}");
    let after = record.after.as_ref().expect("after");
    let a = parse(after.plc_time.as_deref().expect("after time"));
    assert!(
        a >= target && a < target + ChronoDuration::minutes(1),
        "{a}"
    );
    let audit = rig.audit().await;
    assert_eq!(audit[0].0, "ok");

    rig.sessions.shutdown().await;
}

/// 回帰: 先にそのポートを自分で bind して使用中にしたまま gx3sim を起動すると、監視の `slmp_address` が
/// 自分のポートにならず、子が終わる（または時間切れ）。このとき手順は既存の listener に何も送らない（接続も受けない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_SAMPLE"]
async fn gx3sim_on_a_port_in_use_is_not_written_to() {
    let (exe, sample) = gx3sim_support::env_or_panic("BANTO_GX3SIM_SAMPLE");
    let squatter = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    squatter.set_nonblocking(true).expect("nonblocking");
    let port = squatter.local_addr().expect("addr").port();
    let mut gx3sim = Gx3sim::spawn(&exe, &sample, port, &GX3SIM_WRITE_ARGS);
    let result = gx3sim.wait_ready(port).await;
    assert!(
        result.is_err(),
        "not ready on a used port expected: {result:?}"
    );
    // 手順は Err で止まる＝ここから先の書込みはしない。既存の listener は何も受けていない。
    match squatter.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("the squatting listener received a connection: {other:?}"),
    }
}

async fn wait_until(cond: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(tokio::time::Instant::now() < deadline, "condition not met");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_connected(sessions: &HubSessions, id: i64) {
    use banto_driver_api::{DataType, TagKind, TagSpec};
    let handle = sessions.handle_for(id).expect("handle");
    let kind = TagKind::numeric(DataType::U16);
    let spec = TagSpec::new(
        common::hub_drivers()
            .registry
            .get("slmp")
            .expect("slmp driver")
            .base()
            .parse_address("D0", &kind)
            .expect("addr"),
        kind,
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match handle.read(vec![spec.clone()]).await {
            Ok(_) => return,
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(err) => panic!("read failed: {err}"),
        }
    }
}
