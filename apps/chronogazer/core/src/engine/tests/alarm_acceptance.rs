//! H3。設定の REST と実際の取得処理・正本を通す。警報サーバーは loopback に置き、
//! 資格の保存先は alarm_feed の試験専用メモリを使う。
use super::*;
use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, Request, StatusCode},
    routing::get,
    Json,
};
use banto_historian::events::{EventFilter, EventOrder, EventStore};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Mutex};
use tower::ServiceExt;

const PRODUCER: &str = "alarm-acceptance";

fn key() -> String {
    format!("al_abcdefgh_{}", "x".repeat(43))
}

struct Server {
    // 初回は 2 ページ。再有効化と再起動のたびに 1 行ずつ増やす。
    latest: u64,
    requests: Vec<Option<String>>,
}

async fn events(
    State(server): State<Arc<Mutex<Server>>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, StatusCode> {
    let expected = format!("Bearer {}", key());
    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(expected.as_str()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut server = server.lock().unwrap();
    let after = query.get("after");
    server.requests.push(after.cloned());
    let previous = match after {
        None => 0,
        Some(s) => s
            .strip_prefix("h:")
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or(StatusCode::BAD_REQUEST)?,
    };
    let seq = (previous + 1).min(server.latest);
    let mut rows = Vec::new();
    if previous < seq {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        rows.push(json!({
            "seq":seq, "event_id":format!("e{seq}"), "wall_time_ms":at, "observed_time_ms":at-300,
            "kind":"acked", "source":"alarmServer", "hub_id":"hub-a",
            "alarm_id":"heat", "occurrence":"run-a", "recurrence":1, "quality":"good", "value":32.5,
            "actor":"op1", "actor_account_id":7, "actor_account_uid":"sub-7", "actor_source":"session",
            "actor_scada_id":null, "actor_terminal":null, "actor_api_key_id":null, "actor_api_key_label":null,
            "project_id":"plant-a", "project_revision":4, "detail":{"kind":"acked"}
        }));
    }
    Ok(Json(
        json!({"history_id":"h", "reset":false, "reset_reason":null, "gap":null,
        "events":rows, "next":format!("h:{seq}"), "more":seq < server.latest}),
    ))
}

async fn call(
    engine: &RunningEngine,
    token: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> Value {
    let request = Request::builder()
        .method(if body.is_some() { "PUT" } else { "GET" })
        .uri("/api/alarm-feed")
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Banto-Client", "banto")
        .header("Content-Type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let response = engine.router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(&key()));
    serde_json::from_slice(&bytes).unwrap()
}

fn store(engine: &RunningEngine) -> &EventStore {
    let CollectorEvents::Historian(writer) = engine.services().collect.event_history() else {
        panic!("正本がありません");
    };
    writer.store()
}

async fn caught_up(engine: &RunningEngine, token: &str, n: usize) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = call(engine, token, None, StatusCode::OK).await;
            if status["state"] == "current" {
                assert_eq!(status["hasKey"], true);
                assert!(status["lastSuccessMs"].is_i64());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("警報の追いつきが完了しません");
    let store = store(engine);
    assert_eq!(
        store.alarm_cursor(PRODUCER).await.unwrap().after(),
        Some(format!("h:{n}"))
    );
    let filter = EventFilter {
        producer: Some(PRODUCER.into()),
        ..Default::default()
    };
    let page = store
        .list_events(&filter, EventOrder::OldestFirst, 0, 50, None)
        .await
        .unwrap();
    assert_eq!(page.events.len(), n);
    for event in page.events {
        assert_eq!(event.kind, "acked");
        assert_eq!(event.actor_uid.as_deref(), Some("sub-7"));
        assert_eq!(event.value, Some(32.5));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alarm_connection_restarts_at_the_committed_cursor_without_collecting() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = Arc::new(Mutex::new(Server {
        latest: 2,
        requests: Vec::new(),
    }));
    let app = axum::Router::new()
        .route("/api/v1/alarms/events", get(events))
        .with_state(server.clone());
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = TempDir::new();
    let cfg = || config(dir.path(), EngineListen::Disabled);
    let opened = EngineRuntime::open(cfg()).await.unwrap();
    require_login_with_admin(&opened, None).await;
    let engine = opened.start().await.unwrap();
    let token = engine
        .services()
        .rest_auth
        .login("testadmin", "admin-pass-1")
        .await
        .unwrap();
    let mut input = json!({"enabled":true,"producer":PRODUCER,"baseUrl":url,"caPem":""});
    call(
        &engine,
        &token,
        Some(input.clone()),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    input["apiKey"] = json!(key());
    call(&engine, &token, Some(input.clone()), StatusCode::OK).await;
    caught_up(&engine, &token, 2).await;
    assert!(!engine.services().collect.state().is_collecting());
    {
        let guard = server.lock().unwrap();
        assert_eq!(guard.requests[0], None);
        assert_eq!(guard.requests[1].as_deref(), Some("h:1"));
    }
    input.as_object_mut().unwrap().remove("apiKey");
    let mut changed = input.clone();
    changed["baseUrl"] = json!("http://127.0.0.1:1");
    call(
        &engine,
        &token,
        Some(changed),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(
        call(&engine, &token, None, StatusCode::OK).await["baseUrl"],
        url
    );

    input["enabled"] = json!(false);
    let disabled = call(&engine, &token, Some(input.clone()), StatusCode::OK).await;
    assert_eq!(disabled["state"], "disabled");
    assert_eq!(disabled["hasKey"], true);
    assert!(store(&engine).alarm_cursor(PRODUCER).await.is_err());
    {
        let mut guard = server.lock().unwrap();
        guard.requests.clear();
        guard.latest = 3;
    }
    input["enabled"] = json!(true);
    call(&engine, &token, Some(input), StatusCode::OK).await;
    caught_up(&engine, &token, 3).await;
    assert_eq!(server.lock().unwrap().requests[0].as_deref(), Some("h:2"));

    let audit: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_log WHERE resource='alarm_feed' AND action='configure' AND result='ok'")
        .fetch_all(&engine.services().pool).await.unwrap();
    assert_eq!(audit.len(), 3);
    assert!(audit.iter().all(|detail| !detail.contains(&key())));
    assert!(!engine.shutdown(Duration::from_secs(15)).await.timed_out);
    drop(engine);
    {
        let mut guard = server.lock().unwrap();
        guard.requests.clear();
        guard.latest = 4;
    }
    let engine = EngineRuntime::start(cfg()).await.unwrap();
    let token = engine
        .services()
        .rest_auth
        .login("testadmin", "admin-pass-1")
        .await
        .unwrap();
    caught_up(&engine, &token, 4).await;
    assert_eq!(server.lock().unwrap().requests[0].as_deref(), Some("h:3"));
    assert!(!engine.shutdown(Duration::from_secs(15)).await.timed_out);
    http.abort();
}
