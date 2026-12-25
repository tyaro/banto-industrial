//! #1670: `POST /api/v1/values/read-now` を、模擬 PLC の手前の中継で実際の SLMP の
//! フレームとして確かめる。読むタグは無効にして収集から外し、収集は離れた番地の 1 点だけに
//! するので、[`COLLECTED`] 以外の 0401 と、0403 の全部はこの口が送ったもの。
use super::sequence::Relay;
use super::*;
use banto_tagclient::{Endpoint, ErrorKind, ReadValue, RestClient, SecretApiKey};
use tokio::net::TcpListener;
// 0403 に答える方の模擬 PLC（`super` のものは 0401・1401 とラベルだけ）。
use banto_plc::slmp::simulator::Simulator;

const PATH: &str = "/api/v1/values/read-now";
const COLLECTED: u32 = 500;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tags_are_read_in_one_frame_or_in_none() {
    let app = test_app("read-together").await;
    let sim = Simulator::start().await;
    let relay = Relay::start(sim.addr).await;
    let (group_id, group) = setup_connection(&app, "line1", relay.port).await;
    let mut names = Vec::new();
    for (name, address, data_type, enabled) in [
        ("auto", "D100.0", "bit", false),
        ("man", "D100.1", "bit", false),
        ("cas", "D100.2", "bit", false),
        ("near", "D106", "u16", false),
        ("far", "D200", "u16", false),
        ("coil", "M100", "bit", false),
        ("collected", "D500", "u16", true),
    ] {
        let (_, name) = create_tag(
            &app, "line1", group_id, &group, name, address, data_type, false, enabled,
        )
        .await;
        names.push(name);
    }
    let [auto, man, cas, near, far, coil, collected] = &names[..] else {
        unreachable!()
    };
    // 2 件でダブルワード 100 点になり、0403 の上限（iQ-R で 96 点）を超える。
    for (name, address) in [("text1", "D1000"), ("text2", "D2000")] {
        TagService::new(app.pool.clone())
            .create(TagInput {
                string_length: Some(100),
                string_encoding: "utf8".into(),
                ..tag_input(name, group_id, address, "string", false, false)
            })
            .await
            .unwrap();
    }
    app.commit_and_start().await;
    let long = [1, 2].map(|i| format!("line1.{group}.text{i}"));
    let (key, _) = common::published_key(&app.pool, "reader", &[]).await;
    let probe = json!({ "tags": [collected] });
    tokio::time::timeout(Duration::from_secs(10), async {
        while v1_post(&app.router, PATH, &key, probe.clone()).await.0 != StatusCode::OK {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session connects");
    let frames = || -> Vec<(u32, u16)> {
        let mut reads = relay.reads();
        reads.retain(|(number, _)| *number != COLLECTED);
        reads
    };
    assert_eq!(frames(), []);

    sim.set_word(SlmpDevice::D, 100, 0b010);
    let mode = json!({ "tags": [cas, auto, man] });
    let (status, reply) = v1_post(&app.router, PATH, &key, mode.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let expected = json!([
        { "tag": cas, "v": false },
        { "tag": auto, "v": false },
        { "tag": man, "v": true },
    ]);
    assert_eq!(reply["values"], expected);
    assert_eq!(frames(), [(100, 1)]);

    sim.set_word(SlmpDevice::D, 106, 6);
    let body = json!({ "tags": [near, man] });
    let (status, reply) = v1_post(&app.router, PATH, &key, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["values"][0]["v"], 6.0);
    assert_eq!(frames(), [(100, 1), (100, 7)]);

    // 離れた番地とビットデバイスは、0403 のちょうど 1 フレーム。
    sim.set_word(SlmpDevice::D, 200, 2);
    sim.set_bit(SlmpDevice::M, 100, true);
    let body = json!({ "tags": [coil, far, auto, man] });
    let (status, reply) = v1_post(&app.router, PATH, &key, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let expected = json!([
        { "tag": coil, "v": true },
        { "tag": far, "v": 2.0 },
        { "tag": auto, "v": false },
        { "tag": man, "v": true },
    ]);
    assert_eq!(reply["values"], expected);
    assert_eq!(relay.random_reads(), [(3, 0)]);

    // 0403 の点数の上限も超える組は、何も送らずに断る。
    let (status, reply) = v1_post(&app.router, PATH, &key, json!({ "tags": long })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    assert_eq!(reply["error"], "not_one_request");
    assert_eq!((frames().len(), relay.random_reads().len()), (2, 1));

    // PLC が断れば全件の失敗で、原因は 1 件に決まらない。
    sim.inject_end_code(SlmpDevice::D, 100, 0xC051);
    let (status, reply) = v1_post(&app.router, PATH, &key, mode).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["error"], "read_failed");
    assert!(reply.get("tag").is_none() && reply.get("values").is_none());
    assert_eq!(frames().len(), 3);
    sim.stop();
}

/// 実物の Hub の応答を SDK（`read_tags_now`）が読めること。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sdk_reads_tags_together() {
    let app = test_app("read-together-sdk").await;
    let sim = Simulator::start().await;
    let relay = Relay::start(sim.addr).await;
    let (group_id, group) = setup_connection(&app, "line1", relay.port).await;
    let mut names = Vec::new();
    for (name, address, data_type, enabled) in [
        ("auto", "D100.0", "bit", false),
        ("far", "D200", "u16", false),
        ("coil", "M100", "bit", false),
        ("collected", "D500", "u16", true),
    ] {
        let (_, name) = create_tag(
            &app, "line1", group_id, &group, name, address, data_type, false, enabled,
        )
        .await;
        names.push(name);
    }
    let [auto, far, coil, collected] = &names[..] else {
        unreachable!()
    };
    for (name, address) in [("text1", "D1000"), ("text2", "D2000")] {
        TagService::new(app.pool.clone())
            .create(TagInput {
                string_length: Some(100),
                string_encoding: "utf8".into(),
                ..tag_input(name, group_id, address, "string", false, false)
            })
            .await
            .unwrap();
    }
    app.commit_and_start().await;
    let long = [1, 2].map(|i| format!("line1.{group}.text{i}"));
    let (key, _) = common::published_key(&app.pool, "reader", &[]).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = app.router.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = RestClient::with_request_timeout(
        Endpoint::new(format!("http://{address}")).unwrap(),
        SecretApiKey::new(key).unwrap(),
        Duration::from_secs(10),
    )
    .unwrap();
    assert!(client
        .fetch_status()
        .await
        .unwrap()
        .supports_read_together());
    tokio::time::timeout(Duration::from_secs(10), async {
        while client.read_tags_now(&[collected]).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session connects");

    sim.set_word(SlmpDevice::D, 100, 1);
    sim.set_word(SlmpDevice::D, 200, 2);
    sim.set_bit(SlmpDevice::M, 100, true);
    let read = client.read_tags_now(&[coil, far, auto]).await.unwrap();
    assert_eq!(
        read.values(),
        [
            ReadValue::Bool(true),
            ReadValue::Num(2.0),
            ReadValue::Bool(true)
        ]
    );
    assert_eq!(relay.random_reads(), [(3, 0)]);
    let bulk_reads = || relay.reads().iter().filter(|r| r.0 != COLLECTED).count();
    assert_eq!(bulk_reads(), 0);

    let kind = |names: Vec<String>| {
        let client = &client;
        async move {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            client.read_tags_now(&names).await.unwrap_err().kind()
        }
    };
    assert_eq!(kind(long.to_vec()).await, ErrorKind::ReadNotOneRequest);
    let missing = format!("line1.{group}.missing");
    assert_eq!(kind(vec![missing]).await, ErrorKind::ReadNotFound);
    assert_eq!((relay.random_reads().len(), bulk_reads()), (1, 0));

    server.abort();
    sim.stop();
}
