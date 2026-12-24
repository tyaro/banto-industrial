//! #1583: ワード列の専用接続と周期収集との共用接続。切断通知を含む実際の HTTP 経路を通す。
use super::{common, init_db, json, wait_until, Duration, Simulator, SlmpDevice, Value};
use banto_hub_core::{
    profile_lock::HubHostKind,
    runtime::{HubConfig, HubRuntime},
};
use common::http::http;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const NAME: &str = "line1.plan.rows";
const PATH: &str = "/api/v1/values/line1.plan.rows";

// 模擬 PLC が応答した後、指定した 1401 だけを Hub へ返さずに切断する。
// 接続はワード列だけなのでフレームごとに要求と応答が必ず対になる。
async fn frame(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; 13];
    stream.read_exact(&mut data).await?;
    let body = usize::from(u16::from_le_bytes([data[11], data[12]]));
    data.resize(13 + body, 0);
    stream.read_exact(&mut data[13..]).await?;
    Ok(data)
}

async fn relay(listener: TcpListener, addr: SocketAddr, loss: tokio::sync::oneshot::Receiver<()>) {
    let mut loss = loss;
    let mut armed = false;
    loop {
        let (mut hub, _) = listener.accept().await.unwrap();
        let mut device = TcpStream::connect(addr).await.unwrap();
        while let Ok(request) = frame(&mut hub).await {
            device.write_all(&request).await.unwrap();
            let response = frame(&mut device).await.unwrap();
            if request.get(15..17) == Some(&[1, 20][..]) {
                if armed {
                    return;
                }
                armed = loss.try_recv().is_ok();
            }
            if hub.write_all(&response).await.is_err() {
                break;
            }
        }
    }
}

async fn audit(pool: &sqlx::SqlitePool, correlation: &str, expected: &str, reply: &Value) {
    let audits:Vec<(String,String,String,i64)>=sqlx::query_as(
        "SELECT external_name_snapshot,result,detail,word_pending FROM hub_write_audit WHERE correlation_id=?"
    ).bind(correlation).fetch_all(pool).await.unwrap();
    assert_eq!(audits.len(), 1);
    let (name, result, detail, pending) = &audits[0];
    assert_eq!(name, NAME);
    assert_eq!(result, expected);
    assert_eq!(*pending, 0);
    let detail: Value = serde_json::from_str(detail).unwrap();
    for field in [
        "offset",
        "wordCount",
        "confirmedWords",
        "rejectedWords",
        "unknownWords",
        "unsentWords",
    ] {
        assert_eq!(
            detail[field],
            reply.get(field).cloned().unwrap_or(json!(0)),
            "{field}"
        );
    }
    assert!(detail.get("values").is_none());
}

// 製品は受付から 100 ms 以内にブローカーが始められないと、何も送らずに
// word_block_busy を返す。遅い CI では超えるので、その応答だけをやり直す。
// 監査は correlation_id ごとに 1 行なので、やり直しごとに別の ID を使う。
// 戻り値は、最後の応答、その回の correlation_id、busy だった回の ID と応答。
// 無応答は書けたか分からないので、再送せずに落とす。
async fn retry_busy(
    words: usize,
    correlation: &str,
    sent: impl Fn() -> usize,
    mut send: impl AsyncFnMut(String) -> (u16, Value),
) -> (u16, Value, String, Vec<(String, Value)>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut id = correlation.to_owned();
    let mut busy = Vec::new();
    loop {
        let before = sent();
        // 8192 語（9 フレーム）の書込みが遅い CI でも誤って落ちない長さ。
        let limit = tokio::time::Instant::now() + Duration::from_secs(30);
        let (status, reply) = tokio::time::timeout_at(limit, send(id.clone()))
            .await
            .expect("HTTP の応答が無い");
        if status != 503 || reply["error"] != "word_block_busy" {
            return (status, reply, id, busy);
        }
        assert_eq!(reply["confirmedWords"], 0, "{reply}");
        assert_eq!(reply["unsentWords"], words, "{reply}");
        assert_eq!(sent(), before, "busy なのに送信した");
        assert!(
            tokio::time::Instant::now() < deadline,
            "word_block_busy が続く: {reply}"
        );
        busy.push((id, reply));
        tokio::time::sleep(Duration::from_millis(100)).await;
        id = format!("{correlation}-retry{}", busy.len());
    }
}

