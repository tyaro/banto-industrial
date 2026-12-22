//! P4c-2 の受入（設計 §10）: 履歴の口 `GET /api/v1/alarms/history` と古い順の追いつきの口
//! `GET /api/v1/alarms/events`。
//!
//! - 履歴は新しい順で、期間・種類・警報の id で絞れ、通番のカーソル（`before`）で続く。
//!   `limit` は 1〜1000。
//! - 追いつきは古い順で、カーソル（履歴の id ＋通番）で続き、ふつうの再起動の後も同じ
//!   履歴の id のまま続く。
//! - 消えた通番は `gap`（範囲）で返し、空の表・最初からの取得では出ない。途中の欠けは
//!   そこで止めて次の呼び出しの先頭で返す。
//! - 別の履歴の id・まだ振っていない通番は `reset`（作り直し）で、今の履歴の最初から返す。
//! - どちらも `alarm.read`（API キーかセッション）。形の誤りは 400。
//!
//! どれも一時のフォルダとポート 0。消すのは DB の行を直接消して作る（保持の処理はまだ無い）。

use std::net::SocketAddr;
use std::path::Path;

use banto_alarm::{Quality, TagValue};
use banto_alarm_server_core::ack::ACK_PATH;
use banto_alarm_server_core::alarms;
use banto_alarm_server_core::definitions;
mod issuer;
use banto_alarm_server_core::history::{EVENTS_PATH, HISTORY_PATH, MAX_LIMIT};
use banto_alarm_server_core::restore;
use banto_alarm_server_core::runtime::{AlarmInput, HubConnection, HubValue};
use banto_alarm_server_core::{store, Config};
use issuer::{start, RunningServer};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CSRF: (&str, &str) = ("X-Banto-Client", "banto");

fn config(dir: &Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some("hub-a".into());
    config
}

/// 2 つの警報（`alarm-1` は T1、`alarm-2` は T2）を適用済みにする（DB に直接）。
async fn write_definitions(dir: &Path) {
    let bit = |id: &str, tag: &str| {
        json!({
            "id": id, "name": id, "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": tag, "activeWhen": true },
            "onDelayMs": 0, "ackMode": "manual",
        })
    };
    definitions::seed(
        dir,
        "hub-a",
        "project-a",
        1,
        &json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]),
    )
    .await
    .unwrap();
}

fn bit_value(tag: &str, active: bool) -> AlarmInput {
    AlarmInput::value(
        0,
        HubValue {
            tag: tag.into(),
            value: Some(TagValue::Bool(active)),
            quality: Quality::Good,
            int_bits: None,
            source_timestamp_ms: None,
            resolved: true,
        },
    )
}

/// 1 本の HTTP/1.1 の要求。`(状態の番号, 本文)` を返す（tests/ack.rs と同じ手書き）。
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

/// 発行元で権限を付けてから警報サーバーにログインする。
async fn user(server: &RunningServer, username: &str, permissions: &[&str]) -> String {
    server.issuer.create(username, permissions).await;
    login(
        server.local_addr(),
        username,
        &format!("{username}-password-1"),
    )
    .await
}

