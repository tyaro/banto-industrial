//! #1670: `POST /api/v1/values/read-now` を、模擬 PLC の手前の中継で実際の SLMP の
//! フレームとして確かめる。読むタグは無効にして収集から外し、収集は離れた番地の 1 点だけに
//! するので、[`COLLECTED`] 以外の 0401 はこの口が送ったもの。
use super::sequence::Relay;
use super::*;

const PATH: &str = "/api/v1/values/read-now";
const COLLECTED: u32 = 500;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mode_is_read_in_one_frame_and_distant_tags_in_none() {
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

    for other in [far, coil] {
        let body = json!({ "tags": [auto, other] });
        let (status, reply) = v1_post(&app.router, PATH, &key, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["error"], "not_one_request");
    }
    assert_eq!(frames().len(), 2, "nothing is sent for distant tags");

    // PLC が断れば全件の失敗で、原因は 1 件に決まらない。
    sim.inject_end_code(SlmpDevice::D, 100, 0xC051);
    let (status, reply) = v1_post(&app.router, PATH, &key, mode).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
    assert_eq!(reply["error"], "read_failed");
    assert!(reply.get("tag").is_none() && reply.get("values").is_none());
    assert_eq!(frames().len(), 3);
    sim.stop();
}