async fn post_unless_busy(
    addr: SocketAddr,
    key: &str,
    sim: &Simulator,
    pool: &sqlx::SqlitePool,
    offset: u32,
    values: &[u16],
    correlation: &str,
) -> (u16, Value, String) {
    let (status, reply, id, busy) = retry_busy(
        values.len(),
        correlation,
        || sim.write_command_count(),
        async |id| {
            let body = json!({"offset":offset,"values":values,"correlation_id":id});
            http(addr, "POST", PATH, Some(key), Some(body)).await
        },
    )
    .await;
    for (id, reply) in busy {
        audit(pool, &id, "failed", &reply).await;
    }
    (status, reply, id)
}

fn busy_reply() -> (u16, Value) {
    let reply = json!({"error":"word_block_busy","confirmedWords":0,"unsentWords":2});
    (503, reply)
}

#[tokio::test(start_paused = true)]
async fn retry_busy_uses_a_new_id_and_returns_the_successful_one() {
    let mut ids = Vec::new();
    let (status, _, id, busy) = retry_busy(
        2,
        "c",
        || 0,
        async |id| {
            ids.push(id);
            if ids.len() == 1 {
                busy_reply()
            } else {
                (200, json!({}))
            }
        },
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(ids, ["c", "c-retry1"]);
    assert_eq!(id, "c-retry1");
    assert_eq!(busy.len(), 1);
    assert_eq!(busy[0].0, "c");
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "word_block_busy が続く")]
async fn retry_busy_gives_up_at_the_deadline() {
    retry_busy(2, "c", || 0, async |_| busy_reply()).await;
}

#[tokio::test(start_paused = true)]
async fn retry_busy_does_not_resend_after_502() {
    let mut calls = 0;
    let (status, ..) = retry_busy(
        2,
        "c",
        || 0,
        async |_| {
            calls += 1;
            (502, json!({"error":"word_write_failed"}))
        },
    )
    .await;
    assert_eq!((status, calls), (502, 1));
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "HTTP の応答が無い")]
async fn retry_busy_does_not_resend_without_a_reply() {
    let mut calls = 0;
    retry_busy(
        2,
        "c",
        || 0,
        async |_| {
            calls += 1;
            assert_eq!(calls, 1, "再送した");
            std::future::pending().await
        },
    )
    .await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "busy なのに送信した")]
async fn retry_busy_fails_if_busy_reply_sent_a_frame() {
    let count = std::cell::Cell::new(0);
    retry_busy(
        2,
        "c",
        || count.get(),
        async |_| {
            count.set(count.get() + 1);
            busy_reply()
        },
    )
    .await;
}

async fn start_hub(
    dir: &tempfile::TempDir,
) -> (
    banto_hub_core::runtime::RunningHub,
    sqlx::SqlitePool,
    String,
) {
    let db_path = dir.path().join("registry.sqlite3");
    let pool = init_db(&db_path).await.unwrap();
    let key = common::published_key(&pool, "leaps", &[]).await.0;
    let hub = HubRuntime::start(HubConfig {
        drivers: common::hub_drivers(),
        db_path: db_path.to_string_lossy().into_owned(),
        port_override: Some(0),
        bind_override: Some("127.0.0.1".into()),
        data_dir_override: Some(dir.path().join("data")),
        profile_id: "word-blocks".into(),
        host_kind: HubHostKind::Console,
        skip_profile_lock: true,
        default_tls: None,
    })
    .await
    .unwrap();
    (hub, pool, key)
}

