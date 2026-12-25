//! #1668: `POST /api/v1/values/write-together` を、模擬 PLC の手前の中継で実際の SLMP の
//! フレームとして確かめる。この口だけが 0403 と 1402 を使う(収集は 0401)。
use super::sequence::{audits, Relay, RANDOM_READ, RANDOM_WRITE};
use super::*;
use banto_tagclient::{
    Endpoint, RequestedValue, RestClient, SecretApiKey, TogetherOutcome, TogetherReport,
    WriteOptions,
};
use tokio::net::TcpListener;
// 0403・1402 に答える方の模擬 PLC(`super` のものは 0401・1401 とラベルだけ)。
use banto_plc::slmp::simulator::Simulator;

const PATH: &str = "/api/v1/values/write-together";

struct Scene {
    app: TestApp,
    sim: Simulator,
    relay: Relay,
    key: String,
    group: String,
}

/// 離れた番地の REAL・ワードの中のビット・そのワード・M と、2 件で 1402 の上限を超える文字列。
async fn scene(label: &str) -> Scene {
    let app = test_app(label).await;
    let sim = Simulator::start().await;
    // 書くビット(D300.3・M100)の周りは、立っているビットと寝ているビットを混ぜる。
    sim.set_word(SlmpDevice::D, 300, 0x00F0);
    sim.set_bit(SlmpDevice::M, 99, true);
    sim.set_bit(SlmpDevice::M, 111, true);
    let relay = Relay::start(sim.addr).await;
    let (group_id, group) = setup_connection(&app, "line1", relay.port).await;
    let tags = TagService::new(app.pool.clone());
    for (name, address, data_type) in [
        ("mv", "D200", "f32"),
        ("trkf", "D300.3", "bit"),
        ("status", "D300", "u16"),
        ("coil", "M100", "bit"),
        ("text1", "D1000", "string"),
        ("text2", "D2000", "string"),
    ] {
        tags.create(TagInput {
            string_length: (data_type == "string").then_some(100),
            ..tag_input(name, group_id, address, data_type, true, true)
        })
        .await
        .unwrap();
    }
    app.commit_and_start().await;
    app.write_control.enable();
    let (key, _) = common::published_key(&app.pool, "writer", &[]).await;
    let scene = Scene {
        app,
        sim,
        relay,
        key,
        group,
    };
    let probe = format!("/api/v1/values/{}/read-now", scene.tag("mv"));
    tokio::time::timeout(Duration::from_secs(20), async {
        while v1_get_status(&scene.app.router, &probe, &scene.key).await != StatusCode::OK {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session connects");
    scene
}

async fn v1_get_status(router: &Router, path: &str, bearer: &str) -> StatusCode {
    let request = HttpRequest::get(path)
        .header("Authorization", format!("Bearer {bearer}"))
        .body(Body::empty())
        .unwrap();
    router.clone().oneshot(request).await.unwrap().status()
}

impl Scene {
    fn tag(&self, name: &str) -> String {
        format!("line1.{}.{name}", self.group)
    }

    fn body(&self, writes: &[(&str, Value)]) -> Value {
        let writes: Vec<Value> = writes
            .iter()
            .map(|(name, v)| json!({ "tag": self.tag(name), "v": v }))
            .collect();
        json!({ "writes": writes, "correlation_id": "job-1" })
    }

    async fn write(&self, writes: &[(&str, Value)]) -> Value {
        let body = self.body(writes);
        let (status, reply) = v1_post(&self.app.router, PATH, &self.key, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply
    }

    fn real(&self) -> f32 {
        let word = |number| u32::from(self.sim.get_word(SlmpDevice::D, number));
        f32::from_bits(word(200) | word(201) << 16)
    }

    /// 全件の監査が `result` で確定していること。
    async fn assert_audits(&self, count: usize, result: &str) {
        let audits = audits(&self.app.pool).await;
        assert_eq!(audits.len(), count, "{audits:?}");
        assert!(audits.iter().all(|(r, _)| r == result), "{audits:?}");
    }
}

/// REAL とワードの中のビット: 書込みは 1402 のちょうど 1 フレームで、ほかのビットは残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_and_a_bit_in_a_word_go_in_one_write_frame() {
    let scene = scene("together-real-bit").await;
    let reply = scene
        .write(&[("mv", json!(42.5)), ("trkf", json!(true))])
        .await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert!(reply.get("error").is_none());
    let writes = reply["writes"].as_array().unwrap();
    assert_eq!(writes[0]["tag"], scene.tag("mv"));
    assert_eq!(writes[1]["tag"], scene.tag("trkf"));
    assert!(writes.iter().all(|w| w["audit_id"].is_i64()));
    // 1 ワード(書き戻し)と 1 ダブルワード。前後の読取りは別の要求。
    assert_eq!(scene.relay.random_writes(), [(1, 1)]);
    assert_eq!(scene.relay.random_reads(), [(1, 0), (1, 0)]);
    assert!(scene.relay.writes().is_empty());
    assert_eq!(scene.real(), 42.5);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 300), 0x00F8);
    scene.assert_audits(2, "ok").await;
    scene.sim.stop();
}

/// ビットデバイスとワードの混在: 16 点を読んで書き戻し、残りの 15 点は変えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bit_device_and_a_word_go_in_one_write_frame() {
    let scene = scene("together-coil").await;
    let reply = scene
        .write(&[("coil", json!(true)), ("status", json!(7))])
        .await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert_eq!(scene.relay.random_writes(), [(2, 0)]);
    assert!(scene.relay.writes().is_empty());
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 300), 7);
    let on: Vec<u32> = (96..112)
        .filter(|&n| scene.sim.get_bit(SlmpDevice::M, n))
        .collect();
    assert_eq!(on, [99, 100, 111]);
    scene.sim.stop();
}

