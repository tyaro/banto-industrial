//! 警報履歴の定期取得。通信だけを途中で打ち切り、SQLite への確定は最後まで待つ。

use std::{sync::Arc, time::Duration};

use banto_historian::{
    alarm_http::{AlarmClient, FetchError},
    events::{EventStore, EventStoreError},
};
use banto_tstore::{Clock, SystemClock};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::alarm_feed::Progress;

const INTERVAL: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(60);

pub(crate) fn validate(base_url: &str, ca_pem: &str) -> Result<(), &'static str> {
    AlarmClient::new(base_url, ca_pem).map(|_| ())
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|value| *value).await;
}

pub(crate) async fn run(
    store: Arc<EventStore>,
    producer: String,
    base_url: String,
    ca_pem: String,
    api_key: Zeroizing<String>,
    progress: watch::Sender<Progress>,
    mut stop: watch::Receiver<bool>,
) {
    let mut last_success_ms = None;
    progress.send_replace(Progress {
        state: "connecting",
        last_success_ms,
    });
    let Ok(client) = AlarmClient::new(&base_url, &ca_pem) else {
        progress.send_replace(Progress {
            state: "config_error",
            last_success_ms,
        });
        return;
    };
    let mut registered = false;
    let mut retry = INTERVAL;
    while !*stop.borrow() && stop.has_changed().is_ok() {
        if !registered {
            registered = store.register_producer(&producer, &producer).await.is_ok();
        }
        let fetch = async {
            if !registered {
                return Err("storage_error");
            }
            let cursor = store
                .alarm_cursor(&producer)
                .await
                .map_err(|_| "storage_error")?;
            client
                .fetch(cursor, &api_key)
                .await
                .map_err(|error| match error {
                    FetchError::Auth => "auth_error",
                    FetchError::Unavailable => "unavailable",
                    FetchError::TooLarge => "response_error",
                })
        };
        let page = tokio::select! {
            biased;
            _ = stopped(&mut stop) => break,
            result = fetch => result,
        };
        let result = match page {
            Ok(page) => page.commit(&store).await.map_err(|error| match error {
                EventStoreError::InvalidInput(_) => "response_error",
                _ => "storage_error",
            }),
            Err(error) => Err(error),
        };
        let (state, delay) = match result {
            Ok(page) => {
                last_success_ms = Some(SystemClock.now_ms());
                retry = INTERVAL;
                if page.more {
                    ("catching_up", Duration::ZERO)
                } else {
                    ("current", INTERVAL)
                }
            }
            Err(state) => {
                let delay = retry;
                retry = (retry * 2).min(MAX_RETRY);
                (state, delay)
            }
        };
        progress.send_replace(Progress {
            state,
            last_success_ms,
        });
        if !delay.is_zero() {
            tokio::select! {
                _ = stopped(&mut stop) => break,
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::RawQuery, http::HeaderMap, routing::get, Router};
    use banto_tstore::{DataPlace, ManualClock};
    use tokio::time::timeout;

    #[tokio::test]
    async fn inconsistent_success_response_keeps_cursor_and_is_distinct_from_storage_failure() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(
            EventStore::open(
                &DataPlace::Path(root.path().into()),
                Arc::new(ManualClock::new(1_797_552_000_000, 0)),
                "test",
            )
            .await
            .unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        // 最初のページは正常。続きは通番 2 なのに next が 3 を示す。
        let router = Router::new().route(
            "/api/v1/alarms/events",
            get(|RawQuery(query): RawQuery| async move {
                let first = query.as_deref() == Some("limit=100");
                let seq = if first { 1 } else { 2 };
                axum::Json(serde_json::json!({
                    "history_id": "h", "reset": false, "reset_reason": null, "gap": null,
                    "events": [{"seq": seq, "event_id": format!("id-{seq}"),
                        "wall_time_ms": 1797552000000_i64, "kind": "occurred",
                        "source": "alarmServer", "detail": {"kind": "occurred"}}],
                    "next": if first { "h:1" } else { "h:3" }, "more": first
                }))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for expected in ["response_error", "storage_error"] {
            let (stop, rx) = watch::channel(false);
            let (progress, mut status) = watch::channel(Progress {
                state: "connecting",
                last_success_ms: None,
            });
            let task = tokio::spawn(run(
                store.clone(),
                "alarm".into(),
                origin.clone(),
                String::new(),
                Zeroizing::new("test".into()),
                progress,
                rx,
            ));
            let result = *timeout(
                INTERVAL,
                status.wait_for(|p| !matches!(p.state, "connecting" | "catching_up")),
            )
            .await
            .unwrap()
            .unwrap();
            stop.send(true).unwrap();
            task.await.unwrap();
            assert_eq!(result.state, expected);
            if expected == "response_error" {
                assert!(result.last_success_ms.is_some());
                assert_eq!(
                    store
                        .alarm_cursor("alarm")
                        .await
                        .unwrap()
                        .after()
                        .as_deref(),
                    Some("h:1")
                );
                // 次の起動では書き手の登録に失敗させる。
                store.close().await.unwrap();
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn loopback_polls_next_page_immediately_and_stops_while_current() {
        let root = tempfile::tempdir().unwrap();
        let store = Arc::new(
            EventStore::open(
                &DataPlace::Path(root.path().into()),
                Arc::new(ManualClock::new(1_797_552_000_000, 0)),
                "test",
            )
            .await
            .unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new().route("/api/v1/alarms/events", get(
            |headers: HeaderMap, RawQuery(query): RawQuery| async move {
                assert_eq!(headers["authorization"], "Bearer test");
                assert_eq!(headers["x-banto-client"], "banto");
                match query.as_deref() {
                    Some("limit=100") => r#"{"history_id":"h","reset":false,"reset_reason":null,"gap":null,"events":[{"seq":1,"event_id":"a","wall_time_ms":1797552000000,"kind":"occurred","source":"alarmServer","detail":{"kind":"occurred"}}],"next":"h:1","more":true}"#,
                    Some("after=h%3A1&limit=100") => r#"{"history_id":"h","reset":false,"reset_reason":null,"gap":null,"events":[{"seq":2,"event_id":"b","wall_time_ms":1797552000001,"kind":"occurred","source":"alarmServer","detail":{"kind":"occurred"}}],"next":"h:2","more":false}"#,
                    _ => panic!("unexpected cursor"),
                }
            }
        ));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (stop, rx) = watch::channel(false);
        let (progress, mut status) = watch::channel(Progress {
            state: "connecting",
            last_success_ms: None,
        });
        let task = tokio::spawn(run(
            store.clone(),
            "alarm".into(),
            origin,
            String::new(),
            Zeroizing::new("test".into()),
            progress,
            rx,
        ));
        timeout(INTERVAL, status.wait_for(|p| p.state == "current"))
            .await
            .unwrap()
            .unwrap();
        assert!(status.borrow().last_success_ms.is_some());
        stop.send(true).unwrap();
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .alarm_cursor("alarm")
                .await
                .unwrap()
                .after()
                .as_deref(),
            Some("h:2")
        );
        store.close().await.unwrap();
        server.abort();
    }
}
