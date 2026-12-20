//! Hub を立てる結合の試験（P3b・P7c-3 §6）。
//!
//! 本物の Hub（tests/common の [`common::test_hub`]。PLC は無し）に、警報サーバーが
//! `banto-tagclient` で実際に購読し、`GET /api/v1/status` の `hub_id` を照合することを
//! 確かめる。1・2 は定義のタグが Hub に無いので購読は `Unbound` になり、condition は未解決
//! （値の発報・復帰・通信断は tests/hub.rs が口を差し替えて確かめる）。
//!
//! 1. 設定の `hub_id` が Hub と同じ → 判定する（Engine は動作中、`hub_id_matches: true`）。
//! 2. 違う → 判定しない（Engine 単位の評価不能 `hub_mismatch`）。
//! 3. Hub の証明書更新 → 旧 pin での接続失敗、新 pin で内部タグの購読を再開。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use banto_alarm_server_core::api::{EngineState, UnavailableReason};
use banto_alarm_server_core::config::HubConfig;
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::hub::tagclient_factory;
use banto_alarm_server_core::{start, start_with_hub_links, Config, RunningServer};
use banto_hub_core::broker_glue::HubDrivers;
use banto_hub_core::hub_tls_prepare::{generate_identity, Identity};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

mod common;
use common::{test_hub, TestHub};

async fn seed(dir: &Path, hub_id: &str, tag: &str) {
    definitions::seed(
        dir,
        hub_id,
        "project-a",
        1,
        &serde_json::json!([{
            "id": "alarm-1", "name": "alarm-1", "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": tag, "activeWhen": true },
            "ackMode": "manual",
        }]),
    )
    .await
    .unwrap();
}

async fn alarm_server(hub: &TestHub, dir: &Path, hub_id: &str) -> RunningServer {
    seed(dir, hub_id, "Line1.Missing.Fault").await;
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

async fn register_internal_bit(hub: &TestHub) {
    use banto_tags::{
        CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
        TagInput, TagService, MEM_CONNECTION_NAME, VIRTUAL_PROTOCOL,
    };
    let mem = PlcConnectionService::new(hub.pool.clone())
        .create(PlcConnectionInput {
            name: MEM_CONNECTION_NAME.to_string(),
            protocol: VIRTUAL_PROTOCOL.to_string(),
            host: String::new(),
            port: 0,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .unwrap();
    let group = CollectionGroupService::new(hub.pool.clone())
        .create(CollectionGroupInput {
            name: "Panel".into(),
            plc_connection_id: mem.id,
            period_ms: 1_000,
            enabled: true,
            default_writable: false,
            query_sql: None,
        })
        .await
        .unwrap();
    TagService::new(hub.pool.clone())
        .create(TagInput {
            comment: None,
            name: "Fault".into(),
            collection_group_id: group.id,
            address: String::new(),
            data_type: "bit".into(),
            string_length: None,
            string_encoding: "utf8".into(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            enabled: true,
            writable: false,
            write_kind: None,
            tag_kind: "internal".into(),
            expression: None,
            retain: false,
            expected_revision: None,
        })
        .await
        .unwrap();
    let snapshot = banto_collect::RegistrySnapshot::load(&hub.pool)
        .await
        .unwrap();
    hub.manager.commit_catalog(&snapshot).await.unwrap();
}

fn acceptor(identity: &Identity) -> TlsAcceptor {
    let cert = CertificateDer::from_pem_slice(identity.cert_pem.as_bytes()).unwrap();
    let key = PrivatePkcs8KeyDer::from_pem_slice(identity.key_pem.as_bytes()).unwrap();
    let config =
        rustls::ServerConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key.into())
            .unwrap();
    TlsAcceptor::from(Arc::new(config))
}

// サービスや証明書の置き場を使わず、同じ loopback ポートで TLS を終端して
// 試験用 Hub にだけ転送する。各段階で警報サーバーも再起動し、既存の接続を使わせない。
async fn check_pin(
    hub: &TestHub,
    dir: &Path,
    listener: &TcpListener,
    identity: &Identity,
    pin: &str,
) {
    let matches = pin == identity.cert_pem;
    let tls = acceptor(identity);
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some(hub.hub_id.clone());
    config.hub = Some(HubConfig {
        url: format!("https://{}", listener.local_addr().unwrap()),
        api_key: hub.api_key.clone(),
        tls_pinned_certs: vec![pin.to_owned()],
    });
    let rejected = tokio::sync::Notify::new();
    let serve = async {
        let mut streams = tokio::task::JoinSet::new();
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let Ok(mut client) = tls.accept(socket).await else {
                rejected.notify_one();
                continue;
            };
            assert!(matches, "旧 pin で TLS 接続が成立した");
            let mut upstream = TcpStream::connect(hub.server.local_addr()).await.unwrap();
            streams.spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    };
    let check = async {
        let server = start(config).await.unwrap();
        if matches {
            wait_for(&server, "内部タグの購読と Hub の照合", |s| {
                s.engine_status().state == EngineState::Running
                    && s.hub_status().is_some_and(|h| {
                        h.connection == "live"
                            && h.hub_id_matches == Some(true)
                            && h.last_error.is_none()
                    })
            })
            .await;
        } else {
            rejected.notified().await;
            wait_for(&server, "旧 pin で通信失敗・評価不能", |s| {
                s.engine_status().state == EngineState::Unavailable
                    && s.engine_status().reason == Some(UnavailableReason::Disconnected)
                    && s.hub_status().is_some_and(|h| {
                        h.connection == "reconnecting"
                            && h.last_error.as_deref() == Some("transport")
                            && h.hub_id_matches.is_none()
                    })
            })
            .await;
        }
        server.shutdown().await.unwrap();
    };
    tokio::select! {
        _ = serve => panic!("TLS 待ち受けが終了した"),
        result = tokio::time::timeout(Duration::from_secs(30), check) => result.unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_certificate_renewal_requires_replacing_the_pin_to_resume_subscription() {
    let hub = test_hub(HubDrivers::none()).await;
    register_internal_bit(&hub).await;
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), &hub.hub_id, "mem.Panel.Fault").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    // prepare-hub-tls --renew と同じ証明書生成処理。鍵はメモリ上だけで扱う。
    let old = generate_identity(time::OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    check_pin(&hub, dir.path(), &listener, &old, &old.cert_pem).await;
    let new = generate_identity(time::OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    assert!(old.cert_pem != new.cert_pem);
    check_pin(&hub, dir.path(), &listener, &new, &old.cert_pem).await;
    check_pin(&hub, dir.path(), &listener, &new, &new.cert_pem).await;
    hub.shutdown().await;
}