#[tokio::test]
async fn word_block_roundtrip_and_audit_on_native_slmp() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, pool, key) = start_hub(&dir).await;
    let addr = hub.local_addr();
    let sim = Simulator::start().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arm, loss) = tokio::sync::oneshot::channel();
    let relay = tokio::spawn(relay(listener, sim.addr, loss));
    let (status, grant) = http(addr, "POST", "/api/auth/grant/localAdmin", None, None).await;
    assert_eq!(status, 200);
    let admin = grant["token"].as_str();
    for (route, body, expected) in [
        (
            "/api/plc-connections",
            json!({"name":"line1","protocol":"slmp","enabled":true,
            "simulation":false,"settings":{"host":"127.0.0.1","port":port,"cpu_type":"R","word_order":"low_high"}}),
            200,
        ),
        (
            "/api/word-blocks",
            json!({"name":NAME,"connection":"line1","address":"ZR100000","wordCount":320016,"writable":true}),
            201,
        ),
        ("/api/collection/start", json!({}), 200),
        ("/api/write-control/enable", json!({}), 200),
    ] {
        let (status, response) = http(addr, "POST", route, admin, Some(body)).await;
        assert_eq!(status, expected, "{route}: {response}");
    }
    let probe = format!("{PATH}/read-now?offset=0&wordCount=1");
    assert!(
        wait_until(Duration::from_secs(5), || async {
            http(addr, "GET", &probe, Some(&key), None).await.0 == 200
        })
        .await,
        "ワード列だけの接続が起動しなかった"
    );
    for (offset, count, frames) in [
        (319984u32, 32u32, 1),
        (16, 128, 1),
        (1024, 960, 1),
        (4096, 961, 2),
        (32768, 8192, 9),
    ] {
        let values: Vec<_> = (0..count).map(|i| u16::MAX - i as u16).collect();
        let before = sim.write_command_count();
        let (status, reply, correlation) = post_unless_busy(
            addr,
            &key,
            &sim,
            &pool,
            offset,
            &values,
            &format!("plan-{count}"),
        )
        .await;
        assert_eq!(status, 200, "{reply}");
        assert_eq!(reply["confirmedWords"], count);
        assert_eq!(sim.write_command_count(), before + frames);
        let start = 100000 + offset;
        for (i, v) in values.iter().enumerate() {
            assert_eq!(sim.get_word(SlmpDevice::ZR, start + i as u32), *v);
        }
        assert_eq!(sim.get_word(SlmpDevice::ZR, start - 1), 0);
        assert_eq!(sim.get_word(SlmpDevice::ZR, start + count), 0);
        let (status, body) = http(
            addr,
            "GET",
            &format!("{PATH}/read-now?offset={offset}&wordCount={count}"),
            Some(&key),
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["values"], json!(values));
        audit(&pool, &correlation, "ok", &reply).await;
    }
    let before = sim.write_command_count();
    let mut invalid_last = vec![1; 961];
    invalid_last[960] = 65536;
    for invalid in [
        json!({"offset":0,"values":vec![1;8193]}),
        json!({"offset":319056,"values":vec![1;961]}),
        json!({"offset":0,"values":invalid_last}),
        json!({"offset":320015,"values":[1,2]}),
        json!({"offset":0,"values":[]}),
        json!({"offset":0,"values":[1,65536]}),
    ] {
        let (status, body) = http(addr, "POST", PATH, Some(&key), Some(invalid)).await;
        assert_eq!(status, 422, "{body}");
    }
    assert_eq!(sim.write_command_count(), before);
    let mut arm = Some(arm);
    for (offset, correlation, result) in
        [(8192u32, "refusal", "failed"), (16384, "lost", "uncertain")]
    {
        let start = 100000 + offset;
        let lost = correlation == "lost";
        if lost {
            arm.take().unwrap().send(()).unwrap()
        } else {
            sim.inject_end_code(SlmpDevice::ZR, start + 960, 0xc051)
        }
        let before = sim.write_command_count();
        let (status, reply, sent_as) =
            post_unless_busy(addr, &key, &sim, &pool, offset, &[77; 2048], correlation).await;
        assert_eq!(status, 502, "{reply}");
        assert_eq!(reply["confirmedWords"], 960);
        assert_eq!(reply["unknownWords"], if lost { 960 } else { 0 });
        assert_eq!(reply["rejectedWords"], if lost { 0 } else { 960 });
        assert_eq!(reply["unsentWords"], 128);
        assert_eq!(sim.write_command_count(), before + 2);
        assert_eq!(sim.get_word(SlmpDevice::ZR, start + 959), 77);
        assert_eq!(
            sim.get_word(SlmpDevice::ZR, start + 960),
            if lost { 77 } else { 0 }
        );
        assert_eq!(sim.get_word(SlmpDevice::ZR, start + 1920), 0);
        audit(&pool, &sent_as, result, &reply).await;
    }
    relay.await.unwrap();
    hub.shutdown().await;
    pool.close().await;
    sim.stop();
}

