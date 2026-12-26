//! #1669: `POST /api/v1/values/sequence` を、模擬 PLC の手前の中継で実際の SLMP の
//! フレームとして確かめる。見るのは書込み(1401)だけで、いつ混ざってもよい収集の読取りは
//! 数えない。
use super::*;
use banto_hub_core::profile_lock::HubHostKind;
use banto_hub_core::runtime::{HubConfig, HubRuntime};
use banto_tagclient::{
    Endpoint, ReadValue, RequestedValue, RestClient, SecretApiKey, SequenceOutcome, SequenceReport,
    SequenceState, WriteOptions, WriteSequence,
};
use std::net::SocketAddr;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};

const PATH: &str = "/api/v1/values/sequence";

/// 次の `command` を模擬 PLC が処理した後、応答を Hub へ返すのを止める。
struct Hold {
    command: u16,
    reached: oneshot::Sender<()>,
    release: Arc<Notify>,
}

/// 中継を通った要求。
#[derive(Default)]
struct Seen {
    /// 1401 の(先頭の番号, 点数)。
    writes: Mutex<Vec<(u32, u16)>>,
    /// 0401 の(先頭の番号, 点数)。
    reads: Mutex<Vec<(u32, u16)>>,
    /// 0403 の(ワード, ダブルワード)の点数。
    random_reads: Mutex<Vec<(u8, u8)>>,
    /// 1402 のワード単位の(ワード, ダブルワード)の点数。
    random_writes: Mutex<Vec<(u8, u8)>>,
    hold: Mutex<Option<Hold>>,
}

pub(super) struct Relay {
    pub(super) port: u16,
    seen: Arc<Seen>,
}

pub(super) async fn frame(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; 13];
    stream.read_exact(&mut data).await?;
    let body = usize::from(u16::from_le_bytes([data[11], data[12]]));
    data.resize(13 + body, 0);
    stream.read_exact(&mut data[13..]).await?;
    Ok(data)
}

pub(super) const BULK_READ: u16 = 0x0401;
pub(super) const RANDOM_READ: u16 = 0x0403;
const BULK_WRITE: u16 = 0x1401;
pub(super) const RANDOM_WRITE: u16 = 0x1402;

/// `command` なら(先頭の番号, 点数)。番号の幅は iQ-R の形(サブコマンド 2・3)で 4、ほかは 3 バイト。
pub(super) fn bulk(request: &[u8], command: u16) -> Option<(u32, u16)> {
    if request.get(15..17)? != command.to_le_bytes() {
        return None;
    }
    let (number, count) = if request[17] & 2 != 0 {
        ([request[19], request[20], request[21], request[22]], 25)
    } else {
        ([request[19], request[20], request[21], 0], 23)
    };
    Some((
        u32::from_le_bytes(number),
        u16::from_le_bytes([request[count], request[count + 1]]),
    ))
}

impl Relay {
    pub(super) async fn start(device: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = Self {
            port: listener.local_addr().unwrap().port(),
            seen: Arc::default(),
        };
        let seen = relay.seen.clone();
        tokio::spawn(async move {
            while let Ok((hub, _)) = listener.accept().await {
                tokio::spawn(pump(hub, device, seen.clone()));
            }
        });
        relay
    }

    pub(super) fn writes(&self) -> Vec<(u32, u16)> {
        self.seen.writes.lock().unwrap().clone()
    }

    pub(super) fn reads(&self) -> Vec<(u32, u16)> {
        self.seen.reads.lock().unwrap().clone()
    }

    pub(super) fn random_reads(&self) -> Vec<(u8, u8)> {
        self.seen.random_reads.lock().unwrap().clone()
    }

    pub(super) fn random_writes(&self) -> Vec<(u8, u8)> {
        self.seen.random_writes.lock().unwrap().clone()
    }

    /// 次の `command` の応答を止める。返り値は(届いたことの知らせ, 応答を返させる合図)。
    pub(super) fn hold(&self, command: u16) -> (oneshot::Receiver<()>, Arc<Notify>) {
        let (reached, held) = oneshot::channel();
        let release = Arc::new(Notify::new());
        *self.seen.hold.lock().unwrap() = Some(Hold {
            command,
            reached,
            release: release.clone(),
        });
        (held, release)
    }
}

