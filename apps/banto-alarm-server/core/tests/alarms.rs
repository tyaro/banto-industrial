//! P4b の受入（設計 §10）: snapshot と変化の配信（WebSocket）。
//!
//! - snapshot・配信とも `alarm.read` が要る（認証なし 401・権限なし 403）。API キーと
//!   ログインのセッション（ブラウザの形の `Sec-WebSocket-Protocol: bearer, <トークン>` も）で読める。
//! - 保存できなかった入力の状態は snapshot にも配信にも出ない。
//! - 配信の連番は 1 つずつ進み、つないだ直後の snapshot の連番の次から欠けずに当たる。
//! - 溢れた受け手は取り直しの印（`resync`）で飛びを知る。
//! - 再起動で session の世代が上がる。
//!
//! どれも一時のフォルダとポート 0。待ちはどれも上限つき（時間で結果を決めない）。

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use banto_alarm::{AckMode, ConditionSpec, Input, Now, Quality, Source, TagValue};
use banto_alarm_server_core::alarms::{self, Step, Update};
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::first_admin::{run_create_admin, NewAdmin};
use banto_alarm_server_core::runtime::{AlarmInput, AlarmRuntime, HubConnection, HubValue};
use banto_alarm_server_core::{start, store, Config, RunningServer};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const ADMIN: NewAdmin<'static> = NewAdmin {
    username: "owner",
    password: "owner-password-1",
    display_name: "管理者",
};
const CSRF: (&str, &str) = ("X-Banto-Client", "banto");
/// 1 つの通知を待つ上限（来るはずのものが来ないときに試験を止めるため）。
const WAIT: Duration = Duration::from_secs(10);

fn config(dir: &Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some("hub-a".into());
    config
}

async fn write_definitions(dir: &Path) {
    definitions::seed(
        dir,
        "hub-a",
        "project-a",
        7,
        &json!([{
            "id": "alarm-1", "name": "炉 1", "enabled": true, "severity": "medium",
            "source": { "kind": "bit", "tag": "T1", "activeWhen": true },
            "onDelayMs": 0, "ackMode": "manual", "message": "炉 1 異常",
        }]),
    )
    .await
    .unwrap();
}

fn bit_value(active: bool) -> AlarmInput {
    AlarmInput::value(
        0,
        HubValue {
            tag: "T1".into(),
            value: Some(TagValue::Bool(active)),
            quality: Quality::Good,
            source_timestamp_ms: None,
            resolved: true,
        },
    )
}

/// 1 本の HTTP/1.1 の要求。`(状態の番号, 本文)` を返す（tests/auth.rs と同じ手書き）。
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let body = body.map(Value::to_string).unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").expect("ヘッダーと本文");
    let code = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("状態の番号");
    (code, body.to_owned())
}

async fn session_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&Value>,
) -> (u16, String) {
    let bearer = format!("Bearer {token}");
    request(
        addr,
        method,
        path,
        &[CSRF, ("Authorization", &bearer)],
        body,
    )
    .await
}