// A fresh marker in the simulator ties the test to a real collection tick.
// The group's first attempt may be Bad while the broker connects.
async fn sampled_group(addr: SocketAddr, key: &str) -> Option<(i64, u64, u64)> {
    let (status, body) = http(
        addr,
        "GET",
        "/api/v1/values?tags=line1.fast.alive,line1.fast.marker",
        Some(key),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let values = body["values"].as_array().unwrap();
    assert_eq!(values.len(), 2);
    let get = |name: &str| values.iter().find(|v| v["tag"] == name).unwrap();
    let alive = get("line1.fast.alive");
    let marker = get("line1.fast.marker");
    if alive["q"] != "good" || marker["q"] != "good" {
        return None;
    }
    assert_eq!(alive["t"], marker["t"], "mixed collection ticks: {body}");
    Some((
        alive["t"].as_i64().unwrap(),
        alive["v"].as_f64().unwrap() as u64,
        marker["v"].as_f64().unwrap() as u64,
    ))
}

async fn write_heartbeat(addr: SocketAddr, key: &str, word: u16) {
    let (status, body) = http(
        addr,
        "POST",
        "/api/v1/values/line1.fast.alive",
        Some(key),
        Some(json!({"v":word})),
    )
    .await;
    assert_eq!(status, 200, "heartbeat: {body}");
}

async fn start_shared_collection(addr: SocketAddr, port: u16) {
    let (status, grant) = http(addr, "POST", "/api/auth/grant/localAdmin", None, None).await;
    assert_eq!(status, 200);
    let admin = grant["token"].as_str().unwrap();
    let post = async |path: &str, body: Value, expected: u16| {
        let (status, reply) = http(addr, "POST", path, Some(admin), Some(body)).await;
        assert_eq!(status, expected, "{path}: {reply}");
        reply
    };
    let connection = post(
        "/api/plc-connections",
        json!({
            "name":"line1","protocol":"slmp","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":port,"cpu_type":"R","word_order":"low_high"}
        }),
        200,
    )
    .await;
    let group = post(
        "/api/collection-groups",
        json!({
            "name":"fast","plcConnectionId":connection["id"],"periodMs":1000
        }),
        200,
    )
    .await;
    for (name, address, kind) in [("alive", "D0", "heartbeat"), ("marker", "D1", "normal")] {
        post(
            "/api/tags",
            json!({
                "collectionGroupId":group["id"],"name":name,"address":address,
                "dataType":"u16","enabled":true,"writable":kind=="heartbeat","writeKind":kind
            }),
            200,
        )
        .await;
    }
    post("/api/word-blocks",json!({
        "name":NAME,"connection":"line1","address":"ZR100000","wordCount":320016,"writable":true,
        "timing":{"deadlineMs":2000,"reserveMs":200,"stepMs":35}
    }),201).await;
    post("/api/collection/start", json!({}), 200).await;
    post("/api/write-control/enable", json!({}), 200).await;
}

#[tokio::test]
async fn delayed_collection_reply_does_not_shift_the_next_word_read_cutoff() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, pool, key) = start_hub(&dir).await;
    let addr = hub.local_addr();
    let sim = Simulator::start().await;
    sim.set_word(SlmpDevice::D, 1, 11);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let device_addr = sim.addr;
    let (sent, delayed) = tokio::sync::oneshot::channel();
    let relay = tokio::spawn(async move {
        let (mut hub, _) = listener.accept().await.unwrap();
        let mut device = TcpStream::connect(device_addr).await.unwrap();
        let mut first = Some(sent);
        while let Ok(request) = frame(&mut hub).await {
            device.write_all(&request).await.unwrap();
            let response = frame(&mut device).await.unwrap();
            // Only the first collection read (0401, D0/D1) is delayed.
            if request.get(15..17) == Some(&[1, 4][..]) {
                if let Some(sent) = first.take() {
                    tokio::time::sleep(Duration::from_millis(510)).await;
                    sent.send(tokio::time::Instant::now()).unwrap();
                }
            }
            hub.write_all(&response).await.unwrap();
        }
    });
    start_shared_collection(addr, port).await;
    let released = tokio::time::timeout(Duration::from_secs(5), delayed)
        .await
        .unwrap()
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || async {
            matches!(sampled_group(addr, &key).await, Some((_, _, 11)))
        })
        .await
    );
    write_heartbeat(addr, &key, 1).await;
    // 9 steps (480 words each): 9 × 35 ms + 200 ms reserve = 515 ms. A cutoff
    // wrongly based on the reply time would admit this until 485 ms after it.
    // The scheduled next collection is at most 490 ms away; less the 200 ms
    // reserve that is 290 ms < 315 ms, so the correct answer is always busy.
    let path = format!("{PATH}/read-now?offset=0&wordCount=4320");
    let before = sim.read_command_count();
    let (status, busy) = http(addr, "GET", &path, Some(&key), None).await;
    assert_eq!(status, 503, "{busy}");
    assert_eq!(busy["error"], "word_block_busy");
    assert!(
        released.elapsed() < Duration::from_millis(485),
        "missed the regression window"
    );
    assert_eq!(sim.read_command_count(), before);
    // Same request and permissions, with an undelayed tick.
    sim.set_word(SlmpDevice::D, 1, 22);
    assert!(
        wait_until(Duration::from_secs(3), || async {
            matches!(sampled_group(addr, &key).await, Some((_, 1, 22)))
        })
        .await
    );
    write_heartbeat(addr, &key, 2).await;
    let (status, reply) = http(addr, "GET", &path, Some(&key), None).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["values"].as_array().unwrap().len(), 4320);
    hub.shutdown().await;
    relay.abort();
    pool.close().await;
    sim.stop();
}

