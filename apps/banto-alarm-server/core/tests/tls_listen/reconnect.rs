//! #1439 §10。再接続の分布を見る手動試験。接続先は試験自身が開いた TLS の口だけ。
use super::*;
use std::{io::ErrorKind, time::Instant};
use tokio::{sync::Barrier, task::JoinSet, time::timeout};
use tokio_tungstenite::tungstenite::Error as WsError;

enum Failure {
    Refused,
    Timeout,
    Other,
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::ConnectionRefused => Self::Refused,
            ErrorKind::TimedOut => Self::Timeout,
            _ => Self::Other,
        }
    }
}

impl From<WsError> for Failure {
    fn from(error: WsError) -> Self {
        match error {
            WsError::Io(io) => io.into(),
            WsError::Http(_) => Self::Refused,
            _ => Self::Other,
        }
    }
}

// 測定前に一度だけ、試験用の発行元で alarm.read を用意する。応答本文は出力しない。
async fn reader_key(server: &RunningServer, pin: Fingerprint) -> String {
    let (code, body) = tls_request(
        server,
        pin,
        "POST",
        "/api/auth/login",
        &[CSRF],
        Some(&json!({"username": issuer::OWNER, "password": issuer::PASSWORD})),
    )
    .await;
    assert_eq!(code, 200);
    let bearer = format!("Bearer {}", token_of(&body, "token"));
    let (code, body) = tls_request(
        server,
        pin,
        "POST",
        "/api/api-keys",
        &[CSRF, ("Authorization", &bearer)],
        Some(&json!({"name": "reconnect-test", "scopes": ["alarm.read"]})),
    )
    .await;
    assert_eq!(code, 201);
    format!("Bearer {}", token_of(&body, "key"))
}

async fn attempt(
    addr: SocketAddr,
    connector: TlsConnector,
    key: Option<&str>,
) -> Result<(), Failure> {
    let tcp = TcpStream::connect(addr).await?;
    let stream = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await?;
    let Some(key) = key else { return Ok(()) };
    let mut request =
        format!("wss://localhost:{}{}", addr.port(), alarms::STREAM_PATH).into_client_request()?;
    request
        .headers_mut()
        .insert("Authorization", key.parse().map_err(|_| Failure::Other)?);
    let (mut client, _) = tokio_tungstenite::client_async(request, stream).await?;
    while let Some(message) = client.next().await {
        match message? {
            WsMessage::Text(text) => {
                let first: Value = serde_json::from_str(&text).map_err(|_| Failure::Other)?;
                return if first["type"] == "snapshot" && first["conditions"][0]["id"] == "alarm-1" {
                    Ok(())
                } else {
                    Err(Failure::Other)
                };
            }
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            _ => return Err(Failure::Other),
        }
    }
    Err(Failure::Other)
}

fn distribution(times: &mut [Duration]) -> String {
    if times.is_empty() {
        return "n/a".into();
    }
    times.sort_unstable();
    let last = times.len() - 1;
    let ms = |i: usize| times[i].as_secs_f64() * 1000.;
    let median = (ms(last / 2) + ms(times.len() / 2)) / 2.;
    format!("{:.3}/{median:.3}/{:.3}", ms(0), ms(last))
}

async fn measure(count: usize, snapshot: bool) -> bool {
    let dir = tempfile::tempdir().unwrap();
    write_definitions(dir.path()).await;
    let identity = valid_identity();
    let connector = pinned_connector(identity.fingerprint, BOTH);
    let pin = identity.fingerprint;
    let server = issuer::joined(config(dir.path()), None, Some(identity))
        .await
        .unwrap();
    let addr = server.tls_addr().unwrap();
    assert!(addr.ip().is_loopback());
    let key = if snapshot {
        Some(Arc::<str>::from(reader_key(&server, pin).await))
    } else {
        None
    };

    // 全員が準備できてから一斉に開始。TLS 再開は無効、各接続とも TCP から新規。
    let ready = Arc::new(Barrier::new(count + 1));
    let (go, _) = tokio::sync::broadcast::channel::<Instant>(1);
    let mut jobs = JoinSet::new();
    for _ in 0..count {
        let (ready, mut go) = (ready.clone(), go.subscribe());
        let (tls, key) = (connector.clone(), key.clone());
        jobs.spawn(async move {
            ready.wait().await;
            let released = go.recv().await.unwrap();
            let start = Instant::now();
            let result = timeout(WAIT * 2, attempt(addr, tls, key.as_deref()))
                .await
                .unwrap_or(Err(Failure::Timeout));
            result.map(|()| (start.elapsed(), released.elapsed()))
        });
    }
    ready.wait().await;
    go.send(Instant::now()).unwrap();
    let mut times = Vec::new();
    let mut recovery = Duration::ZERO;
    let (mut refused, mut timed_out, mut other) = (0, 0, 0);
    while let Some(job) = jobs.join_next().await {
        match job {
            Ok(Ok((elapsed, completed))) => {
                times.push(elapsed);
                recovery = recovery.max(completed);
            }
            Ok(Err(Failure::Refused)) => refused += 1,
            Ok(Err(Failure::Timeout)) => timed_out += 1,
            Ok(Err(Failure::Other)) | Err(_) => other += 1,
        }
    }
    let all = times.len() == count;
    let total = if all {
        format!("{:.3}", recovery.as_secs_f64() * 1000.)
    } else {
        "n/a".into()
    };
    println!("ok={} refused={refused} timeout={timed_out} other={other} min/median/max_ms={} recovery_ms={total}",
        times.len(), distribution(&mut times));
    server.shutdown().await.unwrap();
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "手動計測 #1439 §10。measure_tls_reconnect -- --ignored --nocapture"]
async fn measure_tls_reconnect() {
    let mut passed = true;
    for snapshot in [false, true] {
        for count in [8, 16, 32, 64] {
            let mode = if snapshot { "snapshot" } else { "handshake" };
            println!("mode={mode} n={count}");
            // 起動・発行・終了の失敗も次の条件の測定を妨げない。
            let result =
                tokio::spawn(timeout(Duration::from_secs(90), measure(count, snapshot))).await;
            match result {
                Ok(Ok(all)) => passed &= all,
                Ok(Err(_)) => {
                    println!("round_timeout");
                    passed = false;
                }
                Err(_) => {
                    println!("round_failed");
                    passed = false;
                }
            }
        }
    }
    assert!(passed, "一斉再接続に失敗した条件があります");
}