/// 1 回にまとまらない組と、書く範囲が重なる組は、何も送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_set_that_does_not_fit_or_overlaps_sends_nothing() {
    let scene = scene("together-refused").await;
    let long = [("text1", json!("A")), ("text2", json!("B"))];
    let reply = scene.write(&long).await;
    assert_eq!(reply["outcome"], "rejected", "{reply}");
    assert_eq!(reply["error"], "not_one_request");
    let overlap = [("status", json!(1)), ("trkf", json!(true))];
    let reply = scene.write(&overlap).await;
    assert_eq!(reply["outcome"], "rejected", "{reply}");
    assert!(reply.get("error").is_none());
    for entry in reply["writes"].as_array().unwrap() {
        assert_eq!(entry["error"], "write_failed");
        assert!(entry["detail"].as_str().unwrap().contains("重なって"));
    }
    assert!(scene.relay.random_reads().is_empty() && scene.relay.random_writes().is_empty());
    assert_eq!(scene.sim.write_command_count(), 0);
    scene.assert_audits(4, "failed").await;
    scene.sim.stop();
}

/// PLC が一部だけ反映して異常を返した: 全件 `uncertain` で、終了コードが分かる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_end_code_on_the_write_is_uncertain_for_every_item() {
    let scene = scene("together-end-code").await;
    scene.sim.fail_next_random_write_after(1, 0xC051);
    let reply = scene
        .write(&[("mv", json!(42.5)), ("trkf", json!(true))])
        .await;
    assert_eq!(reply["outcome"], "uncertain", "{reply}");
    assert_eq!(reply["error"], "plc_error");
    let detail = reply["detail"].as_str().unwrap();
    assert!(detail.to_uppercase().contains("C051"), "{detail}");
    let landed = [
        scene.real() == 42.5,
        scene.sim.get_word(SlmpDevice::D, 300) == 0x00F8,
    ];
    assert_eq!(landed.iter().filter(|l| **l).count(), 1, "{landed:?}");
    assert_eq!(scene.relay.random_writes().len(), 1, "never resent");
    scene.assert_audits(2, "uncertain").await;
    scene.sim.stop();
}

/// 書込みの応答が来ない: `uncertain` で、送り直さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_answer_to_the_write_is_uncertain() {
    let scene = scene("together-lost").await;
    let (held, _release) = scene.relay.hold(RANDOM_WRITE);
    let reply = scene
        .write(&[("mv", json!(42.5)), ("trkf", json!(true))])
        .await;
    held.await.unwrap();
    assert_eq!(reply["outcome"], "uncertain", "{reply}");
    assert_eq!(reply["error"], "write_uncertain");
    assert_eq!(scene.relay.random_writes().len(), 1);
    scene.assert_audits(2, "uncertain").await;
    scene.sim.stop();
}

/// 前の読取りの応答を待つ間に受付を停止して再開しても、前の要求としては書かない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_and_resume_during_the_read_sends_no_write() {
    let scene = scene("together-stop").await;
    let (held, release) = scene.relay.hold(RANDOM_READ);
    let writes = [("mv", json!(42.5)), ("trkf", json!(true))];
    let stop = async {
        tokio::time::timeout(Duration::from_secs(10), held)
            .await
            .expect("the read reaches the device")
            .unwrap();
        scene.app.write_control.disable();
        scene.app.write_control.enable();
        release.notify_one();
    };
    let (reply, ()) = tokio::join!(scene.write(&writes), stop);
    assert_eq!(reply["outcome"], "rejected", "{reply}");
    assert_eq!(reply["error"], "writes_disabled");
    assert_eq!(scene.relay.random_reads().len(), 1);
    assert_eq!(scene.sim.write_command_count(), 0);
    scene.assert_audits(2, "failed").await;
    scene.sim.stop();
}