async fn pump(mut hub: TcpStream, device: SocketAddr, seen: Arc<Seen>) {
    let Ok(mut device) = TcpStream::connect(device).await else {
        return;
    };
    while let Ok(request) = frame(&mut hub).await {
        let command = u16::from_le_bytes([request[15], request[16]]);
        if let Some(read) = bulk(&request, BULK_READ) {
            seen.reads.lock().unwrap().push(read);
        }
        if let Some(write) = bulk(&request, BULK_WRITE) {
            seen.writes.lock().unwrap().push(write);
        }
        let random = match command {
            RANDOM_READ => Some(&seen.random_reads),
            RANDOM_WRITE => Some(&seen.random_writes),
            _ => None,
        };
        if let Some(random) = random {
            random.lock().unwrap().push((request[19], request[20]));
        }
        if device.write_all(&request).await.is_err() {
            return;
        }
        let Ok(response) = frame(&mut device).await else {
            return;
        };
        let held = {
            let mut hold = seen.hold.lock().unwrap();
            hold.take_if(|hold| hold.command == command)
        };
        if let Some(held) = held {
            let _ = held.reached.send(());
            held.release.notified().await;
        }
        if hub.write_all(&response).await.is_err() {
            return;
        }
    }
}

struct Scene {
    app: TestApp,
    sim: Simulator,
    relay: Relay,
    key: String,
    /// 隣り合う番地を逆順に書き、最後に別のワードの bit を立てる。
    body: Value,
}

async fn scene(label: &str) -> Scene {
    let app = test_app(label).await;
    let sim = Simulator::start().await;
    let relay = Relay::start(sim.addr).await;
    let (group_id, group) = setup_connection(&app, "line1", relay.port).await;
    let mut names = Vec::new();
    for (name, address, data_type) in [
        ("high", "D101", "u16"),
        ("low", "D100", "u16"),
        ("go", "D102.3", "bit"),
    ] {
        let (_, name) = create_tag(
            &app, "line1", group_id, &group, name, address, data_type, true, true,
        )
        .await;
        names.push(name);
    }
    app.write_control.enable();
    let (key, _) = common::published_key(&app.pool, "writer", &[]).await;
    let body = json!({
        "writes": [
            { "tag": names[0], "v": 11 },
            { "tag": names[1], "v": 22 },
            { "tag": names[2], "v": true },
        ],
        "only_if": { "tag": names[2], "v": false },
        "correlation_id": "job-1",
    });
    Scene {
        app,
        sim,
        relay,
        key,
        body,
    }
}

impl Scene {
    fn states(reply: &Value) -> Vec<&str> {
        reply["writes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["state"].as_str().unwrap())
            .collect()
    }

    async fn audits(&self) -> Vec<(String, Option<String>)> {
        audits(&self.app.pool).await
    }
}

/// `job-1` の監査の結果(要求の順)。
pub(super) async fn audits(pool: &SqlitePool) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT result, detail FROM hub_write_audit WHERE correlation_id = 'job-1' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_reach_the_wire_one_frame_each_in_request_order() {
    let scene = scene("seq-order").await;
    let (status, reply) = v1_post(&scene.app.router, PATH, &scene.key, scene.body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(Scene::states(&reply), ["ok"; 3]);
    assert_eq!(scene.relay.writes(), [(101, 1), (100, 1), (102, 1)]);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 101), 11);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 100), 22);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 102), 1 << 3);

    // 合図が立ったままなので、同じ条件では 2 回目を書かない。
    let (_, reply) = v1_post(&scene.app.router, PATH, &scene.key, scene.body.clone()).await;
    assert_eq!(reply["outcome"], "condition_not_met", "{reply}");
    assert_eq!(reply["current"], true);
    assert_eq!(Scene::states(&reply), ["not_sent"; 3]);
    assert_eq!(scene.relay.writes().len(), 3);
    scene.sim.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_end_code_on_the_first_item_keeps_the_trigger_off_the_wire() {
    let scene = scene("seq-end-code").await;
    scene.sim.inject_end_code(SlmpDevice::D, 101, 0xC051);
    let (status, reply) = v1_post(&scene.app.router, PATH, &scene.key, scene.body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["outcome"], "stopped", "{reply}");
    assert_eq!(Scene::states(&reply), ["failed", "not_sent", "not_sent"]);
    assert_eq!(reply["writes"][0]["error"], "write_failed");
    assert_eq!(scene.relay.writes(), [(101, 1)]);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 102), 0);
    let audits = scene.audits().await;
    assert_eq!(audits.len(), 3);
    assert!(audits.iter().all(|(result, _)| result == "failed"));
    assert!(audits[2].1.as_deref().unwrap().contains("送っていません"));
    scene.sim.stop();
}

