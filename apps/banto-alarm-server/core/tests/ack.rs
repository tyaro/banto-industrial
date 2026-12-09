//! P4c-1 の受入（設計 §10）: ACK の口 `POST /api/v1/alarms/ack`。
//!
//! - 見ている回だけ受ける（別の回・別の再発報は `other_occurrence`）。確認済み・無い id も
//!   項目ごとの結果で返し、1 つの要求の中で項目ごとに結果が違ってよい。
//! - `alarm.ack` を持つログインのセッションだけ（権限なし・API キー・CSRF の印の無い
//!   セッションは 403、認証なしは 401）。本文の形の誤りは 400 で何も当てない。
//! - 押した人はセッションのアカウントで、ACK のイベントの `actor`（名前）と
//!   `actor_account_id`（`users.id`）に残る。消して同じ名前で作り直したアカウントは別の id。
//! - 別の Hub を検出している間は `hub_mismatch` で断り、同じ Hub の切断の間は受ける。
//! - 受理した ACK は配信の `change` に乗る。保存できなければ `store_error` で状態は変わらない。
//! - 再起動の後も確認済みのまま戻る。相手が途中で切っても ACK とイベントは残る。
//!
//! どれも一時のフォルダとポート 0。待ちはどれも上限つき（時間で結果を決めない）。

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use banto_alarm::{Quality, TagValue};
use banto_alarm_server_core::ack::{ACK_PATH, MAX_ITEMS};
use banto_alarm_server_core::alarms;
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::first_admin::{run_create_admin, NewAdmin};
use banto_alarm_server_core::runtime::{AlarmInput, HubConnection, HubValue};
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
/// 1 つの通知・結果を待つ上限（来るはずのものが来ないときに試験を止めるため）。
const WAIT: Duration = Duration::from_secs(10);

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

/// viewer の利用者 `username` を作り、`permissions` を付けてログインする。
async fn user(addr: SocketAddr, admin: &str, username: &str, permissions: &[&str]) -> String {
    user_with_id(addr, admin, username, permissions).await.1
}