#[tokio::test]
async fn shared_word_read_waits_for_next_tick_without_blocking_heartbeat() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, pool, key) = start_hub(&dir).await;
    let addr = hub.local_addr();
    let sim = Simulator::start().await;
    sim.set_word(SlmpDevice::ZR, 100000, 123);
    sim.set_word(SlmpDevice::ZR, 108191, 456);
    start_shared_collection(addr, sim.addr.port()).await;
    assert!(
        wait_until(Duration::from_secs(6), || async {
            sampled_group(addr, &key).await.is_some()
        })
        .await
    );
    // 生存信号がまだ一度も成功していないので、書込みは時刻によらず busy になる。
    let before = sim.write_command_count();
    let body = json!({"offset":0,"values":[1,2],"correlation_id":"busy-write"});
    let (status, busy) = http(addr, "POST", PATH, Some(&key), Some(body)).await;
    assert_eq!(status, 503, "{busy}");
    assert_eq!(busy["error"], "word_block_busy");
    assert_eq!(busy["confirmedWords"], 0, "{busy}");
    assert_eq!(busy["unsentWords"], 2, "{busy}");
    assert_eq!(sim.write_command_count(), before);
    audit(&pool, "busy-write", "failed", &busy).await;
    sim.set_word(SlmpDevice::D, 1, 11);
    let first = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if let Some((t, _, 11)) = sampled_group(addr, &key).await {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    write_heartbeat(addr, &key, 1).await;
    // 18 × 35 ms + 200 ms leaves only 170 ms after a fresh 1 s tick.
    // Enter well past that boundary, with ample time before the next tick.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let path = format!("{PATH}/read-now?offset=0&wordCount=8192");
    let before = sim.read_command_count();
    let (status, busy) = http(addr, "GET", &path, Some(&key), None).await;
    assert_eq!(status, 503, "{busy}");
    assert_eq!(busy["error"], "word_block_busy");
    assert_eq!(sim.read_command_count(), before);
    let waiting_path = format!("{path}&waitMs=1500");
    let read = http(addr, "GET", &waiting_path, Some(&key), None);
    tokio::pin!(read);
    tokio::select! {
        early=&mut read=>panic!("read returned before heartbeat: {}",early.0),
        _=async{
            tokio::time::sleep(Duration::from_millis(80)).await;
            sim.set_word(SlmpDevice::D,1,22);
            write_heartbeat(addr,&key,2).await;
            assert_eq!(sim.get_word(SlmpDevice::D,0),2);
        }=>{}
    }
    let (status, body) = tokio::time::timeout(Duration::from_secs(4), &mut read)
        .await
        .unwrap();
    assert_eq!(status, 200, "{body}");
    let words = body["values"].as_array().unwrap();
    assert_eq!(words.len(), 8192);
    assert_eq!(words[0], 123);
    assert_eq!(words[8191], 456);
    let (next, alive, marker) = sampled_group(addr, &key).await.unwrap();
    assert!(next > first);
    assert_eq!((alive, marker), (2, 22));
    hub.shutdown().await;
    pool.close().await;
    sim.stop();
}
