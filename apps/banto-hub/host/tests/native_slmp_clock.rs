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
}

/// 模擬の時計（毎スキャン 1 秒進む）と 3 本の回路を動かすタスク。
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
            loop {
                interval.tick().await;
                // SM400 → DATERD D3010: 毎スキャン、模擬の時計を出す（その後 1 秒進める）。
                let now = {
                    let mut guard = c.lock().unwrap();
                    let now = *guard;
                    *guard = now + ChronoDuration::seconds(1);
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
                        Some(time) if m.load(Ordering::SeqCst) != Mode::ForceError as u8 => {
                            *c.lock().unwrap() = time;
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
    wait_until(|| sec_now() > first + ChronoDuration::seconds(3)).await;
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

/// gx3sim の子プロセス。Drop で必ず kill・wait する。出力の行は別スレッドが `lines` に貯める。
struct Gx3sim {
    child: std::process::Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Drop for Gx3sim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Gx3sim {
    /// `gx3sim --monitor <sample> --slmp <port> --slmp-write D3000-D3006 --slmp-write M1000` を起動し、
    /// stdout・stderr を pipe にして行ごとに読むスレッドを立てる。
    fn spawn(exe: &str, sample: &str, port: u16) -> Self {
        use std::io::BufRead;
        let mut child = std::process::Command::new(exe)
            .arg("--monitor")
            .arg(sample)
            .args(["--slmp", &port.to_string()])
            .args(["--slmp-write", "D3000-D3006", "--slmp-write", "M1000"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn gx3sim");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let out = child.stdout.take().expect("stdout");
        let err = child.stderr.take().expect("stderr");
        for stream in [
            Box::new(out) as Box<dyn std::io::Read + Send>,
            Box::new(err) as Box<dyn std::io::Read + Send>,
        ] {
            let lines = lines.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream);
                let mut buf = Vec::new();
                while reader.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
                    let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                    lines.lock().unwrap().push(line);
                    buf.clear();
                }
            });
        }
        Self { child, lines }
    }

    /// 出力の末尾（診断用）。
    fn tail(&self) -> String {
        let lines = self.lines.lock().unwrap();
        let from = lines.len().saturating_sub(10);
        lines[from..].join("\n")
    }

    /// 子がまだ生きていること。終わっていれば `Err`（出力の末尾つき）。
    fn ensure_alive(&mut self) -> Result<(), String> {
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!(
                "gx3sim exited ({status}); output tail:\n{}",
                self.tail()
            )),
            Err(err) => Err(format!("try_wait failed: {err}")),
        }
    }

    /// `待受開始` と `:<port>` を含む行が出るまで待つ（上限 15 秒）。TCP には触れない
    /// （使用中の別プロセスの listener に接続しないため）。待つ間に子が終わったら `Err`。
    async fn wait_listening(&mut self, port: u16) -> Result<(), String> {
        let needle = format!(":{port}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let seen = self.lines.lock().unwrap().iter().any(|l| {
                l.contains("待受開始")
                    && l.match_indices(&needle).any(|(i, _)| {
                        !l[i + needle.len()..]
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_digit())
                    })
            });
            if seen {
                return Ok(());
            }
            self.ensure_alive()?;
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "gx3sim did not report listening on :{port}; output tail:\n{}",
                    self.tail()
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// 実機に近い確かめ: 試験が自分で gx3sim を `127.0.0.1` に起動し、その相手だけに場面 1 を走らせる。
/// 外から向け先は渡せない（実 PLC に書かないため）。`BANTO_GX3SIM_EXE`（実行ファイル）と
/// `BANTO_GX3SIM_SAMPLE`（`samples/plc-clock-handshake.gx3`）のどちらかが無ければ何もしない。
/// 子の「待受開始」の行を見るまで書かず、書く直前にも子が生きていることを確かめる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_SAMPLE"]
async fn a_clock_sync_against_gx3sim_sets_the_clock() {
    let (Ok(exe), Ok(sample)) = (
        std::env::var("BANTO_GX3SIM_EXE"),
        std::env::var("BANTO_GX3SIM_SAMPLE"),
    ) else {
        return;
    };
    let host = "127.0.0.1";
    let port = {
        let l = std::net::TcpListener::bind((host, 0)).expect("free port");
        l.local_addr().expect("addr").port()
    };
    let mut gx3sim = Gx3sim::spawn(&exe, &sample, port);
    if let Err(msg) = gx3sim.wait_listening(port).await {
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

/// 回帰: 先にそのポートを自分で bind して使用中にしたまま gx3sim を起動すると、待受開始の行が出ずに
/// 子が終わる（または時間切れ）。このとき手順は既存の listener に何も送らない（接続も受けない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs gx3sim; set BANTO_GX3SIM_EXE and BANTO_GX3SIM_SAMPLE"]
async fn gx3sim_on_a_port_in_use_is_not_written_to() {
    let (Ok(exe), Ok(sample)) = (
        std::env::var("BANTO_GX3SIM_EXE"),
        std::env::var("BANTO_GX3SIM_SAMPLE"),
    ) else {
        return;
    };
    let squatter = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    squatter.set_nonblocking(true).expect("nonblocking");
    let port = squatter.local_addr().expect("addr").port();
    let mut gx3sim = Gx3sim::spawn(&exe, &sample, port);
    let result = gx3sim.wait_listening(port).await;
    assert!(result.is_err(), "no listening line expected: {result:?}");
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
