//! `/api/opcua-connections`（#1017、段 2 の 5 本目）。本物の OPC UA サーバーとクライアントで
//! 確かめる。

use super::super::*;
use super::common::{admin_get, CLIENT_HEADER};
use super::opcua_certificates::{Env, Peer};
use crate::opcua::tests::secure_only;
use crate::opcua::{start_gate, OpcUaState};
use crate::settings::OpcUaSettings;
use axum::body::Body;
use axum::http::{header, Request as HttpRequest};
use banto_opcua_client::OpcUaClient;
use tower::ServiceExt;

const PATH: &str = "/api/opcua-connections";

async fn read(env: &Env) -> serde_json::Value {
    let (status, body) = admin_get(&env.router, PATH, &env.token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["capacity"], 256);
    body
}

/// 記録が `count` 件になった応答。
async fn events(env: &Env, count: usize) -> Vec<serde_json::Value> {
    let body = read(env).await;
    assert_eq!(body["state"], "running");
    let events = body["events"].as_array().unwrap().clone();
    assert_eq!(events.len(), count, "{events:?}");
    events
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn accepted_connections_are_listed_newest_first_until_the_restart() {
    let env = Env::new("opcua-connections").await;
    let empty = |state: &str| json!({ "state": state, "capacity": 256, "events": [] });
    assert_eq!(read(&env).await, empty("stopped"));

    let settings = OpcUaSettings {
        plain_endpoint: true,
        ..secure_only(env.port)
    };
    let gate = start_gate::hold(env.port);
    env.save_settings(&settings).await;
    assert_eq!(read(&env).await, empty("starting"));
    drop(gate);
    env.wait(OpcUaState::Running).await;
    events(&env, 0).await;

    let plain = OpcUaClient::connect(&format!("opc.tcp://127.0.0.1:{}/", env.port))
        .await
        .expect("plain");
    let first = events(&env, 1).await.remove(0);
    // 項目はこれで全部。断った相手が送った利用者名は出さない（モジュール doc）。
    assert_eq!(
        first,
        json!({
            "at": first["at"],
            "outcome": "accepted",
            "kind": "anonymous_accepted",
            "securityPolicy": "None",
            "securityMode": "None",
            "reason": null,
            "apiKeyName": null,
        })
    );
    let now = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    assert!((now - first["at"].as_i64().unwrap()).abs() < 600_000);

    // 証明書で断った相手は、ここには出ない。信頼すると出る。
    let peer = Peer::new(&env.pki);
    assert!(peer.connect(env.port).await.is_err());
    events(&env, 1).await;
    assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
    let secure = peer.connect(env.port).await.expect("trusted");
    let listed = events(&env, 2).await;
    assert_eq!(listed[0]["securityPolicy"], "Basic256Sha256");
    assert_eq!(listed[0]["securityMode"], "SignAndEncrypt");
    assert_eq!(listed[1], first);

    let _ = plain.disconnect().await;
    let _ = secure.disconnect().await;
    assert!(env.publisher.restart().await.is_some());
    env.wait(OpcUaState::Running).await;
    events(&env, 0).await;

    env.stop().await;
    assert_eq!(read(&env).await, empty("stopped"));
    env.publisher.shutdown().await;
}

/// 未ログイン・API キー・編集者・閲覧者は読めない。応答は保存させない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_admin_session_may_read_the_connections() {
    let env = Env::new("opcua-connections-roles").await;
    let request = |token: Option<&str>| {
        let mut request = HttpRequest::get(PATH).header(CLIENT_HEADER.0, CLIENT_HEADER.1);
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        request.body(Body::empty()).unwrap()
    };
    let (router, callers) = env.refused_callers().await;
    for (token, expected) in &callers {
        let response = router
            .clone()
            .oneshot(request(token.as_deref()))
            .await
            .unwrap();
        assert_eq!(response.status(), *expected);
    }
    let response = env
        .router
        .clone()
        .oneshot(request(Some(&env.token)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}