/// `alarm.read` の API キーを発行する。
async fn read_key(addr: SocketAddr, admin: &str) -> String {
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        admin,
        Some(&json!({ "name": "historian-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    serde_json::from_str::<Value>(&body).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// API キーで GET する。200 を確かめて本文を返す。
async fn get(addr: SocketAddr, key: &str, path: &str) -> Value {
    let (code, body) = get_code(addr, key, path).await;
    assert_eq!(code, 200, "{path} → {body}");
    serde_json::from_str(&body).unwrap()
}

async fn get_code(addr: SocketAddr, key: &str, path: &str) -> (u16, String) {
    let bearer = format!("Bearer {key}");
    request(addr, "GET", path, &[("Authorization", &bearer)], None).await
}

/// DB の `events` の (通番, 種類, 警報の id, 壁時計の時刻) を通番の順に読む。
async fn db_events(dir: &Path) -> Vec<(i64, String, Option<String>, i64)> {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows = sqlx::query_as("SELECT seq, kind, alarm_id, wall_time_ms FROM events ORDER BY seq")
        .fetch_all(&pool)
        .await
        .unwrap();
    pool.close().await;
    rows
}

/// 今までに振った通番の最大（`sqlite_sequence`）。
async fn assigned_max(dir: &Path) -> i64 {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let max = sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'events'")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    max
}

/// DB の `events` の行を直接消す（保持の処理の代わり）。
async fn delete_events(dir: &Path, condition: &str) {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM events WHERE {condition}"
    )))
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

fn seqs(events: &Value) -> Vec<i64> {
    events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect()
}

/// 管理者・`alarm.read`＋`alarm.ack` の運転員 `op1` を用意し、発報・復帰・ACK のイベントを
/// 作る。`(server, admin, op, key)`。
async fn server_with_events(dir: &Path) -> (RunningServer, String, String, String) {
    write_definitions(dir).await;
    let server = start(config(dir)).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let op = user(&server, "op1", &["alarm.read", "alarm.ack"]).await;
    let key = read_key(addr, &admin).await;
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    for (tag, active) in [
        ("T1", true),
        ("T2", false),
        ("T2", true),
        ("T1", false),
        ("T2", false),
        ("T1", true),
    ] {
        input.request(bit_value(tag, active)).await.unwrap();
    }
    // alarm-1 の今の回を ACK する（`acked` のイベント）。
    let (code, body) = session_call(addr, "GET", alarms::SNAPSHOT_PATH, &op, None).await;
    assert_eq!(code, 200, "{body}");
    let snapshot: Value = serde_json::from_str(&body).unwrap();
    let c = snapshot["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "alarm-1")
        .unwrap()
        .clone();
    let (code, body) = session_call(
        addr,
        "POST",
        ACK_PATH,
        &op,
        Some(&json!({ "items": [{ "id": "alarm-1", "occurrence": c["occurrence"], "recurrence": c["recurrence"] }] })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    (server, admin, op, key)
}

/// H3 の取り手を実際の警報履歴の口につなぐ。続きを取り直しても同じ警報を増やさない。
#[tokio::test(flavor = "multi_thread")]
async fn historian_preserves_alarm_identity_and_resumes_at_the_tail() {
    use banto_historian::{
        alarm_http::AlarmClient,
        events::{EventCategory, EventFilter, EventOrder, EventStore},
    };
    use banto_tstore::{DataPlace, SystemClock};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let wire = get(addr, &key, EVENTS_PATH).await;
    let events = wire["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["kind"] == "acked"));

    let root = tempfile::tempdir().unwrap();
    let store = EventStore::open(
        &DataPlace::Path(root.path().into()),
        Arc::new(SystemClock),
        "test",
    )
    .await
    .unwrap();
    let producer = "station-a";
    store.register_producer(producer, producer).await.unwrap();
    let client = AlarmClient::new(&format!("http://{addr}"), "").unwrap();
    for expected in [events.len(), 0, 0] {
        let cursor = store.alarm_cursor(producer).await.unwrap();
        let page = client.fetch(cursor, &key).await.unwrap();
        let saved = page.commit(&store).await.unwrap();
        assert!(!saved.more && saved.reset_reason.is_none() && saved.gap.is_none());
        assert_eq!(saved.next.after().as_deref(), wire["next"].as_str());
        assert_eq!(saved.results.len(), expected);
        for result in saved.results {
            assert!(!result.unwrap().duplicate);
        }
    }

    let filter = EventFilter {
        producer: Some(producer.into()),
        ..Default::default()
    };
    let page = store
        .read_events(&filter, EventOrder::OldestFirst, 100, None)
        .await
        .unwrap();
    assert!(page.next.is_none());
    assert_eq!(page.events.len(), events.len());
    for event in events {
        let id = event["event_id"].as_str().unwrap();
        let row = page
            .events
            .iter()
            .find(|e| e.producer_event_id == id)
            .unwrap();
        assert_eq!(row.category, EventCategory::Alarm);
        assert_eq!(row.kind, event["kind"].as_str().unwrap());
        assert_eq!(row.time_ms, event["wall_time_ms"].as_i64().unwrap());
        if event["kind"] == "acked" {
            assert_eq!(row.actor_name.as_deref(), Some("op1"));
        }
    }
    store.close().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_is_newest_first_filtered_and_continues_with_the_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let all = db_events(dir.path()).await;
    assert!(all.len() >= 6, "{all:?}");
    let newest_first: Vec<i64> = all.iter().rev().map(|e| e.0).collect();

    // 絞らなければ全部を新しい順。続きは無い。
    let page = get(addr, &key, HISTORY_PATH).await;
    assert_eq!(seqs(&page["events"]), newest_first);
    assert_eq!(page["next_before"], Value::Null);
    assert_eq!(page["history_id"].as_str().unwrap().len(), 36);
    // ACK のイベントは押した人と全部の列を持つ。
    let acked = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "acked")
        .unwrap();
    assert_eq!(acked["actor"], "op1");
    assert_eq!(acked["alarm_id"], "alarm-1");
    assert_eq!(acked["hub_id"], "hub-a");
    assert_eq!(acked["source"], "alarmServer");
    assert!(acked["event_id"].is_string() && acked["occurrence"].is_string());
    assert!(acked["detail"].is_object());

    // limit=2 でカーソルをたどると、同じ並びを欠けも重なりも無く返す。
    let mut walked = Vec::new();
    let mut path = format!("{HISTORY_PATH}?limit=2");
    loop {
        let page = get(addr, &key, &path).await;
        let got = seqs(&page["events"]);
        assert!(got.len() <= 2);
        walked.extend(got);
        match page["next_before"].as_i64() {
            Some(before) => path = format!("{HISTORY_PATH}?limit=2&before={before}"),
            None => break,
        }
    }
    assert_eq!(walked, newest_first);

    // 種類で絞る（カンマで複数）。
    let occurred: Vec<i64> = all
        .iter()
        .rev()
        .filter(|e| e.1 == "occurred")
        .map(|e| e.0)
        .collect();
    assert_eq!(occurred.len(), 2, "{all:?}");
    let page = get(addr, &key, &format!("{HISTORY_PATH}?kind=occurred")).await;
    assert_eq!(seqs(&page["events"]), occurred);
    let page = get(addr, &key, &format!("{HISTORY_PATH}?kind=occurred,acked")).await;
    let expected: Vec<i64> = all
        .iter()
        .rev()
        .filter(|e| e.1 == "occurred" || e.1 == "acked")
        .map(|e| e.0)
        .collect();
    assert_eq!(seqs(&page["events"]), expected);
    // 警報の id で絞る。種類と組み合わせ、limit で切れたら続きのカーソル。
    let page = get(addr, &key, &format!("{HISTORY_PATH}?alarm=alarm-2")).await;
    let expected: Vec<i64> = all
        .iter()
        .rev()
        .filter(|e| e.2.as_deref() == Some("alarm-2"))
        .map(|e| e.0)
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(seqs(&page["events"]), expected);
    let page = get(
        addr,
        &key,
        &format!("{HISTORY_PATH}?alarm=alarm-1&kind=occurred,reoccurred&limit=1"),
    )
    .await;
    let alarm1_occurred: Vec<i64> = all
        .iter()
        .rev()
        .filter(|e| (e.1 == "occurred" || e.1 == "reoccurred") && e.2.as_deref() == Some("alarm-1"))
        .map(|e| e.0)
        .collect();
    assert_eq!(alarm1_occurred.len(), 2);
    assert_eq!(seqs(&page["events"]), alarm1_occurred[..1]);
    assert_eq!(page["next_before"], alarm1_occurred[0]);
    // 期間（from 以上 to 未満、壁時計の時刻）。
    let middle = all[all.len() / 2].3;
    let page = get(addr, &key, &format!("{HISTORY_PATH}?from={middle}")).await;
    let expected: Vec<i64> = all
        .iter()
        .rev()
        .filter(|e| e.3 >= middle)
        .map(|e| e.0)
        .collect();
    assert_eq!(seqs(&page["events"]), expected);
    let page = get(addr, &key, &format!("{HISTORY_PATH}?to={middle}")).await;
    let expected: Vec<i64> = all
        .iter()
        .rev()
        .filter(|e| e.3 < middle)
        .map(|e| e.0)
        .collect();
    assert_eq!(seqs(&page["events"]), expected);

    // 上限ちょうどは受け、0・上限超え・知らない種類・知らない欄・負の before・数字でない
    // 期間・from > to は 400。
    get(addr, &key, &format!("{HISTORY_PATH}?limit={MAX_LIMIT}")).await;
    for bad in [
        "limit=0".to_owned(),
        format!("limit={}", MAX_LIMIT + 1),
        "kind=nope".to_owned(),
        "kind=occurred,".to_owned(),
        "alarm_id=alarm-1".to_owned(),
        "before=-1".to_owned(),
        "from=yesterday".to_owned(),
        "from=2&to=1".to_owned(),
    ] {
        let (code, body) = get_code(addr, &key, &format!("{HISTORY_PATH}?{bad}")).await;
        assert_eq!(code, 400, "{bad} → {body}");
    }
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_catch_up_is_oldest_first_and_its_cursor_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let all: Vec<i64> = db_events(dir.path()).await.iter().map(|e| e.0).collect();
    assert_eq!(all, (1..=all.len() as i64).collect::<Vec<_>>());

    // 最初から limit=3 でたどる。欠けも作り直しも無い。
    let mut walked = Vec::new();
    let mut path = format!("{EVENTS_PATH}?limit=3");
    let history_id;
    loop {
        let page = get(addr, &key, &path).await;
        assert_eq!(page["reset"], false);
        assert_eq!(page["gap"], Value::Null);
        let got = seqs(&page["events"]);
        assert!(got.len() <= 3);
        walked.extend(got);
        let next = page["next"].as_str().unwrap().to_owned();
        assert_eq!(
            next,
            format!(
                "{}:{}",
                page["history_id"].as_str().unwrap(),
                walked.last().unwrap()
            )
        );
        path = format!("{EVENTS_PATH}?limit=3&after={next}");
        if page["more"] == false {
            history_id = page["history_id"].as_str().unwrap().to_owned();
            break;
        }
    }
    assert_eq!(walked, all);
    // 全部取った後は空で、カーソルはそのまま。
    let last = *all.last().unwrap();
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after={history_id}:{last}"),
    )
    .await;
    assert_eq!(seqs(&page["events"]), Vec::<i64>::new());
    assert_eq!(page["next"], format!("{history_id}:{last}"));
    assert_eq!(page["more"], false);
    assert_eq!(page["gap"], Value::Null);
    server.shutdown().await.unwrap();

    // ふつうの再起動: 同じ履歴の id で、カーソルの続き（再起動で増えたものだけ）を返す。
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    input.request(bit_value("T1", false)).await.unwrap();
    let after_restart: Vec<i64> = db_events(dir.path())
        .await
        .iter()
        .map(|e| e.0)
        .filter(|&seq| seq > last)
        .collect();
    assert!(!after_restart.is_empty());
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after={history_id}:{last}"),
    )
    .await;
    assert_eq!(page["history_id"], history_id.as_str());
    assert_eq!(page["reset"], false);
    assert_eq!(page["gap"], Value::Null);
    assert_eq!(seqs(&page["events"]), after_restart);
    let event = &page["events"][0];
    assert!(event["event_id"].is_string());
    assert_eq!(event["source"], "alarmServer");
    assert_eq!(event["hub_id"], "hub-a");
    assert!(event["wall_time_ms"].is_i64());
    assert!(event["detail"]["kind"].is_string());
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn deleted_sequence_numbers_are_a_gap_and_an_empty_or_fresh_history_has_none() {
    // 空の表: 最初からも 0 からも欠けは出ない。
    let empty = tempfile::tempdir().unwrap();
    let server = start(config(empty.path())).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let key = read_key(addr, &admin).await;
    let page = get(addr, &key, EVENTS_PATH).await;
    let empty_id = page["history_id"].as_str().unwrap().to_owned();
    for path in [
        EVENTS_PATH.to_owned(),
        format!("{EVENTS_PATH}?after={empty_id}:0"),
    ] {
        let page = get(addr, &key, &path).await;
        assert_eq!(page["gap"], Value::Null, "{page}");
        assert_eq!(page["reset"], false);
        assert_eq!(page["events"], json!([]));
        assert_eq!(page["next"], format!("{empty_id}:0"));
        assert_eq!(page["more"], false);
    }
    server.shutdown().await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let id = get(addr, &key, EVENTS_PATH).await["history_id"]
        .as_str()
        .unwrap()
        .to_owned();
    server.shutdown().await.unwrap();
    let max = db_events(dir.path()).await.last().unwrap().0;
    assert!(max >= 8, "{max}");
    // 古い 2 つ（保持の削除の代わり）と、真ん中の 5 を消す。
    delete_events(dir.path(), "seq <= 2 OR seq = 5").await;

    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    // 再起動で足されたイベントも含めた、振った最大。
    let max = db_events(dir.path()).await.last().unwrap().0;
    let events = |page: &Value| seqs(&page["events"]);
    // 最初から・0 から: 1〜2 が欠け、3・4 を返して 5 の手前で止める。
    for path in [
        EVENTS_PATH.to_owned(),
        format!("{EVENTS_PATH}?after={id}:0"),
    ] {
        let page = get(addr, &key, &path).await;
        assert_eq!(page["gap"], json!({ "from": 1, "to": 2 }), "{page}");
        assert_eq!(page["reset"], false);
        assert_eq!(events(&page), [3, 4]);
        assert_eq!(page["more"], true);
        assert_eq!(page["next"], format!("{id}:4"));
    }
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:1")).await;
    assert_eq!(page["gap"], json!({ "from": 2, "to": 2 }));
    // 消えていない位置からは欠けは出ない。
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:2")).await;
    assert_eq!(page["gap"], Value::Null);
    assert_eq!(events(&page), [3, 4]);
    // 途中の欠けは次の呼び出しの先頭で返す。
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:4")).await;
    assert_eq!(page["gap"], json!({ "from": 5, "to": 5 }));
    assert_eq!(events(&page), (6..=max).collect::<Vec<_>>());
    assert_eq!(page["more"], false);
    assert_eq!(page["next"], format!("{id}:{max}"));
    // limit で切れたときは欠けではない（more だけ）。
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:5&limit=1")).await;
    assert_eq!(page["gap"], Value::Null);
    assert_eq!(events(&page), [6]);
    assert_eq!(page["more"], true);
    server.shutdown().await.unwrap();

    // 残りを全部消す: 振った最大（`assigned`）からは欠けは無く、途中からは振った最大まで
    // 欠け。再起動で足されたイベントは振った最大の次から続く。
    delete_events(dir.path(), "1 = 1").await;
    let assigned = assigned_max(dir.path()).await;
    assert!(assigned >= max);
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:{assigned}")).await;
    assert_eq!(page["gap"], Value::Null, "{page}");
    if let Some(first) = page["events"][0]["seq"].as_i64() {
        assert_eq!(first, assigned + 1);
    }
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:3")).await;
    assert_eq!(page["gap"], json!({ "from": 4, "to": assigned }), "{page}");
    if let Some(first) = page["events"][0]["seq"].as_i64() {
        assert_eq!(first, assigned + 1);
    } else {
        assert_eq!(page["next"], format!("{id}:{assigned}"));
        assert_eq!(page["more"], false);
    }
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn another_history_id_or_an_unassigned_number_is_a_reset_from_the_beginning() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let all: Vec<i64> = db_events(dir.path()).await.iter().map(|e| e.0).collect();
    let id = get(addr, &key, EVENTS_PATH).await["history_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let last = *all.last().unwrap();

    // 別の履歴の id（作り直し・置き換え）: 今の履歴の最初から返し、カーソルは今の id。
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after=0190aaaa-old-history:3"),
    )
    .await;
    assert_eq!(page["reset"], true);
    assert_eq!(page["reset_reason"], "history_changed");
    assert_eq!(page["gap"], Value::Null);
    assert_eq!(seqs(&page["events"]), all);
    assert_eq!(page["next"], format!("{id}:{last}"));
    // 同じ履歴の id で、まだ振っていない通番（古い控えに戻したなど）も続けられない。
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after={id}:{}", last + 10),
    )
    .await;
    assert_eq!(page["reset"], true);
    assert_eq!(page["reset_reason"], "cursor_ahead");
    assert_eq!(seqs(&page["events"]), all);
    // ふつうのカーソルは作り直しではない。
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after={id}:{last}")).await;
    assert_eq!(page["reset"], false);
    assert_eq!(page["reset_reason"], Value::Null);
    server.shutdown().await.unwrap();

    // 作り直しで今の履歴の先頭が消えていれば、作り直しと欠けを両方返す（別の欄）。
    delete_events(dir.path(), "seq = 1").await;
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let page = get(addr, &key, &format!("{EVENTS_PATH}?after=other:3")).await;
    assert_eq!(page["reset"], true);
    assert_eq!(page["gap"], json!({ "from": 1, "to": 1 }));
    assert_eq!(seqs(&page["events"])[0], 2);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn history_and_catch_up_need_alarm_read_and_a_well_formed_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin, op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let nobody = user(&server, "nobody", &[]).await;
    for path in [HISTORY_PATH, EVENTS_PATH] {
        // 認証なしは 401、`alarm.read` の無い利用者（管理者も既定では持たない）は 403。
        let (code, _) = request(addr, "GET", path, &[], None).await;
        assert_eq!(code, 401, "{path}");
        for token in [&nobody, &admin] {
            let (code, _) = session_call(addr, "GET", path, token, None).await;
            assert_eq!(code, 403, "{path}");
        }
        // API キーと `alarm.read` のセッションは読める。
        let (code, _) = get_code(addr, &key, path).await;
        assert_eq!(code, 200, "{path}");
        let (code, _) = session_call(addr, "GET", path, &op, None).await;
        assert_eq!(code, 200, "{path}");
    }
    let id = get(addr, &key, EVENTS_PATH).await["history_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // 形の違う after・数字でない通番・負の数・上限を超える limit・知らない欄は 400。
    for bad in [
        format!("after={id}"),
        format!("after={id}:"),
        "after=:3".to_owned(),
        format!("after={id}:x"),
        format!("after={id}:-1"),
        format!("after={id}:1.5"),
        "limit=0".to_owned(),
        format!("limit={}", MAX_LIMIT + 1),
        "since=1".to_owned(),
    ] {
        let (code, body) = get_code(addr, &key, &format!("{EVENTS_PATH}?{bad}")).await;
        assert_eq!(code, 400, "{bad} → {body}");
    }
    server.shutdown().await.unwrap();
}

/// T1 を反転し続けて、振った通番の最大が `target` 以上になるまでイベントを足す。
async fn advance_to(dir: &Path, server: &RunningServer, state: &mut bool, target: i64) -> i64 {
    let input = server.input().unwrap();
    loop {
        let assigned = assigned_max(dir).await;
        if assigned >= target {
            return assigned;
        }
        for _ in 0..(target - assigned) {
            *state = !*state;
            input.request(bit_value("T1", *state)).await.unwrap();
        }
    }
}

/// 動いている DB の控えを 1 つのファイルに取る（`VACUUM INTO`。WAL の中身も入る）。
async fn backup_to(dir: &Path, path: &Path) {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let escaped = path.to_string_lossy().replace('\'', "''");
    sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM INTO '{escaped}'")))
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

/// `more` に従って最後まで取り、(返したイベントの通番, 欠けの範囲, 最後のカーソル) を返す。
async fn walk(
    addr: SocketAddr,
    key: &str,
    after: &str,
    limit: u32,
) -> (Vec<i64>, Vec<(i64, i64)>, String) {
    let mut events = Vec::new();
    let mut gaps = Vec::new();
    let mut next = after.to_owned();
    for _ in 0..1000 {
        let page = get(
            addr,
            key,
            &format!("{EVENTS_PATH}?after={next}&limit={limit}"),
        )
        .await;
        assert_eq!(page["reset"], false, "{page}");
        if !page["gap"].is_null() {
            gaps.push((
                page["gap"]["from"].as_i64().unwrap(),
                page["gap"]["to"].as_i64().unwrap(),
            ));
        }
        events.extend(seqs(&page["events"]));
        next = page["next"].as_str().unwrap().to_owned();
        if page["more"] == false {
            return (events, gaps, next);
        }
    }
    panic!("more が終わりません");
}

#[tokio::test(flavor = "multi_thread")]
async fn head_middle_and_tail_gaps_are_all_walked_by_following_more() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let id = get(addr, &key, EVENTS_PATH).await["history_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let assigned = assigned_max(dir.path()).await;
    assert!(assigned >= 8, "{assigned}");
    // 先頭・途中・末尾の 2 つを消す（動いている間に。止めて消すと再起動のイベントが
    // 末尾の後ろに足され、末尾の欠けにならない）。
    delete_events(
        dir.path(),
        &format!("seq = 1 OR seq = 4 OR seq >= {}", assigned - 1),
    )
    .await;
    assert_eq!(assigned_max(dir.path()).await, assigned);

    // 末尾の欠けが既知なら、行が尽きても more: true（2026-12-09 オーナー・Codex）。
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after={id}:{}", assigned - 3),
    )
    .await;
    assert_eq!(seqs(&page["events"]), [assigned - 2]);
    assert_eq!(page["gap"], Value::Null);
    assert_eq!(page["more"], true, "{page}");
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after={id}:{}", assigned - 2),
    )
    .await;
    assert_eq!(page["gap"], json!({ "from": assigned - 1, "to": assigned }));
    assert_eq!(page["events"], json!([]));
    assert_eq!(page["next"], format!("{id}:{assigned}"));
    assert_eq!(page["more"], false);

    // どの limit でも、more に従う同じループで欠けと行が 1〜assigned を過不足なく覆う。
    for limit in [1, 2, 3, 1000] {
        let (events, gaps, next) = walk(addr, &key, &format!("{id}:0"), limit).await;
        assert_eq!(
            gaps,
            [(1, 1), (4, 4), (assigned - 1, assigned)],
            "limit={limit}"
        );
        let mut covered: Vec<i64> = events.clone();
        for (from, to) in &gaps {
            covered.extend(*from..=*to);
        }
        covered.sort_unstable();
        assert_eq!(covered, (1..=assigned).collect::<Vec<_>>(), "limit={limit}");
        assert_eq!(next, format!("{id}:{assigned}"));
    }
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_and_catch_up_carry_the_issuer_subject() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    for path in [EVENTS_PATH.to_owned(), format!("{HISTORY_PATH}?kind=acked")] {
        let page = get(addr, &key, &path).await;
        let acked = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "acked")
            .unwrap_or_else(|| panic!("{page}"))
            .clone();
        assert_eq!(acked["actor"], "op1");
        assert_eq!(acked["actor_account_id"], Value::Null);
        let uid = server.issuer.account("op1").await.account_uid.unwrap();
        assert_eq!(acked["actor_account_uid"], uid.as_str(), "{acked}");
        let other = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] != "acked");
        if let Some(other) = other {
            assert_eq!(other["actor_account_id"], Value::Null);
            assert_eq!(other["actor_account_uid"], Value::Null);
        }
    }
    server.shutdown().await.unwrap();
}

