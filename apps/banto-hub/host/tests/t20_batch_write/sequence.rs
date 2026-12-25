//! #1669: `POST /api/v1/values/sequence` を、模擬 PLC の手前の中継で実際の SLMP の
//! フレームとして確かめる。見るのは書込み(1401)だけで、いつ混ざってもよい収集の読取りは
//! 数えない。
use super::*;
use std::net::SocketAddr;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};

const PATH: &str = "/api/v1/values/sequence";

/// 最初の 1401 を模擬 PLC が処理した後、応答を Hub へ返すのを止める。
struct Hold {
    reached: oneshot::Sender<()>,
    release: Arc<Notify>,
}

struct Relay {
    port: u16,
    /// 届いた 1401 の(先頭の番号, 点数)。
    writes: Arc<Mutex<Vec<(u32, u16)>>>,
    hold: Arc<Mutex<Option<Hold>>>,
}

async fn frame(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; 13];
    stream.read_exact(&mut data).await?;
    let body = usize::from(u16::from_le_bytes([data[11], data[12]]));
    data.resize(13 + body, 0);
    stream.read_exact(&mut data[13..]).await?;
    Ok(data)
}

/// 1401 なら(先頭の番号, 点数)。番号の幅は iQ-R の形(サブコマンド 2・3)で 4、ほかは 3 バイト。
fn written(request: &[u8]) -> Option<(u32, u16)> {
    if request.get(15..17)? != [0x01, 0x14] {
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
    async fn start(device: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay = Self {
            port: listener.local_addr().unwrap().port(),
            writes: Arc::default(),
            hold: Arc::default(),
        };
        let (writes, hold) = (relay.writes.clone(), relay.hold.clone());
        tokio::spawn(async move {
            while let Ok((hub, _)) = listener.accept().await {
                tokio::spawn(pump(hub, device, writes.clone(), hold.clone()));
            }
        });
        relay
    }

    fn writes(&self) -> Vec<(u32, u16)> {
        self.writes.lock().unwrap().clone()
    }
}

async fn pump(
    mut hub: TcpStream,
    device: SocketAddr,
    writes: Arc<Mutex<Vec<(u32, u16)>>>,
    hold: Arc<Mutex<Option<Hold>>>,
) {
    let Ok(mut device) = TcpStream::connect(device).await else {
        return;
    };
    while let Ok(request) = frame(&mut hub).await {
        let write = written(&request);
        if let Some(write) = write {
            writes.lock().unwrap().push(write);
        }
        if device.write_all(&request).await.is_err() {
            return;
        }
        let Ok(response) = frame(&mut device).await else {
            return;
        };
        let held = write.and_then(|_| hold.lock().unwrap().take());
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

    /// `job-1` の監査の結果(要求の順)。
    async fn audits(&self) -> Vec<(String, Option<String>)> {
        sqlx::query_as(
            "SELECT result, detail FROM hub_write_audit WHERE correlation_id = 'job-1' ORDER BY id",
        )
        .fetch_all(&self.app.pool)
        .await
        .unwrap()
    }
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
    let (reached, held) = oneshot::channel();
    let release = Arc::new(Notify::new());
    *scene.relay.hold.lock().unwrap() = Some(Hold {
        reached,
        release: release.clone(),
    });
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
