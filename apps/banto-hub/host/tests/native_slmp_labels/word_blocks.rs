//! #1583: ワード列だけの接続。切断通知を含む実際の HTTP 経路を通す。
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

#[tokio::test]
async fn word_block_roundtrip_and_audit_on_native_slmp() {
    let dir = tempfile::tempdir().unwrap();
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
        let correlation = format!("plan-{count}");
        let before = sim.write_command_count();
        let (status, reply) = http(
            addr,
            "POST",
            PATH,
            Some(&key),
            Some(json!({
                "offset":offset,"values":values,"correlation_id":correlation
            })),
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
        let (status, reply) = http(
            addr,
            "POST",
            PATH,
            Some(&key),
            Some(json!({
                "offset":offset,"values":vec![77;2048],"correlation_id":correlation
            })),
        )
        .await;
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
        audit(&pool, correlation, result, &reply).await;
    }
    relay.await.unwrap();
    hub.shutdown().await;
    pool.close().await;
    sim.stop();
}