async fn reoccur_and_ack_alarm_1(server: &RunningServer, token: &str) {
    let addr = server.local_addr();
    let input = server.input().unwrap();
    input.request(bit_value("T1", false)).await.unwrap();
    input.request(bit_value("T1", true)).await.unwrap();
    let (code, body) = session_call(addr, "GET", alarms::SNAPSHOT_PATH, token, None).await;
    assert_eq!(code, 200, "{body}");
    let snapshot: Value = serde_json::from_str(&body).unwrap();
    let c = snapshot["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "alarm-1")
        .unwrap()
        .clone();
    let (code, body) = session_call(
        addr,
        "POST",
        ACK_PATH,
        token,
        Some(&json!({ "items": [{ "id": "alarm-1", "occurrence": c["occurrence"], "recurrence": c["recurrence"] }] })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["results"][0]["result"],
        "accepted",
        "{body}"
    );
}

/// 追いつきの口で最初から全部取り、ACK のイベントを (通番, actor, actor_account_id,
/// actor_account_uid) で返す。
async fn acked_events(addr: SocketAddr, key: &str) -> Vec<(i64, String, Option<i64>, String)> {
    let page = get(addr, key, &format!("{EVENTS_PATH}?limit=1000")).await;
    assert_eq!(page["more"], false, "{page}");
    page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "acked")
        .map(|e| {
            (
                e["seq"].as_i64().unwrap(),
                e["actor"].as_str().unwrap().to_owned(),
                e["actor_account_id"].as_i64(),
                e["actor_account_uid"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// 自動の確認（`ackMode: "autoOnReturn"` の復帰で出る `autoAcked`）も種類で絞れる
/// （Codex の指摘、2026-12-09。前は `EVENT_KINDS` に無く 400 だった）。
#[tokio::test(flavor = "multi_thread")]
async fn the_history_filters_auto_acked_events_by_kind() {
    let dir = tempfile::tempdir().unwrap();
    let bit = |id: &str, tag: &str, ack_mode: &str| {
        json!({
            "id": id, "name": id, "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": tag, "activeWhen": true },
            "onDelayMs": 0, "ackMode": ack_mode,
        })
    };
    definitions::seed(
        dir.path(),
        "hub-a",
        "project-a",
        1,
        &json!([
            bit("alarm-1", "T1", "manual"),
            bit("alarm-3", "T3", "autoOnReturn")
        ]),
    )
    .await
    .unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let op = user(&server, "op1", &["alarm.read", "alarm.ack"]).await;
    let key = read_key(addr, &admin).await;
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    // alarm-3: 発報 → 未確認のまま復帰（自動の確認）。alarm-1: 発報 → 手で ACK。
    input.request(bit_value("T3", true)).await.unwrap();
    input.request(bit_value("T3", false)).await.unwrap();
    reoccur_and_ack_alarm_1(&server, &op).await;

    let kinds = |page: &Value| -> Vec<(String, String)> {
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["kind"].as_str().unwrap().to_owned(),
                    e["alarm_id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let page = get(addr, &key, &format!("{HISTORY_PATH}?kind=autoAcked")).await;
    assert_eq!(
        kinds(&page),
        [("autoAcked".to_owned(), "alarm-3".to_owned())],
        "{page}"
    );
    let page = get(addr, &key, &format!("{HISTORY_PATH}?kind=acked,autoAcked")).await;
    let mut got = kinds(&page);
    got.sort();
    assert_eq!(
        got,
        [
            ("acked".to_owned(), "alarm-1".to_owned()),
            ("autoAcked".to_owned(), "alarm-3".to_owned()),
        ],
        "{page}"
    );
    server.shutdown().await.unwrap();
}

/// 警報 DB を戻しても、発行元の利用者と既存の ACK の sub は変わらない。
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_preserves_the_issuer_accounts_and_historical_subjects() {
    let dir = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let backup = backups.path().join("alarm-a.db");
    // 利用者 A（op1）の ACK は server_with_events の中。
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let a_uid = server.issuer.account("op1").await.account_uid.unwrap();
    assert_eq!(a_uid.len(), 32, "{a_uid}");
    assert!(a_uid
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    let before = acked_events(addr, &key).await;
    assert_eq!(before.len(), 1, "{before:?}");
    let (a_seq, _, _, _) = before[0].clone();
    assert_eq!(before[0], (a_seq, "op1".to_owned(), None, a_uid.clone()));
    backup_to(dir.path(), &backup).await;

    // 利用者 B（op2）を作って ACK する。取り手はこの ACK を読んで集約した。
    let op2 = user(&server, "op2", &["alarm.read", "alarm.ack"]).await;
    let b_uid = server.issuer.account("op2").await.account_uid.unwrap();
    reoccur_and_ack_alarm_1(&server, &op2).await;
    let b_ack = acked_events(addr, &key)
        .await
        .into_iter()
        .find(|e| e.1 == "op2")
        .expect("B の ACK");
    assert_eq!((b_ack.2, b_ack.3.clone()), (None, b_uid.clone()));
    server.shutdown().await.unwrap();

    // 戻す（B は戻した DB に居ない）。
    restore::run_restore(dir.path(), &backup).await.unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    server
        .input()
        .unwrap()
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();

    // 発行元で利用者 C を作る。B の登録も残っている。
    let op3 = user(&server, "op3", &["alarm.read", "alarm.ack"]).await;
    let c_uid = server.issuer.account("op3").await.account_uid.unwrap();
    assert_eq!(
        server.issuer.account("op2").await.account_uid.as_deref(),
        Some(b_uid.as_str())
    );
    assert_ne!(c_uid, b_uid);
    reoccur_and_ack_alarm_1(&server, &op3).await;

    let after = acked_events(addr, &key).await;
    // 元の A の ACK は読み直しても操作者が変わらない。
    let a_again = after
        .iter()
        .find(|e| e.0 == a_seq)
        .expect("A の ACK")
        .clone();
    assert_eq!(a_again, (a_seq, "op1".to_owned(), None, a_uid.clone()));
    // C の ACK は B の uid と違う（集約で B と混ざらない）。
    let c_ack = after
        .iter()
        .find(|e| e.1 == "op3")
        .expect("C の ACK")
        .clone();
    assert_eq!(c_ack.2, b_ack.2);
    assert_eq!(c_ack.3, c_uid);
    assert_ne!(c_ack.3, b_ack.3);
    assert!(after.iter().all(|e| e.1 != "op2"), "{after:?}");
    server.shutdown().await.unwrap();
}

/// オーナーの手順（2026-12-09）: 通番 80 の時点のバックアップ → 100 まで進めて取り手が
/// H:100 まで取る → `restore` で戻す → 105 まで進める → 取り手が H:100 から取る。
/// 同じ履歴の id のままだと 101〜105 だけが返って 81〜100 が黙って抜けるので、復元は
/// 履歴の id を新しくし、取り手は `history_changed` で新しい履歴の最初から取る。
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_renews_the_history_id_so_the_catch_up_resets_instead_of_skipping() {
    let dir = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let backup = backups.path().join("alarm-80.db");
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let addr = server.local_addr();
    let mut t1 = true;
    let at_backup = advance_to(dir.path(), &server, &mut t1, 80).await;
    backup_to(dir.path(), &backup).await;
    let caught_up = advance_to(dir.path(), &server, &mut t1, 100).await;
    // 取り手が最初から H:100 まで取る。
    let page = get(addr, &key, &format!("{EVENTS_PATH}?limit=1000")).await;
    assert_eq!(page["more"], false);
    let old_id = page["history_id"].as_str().unwrap().to_owned();
    let cursor = page["next"].as_str().unwrap().to_owned();
    assert_eq!(cursor, format!("{old_id}:{caught_up}"));
    let old_event_ids: std::collections::HashSet<String> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(old_event_ids.len() as i64, caught_up);

    // ふつうの再起動では履歴の id は変わらず、カーソルはそのまま続く。
    server.shutdown().await.unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let page = get(
        server.local_addr(),
        &key,
        &format!("{EVENTS_PATH}?after={cursor}"),
    )
    .await;
    assert_eq!(page["history_id"], old_id.as_str());
    assert_eq!(page["reset"], false);
    server.shutdown().await.unwrap();

    // 戻す（警報サーバーは止めてある）。
    let restored = restore::run_restore(dir.path(), &backup).await.unwrap();
    assert_ne!(restored.history_id, old_id);
    assert!(restored.pre_restore_backup_file_name.is_some());

    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    server
        .input()
        .unwrap()
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    // 戻した DB は通番 80 の時点から振り直す。
    let first_after_restore = db_events(dir.path())
        .await
        .iter()
        .map(|e| e.0)
        .find(|&seq| seq > at_backup);
    let now = advance_to(dir.path(), &server, &mut t1, caught_up + 5).await;
    assert!(first_after_restore.is_none_or(|seq| seq == at_backup + 1));

    // 取り手は H:100 から: 作り直しとして新しい履歴の最初から返る（欠けではない）。
    let page = get(
        addr,
        &key,
        &format!("{EVENTS_PATH}?after={cursor}&limit=1000"),
    )
    .await;
    assert_eq!(page["reset"], true, "{page}");
    assert_eq!(page["reset_reason"], "history_changed");
    assert_eq!(page["history_id"], restored.history_id.as_str());
    assert_eq!(page["gap"], Value::Null);
    let got = seqs(&page["events"]);
    assert_eq!(got, (1..=now).collect::<Vec<_>>());
    // 戻した後に振り直した 81〜100 は旧い履歴とは別のイベント（id で重複を除いても残る）。
    let renumbered: Vec<String> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| (at_backup + 1..=caught_up).contains(&e["seq"].as_i64().unwrap()))
        .map(|e| e["event_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(renumbered.len() as i64, caught_up - at_backup);
    assert!(renumbered.iter().all(|id| !old_event_ids.contains(id)));
    // 戻す前と共通の部分（1〜80）は同じイベントの id（取り手は id で重複を除ける）。
    assert!(page["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["seq"].as_i64().unwrap() <= at_backup)
        .all(|e| old_event_ids.contains(e["event_id"].as_str().unwrap())));
    server.shutdown().await.unwrap();

    // 監査に残る。
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let audited: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'restore_applied'")
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    assert_eq!(audited, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_is_refused_while_running_and_for_a_file_that_is_not_an_alarm_db() {
    let dir = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let backup = backups.path().join("alarm.db");
    let (server, _admin, _op, key) = server_with_events(dir.path()).await;
    let id = get(server.local_addr(), &key, EVENTS_PATH).await["history_id"]
        .as_str()
        .unwrap()
        .to_owned();
    backup_to(dir.path(), &backup).await;
    // 動いている間は排他で断り、何も変えない。
    let err = restore::run_restore(dir.path(), &backup).await.unwrap_err();
    assert!(matches!(err, restore::RestoreError::Locked(_)), "{err}");
    server.shutdown().await.unwrap();

    // 警報サーバーの DB でないファイル・無いファイルは断り、今の DB はそのまま。
    let other = backups.path().join("other.db");
    let pool = banto_storage::connect_sqlite(&other).await.unwrap();
    sqlx::query("CREATE TABLE x (a INTEGER)")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let err = restore::run_restore(dir.path(), &other).await.unwrap_err();
    assert!(matches!(err, restore::RestoreError::Refused(_)), "{err}");
    let err = restore::run_restore(dir.path(), &backups.path().join("none.db"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, restore::RestoreError::ReadSource { .. }),
        "{err}"
    );
    let server = start(config(dir.path())).await.unwrap();
    let page = get(server.local_addr(), &key, EVENTS_PATH).await;
    assert_eq!(page["history_id"], id.as_str());
    server.shutdown().await.unwrap();
}