/// 1 件目の途中で呼び手が切れても、残りの書込みと監査の確定は最後まで進む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_that_goes_away_does_not_stop_the_job_or_its_audit() {
    let scene = scene("seq-caller-gone").await;
    let (held, release) = scene.relay.hold(BULK_WRITE);
    let (router, key, body) = (
        scene.app.router.clone(),
        scene.key.clone(),
        scene.body.clone(),
    );
    let caller = tokio::spawn(async move { v1_post(&router, PATH, &key, body).await });
    tokio::time::timeout(Duration::from_secs(10), held)
        .await
        .expect("the first write reaches the device")
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    release.notify_one();

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let audits = scene.audits().await;
            if audits.len() == 3 && audits.iter().all(|(result, _)| result == "ok") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("every audit row settles as ok");
    assert_eq!(scene.relay.writes(), [(101, 1), (100, 1), (102, 1)]);
    scene.sim.stop();
}

/// 1 件目の応答待ちの間に呼び手が切れ、続けて Hub が終了しても、終了は順番書きの確定を
/// 待ってから設定 DB を閉じる。1 件目は `ok`、残りは送らずに確定する。本物の起動と終了を通す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_settles_the_audit_and_sends_nothing_more() {
    let env = TempEnv::new(TEMP_ENV_PREFIX, "seq-shutdown");
    let pool = init_db(env.registry_path()).await.expect("init_db");
    let sim = Simulator::start().await;
    let relay = Relay::start(sim.addr).await;
    let conn = PlcConnectionService::new(pool.clone())
        .create(slmp_conn_input("line1", relay.port))
        .await
        .unwrap();
    let group = CollectionGroupService::new(pool.clone())
        .create(group_input("g", conn.id, 100))
        .await
        .unwrap();
    for (name, address, data_type) in [
        ("high", "D101", "u16"),
        ("low", "D100", "u16"),
        ("go", "D102.3", "bit"),
    ] {
        TagService::new(pool.clone())
            .create(tag_input(name, group.id, address, data_type, true, true))
            .await
            .unwrap();
    }
    let (key, _) = common::published_key(&pool, "writer", &[]).await;
    let hub = HubRuntime::start(HubConfig {
        drivers: common::hub_drivers(),
        db_path: env.registry_path().to_string_lossy().into_owned(),
        port_override: Some(0),
        bind_override: Some("127.0.0.1".into()),
        data_dir_override: Some(env.data_dir()),
        profile_id: "seq-shutdown".into(),
        host_kind: HubHostKind::Console,
        skip_profile_lock: true,
        default_tls: None,
    })
    .await
    .unwrap();
    let addr = hub.local_addr();
    let (status, grant) =
        common::http::http(addr, "POST", "/api/auth/grant/localAdmin", None, None).await;
    assert_eq!(status, 200, "{grant}");
    let admin = grant["token"].as_str();
    for route in ["/api/collection/start", "/api/write-control/enable"] {
        let (status, reply) = common::http::http(addr, "POST", route, admin, Some(json!({}))).await;
        assert_eq!(status, 200, "{route}: {reply}");
    }
    let probe = "/api/v1/values/line1.g.high/read-now";
    tokio::time::timeout(Duration::from_secs(20), async {
        while common::http::http(addr, "GET", probe, Some(&key), None)
            .await
            .0
            != 200
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session connects");

    let (held, release) = relay.hold(BULK_WRITE);
    let body = json!({
        "writes": [
            { "tag": "line1.g.high", "v": 11 },
            { "tag": "line1.g.low", "v": 22 },
            { "tag": "line1.g.go", "v": true },
        ],
        "correlation_id": "job-1",
    });
    let caller_key = key.clone();
    let caller = tokio::spawn(async move {
        common::http::http(addr, "POST", PATH, Some(&caller_key), Some(body)).await
    });
    tokio::time::timeout(Duration::from_secs(10), held)
        .await
        .expect("the first write reaches the device")
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());

    let shutdown = tokio::spawn(hub.shutdown_and_report());
    // 終了が受付を閉じたことは、何も書かない要求が 503 に変わることで分かる(待ち受けは、
    // broker が 1 件目を待っている間は開いている)。応答の上限(1 秒)の内に解放する。
    let harmless = json!({ "writes": [{ "tag": "line1.g.absent", "v": 1 }] });
    tokio::time::timeout(Duration::from_secs(10), async {
        while common::http::http(addr, "POST", PATH, Some(&key), Some(harmless.clone()))
            .await
            .0
            != 503
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the shutdown closes the intake");
    assert!(!shutdown.is_finished());
    release.notify_one();
    let report = tokio::time::timeout(Duration::from_secs(60), shutdown)
        .await
        .expect("the shutdown ends")
        .unwrap();
    assert!(report.db_closed, "{report:?}");

    let audits = audits(&pool).await;
    let results: Vec<&str> = audits.iter().map(|(result, _)| result.as_str()).collect();
    assert_eq!(results, ["ok", "failed", "failed"], "{audits:?}");
    for (_, detail) in &audits[1..] {
        let detail = detail.as_deref().unwrap();
        assert!(detail.contains("送っていません: Hub の終了"), "{detail}");
    }
    assert_eq!(relay.writes(), [(101, 1)]);
    assert_eq!(sim.get_word(SlmpDevice::D, 101), 11);
    assert_eq!(sim.get_word(SlmpDevice::D, 100), 0);
    assert_eq!(sim.get_word(SlmpDevice::D, 102), 0);
    pool.close().await;
    sim.stop();
}

/// 1 件でも `write:` が足りなければ、一括と同じ 403 で何も書かず、足りない件を監査に残す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_scope_refuses_everything_and_is_audited() {
    let scene = scene("seq-scope").await;
    let tag = |i: usize| scene.body["writes"][i]["tag"].as_str().unwrap();
    let scopes = [
        format!("write:{}", tag(0)),
        format!("write:{}", tag(1)),
        "read".to_string(),
    ];
    let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
    let (key, _) = common::legacy_key(&scene.app.pool, "partial", &scopes).await;
    let (status, reply) = v1_post(&scene.app.router, PATH, &key, scene.body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply["error"], "missing_write_scope");
    assert!(scene.relay.writes().is_empty());
    scene.app.write_audit.write_pending().await.unwrap();
    let audits = scene.audits().await;
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].0, "rejected");
    scene.sim.stop();
}