/// 前の読取りの途中で呼び手が切れても、書込みと監査の確定は最後まで進む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_that_goes_away_does_not_stop_the_write_or_its_audit() {
    let scene = scene("together-caller-gone").await;
    let (held, release) = scene.relay.hold(RANDOM_READ);
    let body = scene.body(&[("mv", json!(42.5)), ("trkf", json!(true))]);
    let (router, key) = (scene.app.router.clone(), scene.key.clone());
    let caller = tokio::spawn(async move { v1_post(&router, PATH, &key, body).await });
    tokio::time::timeout(Duration::from_secs(10), held)
        .await
        .expect("the read reaches the device")
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    release.notify_one();
    // 行は `failed` の仮置きで作られる。
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let audits = audits(&scene.app.pool).await;
            if audits.len() == 2 && audits.iter().all(|(result, _)| result == "ok") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("every audit row settles");
    scene.assert_audits(2, "ok").await;
    assert_eq!(scene.real(), 42.5);
    assert_eq!(scene.relay.random_writes(), [(1, 1)]);
    scene.sim.stop();
}

/// 実物の Hub の応答を SDK(`write_together`)が読めること。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sdk_writes_tags_together() {
    let scene = scene("together-sdk").await;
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
    assert!(client
        .fetch_status()
        .await
        .unwrap()
        .supports_write_together());
    let [mv, trkf, status] = ["mv", "trkf", "status"].map(|name| scene.tag(name));
    let catalog = client.fetch_catalog().await.unwrap();
    for name in [&mv, &trkf] {
        let tag = catalog.tags.iter().find(|t| t.external_name == *name);
        assert!(tag.unwrap().write_together, "{name}");
    }
    let audited = |report: &TogetherReport| report.writes().iter().all(|w| w.audit_id().is_some());
    let options = WriteOptions::default().with_correlation_id("job-1");
    let real_and_bit = [
        (mv.as_str(), RequestedValue::Num(42.5)),
        (trkf.as_str(), RequestedValue::Bool(true)),
    ];

    // 口の無い Hub では単票の口(`/values/{tag}`)に当たる。形が合わず、何も書かれない。
    let old = json!({ "writes": [{ "tag": mv, "v": 1.0 }] });
    let request = HttpRequest::post("/api/v1/values/write-together-absent")
        .header("Authorization", format!("Bearer {}", scene.key))
        .header("Content-Type", "application/json")
        .body(Body::from(old.to_string()))
        .unwrap();
    let response = scene.app.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(scene.sim.write_command_count(), 0);

    let report = client
        .write_together(&real_and_bit, options.clone())
        .await
        .unwrap();
    assert!(report.is_completed(), "{report:?}");
    assert!(audited(&report), "{report:?}");
    assert_eq!(scene.relay.random_writes(), [(1, 1)]);
    assert!(scene.relay.writes().is_empty());
    assert_eq!(scene.real(), 42.5);
    assert_eq!(scene.sim.get_word(SlmpDevice::D, 300), 0x00F8);

    let written = scene.sim.write_command_count();
    let overlap = [
        (status.as_str(), RequestedValue::Num(1.0)),
        (trkf.as_str(), RequestedValue::Bool(false)),
    ];
    let report = client
        .write_together(&overlap, options.clone())
        .await
        .unwrap();
    assert_eq!(report.outcome(), TogetherOutcome::Rejected, "{report:?}");
    assert_eq!(report.writes()[0].code(), Some("write_failed"));
    assert_eq!(scene.sim.write_command_count(), written);
    assert_eq!(scene.relay.random_writes().len(), 1);

    scene.sim.fail_next_random_write_after(1, 0xC051);
    let report = client
        .write_together(&real_and_bit, options.clone())
        .await
        .unwrap();
    assert_eq!(report.outcome(), TogetherOutcome::Uncertain, "{report:?}");
    assert_eq!(report.code(), Some("plc_error"));
    assert!(audited(&report), "{report:?}");
    assert_eq!(scene.relay.random_writes().len(), 2, "never resent");

    server.abort();
    scene.sim.stop();
}
