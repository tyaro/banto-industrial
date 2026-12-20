//! #678 条件6。1 要求 1 ノードの相手で、2 件目を受け取った直後に線を切る。
use super::*;
use banto_driver_conformance::proxy::FaultProxy;
use futures_util::FutureExt;
use std::num::NonZeroUsize;

async fn wait_for_setpoint(app: &TestApp, key: &str, expected: f64) {
    assert!(
        wait_until(Duration::from_secs(10), || async {
            let (status, body) =
                get_json(&app.router, "/api/v1/values/Ua.Cell.Setpoint/read-now", key).await;
            status == StatusCode::OK && body["q"] == "good" && body["v"] == expected
        })
        .await,
        "Setpoint が {expected} で読み取れること"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_write_audits_each_node_and_never_replays_after_reconnect() {
    let app = test_app("opcua-split").await;
    // 発見時に返るポートもプロキシ経由になるよう、別の loopback に同じ番号で bind。
    let (relay, upstream) = ua::relay().await;
    let proxy = FaultProxy::start(relay).await.unwrap();
    let port = proxy.local_addr().port();
    let server = ua::TestServer::start_with(
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
        port,
        NonZeroUsize::new(1),
    )
    .await;
    *upstream.lock().unwrap() = Some(server.addr());
    // 切断直後の単票書き込みまで、次の周期読取で切断を検知させない。
    let key = register(
        &app,
        &format!("opc.tcp://127.0.0.1:{port}/"),
        60_000,
        &[
            ("Setpoint", &ua::tag("Setpoint"), "f64"),
            ("Hold", &ua::tag("Hold"), "i16"),
            ("Level", &ua::tag("Level"), "i16"),
        ],
    )
    .await;
    app.commit_and_start().await;
    wait_for_setpoint(&app, &key, 0.0).await;
    let connections = proxy.accept_count();
    let batch = v1_post(
        &app.router,
        "/api/v1/values/batch",
        &key,
        json!({"writes": [
            {"tag":"Ua.Cell.Setpoint","v":1.25},
            {"tag":"Ua.Cell.Hold","v":5},
            {"tag":"Ua.Cell.Level","v":7}
        ]}),
    );
    let ((status, body), ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(batch, async {
            server.hold.entered.notified().await;
            proxy.close_all().await;
        })
    })
    .await
    .expect("2 件目の応答前に切断");
    assert_eq!(status, StatusCode::OK, "{body}");
    let writes = body["writes"].as_array().unwrap();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0]["ok"], true, "{body}");
    assert_eq!(writes[1]["error"], "write_uncertain", "{body}");
    assert_eq!(writes[2]["error"], "write_failed", "{body}");
    assert_eq!(proxy.accept_count(), connections);
    let level = "/api/v1/values/Ua.Cell.Level";
    let (status, body) = v1_post(&app.router, level, &key, json!({"v":8})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"], "write_failed", "{body}");

    let (status, audit) = admin_post(
        &app.router,
        "/api/write-audit/list",
        &app.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{audit}");
    let rows = audit["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{audit}");
    for (tag, value, result) in [
        ("Ua.Cell.Setpoint", 1.25, "ok"),
        ("Ua.Cell.Hold", 5.0, "uncertain"),
        ("Ua.Cell.Level", 7.0, "failed"),
        // §3。切断が判明したセッションへの次の単票も未送信。
        ("Ua.Cell.Level", 8.0, "failed"),
    ] {
        assert!(
            rows.iter().any(|r| r["externalNameSnapshot"] == tag
                && r["valueRequested"] == value
                && r["result"] == result),
            "{tag} {value}: {audit}"
        );
    }
    wait_for_setpoint(&app, &key, 1.25).await;
    assert!(proxy.accept_count() > connections);
    let (status, body) = v1_post(&app.router, level, &key, json!({"v":9})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Hold は最初の処理をまだ解放していない。再送なら再度 entered が届く。
    assert!(server.hold.entered.notified().now_or_never().is_none());
    assert_eq!(
        *server.writes.lock().unwrap(),
        vec![
            ("Setpoint".to_owned(), MappedValue::Double(1.25)),
            ("Level".to_owned(), MappedValue::Int16(9))
        ]
    );
    server.hold.release.notify_one();
    app.controller.stop().await;
    server.stop().await;
}
