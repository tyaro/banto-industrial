//! #678 Hub をクライアントにして、実ドライバからループバックの OPC UA サーバーへ接続。
use super::*;
use banto_opcua_server::model::{MappedValue, Quality};
use banto_tags::ConnectionSettingsInput;
use std::net::{IpAddr, Ipv4Addr};

#[path = "opcua_client/split.rs"]
mod split;
#[path = "../../../../../crates/banto-driver-opcua/tests/common/mod.rs"]
mod ua;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

async fn register(
    app: &TestApp,
    endpoint: &str,
    period_ms: i64,
    tags: &[(&str, &str, &str)],
) -> String {
    let registry = app.manager.registry().clone();
    let conn = PlcConnectionService::with_registry(app.pool.clone(), registry.clone())
        .create_settings(ConnectionSettingsInput {
            name: "Ua".into(),
            protocol: "opcua".into(),
            enabled: true,
            simulation: false,
            settings: json!({"endpointUrl": endpoint})
                .as_object()
                .unwrap()
                .clone(),
            secrets: Default::default(),
        })
        .await
        .unwrap();
    let group = CollectionGroupService::with_registry(app.pool.clone(), registry.clone())
        .create(group_input("Cell", conn.id, period_ms))
        .await
        .unwrap();
    let service = TagService::with_registry(app.pool.clone(), registry);
    for &(name, node_id, ty) in tags {
        service
            .create(tag_input(name, group.id, node_id, ty, true, true))
            .await
            .unwrap();
    }
    app.write_control.enable();
    common::published_key(&app.pool, "opcua-writer", &[])
        .await
        .0
}

async fn cached(app: &TestApp, tag: &str) -> Value {
    let (status, body) = get_json(
        &app.router,
        &format!("/api/v1/values/Ua.Cell.{tag}"),
        &app.admin_token,
    )
    .await;
    if status == StatusCode::OK {
        body
    } else {
        Value::Null
    }
}

async fn expect_cached(app: &TestApp, tag: &str, quality: &str, value: Value) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let row = cached(app, tag).await;
        if row["q"] == quality && row["v"] == value {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{tag}: expected {quality} {value}, got {row}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// REST は未収集でも Bad を返すため、収集処理が実際に残した試料も確かめる。
async fn collected(app: &TestApp, tag: &str) -> banto_collect::CurrentReading {
    let id: i64 = sqlx::query_scalar("SELECT id FROM tags WHERE name=?")
        .bind(tag)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    app.manager
        .current_values()
        .unwrap()
        .get_reading(&format!("tag:{id}"))
        .expect("周期収集の試料がある")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn polling_preserves_source_time_isolates_bad_nodes_and_reconnects() {
    let app = test_app("opcua-poll").await;
    let server = ua::TestServer::start(LOCALHOST, 0).await;
    let port = server.addr().port();
    register(
        &app,
        &server.endpoint(),
        200,
        &[
            ("Ratio", &ua::tag("Ratio"), "f64"),
            ("Flag", &ua::tag("Flag"), "bit"),
            ("Missing", &ua::tag("Missing"), "f64"),
            // Server_NamespaceArray は nsu= の解決にも使う実在する String[]。
            ("Array", "ns=0;i=2255", "f64"),
        ],
    )
    .await;
    app.commit_and_start().await;
    let first = expect_cached(&app, "Ratio", "good", json!(0.1)).await;
    expect_cached(&app, "Flag", "good", json!(1.0)).await;
    // REST の t は収集時刻。機器の SourceTimestamp は Hub の現在値が別に保持する。
    let reading = collected(&app, "Ratio").await;
    let source_ms = ua::sampled_at()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert_eq!(reading.source_time_ms, Some(source_ms));
    assert_ne!(first["t"], source_ms);
    for tag in ["Missing", "Array"] {
        expect_cached(&app, tag, "bad", Value::Null).await;
        assert_eq!(
            collected(&app, tag).await.sample.quality,
            banto_collect::Quality::Bad
        );
    }
    server.set_double("Ratio", 2.5, Quality::Good);
    expect_cached(&app, "Ratio", "good", json!(2.5)).await;
    server.stop().await;
    expect_cached(&app, "Ratio", "bad", Value::Null).await;
    expect_cached(&app, "Flag", "bad", Value::Null).await;
    let restarted = ua::TestServer::start(LOCALHOST, port).await;
    restarted.set_double("Ratio", 3.5, Quality::Good);
    expect_cached(&app, "Ratio", "good", json!(3.5)).await;
    expect_cached(&app, "Flag", "good", json!(1.0)).await;
    app.controller.stop().await;
    restarted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_reach_the_node_or_record_the_servers_refusal_in_the_audit() {
    let app = test_app("opcua-write").await;
    let server = ua::TestServer::start(LOCALHOST, 0).await;
    let key = register(
        &app,
        &server.endpoint(),
        200,
        &[
            ("Setpoint", &ua::tag("Setpoint"), "f64"),
            ("Level", &ua::tag("Level"), "f64"), // 相手は Int16。読めるが Double は書けない。
            ("Count", &ua::tag("Count"), "i16"), // 相手で読取り専用。
        ],
    )
    .await;
    app.commit_and_start().await;
    expect_cached(&app, "Setpoint", "good", json!(0.0)).await;
    for (name, value, code) in [
        ("Setpoint", 2.25, None),
        ("Level", 12.0, Some("0x80740000")), // BadTypeMismatch
        ("Count", 42.0, Some("0x803B0000")), // BadNotWritable
    ] {
        let (status, body) = v1_post(
            &app.router,
            &format!("/api/v1/values/Ua.Cell.{name}"),
            &key,
            json!({"v":value}),
        )
        .await;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT a.result, a.detail FROM hub_write_audit a JOIN tags t ON t.id=a.tag_id
             WHERE a.action='write' AND t.name=?",
        )
        .bind(name)
        .fetch_all(&app.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "{name}: {rows:?} {body}");
        let (result, detail) = &rows[0];
        if let Some(code) = code {
            assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
            assert_eq!(body["error"], "write_failed");
            assert_eq!(result, "failed");
            assert!(detail.contains(code), "{name}: {detail}");
        } else {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["result"], "ok");
            assert_eq!(result, "ok");
        }
    }
    assert_eq!(
        *server.writes.lock().unwrap(),
        [("Setpoint".to_string(), MappedValue::Double(2.25))]
    );
    expect_cached(&app, "Setpoint", "good", json!(2.25)).await;
    expect_cached(&app, "Level", "good", json!(0.0)).await;
    expect_cached(&app, "Count", "good", json!(-2.0)).await;
    app.controller.stop().await;
    server.stop().await;
}