/// 実物の Hub の応答を SDK が読めること: 全件成功、条件の不一致、1 件目の失敗。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sdk_reads_real_sequence_reports() {
    let scene = scene("seq-sdk").await;
    let tag = |i: usize| scene.body["writes"][i]["tag"].as_str().unwrap();
    let sequence = WriteSequence::new()
        .then(tag(0), RequestedValue::Num(11.0))
        .then(tag(1), RequestedValue::Num(22.0))
        .then(tag(2), RequestedValue::Bool(true));
    let guarded = sequence
        .clone()
        .only_if(tag(2), RequestedValue::Bool(false));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = scene.app.router.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = RestClient::with_request_timeout(
        Endpoint::new(format!("http://{address}")).unwrap(),
        SecretApiKey::new(scene.key.clone()).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    let states = |report: &SequenceReport| -> Vec<SequenceState> {
        report.writes().iter().map(|w| w.state()).collect()
    };
    assert!(client
        .fetch_status()
        .await
        .unwrap()
        .supports_write_sequence());

    let report = client
        .write_sequence(&guarded, WriteOptions::default())
        .await
        .unwrap();
    assert!(report.is_completed(), "{report:?}");
    assert_eq!(states(&report), [SequenceState::Ok; 3]);
    assert!(report.writes().iter().all(|w| w.audit_id().is_some()));
    assert_eq!(scene.relay.writes(), [(101, 1), (100, 1), (102, 1)]);

    let report = client
        .write_sequence(&guarded, WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(report.outcome(), SequenceOutcome::ConditionNotMet);
    assert_eq!(report.code(), Some("condition_not_met"));
    assert_eq!(report.current(), Some(&ReadValue::Bool(true)));
    assert_eq!(states(&report), [SequenceState::NotSent; 3]);
    assert_eq!(scene.relay.writes().len(), 3);

    scene.sim.set_word(SlmpDevice::D, 102, 0);
    scene.sim.inject_end_code(SlmpDevice::D, 101, 0xC051);
    let report = client
        .write_sequence(&sequence, WriteOptions::default())
        .await
        .unwrap();
    assert_eq!(report.outcome(), SequenceOutcome::Stopped);
    assert_eq!(
        states(&report),
        [
            SequenceState::Failed,
            SequenceState::NotSent,
            SequenceState::NotSent
        ]
    );
    assert_eq!(report.writes()[0].code(), Some("write_failed"));
    assert_eq!(scene.relay.writes()[3..], [(101, 1)]);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 102), 0);

    server.abort();
    scene.sim.stop();
}