/// [`user`] と同じで、アカウントの id（`users.id`）も返す。
async fn user_with_id(
    addr: SocketAddr,
    admin: &str,
    username: &str,
    permissions: &[&str],
) -> (i64, String) {
    let password = format!("{username}-password-1");
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/users",
        admin,
        Some(&json!({
            "username": username, "password": password,
            "displayName": username, "role": "viewer",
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
            "displayName": username, "role": "viewer", "permissions": permissions,
        })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    (id, login(addr, username, &password).await)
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

async fn snapshot(addr: SocketAddr, token: &str) -> Value {
    let (code, body) = session_call(addr, "GET", alarms::SNAPSHOT_PATH, token, None).await;
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn condition<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("{id} が snapshot に無い: {snapshot}"))
}

/// snapshot の今の回をそのまま ACK の項目にする。
fn viewed(snapshot: &Value, id: &str) -> Value {
    let c = condition(snapshot, id);
    json!({ "id": id, "occurrence": c["occurrence"], "recurrence": c["recurrence"] })
}

/// ACK を送り、200 の結果の `result` の列を返す。
async fn ack(addr: SocketAddr, token: &str, items: Vec<Value>) -> Vec<String> {
    let (code, body) = session_call(
        addr,
        "POST",
        ACK_PATH,
        token,
        Some(&json!({ "items": items })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), items.len(), "{body}");
    for (result, item) in results.iter().zip(&items) {
        // 結果は送った順で、どの項目かを持つ。
        assert_eq!(result["id"], item["id"], "{body}");
        assert_eq!(result["occurrence"], item["occurrence"], "{body}");
        assert_eq!(result["recurrence"], item["recurrence"], "{body}");
    }
    results
        .iter()
        .map(|r| r["result"].as_str().unwrap().to_owned())
        .collect()
}

/// ACK のイベント（種類・警報・押した人）。
async fn ack_events(dir: &Path) -> Vec<(String, Option<String>)> {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows =
        sqlx::query_as("SELECT alarm_id, actor FROM events WHERE kind = 'acked' ORDER BY seq")
            .fetch_all(&pool)
            .await
            .unwrap();
    pool.close().await;
    rows
}

/// ACK のイベントの押した人（名前・アカウントの id）。
async fn ack_actors(dir: &Path) -> Vec<(Option<String>, Option<i64>)> {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows = sqlx::query_as(
        "SELECT actor, actor_account_id FROM events WHERE kind = 'acked' ORDER BY seq",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    rows
}

/// 管理者・`alarm.read`＋`alarm.ack` の運転員 `op1` を用意し、`alarm-1` を発報させる。
async fn acking_server(dir: &Path) -> (RunningServer, String, String) {
    run_create_admin(dir, ADMIN).await.unwrap();
    write_definitions(dir).await;
    let server = start(config(dir)).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, ADMIN.username, ADMIN.password).await;
    let op = user(addr, &admin, "op1", &["alarm.read", "alarm.ack"]).await;
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    input.request(bit_value("T1", true)).await.unwrap();
    input.request(bit_value("T2", false)).await.unwrap();
    (server, admin, op)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_viewed_occurrence_is_acknowledged_and_each_item_gets_its_own_result() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin, op) = acking_server(dir.path()).await;
    let addr = server.local_addr();
    let key = read_key(addr, &admin).await;
    let before = snapshot(addr, &op).await;
    assert_eq!(condition(&before, "alarm-1")["display"], "active_unacked");
    let occurrence = condition(&before, "alarm-1")["occurrence"]
        .as_str()
        .unwrap()
        .to_owned();

    // 配信を開いておく（ACK が `change` に乗るのを見る）。
    let mut stream_request = format!("ws://{addr}{}", alarms::STREAM_PATH)
        .into_client_request()
        .unwrap();
    stream_request
        .headers_mut()
        .insert("Authorization", format!("Bearer {key}").parse().unwrap());
    let (mut client, _) = tokio_tungstenite::connect_async(stream_request)
        .await
        .unwrap();
    let first = next_json(&mut client).await;
    assert_eq!(first["type"], "snapshot");
    let n = first["seq"].as_u64().unwrap();

    // 1 つの要求で、別の回・別の再発報・無い id・見ている回・同じ回をもう一度・
    // 発生していない警報（回が無い）。
    let results = ack(
        addr,
        &op,
        vec![
            json!({ "id": "alarm-1", "occurrence": "0190aaaa-0000-7000-8000-000000000000", "recurrence": 0 }),
            json!({ "id": "alarm-1", "occurrence": occurrence, "recurrence": 1 }),
            json!({ "id": "no-such-alarm", "occurrence": occurrence, "recurrence": 0 }),
            viewed(&before, "alarm-1"),
            viewed(&before, "alarm-1"),
            json!({ "id": "alarm-2", "occurrence": occurrence, "recurrence": 0 }),
        ],
    )
    .await;
    assert_eq!(
        results,
        [
            "other_occurrence",
            "other_occurrence",
            "not_found",
            "accepted",
            "already_acknowledged",
            "other_occurrence",
        ]
    );

    // 受理した 1 件だけが状態を変え、配信の `change`（N+1）に乗る。
    let change = next_json(&mut client).await;
    assert_eq!(change["type"], "change", "{change}");
    assert_eq!(change["seq"], n + 1, "{change}");
    assert_eq!(change["conditions"][0]["id"], "alarm-1");
    assert_eq!(change["conditions"][0]["display"], "active_acked");
    let events = change["events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{change}");
    assert_eq!(events[0]["kind"], "acked");
    assert_eq!(
        events[0]["actor"], "op1",
        "押した人はセッションのアカウント"
    );
    assert!(change["version"].as_u64().unwrap() > first["version"].as_u64().unwrap());
    let after = snapshot(addr, &op).await;
    assert_eq!(after["seq"], n + 1);
    assert_eq!(condition(&after, "alarm-1")["acked"], true);
    assert_eq!(condition(&after, "alarm-2")["display"], "normal");

    drop(client);
    server.shutdown().await.unwrap();
    assert_eq!(
        ack_events(dir.path()).await,
        [("alarm-1".to_owned(), Some("op1".to_owned()))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ack_needs_a_logged_in_session_with_alarm_ack_and_a_well_formed_body() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin, op) = acking_server(dir.path()).await;
    let addr = server.local_addr();
    let key = read_key(addr, &admin).await;
    let reader = user(addr, &admin, "reader", &["alarm.read"]).await;
    let body = json!({ "items": [viewed(&snapshot(addr, &op).await, "alarm-1")] });

    // 認証なしは 401。
    let (code, _) = request(addr, "POST", ACK_PATH, &[CSRF], Some(&body)).await;
    assert_eq!(code, 401);
    // `alarm.ack` の無い利用者（管理者も既定では持たない）は 403。
    for token in [&reader, &admin] {
        let (code, _) = session_call(addr, "POST", ACK_PATH, token, Some(&body)).await;
        assert_eq!(code, 403);
    }
    // API キーは `alarm.read` でも ACK できない。
    let key_bearer = format!("Bearer {key}");
    let (code, _) = request(
        addr,
        "POST",
        ACK_PATH,
        &[("Authorization", &key_bearer)],
        Some(&body),
    )
    .await;
    assert_eq!(code, 403);
    // CSRF の印の無いセッションは 403。
    let op_bearer = format!("Bearer {op}");
    let (code, _) = request(
        addr,
        "POST",
        ACK_PATH,
        &[("Authorization", &op_bearer)],
        Some(&body),
    )
    .await;
    assert_eq!(code, 403);

    // 本文の形の誤りは 400 で、どの項目も当てない: 空・上限超え・押した人の名前を
    // 本文で渡す形（知らない欄）・欄の欠け・JSON でない。
    let item = viewed(&snapshot(addr, &op).await, "alarm-1");
    let mut with_user = item.clone();
    with_user["user"] = json!("someone-else");
    let too_many = vec![item.clone(); MAX_ITEMS + 1];
    for bad in [
        json!({ "items": [] }),
        json!({ "items": too_many }),
        json!({ "items": [with_user] }),
        json!({ "items": [item.clone()], "user": "someone-else" }),
        json!({ "items": [{ "id": "alarm-1" }] }),
        json!("ack"),
    ] {
        let (code, body) = session_call(addr, "POST", ACK_PATH, &op, Some(&bad)).await;
        assert_eq!(code, 400, "{bad} → {body}");
    }
    assert_eq!(
        condition(&snapshot(addr, &op).await, "alarm-1")["display"],
        "active_unacked"
    );
    // 上限ちょうどは受ける（同じ回が 1 回受理、残りは確認済み）。
    let at_limit = vec![item; MAX_ITEMS];
    let results = ack(addr, &op, at_limit).await;
    assert_eq!(results[0], "accepted");
    assert!(results[1..].iter().all(|r| r == "already_acknowledged"));

    server.shutdown().await.unwrap();
    assert!(ack_events(dir.path()).await.len() == 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ack_that_could_not_be_stored_is_a_store_error_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, op) = acking_server(dir.path()).await;
    let addr = server.local_addr();
    let before = snapshot(addr, &op).await;

    // イベントを書けなくする（別の接続から。表は同じ DB）。
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_events BEFORE INSERT ON events \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let results = ack(addr, &op, vec![viewed(&before, "alarm-1")]).await;
    assert_eq!(results, ["store_error"]);
    let after = snapshot(addr, &op).await;
    assert_eq!(after["seq"], before["seq"], "連番は進まない");
    assert_eq!(condition(&after, "alarm-1")["display"], "active_unacked");
    assert!(after["engine"]["store_error"].is_string(), "{after}");

    // 書けるようになれば、同じ回をもう一度送って受理される。
    sqlx::query("DROP TRIGGER refuse_events")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let results = ack(addr, &op, vec![viewed(&before, "alarm-1")]).await;
    assert_eq!(results, ["accepted"]);
    assert_eq!(
        condition(&snapshot(addr, &op).await, "alarm-1")["display"],
        "active_acked"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_acknowledged_alarm_is_restored_as_acknowledged_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, op) = acking_server(dir.path()).await;
    let addr = server.local_addr();
    let viewed_item = viewed(&snapshot(addr, &op).await, "alarm-1");
    assert_eq!(
        ack(addr, &op, vec![viewed_item.clone()]).await,
        ["accepted"]
    );
    server.shutdown().await.unwrap();

    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let op = login(addr, "op1", "op1-password-1").await;
    let restored = snapshot(addr, &op).await;
    assert_eq!(restored["generation"], 2);
    let c = condition(&restored, "alarm-1");
    assert_eq!(c["display"], "active_acked", "{restored}");
    assert_eq!(c["occurrence"], viewed_item["occurrence"]);
    // 同じ回は確認済み。
    assert_eq!(
        ack(addr, &op, vec![viewed_item]).await,
        ["already_acknowledged"]
    );
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_definitions_every_item_is_engine_stopped() {
    let dir = tempfile::tempdir().unwrap();
    run_create_admin(dir.path(), ADMIN).await.unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, ADMIN.username, ADMIN.password).await;
    let op = user(addr, &admin, "op1", &["alarm.read", "alarm.ack"]).await;
    let item = json!({ "id": "alarm-1", "occurrence": "x", "recurrence": 0 });
    assert_eq!(ack(addr, &op, vec![item]).await, ["engine_stopped"]);
    server.shutdown().await.unwrap();
}

/// 相手が途中で切っても、受けた ACK は最後まで当たり、状態とイベントが残る（POST は
/// banto の `detach_writes` が応答の future から切り離す）。時間に頼らない形は
/// tests/auth.rs の `a_write_finishes_with_its_audit_row_even_if_the_client_disconnects` と同じ:
/// DB の書き込みの lock を外から持って判定の task の保存を止め、書き込みが handler に
/// 入ったのを待ってから切る。lock を持つのは sqlx の既定の busy_timeout（5 秒）より十分短い間だけ。
#[tokio::test(flavor = "multi_thread")]
async fn an_ack_is_kept_with_its_event_even_if_the_client_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, op) = acking_server(dir.path()).await;
    let addr = server.local_addr();
    let body = json!({ "items": [viewed(&snapshot(addr, &op).await, "alarm-1")] }).to_string();

    let hold = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let mut conn = hold.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .unwrap();

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST {ACK_PATH} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}: {}\r\nAuthorization: Bearer {op}\r\n\r\n{body}",
        body.len(),
        CSRF.0,
        CSRF.1
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let entered = tokio::time::Instant::now() + Duration::from_secs(3);
    while server.running_writes() == 0 {
        assert!(tokio::time::Instant::now() < entered, "書き込みが始まる");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stream.shutdown().await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut raw))
        .await
        .expect("サーバーが切断を読んで接続を閉じる")
        .unwrap();
    assert!(
        raw.is_empty(),
        "応答なしで閉じられる: {}",
        String::from_utf8_lossy(&raw)
    );

    sqlx::query("COMMIT").execute(&mut *conn).await.unwrap();
    drop(conn);
    hold.close().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while server.running_writes() > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "切り離した ACK が終わる"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        condition(&snapshot(addr, &op).await, "alarm-1")["display"],
        "active_acked"
    );
    server.shutdown().await.unwrap();
    assert_eq!(
        ack_events(dir.path()).await,
        [("alarm-1".to_owned(), Some("op1".to_owned()))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recreated_account_with_the_same_name_leaves_a_different_account_id_on_its_ack() {
    let dir = tempfile::tempdir().unwrap();
    run_create_admin(dir.path(), ADMIN).await.unwrap();
    write_definitions(dir.path()).await;
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, ADMIN.username, ADMIN.password).await;
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    input.request(bit_value("T2", false)).await.unwrap();

    // 利用者 A（op1）で 1 回目を ACK。
    let (first_id, op) = user_with_id(addr, &admin, "op1", &["alarm.read", "alarm.ack"]).await;
    input.request(bit_value("T1", true)).await.unwrap();
    let viewing = snapshot(addr, &op).await;
    assert_eq!(
        ack(addr, &op, vec![viewed(&viewing, "alarm-1")]).await,
        ["accepted"]
    );

    // A を消し、同じ名前で作り直す。
    let (code, body) = session_call(
        addr,
        "DELETE",
        &format!("/api/users/{first_id}"),
        &admin,
        None,
    )
    .await;
    assert!((200..300).contains(&code), "{code} {body}");
    let (second_id, op) = user_with_id(addr, &admin, "op1", &["alarm.read", "alarm.ack"]).await;
    assert_ne!(first_id, second_id, "users.id は使い回さない");

    // 復帰（確認済み → 正常）→ 新しい回を、作り直した A で ACK。
    input.request(bit_value("T1", false)).await.unwrap();
    input.request(bit_value("T1", true)).await.unwrap();
    let viewing = snapshot(addr, &op).await;
    assert_eq!(
        ack(addr, &op, vec![viewed(&viewing, "alarm-1")]).await,
        ["accepted"]
    );

    server.shutdown().await.unwrap();
    assert_eq!(
        ack_actors(dir.path()).await,
        [
            (Some("op1".to_owned()), Some(first_id)),
            (Some("op1".to_owned()), Some(second_id)),
        ],
        "同じ名前でも 2 つの ACK のアカウントの id は違う"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ack_while_another_hub_is_detected_is_refused_but_one_while_disconnected_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, op) = acking_server(dir.path()).await;
    let addr = server.local_addr();
    let input = server.input().unwrap();
    let viewing = snapshot(addr, &op).await;

    // 別の Hub を検出している間は断り、何も書かない。
    input
        .request(AlarmInput::connection(0, HubConnection::HubMismatch))
        .await
        .unwrap();
    let during = snapshot(addr, &op).await;
    assert_eq!(during["engine"]["reason"], "hub_mismatch", "{during}");
    assert_eq!(
        ack(addr, &op, vec![viewed(&viewing, "alarm-1")]).await,
        ["hub_mismatch"]
    );
    assert_eq!(
        condition(&snapshot(addr, &op).await, "alarm-1")["acked"],
        false
    );

    // 同じ Hub の切断の間は、既に発報した同じ回の確認として受ける。確認済み（`acked`）と
    // 評価できない（Engine の `unavailable`）は別の欄。
    input
        .request(AlarmInput::connection(0, HubConnection::Disconnected))
        .await
        .unwrap();
    assert_eq!(
        ack(addr, &op, vec![viewed(&viewing, "alarm-1")]).await,
        ["accepted"]
    );
    let after = snapshot(addr, &op).await;
    assert_eq!(after["engine"]["state"], "unavailable", "{after}");
    assert_eq!(after["engine"]["reason"], "disconnected", "{after}");
    assert_eq!(condition(&after, "alarm-1")["acked"], true, "{after}");

    server.shutdown().await.unwrap();
    assert_eq!(
        ack_events(dir.path()).await,
        [("alarm-1".to_owned(), Some("op1".to_owned()))],
        "断った ACK はイベントを残さない"
    );
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 次の JSON の通知（ping・pong は飛ばす）。
async fn next_json(client: &mut Client) -> Value {
    loop {
        let message = tokio::time::timeout(WAIT, client.next())
            .await
            .expect("通知が上限の時間内に来ない");
        match message {
            Some(Ok(WsMessage::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(_)) => continue,
            other => panic!("配信が閉じた: {other:?}"),
        }
    }
}
