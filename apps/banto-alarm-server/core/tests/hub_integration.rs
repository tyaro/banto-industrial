//! Hub を立てる結合の試験（P3b、1 本だけ。設計 §10 の注「Hub の結合の試験は最小に」）。
//!
//! 本物の Hub（tests/common の [`common::test_hub`]。PLC は無し）に、警報サーバーが
//! `banto-tagclient` で実際に購読し、`GET /api/v1/status` の `hub_id` を照合することを
//! 確かめる。定義のタグは Hub に無いので購読は `Unbound` になり、condition は未解決
//! （値の発報・復帰・通信断は tests/hub.rs が口を差し替えて確かめる）。
//!
//! 1. 設定の `hub_id` が Hub と同じ → 判定する（Engine は動作中、`hub_id_matches: true`）。
//! 2. 違う → 判定しない（Engine 単位の評価不能 `hub_mismatch`）。

use std::time::Duration;

use banto_alarm_server_core::api::{EngineState, UnavailableReason};
use banto_alarm_server_core::config::HubConfig;
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::hub::tagclient_factory;
use banto_alarm_server_core::{start_with_hub_links, Config, RunningServer};
use banto_hub_core::broker_glue::HubDrivers;

mod common;
use common::{test_hub, TestHub};

async fn alarm_server(hub: &TestHub, dir: &std::path::Path, hub_id: &str) -> RunningServer {
    definitions::seed(
        dir,
        hub_id,
        "project-a",
        1,
        &serde_json::json!([{
            "id": "alarm-1", "name": "alarm-1", "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": "Line1.Missing.Fault", "activeWhen": true },
            "ackMode": "manual",
        }]),
    )
    .await
    .unwrap();
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some(hub_id.to_owned());
    // 同じ PC の Hub への平文 http は製品の設定が断る（P7b-1）ので、設定には `[hub]` を置かず、
    // 購読を作る口に同じ接続先を渡す（製品の設定の検証を弱めない）。
    let factory = tagclient_factory(HubConfig {
        url: hub.url(),
        api_key: hub.api_key.clone(),
        tls_pinned_certs: Vec::new(),
    });
    start_with_hub_links(config, factory).await.unwrap()
}

async fn wait_for(server: &RunningServer, what: &str, check: impl Fn(&RunningServer) -> bool) {
    for _ in 0..500 {
        if check(server) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "{what} にならない: engine {:?}, hub {:?}",
        server.engine_status(),
        server.hub_status()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn it_subscribes_to_a_real_hub_and_checks_the_hub_id() {
    let hub = test_hub(HubDrivers::none()).await;
    let dir = tempfile::tempdir().unwrap();

    let server = alarm_server(&hub, dir.path(), &hub.hub_id).await;
    wait_for(&server, "同じ Hub で動作中", |s| {
        s.engine_status().state == EngineState::Running
            && s.hub_status()
                .is_some_and(|h| h.hub_id_matches == Some(true))
    })
    .await;
    let status = server.hub_status().unwrap();
    assert_eq!(status.observed_hub_id.as_deref(), Some(hub.hub_id.as_str()));
    assert_eq!(status.connection, "unbound", "定義のタグは Hub に無い");
    server.shutdown().await.unwrap();

    let server = alarm_server(&hub, dir.path(), "00000000-0000-4000-8000-000000000000").await;
    wait_for(&server, "別の Hub", |s| {
        s.engine_status().reason == Some(UnavailableReason::HubMismatch)
    })
    .await;
    assert_eq!(server.hub_status().unwrap().hub_id_matches, Some(false));
    server.shutdown().await.unwrap();

    hub.shutdown().await;
}