async fn login(addr: SocketAddr, username: &str, password: &str) -> String {
    let (code, body) = request(
        addr,
        "POST",
        "/api/auth/login",
        &[CSRF],
        Some(&json!({ "username": username, "password": password })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// `alarm.read` の API キーを発行する。
async fn read_key(addr: SocketAddr, admin: &str) -> String {
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        admin,
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// viewer の利用者を作ってログインする（`permissions` を付けて）。
async fn operator(addr: SocketAddr, admin: &str, permissions: &[&str]) -> String {
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/users",
        admin,
        Some(&json!({
            "username": "op1", "password": "op1-password-1",
            "displayName": "運転員 1", "role": "viewer",
        })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();
    let (code, body) = session_call(
        addr,
        "PUT",
        &format!("/api/users/{id}"),
        admin,
        Some(&json!({
            "displayName": "運転員 1", "role": "viewer", "permissions": permissions,
        })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    login(addr, "op1", "op1-password-1").await
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 配信につなぐ。`headers` は追加のヘッダー（`Authorization` か `Sec-WebSocket-Protocol`）。
async fn connect(
    addr: SocketAddr,
    headers: &[(&'static str, String)],
) -> Result<Client, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://{addr}{}", alarms::STREAM_PATH)
        .into_client_request()
        .unwrap();
    for (name, value) in headers {
        request.headers_mut().insert(*name, value.parse().unwrap());
    }
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(client, _)| client)
}

fn http_status(err: &tokio_tungstenite::tungstenite::Error) -> Option<u16> {
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => Some(response.status().as_u16()),
        _ => None,
    }
}

/// 次の JSON の通知（ping・pong は飛ばす）。閉じたら close の code を `Err` で返す。
async fn next_json(client: &mut Client) -> Result<Value, Option<u16>> {
    loop {
        let message = tokio::time::timeout(WAIT, client.next())
            .await
            .expect("通知が上限の時間内に来ない");
        match message {
            Some(Ok(WsMessage::Text(text))) => return Ok(serde_json::from_str(&text).unwrap()),
            Some(Ok(WsMessage::Close(frame))) => {
                return Err(frame.map(|frame| u16::from(frame.code)))
            }
            Some(Ok(_)) => continue,
            Some(Err(_)) | None => return Err(None),
        }
    }
}

async fn rest_snapshot(addr: SocketAddr, key: &str) -> Value {
    let bearer = format!("Bearer {key}");
    let (code, body) = request(
        addr,
        "GET",
        alarms::SNAPSHOT_PATH,
        &[("Authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

async fn admin_server(dir: &Path) -> (RunningServer, String) {
    run_create_admin(dir, ADMIN).await.unwrap();
    write_definitions(dir).await;
    let server = start(config(dir)).await.unwrap();
    let admin = login(server.local_addr(), "owner", "owner-password-1").await;
    (server, admin)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_snapshot_and_the_stream_need_alarm_read() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin) = admin_server(dir.path()).await;
    let addr = server.local_addr();

    // 認証なしは 401、管理者でも `alarm.read` が無ければ 403。
    let (code, _) = request(addr, "GET", alarms::SNAPSHOT_PATH, &[], None).await;
    assert_eq!(code, 401);
    let (code, _) = session_call(addr, "GET", alarms::SNAPSHOT_PATH, &admin, None).await;
    assert_eq!(code, 403);
    let err = connect(addr, &[]).await.unwrap_err();
    assert_eq!(http_status(&err), Some(401), "{err}");
    let err = connect(
        addr,
        &[("Sec-WebSocket-Protocol", format!("bearer, {admin}"))],
    )
    .await
    .unwrap_err();
    assert_eq!(http_status(&err), Some(403), "{err}");
    // ほかの形の subprotocol からはトークンを取らない。
    let err = connect(
        addr,
        &[("Sec-WebSocket-Protocol", format!("chat, {admin}"))],
    )
    .await
    .unwrap_err();
    assert_eq!(http_status(&err), Some(401), "{err}");

    // API キー（`alarm.read`）で読める。中身の主な欄。
    let key = read_key(addr, &admin).await;
    let snapshot = rest_snapshot(addr, &key).await;
    assert_eq!(snapshot["generation"], 1, "{snapshot}");
    assert_eq!(snapshot["session_id"], server.status().session.id.as_str());
    assert_eq!(snapshot["hub_id"], "hub-a");
    assert_eq!(snapshot["engine"]["state"], "unavailable", "{snapshot}");
    assert_eq!(snapshot["engine"]["reason"], "disconnected", "{snapshot}");
    assert_eq!(snapshot["applied"]["project_id"], "project-a", "{snapshot}");
    assert_eq!(snapshot["applied"]["revision"], 7, "{snapshot}");
    assert_eq!(snapshot["applied"]["alarms"], 1);
    let condition = &snapshot["conditions"][0];
    assert_eq!(condition["id"], "alarm-1", "{snapshot}");
    assert_eq!(condition["name"], "炉 1");
    assert_eq!(condition["message"], "炉 1 異常");
    assert_eq!(condition["severity"], "medium");
    assert_eq!(condition["unavailable"], "initial_value");
    let mut client = connect(addr, &[("Authorization", format!("Bearer {key}"))])
        .await
        .unwrap();
    let first = next_json(&mut client).await.unwrap();
    assert_eq!(first["type"], "snapshot");
    assert_eq!(first["seq"], snapshot["seq"]);
    drop(client);

    // ログインのセッション: `alarm.read` を付けた利用者はブラウザの形（subprotocol）で読める。
    let op = operator(addr, &admin, &["alarm.read"]).await;
    let (code, _) = session_call(addr, "GET", alarms::SNAPSHOT_PATH, &op, None).await;
    assert_eq!(code, 200);
    let mut client = connect(addr, &[("Sec-WebSocket-Protocol", format!("bearer, {op}"))])
        .await
        .unwrap();
    assert_eq!(next_json(&mut client).await.unwrap()["type"], "snapshot");
    // `Authorization` で送るセッションの要求は、ほかの口と同じく CSRF の印が要る。
    let err = connect(addr, &[("Authorization", format!("Bearer {op}"))])
        .await
        .unwrap_err();
    assert_eq!(http_status(&err), Some(403), "{err}");
    let mut client2 = connect(
        addr,
        &[
            ("Authorization", format!("Bearer {op}")),
            ("X-Banto-Client", "banto".into()),
        ],
    )
    .await
    .unwrap();
    assert_eq!(next_json(&mut client2).await.unwrap()["type"], "snapshot");

    // 止めると開いている配信は 1001 で閉じる。
    let stopping = tokio::spawn(server.shutdown());
    assert_eq!(next_json(&mut client).await.unwrap_err(), Some(1001));
    let _ = client2.close(None).await;
    stopping.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stream_continues_from_the_snapshot_one_by_one_and_a_restart_raises_the_generation() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin) = admin_server(dir.path()).await;
    let addr = server.local_addr();
    let key = read_key(addr, &admin).await;
    let input = server.input().unwrap();

    // 先に 1 つ確定させておく（snapshot の連番が 0 でない所から始める）。
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    let mut client = connect(addr, &[("Authorization", format!("Bearer {key}"))])
        .await
        .unwrap();
    let snapshot = next_json(&mut client).await.unwrap();
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["engine"]["state"], "reconciling", "{snapshot}");
    let n = snapshot["seq"].as_u64().unwrap();
    assert!(n >= 1, "{snapshot}");

    // 発報 → 復帰 → 再発報: N+1・N+2・N+3 が欠けずに来て、イベントの履歴の通番も増える。
    for active in [true, false, true] {
        input.request(bit_value(active)).await.unwrap();
    }
    let mut last_event_seq = 0;
    let mut displays = Vec::new();
    for expected in n + 1..=n + 3 {
        let change = next_json(&mut client).await.unwrap();
        assert_eq!(change["type"], "change", "{change}");
        assert_eq!(change["seq"], expected, "{change}");
        assert_eq!(change["generation"], 1);
        assert_eq!(change["session_id"], snapshot["session_id"]);
        let condition = &change["conditions"][0];
        assert_eq!(condition["id"], "alarm-1");
        assert_eq!(condition["message"], "炉 1 異常");
        displays.push(condition["display"].as_str().unwrap().to_owned());
        let events = change["events"].as_array().unwrap();
        assert!(!events.is_empty(), "{change}");
        for event in events {
            let seq = event["seq"].as_i64().unwrap();
            assert!(seq > last_event_seq, "{change}");
            last_event_seq = seq;
        }
    }
    assert_eq!(
        displays,
        ["active_unacked", "returned_unacked", "active_unacked"]
    );
    // REST の snapshot も同じ所まで進んでいる（確定した状態）。
    let rest = rest_snapshot(addr, &key).await;
    assert_eq!(rest["seq"], n + 3);
    assert_eq!(rest["engine"]["state"], "running", "{rest}");
    assert_eq!(rest["conditions"][0]["display"], "active_unacked");

    // 同じ値（変化なし）は連番を進めず、何も送らない。次の変化が N+4。
    input.request(bit_value(true)).await.unwrap();
    input.request(bit_value(false)).await.unwrap();
    let change = next_json(&mut client).await.unwrap();
    assert_eq!(change["seq"], n + 4, "{change}");
    drop(client);
    let session_id = rest["session_id"].as_str().unwrap().to_owned();
    server.shutdown().await.unwrap();

    // 再起動: 世代が上がり session id が変わる。復元した状態が snapshot に出る。
    let server = start(config(dir.path())).await.unwrap();
    let rest = rest_snapshot(server.local_addr(), &key).await;
    assert_eq!(rest["generation"], 2, "{rest}");
    assert_ne!(rest["session_id"], session_id.as_str());
    assert_eq!(
        rest["conditions"][0]["display"], "returned_unacked",
        "{rest}"
    );
    server.shutdown().await.unwrap();
}

// ---- 判定の task を直接回す（保存の失敗・溢れ） ----

const TAG: &str = "Line1.Fault";

fn specs() -> std::collections::BTreeMap<String, ConditionSpec> {
    std::collections::BTreeMap::from([(
        "alarm-1".to_owned(),
        ConditionSpec {
            source: Source::Bit {
                tag: TAG.to_owned(),
                active_when: true,
            },
            on_delay_ms: 0,
            off_delay_ms: 0,
            ack_mode: AckMode::Manual,
        },
    )])
}

fn at(mono_ms: u64) -> Now {
    Now {
        mono_ms,
        wall_ms: 1_700_000_000_000 + i64::try_from(mono_ms).unwrap(),
    }
}

fn value(active: bool) -> Input {
    AlarmInput::value(
        0,
        HubValue {
            tag: TAG.to_owned(),
            value: Some(TagValue::Bool(active)),
            quality: Quality::Good,
            source_timestamp_ms: None,
            resolved: true,
        },
    )
    .to_engine_input()
}

async fn runtime(dir: &Path) -> (sqlx::SqlitePool, AlarmRuntime) {
    let pool = store::open(dir).await.unwrap();
    let session = store::begin_session(&pool).await.unwrap();
    let rt = AlarmRuntime::start(pool.clone(), "hub-a", &session, &specs(), at(0))
        .await
        .unwrap();
    (pool, rt)
}

#[tokio::test]
async fn a_step_that_could_not_be_stored_is_neither_in_the_snapshot_nor_in_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, mut rt) = runtime(dir.path()).await;
    let mut updates = rt.updates().subscribe();
    rt.process(at(10), &value(false)).await.unwrap();
    let before = rt.snapshot();
    assert_eq!(before.conditions[0].display, "normal");
    match updates.try_recv().unwrap() {
        Update::Change(change) => {
            assert_eq!(change.seq, before.seq);
            // 配信の版はその時の snapshot の版と同じ。
            assert_eq!(change.version, before.version);
        }
        other => panic!("{other:?}"),
    }

    sqlx::query(
        "CREATE TRIGGER refuse_events BEFORE INSERT ON events \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    rt.process(at(20), &value(true)).await.unwrap_err();
    // snapshot は前の状態・前の連番のまま、「履歴に書けない」だけが出る。
    let after = rt.snapshot();
    assert_eq!(after.seq, before.seq);
    assert_eq!(after.conditions, before.conditions);
    assert!(after.engine.store_error.is_some());
    // 配信は連番の進まない `status` だけ。
    match updates.try_recv().unwrap() {
        Update::Status(status) => {
            assert_eq!(status.seq, before.seq);
            assert!(status.engine.store_error.is_some());
            // 同じ seq でも版は進み、snapshot の版と一致する（古い status を見分けられる）。
            assert!(status.version > before.version);
            assert_eq!(status.version, after.version);
        }
        other => panic!("{other:?}"),
    }
    assert!(updates.try_recv().is_err());

    sqlx::query("DROP TRIGGER refuse_events")
        .execute(&pool)
        .await
        .unwrap();
    rt.process(at(30), &value(true)).await.unwrap();
    let change = match updates.try_recv().unwrap() {
        Update::Change(change) => change,
        other => panic!("{other:?}"),
    };
    assert_eq!(change.seq, before.seq + 1);
    assert!(change.version > after.version);
    assert_eq!(change.version, rt.snapshot().version);
    assert_eq!(change.conditions[0].display, "active_unacked");
    assert_eq!(change.events[0].kind, "occurred");
    assert!(change.events[0].seq > 0);
    assert_eq!(rt.snapshot().seq, change.seq);
}

#[tokio::test]
async fn a_receiver_that_falls_behind_is_told_to_resync_and_one_that_keeps_up_sees_no_gap() {
    let dir = tempfile::tempdir().unwrap();
    let (_pool, mut rt) = runtime(dir.path()).await;
    let mut slow = rt.updates().subscribe();
    let mut fast = rt.updates().subscribe();
    let mut fast_last = rt.snapshot().seq;
    let mut fast_ver = rt.snapshot().version;
    let total = alarms_capacity() + 4;
    for i in 0..total {
        rt.process(at(10 + i as u64), &value(i % 2 == 0))
            .await
            .unwrap();
        // ついていく受け手: 1 つずつ、飛びなく当たる。
        match alarms::next_step(fast.recv().await, &mut fast_last, &mut fast_ver) {
            Step::Send(Update::Change(change)) => assert_eq!(change.seq, fast_last),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(fast_last, rt.snapshot().seq);
    // 読まなかった受け手: 送り手は止まらず、受け手は取り直しになる。
    let (mut slow_last, mut slow_ver) = (0, 0);
    assert!(matches!(
        alarms::next_step(slow.recv().await, &mut slow_last, &mut slow_ver),
        Step::Resync("lagged")
    ));
}

fn alarms_capacity() -> usize {
    banto_alarm_server_core::runtime::UPDATES_CAPACITY
}
