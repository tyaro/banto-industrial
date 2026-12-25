//! P5a の受入（設計 §6「P5a で決めたこと」）: 定義の適用の口。
//!
//! 最初の適用（`If-None-Match: *`）・`If-Match` の 428／412・同じ版は何もしない・hash の照合・
//! 検査の誤りの列・別の Project の 409・API キーと権限の無い利用者の 403・再起動の後も同じ
//! 定義で判定が続く・定義の変更で発報中の回が終わる（未確認なら `ended`）・文言と優先度だけの
//! 変更では回が終わらない・保存に失敗したら Engine も版も変わらない・タグを足したら購読を
//! 作り直して判定する・作り直す間に前の購読が送る値と通信の状態は購読の世代で断る・見張りが
//! 動く前に処理した適用でも購読を作る・`ETag` は適用の世代から作る・適用が確定した他の
//! 警報の遅延の印を残さない。P5b の受入（§6「P5b で決めたこと」）: 別の Project への引き継ぎで
//! 前の回が全部終わり新しい定義で初期値待ちから始まる・購読の世代が進む・断り方・保存に失敗
//! したら何も変わらない・同じ警報の id でも各イベントの所属（`project_id`）で警報ごとの履歴の
//! 両側を区別できる。どれも一時のフォルダとポート 0。待ちはどれも上限つき。

use std::collections::BTreeSet;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use banto_alarm::{Quality, TagValue};
use banto_alarm_server_core::ack::ACK_PATH;
use banto_alarm_server_core::alarms;
use banto_alarm_server_core::apply::MAX_APPLY_BODY_BYTES;
use banto_alarm_server_core::definitions;
mod issuer;
use banto_alarm_server_core::hub;
use banto_alarm_server_core::hub::{
    HubFeed, HubFeedState, HubIdProbe, HubLink, HubLinkError, HubLinkFactory, TagReading,
};
use banto_alarm_server_core::runtime::{
    self, AckActor, AlarmInput, AlarmRuntime, Applier, ApplyCommand, ApplyMode, Clock,
    HubConnection, HubValue, Precondition,
};
use banto_alarm_server_core::{store, Config};
use futures_util::StreamExt;
use issuer::{start, start_with_hub_links, RunningServer};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const CSRF: (&str, &str) = ("X-Banto-Client", "banto");
const PATH: &str = "/api/v1/definitions/hub-a";
const WAIT: Duration = Duration::from_secs(10);

fn config(dir: &Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some("hub-a".into());
    config
}

struct Reply {
    code: u16,
    head: String,
    body: Value,
}

impl Reply {
    fn etag(&self) -> Option<String> {
        self.head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("etag")
                .then(|| value.trim().to_owned())
        })
    }
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Reply {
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
    // 本文の上限で断るときは送り切る前に応答して閉じるので、送りながら読む。
    let (mut read, mut write) = stream.split();
    let mut raw = Vec::new();
    let _ = tokio::join!(write.write_all(body.as_bytes()), read.read_to_end(&mut raw));
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").expect("ヘッダーと本文");
    let code = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("状態の番号");
    Reply {
        code,
        head: head.to_owned(),
        body: serde_json::from_str(body).unwrap_or(Value::Null),
    }
}

async fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    extra: &[(&str, &str)],
    body: Option<&Value>,
) -> Reply {
    let bearer = format!("Bearer {token}");
    let mut headers = vec![CSRF, ("Authorization", bearer.as_str())];
    headers.extend_from_slice(extra);
    request(addr, method, path, &headers, body).await
}

async fn login(addr: SocketAddr, username: &str, password: &str) -> String {
    let reply = request(
        addr,
        "POST",
        "/api/auth/login",
        &[CSRF],
        Some(&json!({ "username": username, "password": password })),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    reply.body["token"].as_str().unwrap().to_owned()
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

async fn read_key(addr: SocketAddr, admin: &str) -> String {
    let reply = call(
        addr,
        "POST",
        "/api/api-keys",
        admin,
        &[],
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(reply.code, 201, "{}", reply.body);
    reply.body["key"].as_str().unwrap().to_owned()
}

/// 管理者と、`alarm.read`＋`alarm.ack`＋`alarm.define` の `eng`（適用する人）。
async fn setup(dir: &Path) -> (RunningServer, String, String) {
    let server = start(config(dir)).await.unwrap();
    let (admin, eng) = users(&server).await;
    (server, admin, eng)
}

async fn users(server: &RunningServer) -> (String, String) {
    let addr = server.local_addr();
    let admin = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let eng = user(server, "eng", &["alarm.read", "alarm.ack", "alarm.define"]).await;
    (admin, eng)
}

fn bit(id: &str, tag: &str) -> Value {
    json!({
        "id": id, "name": format!("名前 {id}"), "enabled": true, "severity": "high",
        "source": { "kind": "bit", "tag": tag, "activeWhen": true },
        "ackMode": "manual",
    })
}

fn body(project: &str, revision: u64, list: &Value) -> Value {
    let hash = definitions::definitions_hash(list.as_array().unwrap()).unwrap();
    json!({ "project_id": project, "revision": revision, "hash": hash, "definitions": list })
}

async fn put(addr: SocketAddr, token: &str, precondition: (&str, &str), body: &Value) -> Reply {
    call(addr, "PUT", PATH, token, &[precondition], Some(body)).await
}

const FIRST: (&str, &str) = ("If-None-Match", "*");

fn if_match(etag: &str) -> (&str, &str) {
    ("If-Match", etag)
}

async fn snapshot(addr: SocketAddr, token: &str) -> Value {
    let reply = call(addr, "GET", alarms::SNAPSHOT_PATH, token, &[], None).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    reply.body
}

fn condition<'a>(snapshot: &'a Value, id: &str) -> Option<&'a Value> {
    snapshot["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
}

fn bit_value(subscription: u64, tag: &str, value: bool) -> AlarmInput {
    AlarmInput::value(
        subscription,
        HubValue {
            tag: tag.into(),
            value: Some(TagValue::Bool(value)),
            quality: Quality::Good,
            int_bits: None,
            source_timestamp_ms: None,
            resolved: true,
        },
    )
}

/// 種類・警報・`detail`・人のイベントの列。
async fn events(dir: &Path) -> Vec<(String, Option<String>, Value, Option<String>)> {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows: Vec<(String, Option<String>, String, Option<String>)> =
        sqlx::query_as("SELECT kind, alarm_id, detail, actor FROM events ORDER BY seq")
            .fetch_all(&pool)
            .await
            .unwrap();
    pool.close().await;
    rows.into_iter()
        .map(|(kind, alarm, detail, actor)| {
            (kind, alarm, serde_json::from_str(&detail).unwrap(), actor)
        })
        .collect()
}

async fn current_history_id(dir: &Path) -> String {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let id = store::history_id(&pool).await.unwrap();
    pool.close().await;
    id
}

async fn sql(dir: &Path, statement: &'static str) {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    sqlx::query(statement).execute(&pool).await.unwrap();
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_apply_needs_if_none_match_and_later_ones_the_current_etag() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();

    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(
        (reply.code, &reply.body["kind"]),
        (404, &json!("not_applied"))
    );

    let list = json!([bit("alarm-1", "T1")]);
    let first = body("project-a", 1, &list);
    // 版の前提が無ければ 428、まだ何も無いのに If-Match なら 412。
    let reply = call(addr, "PUT", PATH, &eng, &[], Some(&first)).await;
    assert_eq!(reply.code, 428, "{}", reply.body);
    assert_eq!(reply.body["kind"], "precondition_required");
    let fake = format!("\"{}\"", "0".repeat(64));
    let reply = put(addr, &eng, if_match(&fake), &first).await;
    assert_eq!(reply.code, 412, "{}", reply.body);
    assert_eq!(reply.body["current_etag"], Value::Null);
    let reply = put(addr, &eng, ("If-Match", "*"), &first).await;
    assert_eq!(reply.code, 400, "If-Match: * は受けない: {}", reply.body);

    // 最初の適用。
    let reply = put(addr, &eng, FIRST, &first).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["unchanged"], false);
    assert_eq!(reply.body["added"], json!(["alarm-1"]));
    assert_eq!(reply.body["applied"]["revision"], 1);
    assert_eq!(reply.body["applied"]["applied_by"], "eng");
    let etag = reply.etag().expect("ETag");
    // ETag は履歴の id・適用の世代・hash の先頭。
    assert_eq!(reply.body["applied"]["apply_generation"], 1);
    let history_id = current_history_id(dir.path()).await;
    assert_eq!(
        etag,
        format!(
            "\"{history_id}-1-{}\"",
            &first["hash"].as_str().unwrap()[..16]
        )
    );

    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.etag().as_deref(), Some(etag.as_str()));
    assert_eq!(reply.body["apply_generation"], 1);
    assert_eq!(reply.body["project_id"], "project-a");
    assert_eq!(reply.body["definitions"], list);

    // 2 度目の If-None-Match は 412（今の ETag を返す）。
    let reply = put(addr, &eng, FIRST, &first).await;
    assert_eq!(reply.code, 412, "{}", reply.body);
    assert_eq!(reply.body["current_etag"], etag.as_str());
    // 同じ版は何もしない。
    let reply = put(addr, &eng, if_match(&etag), &first).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["unchanged"], true);
    let seq_before = snapshot(addr, &eng).await["seq"].clone();
    // 古い ETag の適用は 412、同じ revision で別の定義は 409。
    let second = body(
        "project-a",
        2,
        &json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]),
    );
    let reply = put(addr, &eng, if_match(&fake), &second).await;
    assert_eq!(reply.code, 412, "{}", reply.body);
    let reused = body("project-a", 1, &json!([bit("alarm-2", "T2")]));
    let reply = put(addr, &eng, if_match(&etag), &reused).await;
    assert_eq!(reply.code, 409, "{}", reply.body);
    assert_eq!(reply.body["kind"], "revision_reused");
    assert_eq!(
        snapshot(addr, &eng).await["seq"],
        seq_before,
        "断った適用は何も変えない"
    );

    let reply = put(addr, &eng, if_match(&etag), &second).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["added"], json!(["alarm-2"]));
    let snap = snapshot(addr, &eng).await;
    assert_eq!(
        snap["seq"],
        seq_before.as_u64().unwrap() + 1,
        "1 つの適用は連番 1 つ"
    );
    assert_eq!(snap["applied"]["revision"], 2);
    assert_eq!(snap["applied"]["alarms"], 2);
    // タグの集まりが変わったので購読の世代を切り替え、Engine は未接続（Hub の購読は無い）。
    assert_eq!(snap["engine"]["state"], "unavailable", "{snap}");
    assert_eq!(snap["engine"]["reason"], "disconnected", "{snap}");
    let second_etag = reply.etag().unwrap();
    assert_eq!(reply.body["applied"]["apply_generation"], 2);
    assert!(
        events(dir.path())
            .await
            .iter()
            .any(|(kind, _, detail, _)| kind == "definitionsApplied"
                && detail["resubscribed"] == true),
        "タグの集まりを変えた適用は購読を切り替えた印を持つ"
    );

    // 同じ定義で revision だけ進めても ETag は変わり、前の ETag では適用できない
    // （PR #1490 のオーナーのレビュー: hash だけの ETag では版だけの同時更新を検知できない）。
    let second_list = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    let third = body("project-a", 3, &second_list);
    assert_eq!(third["hash"], second["hash"]);
    let reply = put(addr, &eng, if_match(&second_etag), &third).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["unchanged"], false);
    assert_eq!(reply.body["applied"]["apply_generation"], 3);
    let third_etag = reply.etag().unwrap();
    assert_ne!(third_etag, second_etag);
    let stale = body("project-a", 4, &second_list);
    let reply = put(addr, &eng, if_match(&second_etag), &stale).await;
    assert_eq!(reply.code, 412, "版だけ進めた後の古い ETag: {}", reply.body);
    assert_eq!(reply.body["current_etag"], third_etag.as_str());

    // 前の版の内容に戻しても、ETag は前のどれとも違い、最初の ETag は通らない。
    let back = body("project-a", 4, &list);
    assert_eq!(back["hash"], first["hash"]);
    let reply = put(addr, &eng, if_match(&third_etag), &back).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let back_etag = reply.etag().unwrap();
    for earlier in [&etag, &second_etag, &third_etag] {
        assert_ne!(&back_etag, earlier);
    }
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 5, &list)).await;
    assert_eq!(
        reply.code, 412,
        "内容が同じでも最初の ETag は通らない: {}",
        reply.body
    );
    server.shutdown().await.unwrap();

    // 適用のイベントは受理した 4 回だけ（同じ版・断った適用は書かない）。押した人つき。
    let applied: Vec<_> = events(dir.path())
        .await
        .into_iter()
        .filter(|(kind, ..)| kind == "definitionsApplied")
        .collect();
    assert_eq!(applied.len(), 4, "{applied:?}");
    assert_eq!(applied[0].3.as_deref(), Some("eng"));
    assert_eq!(applied[1].2["previous"]["revision"], 1);
    assert_eq!(applied[1].2["added"], json!(["alarm-2"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_body_hash_or_definition_is_refused_and_nothing_is_applied() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();

    // 別の hub_id は 404。
    let reply = call(
        addr,
        "PUT",
        "/api/v1/definitions/hub-b",
        &eng,
        &[FIRST],
        Some(&body("project-a", 1, &json!([bit("alarm-1", "T1")]))),
    )
    .await;
    assert_eq!(
        (reply.code, &reply.body["kind"]),
        (404, &json!("unknown_hub"))
    );
    let reply = call(addr, "GET", "/api/v1/definitions/hub-b", &eng, &[], None).await;
    assert_eq!(reply.code, 404);

    // hash の不一致（計算した値を返す）。
    let list = json!([bit("alarm-1", "T1")]);
    let mut wrong = body("project-a", 1, &list);
    let right = wrong["hash"].clone();
    wrong["hash"] = json!("f".repeat(64));
    let reply = put(addr, &eng, FIRST, &wrong).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "hash_mismatch");
    assert_eq!(reply.body["computed"], right);

    // 検査の誤り: どの警報の何が悪いか。
    let mut bad = bit("alarm-2", "");
    bad["onDelayMs"] = json!(-5);
    let list = json!([bit("alarm-1", "T1"), bit("alarm-1", "T9"), bad]);
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "invalid_definitions");
    let problems: Vec<(u64, String, String)> = reply.body["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["index"].as_u64().unwrap(),
                p["field"].as_str().unwrap().to_owned(),
                p["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        problems,
        [
            (1, "id".into(), "duplicate".into()),
            (2, "source.tag".into(), "empty".into()),
            (2, "onDelayMs".into(), "out_of_range".into()),
        ]
    );

    // 上下限は第 1 段階では受けない。件数の上限。知らない欄。
    let threshold = json!([{
        "id": "a", "name": "a", "enabled": true, "severity": "high",
        "source": { "kind": "threshold", "tag": "T", "limits": { "h": { "value": 1, "severity": "high" } } },
    }]);
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &threshold)).await;
    assert_eq!(reply.code, 400);
    assert_eq!(reply.body["problems"][0]["code"], "unsupported");
    let many = Value::Array(
        (0..=definitions::MAX_DEFINITIONS)
            .map(|i| bit(&format!("a{i}"), "T"))
            .collect(),
    );
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &many)).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    let mut unknown = body("project-a", 1, &json!([bit("alarm-1", "T1")]));
    unknown["projectId"] = json!("x");
    let reply = put(addr, &eng, FIRST, &unknown).await;
    assert_eq!(reply.code, 400, "{}", reply.body);

    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.code, 404, "どれも適用していない: {}", reply.body);
    server.shutdown().await.unwrap();
    assert!(events(dir.path()).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn as_many_definitions_as_the_limit_are_accepted() {
    assert_eq!(definitions::MAX_DEFINITIONS, 4096);
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let list = |n: usize| Value::Array((0..n).map(|i| bit(&format!("a{i}"), "T")).collect());
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list(4097))).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "bad_request");
    assert_eq!(reply.body["message"], "definitions は 4096 件までです");
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list(4096))).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let snap = snapshot(addr, &eng).await;
    assert_eq!(snap["conditions"].as_array().unwrap().len(), 4096);
    server.shutdown().await.unwrap();
}

/// `PUT` と引き継ぎの本文は axum の既定（2 MB）を超えても受け、8 MiB を超えたら断る。
#[tokio::test(flavor = "multi_thread")]
async fn the_apply_body_limit_is_above_the_default_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let list = |message: usize| {
        let mut definition = bit("alarm-1", "T1");
        definition["message"] = json!("a".repeat(message));
        json!([definition])
    };
    let large = body("project-a", 1, &list(3 * 1024 * 1024));
    let too_large = body("project-a", 2, &list(8 * 1024 * 1024));

    let reply = put(addr, &eng, FIRST, &too_large).await;
    assert_eq!(reply.code, 400, "{}", reply.body["kind"]);
    assert_eq!(reply.body["kind"], "bad_request");
    let reply = put(addr, &eng, FIRST, &large).await;
    assert_eq!(reply.code, 200, "{}", reply.body["kind"]);
    let etag = reply.etag().unwrap();

    let takeover_body = |mut body: Value| {
        body["project_id"] = json!("project-b");
        body["from_project_id"] = json!("project-a");
        body
    };
    let reply = takeover(addr, &eng, &[if_match(&etag)], &takeover_body(too_large)).await;
    assert_eq!(reply.code, 400, "{}", reply.body["kind"]);
    assert_eq!(reply.body["kind"], "bad_request");
    let reply = takeover(addr, &eng, &[if_match(&etag)], &takeover_body(large)).await;
    assert_eq!(reply.code, 200, "{}", reply.body["kind"]);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_session_with_alarm_define_applies_and_another_project_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let key = read_key(addr, &admin).await;
    let reader = user(&server, "reader", &["alarm.read"]).await;
    let first = body("project-a", 1, &json!([bit("alarm-1", "T1")]));

    // API キー（alarm.read だけ。定義のスコープは作らない）・alarm.define の無い利用者・
    // 権限の無い管理者は 403。
    for token in [&key, &reader, &admin] {
        let reply = put(addr, token, FIRST, &first).await;
        assert_eq!(reply.code, 403, "{}", reply.body);
    }
    let reply = request(addr, "PUT", PATH, &[CSRF, FIRST], Some(&first)).await;
    assert_eq!(reply.code, 401);

    let reply = put(addr, &eng, FIRST, &first).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    // 読むのは API キーでもよい。
    let reply = call(addr, "GET", PATH, &key, &[], None).await;
    assert_eq!(reply.code, 200, "{}", reply.body);

    // 別の Project は 409（引き継ぎは P5b）。
    let other = body("project-b", 5, &json!([bit("alarm-1", "T1")]));
    let reply = put(addr, &eng, if_match(&etag), &other).await;
    assert_eq!(reply.code, 409, "{}", reply.body);
    assert_eq!(reply.body["kind"], "other_project");
    assert_eq!(reply.body["current_project_id"], "project-a");
    server.shutdown().await.unwrap();
}

/// 発報中・未確認の `alarm-1`（T1）と `alarm-2`（T2）を作る。
fn two_list() -> Value {
    let mut two = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    two[1]["message"] = json!("前の文言");
    two
}

async fn two_active(server: &RunningServer, eng: &str) -> (Value, String) {
    let addr = server.local_addr();
    let two = two_list();
    let reply = put(addr, eng, FIRST, &body("project-a", 1, &two)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(
            input.subscription(),
            HubConnection::Live,
        ))
        .await
        .unwrap();
    input
        .request(bit_value(input.subscription(), "T1", true))
        .await
        .unwrap();
    input
        .request(bit_value(input.subscription(), "T2", true))
        .await
        .unwrap();
    (two, reply.etag().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_evaluation_change_ends_the_round_and_a_display_change_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let (mut list, etag) = two_active(&server, &eng).await;
    let before = snapshot(addr, &eng).await;
    let first_round = condition(&before, "alarm-1").unwrap()["occurrence"].clone();
    let kept_round = condition(&before, "alarm-2").unwrap()["occurrence"].clone();
    assert_eq!(
        condition(&before, "alarm-2").unwrap()["display"],
        "active_unacked"
    );

    // alarm-1 は発報極性を変える（評価に関わる）、alarm-2 は文言・名前・優先度だけ（U9=a）。
    list[0]["source"]["activeWhen"] = json!(false);
    list[1]["message"] = json!("新しい文言");
    list[1]["name"] = json!("新しい名前");
    list[1]["severity"] = json!("low");
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["changed"], json!(["alarm-1"]));
    assert_eq!(reply.body["display_changed"], json!(["alarm-2"]));
    assert_eq!(reply.body["ended"], json!(["alarm-1"]));
    let etag = reply.etag().unwrap();

    let after = snapshot(addr, &eng).await;
    assert_eq!(after["seq"], before["seq"].as_u64().unwrap() + 1);
    let one = condition(&after, "alarm-1").unwrap();
    assert_eq!(one["display"], "normal", "{after}");
    assert_eq!(one["occurrence"], Value::Null);
    assert_eq!(
        one["unavailable"], "initial_value",
        "始め直して最初の値を待つ"
    );
    let two = condition(&after, "alarm-2").unwrap();
    assert_eq!(two["display"], "active_unacked", "回は続く");
    assert_eq!(two["occurrence"], kept_round);
    assert_eq!(two["message"], "新しい文言");
    assert_eq!(two["name"], "新しい名前");
    assert_eq!(two["severity"], "low");

    // alarm-2 を消すと削除で終わる。
    let reply = put(
        addr,
        &eng,
        if_match(&etag),
        &body("project-a", 3, &json!([list[0].clone()])),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["removed"], json!(["alarm-2"]));
    assert_eq!(reply.body["ended"], json!(["alarm-2"]));
    let after = snapshot(addr, &eng).await;
    assert!(condition(&after, "alarm-2").is_none(), "{after}");
    server.shutdown().await.unwrap();

    let ended: Vec<_> = events(dir.path())
        .await
        .into_iter()
        .filter(|(kind, ..)| kind == "ended" || kind == "definitionsApplied")
        .map(|(kind, alarm, detail, _)| {
            (
                kind,
                alarm,
                detail["reason"].clone(),
                detail["unacked"].clone(),
            )
        })
        .collect();
    assert_eq!(
        ended,
        [
            ("definitionsApplied".into(), None, Value::Null, Value::Null),
            (
                "ended".into(),
                Some("alarm-1".into()),
                json!("definitionChanged"),
                json!(true)
            ),
            ("definitionsApplied".into(), None, Value::Null, Value::Null),
            (
                "ended".into(),
                Some("alarm-2".into()),
                json!("definitionDeleted"),
                json!(true)
            ),
            ("definitionsApplied".into(), None, Value::Null, Value::Null),
        ]
    );
    let _ = first_round;
    // 最後の状態の行も消える。
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT alarm_id FROM condition_states ORDER BY alarm_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    pool.close().await;
    assert_eq!(rows, ["alarm-1"]);
}

/// `ended` は終える時点で発報中か未確認の回だけ書く。復帰して確認も済んだ警報は、最後の回の
/// 識別子が残っていても終わった回なので書かない（PR #1490 の Codex の指摘）。
#[tokio::test(flavor = "multi_thread")]
async fn only_a_round_that_is_active_or_unacked_writes_ended_when_definitions_change() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let mut list = json!([
        bit("alarm-1", "T1"),
        bit("alarm-2", "T2"),
        bit("alarm-3", "T3"),
        bit("alarm-4", "T4")
    ]);
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    let input = server.input().unwrap();
    let sub = input.subscription();
    input
        .request(AlarmInput::connection(sub, HubConnection::Live))
        .await
        .unwrap();
    for tag in ["T1", "T2", "T3", "T4"] {
        input.request(bit_value(sub, tag, true)).await.unwrap();
    }
    // alarm-1: 発報 → 復帰 → ACK 済み。alarm-3: 復帰したが未確認。alarm-4: 発報中に ACK 済み。
    // alarm-2: 発報中で未確認。
    let snap = snapshot(addr, &eng).await;
    for id in ["alarm-1", "alarm-4"] {
        let c = condition(&snap, id).unwrap();
        input
            .request(AlarmInput::Ack {
                condition: id.into(),
                occurrence: c["occurrence"].as_str().unwrap().into(),
                recurrence: u32::try_from(c["recurrence"].as_u64().unwrap()).unwrap(),
                actor: AckActor::Session {
                    user: "op".into(),
                    account_id: None,
                    account_uid: "0123456789abcdef0123456789abcdef".into(),
                    terminal: None,
                }
                .into(),
                request_id: None,
            })
            .await
            .unwrap();
    }
    input.request(bit_value(sub, "T1", false)).await.unwrap();
    input.request(bit_value(sub, "T3", false)).await.unwrap();
    let snap = snapshot(addr, &eng).await;
    assert_eq!(condition(&snap, "alarm-1").unwrap()["display"], "normal");
    assert_ne!(
        condition(&snap, "alarm-1").unwrap()["occurrence"],
        Value::Null,
        "最後の回の識別子は残る"
    );
    assert_eq!(
        condition(&snap, "alarm-3").unwrap()["display"],
        "returned_unacked"
    );

    for i in 0..4 {
        list[i]["source"]["activeWhen"] = json!(false);
    }
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(
        reply.body["ended"],
        json!(["alarm-2", "alarm-3", "alarm-4"]),
        "ACK 済みで復帰した alarm-1 は入らない"
    );
    server.shutdown().await.unwrap();

    let ended: Vec<_> = events(dir.path())
        .await
        .into_iter()
        .filter(|(kind, ..)| kind == "ended")
        .map(|(_, alarm, detail, _)| (alarm.unwrap(), detail["unacked"].clone()))
        .collect();
    assert_eq!(
        ended,
        [
            ("alarm-2".to_owned(), json!(true)),
            ("alarm-3".to_owned(), json!(true)),
            ("alarm-4".to_owned(), json!(false)),
        ]
    );
}

/// 適用の `step` は他の警報の満了した待ちも確定する。終える警報の `ended` の判定は、その
/// 警報自身のイベントだけで決める（他の警報のイベントは保存するだけ）。
async fn ended_with_other_alarms_delay_settled(
    delayed_field: &str,
    a_active: bool,
    other_tag_start: bool,
) -> (Value, Vec<(String, Option<String>)>) {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let mut list = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    list[1][delayed_field] = json!(150);
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    let input = server.input().unwrap();
    let sub = input.subscription();
    input
        .request(AlarmInput::connection(sub, HubConnection::Live))
        .await
        .unwrap();
    // alarm-1 は発報して ACK 済み。a_active でなければさらに復帰させて正常にする。
    input.request(bit_value(sub, "T1", true)).await.unwrap();
    input
        .request(bit_value(sub, "T2", other_tag_start))
        .await
        .unwrap();
    let snap = snapshot(addr, &eng).await;
    let c = condition(&snap, "alarm-1").unwrap();
    input
        .request(AlarmInput::Ack {
            condition: "alarm-1".into(),
            occurrence: c["occurrence"].as_str().unwrap().into(),
            recurrence: u32::try_from(c["recurrence"].as_u64().unwrap()).unwrap(),
            actor: AckActor::Session {
                user: "op".into(),
                account_id: None,
                account_uid: "0123456789abcdef0123456789abcdef".into(),
                terminal: None,
            }
            .into(),
            request_id: None,
        })
        .await
        .unwrap();
    if !a_active {
        input.request(bit_value(sub, "T1", false)).await.unwrap();
    }
    if delayed_field == "offDelayMs" {
        // alarm-2 を復帰の遅延中にする（満了は次の `step` で確定する）。
        input.request(bit_value(sub, "T2", false)).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(400)).await;

    list[0]["source"]["activeWhen"] = json!(false);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let ended = reply.body["ended"].clone();
    server.shutdown().await.unwrap();
    let kinds = events(dir.path())
        .await
        .into_iter()
        .filter(|(kind, ..)| matches!(kind.as_str(), "ended" | "returned" | "occurred"))
        .map(|(kind, alarm, ..)| (kind, alarm))
        .collect();
    (ended, kinds)
}

#[tokio::test(flavor = "multi_thread")]
async fn another_alarms_settled_return_does_not_hide_the_ended_of_an_active_acked_alarm() {
    let (ended, kinds) = ended_with_other_alarms_delay_settled("offDelayMs", true, true).await;
    assert_eq!(ended, json!(["alarm-1"]), "{kinds:?}");
    assert!(
        kinds.contains(&("returned".to_owned(), Some("alarm-2".to_owned()))),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&("ended".to_owned(), Some("alarm-1".to_owned()))),
        "{kinds:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_alarms_settled_occurrence_does_not_add_an_ended_to_a_finished_alarm() {
    let (ended, kinds) = ended_with_other_alarms_delay_settled("onDelayMs", false, true).await;
    assert_eq!(ended, json!([]), "{kinds:?}");
    assert!(
        kinds.contains(&("occurred".to_owned(), Some("alarm-2".to_owned()))),
        "{kinds:?}"
    );
    assert!(
        !kinds.contains(&("ended".to_owned(), Some("alarm-1".to_owned()))),
        "{kinds:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_applied_definitions_are_judged_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let (_, etag) = two_active(&server, &eng).await;
    let round = condition(&snapshot(addr, &eng).await, "alarm-1").unwrap()["occurrence"].clone();
    server.shutdown().await.unwrap();

    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let eng = login(addr, "eng", "eng-password-1").await;
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.etag().as_deref(), Some(etag.as_str()));
    // ふつうの再起動では履歴の id は変わらず、前の ETag の If-Match が通る。
    let same = body("project-a", 1, &two_list());
    let reply = put(addr, &eng, if_match(&etag), &same).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["unchanged"], true);
    assert_eq!(reply.etag().as_deref(), Some(etag.as_str()));
    let snap = snapshot(addr, &eng).await;
    assert_eq!(snap["applied"]["revision"], 1, "{snap}");
    assert_eq!(snap["applied"]["applied_by"], "eng");
    assert_eq!(
        condition(&snap, "alarm-1").unwrap()["occurrence"],
        round,
        "回を戻す"
    );
    assert_eq!(condition(&snap, "alarm-2").unwrap()["message"], "前の文言");
    // 同じ定義で判定が続く（復帰で返る）。
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(
            input.subscription(),
            HubConnection::Live,
        ))
        .await
        .unwrap();
    input
        .request(bit_value(input.subscription(), "T1", false))
        .await
        .unwrap();
    let snap = snapshot(addr, &eng).await;
    assert_eq!(
        condition(&snap, "alarm-1").unwrap()["display"],
        "returned_unacked"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_changes_when_the_apply_cannot_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let (mut list, etag) = two_active(&server, &eng).await;
    let before = snapshot(addr, &eng).await;

    sql(
        dir.path(),
        "CREATE TRIGGER refuse_apply BEFORE UPDATE ON applied_definitions \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .await;
    list[0]["source"]["activeWhen"] = json!(false);
    let next = body("project-a", 2, &list);
    let history_seq = snapshot(addr, &eng).await["history_seq"].clone();
    let reply = put(addr, &eng, if_match(&etag), &next).await;
    assert_eq!(reply.code, 503, "{}", reply.body);
    assert_eq!(reply.body["kind"], "store_error");
    assert_eq!(snapshot(addr, &eng).await["history_seq"], history_seq);

    let after = snapshot(addr, &eng).await;
    assert_eq!(after["seq"], before["seq"], "Engine は前のまま");
    assert_eq!(after["applied"]["revision"], 1, "版も前のまま");
    assert_eq!(after["conditions"], before["conditions"]);
    assert!(after["engine"]["store_error"].is_string(), "{after}");
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.etag().as_deref(), Some(etag.as_str()));
    assert!(events(dir.path())
        .await
        .iter()
        .all(|(kind, ..)| kind != "ended"));

    // 書けるようになれば同じ要求が通る（前の版の ETag のまま）。
    sql(dir.path(), "DROP TRIGGER refuse_apply").await;
    let reply = put(addr, &eng, if_match(&etag), &next).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["ended"], json!(["alarm-1"]));
    assert_eq!(
        snapshot(addr, &eng).await["engine"]["store_error"],
        Value::Null
    );
    server.shutdown().await.unwrap();
}

// ---- 購読の差し替え（差し替えた Hub の購読で） ----

struct Probe;

impl HubIdProbe for Probe {
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        Box::pin(async { Ok(Some("hub-a".to_owned())) })
    }
}

fn reading(tag: &str, v: f64) -> TagReading {
    TagReading {
        tag: tag.into(),
        resolved: true,
        data_type: "bit".into(),
        v: Some(v),
        quality: Quality::Good,
        t: Some(1_700_000_000_000),
    }
}

fn up(readings: Vec<TagReading>) -> HubFeedState {
    up_in(1, readings)
}

/// tagclient の世代 `generation` の様子。
fn up_in(generation: u64, readings: Vec<TagReading>) -> HubFeedState {
    HubFeedState {
        connection: "live".into(),
        last_error: None,
        feed: HubFeed::Up {
            generation,
            readings,
        },
    }
}

/// `check` が真になるまで snapshot を読み直す（上限つき）。
async fn eventually(addr: SocketAddr, token: &str, check: impl Fn(&Value) -> bool) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let snap = snapshot(addr, token).await;
        if check(&snap) {
            return snap;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "待っても変わらない: {snap}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn display_of(snap: &Value, id: &str) -> Option<String> {
    condition(snap, id).and_then(|c| c["display"].as_str().map(str::to_owned))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_tag_rebuilds_the_subscription_and_the_same_tags_are_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    definitions::seed(
        dir.path(),
        "hub-a",
        "project-a",
        1,
        &json!([bit("alarm-1", "T1")]),
    )
    .await
    .unwrap();
    // T1 は 0、T2 は 1。
    let (_feed, rx) = watch::channel(up(vec![reading("T1", 0.0), reading("T2", 1.0)]));
    let built: Arc<Mutex<Vec<BTreeSet<String>>>> = Arc::default();
    let factory: HubLinkFactory = {
        let built = built.clone();
        Arc::new(move |tags: &BTreeSet<String>| {
            built.lock().unwrap().push(tags.clone());
            Ok::<_, HubLinkError>(HubLink::new(rx.clone(), Arc::new(Probe)))
        })
    };
    let server = start_with_hub_links(config(dir.path()), factory)
        .await
        .unwrap();
    let addr = server.local_addr();
    let (_admin, eng) = users(&server).await;
    eventually(addr, &eng, |s| s["engine"]["state"] == "running").await;
    let etag = call(addr, "GET", PATH, &eng, &[], None)
        .await
        .etag()
        .unwrap();
    let tags = |list: &[&str]| {
        list.iter()
            .map(|t| (*t).to_owned())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(*built.lock().unwrap(), [tags(&["T1"])]);

    // T2 の警報を足す: 購読を T1・T2 で作り直し、T2 の今の値で発報する。
    let list = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    let snap = eventually(addr, &eng, |s| {
        display_of(s, "alarm-2").as_deref() == Some("active_unacked")
            && s["engine"]["state"] == "running"
    })
    .await;
    assert_eq!(display_of(&snap, "alarm-1").as_deref(), Some("normal"));
    assert_eq!(*built.lock().unwrap(), [tags(&["T1"]), tags(&["T1", "T2"])]);

    // タグが同じ変更（alarm-1 の発報極性）は作り直さず、今の値を入れ直して判定し直す。
    let mut list = list;
    list[0]["source"]["activeWhen"] = json!(false);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 3, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    eventually(addr, &eng, |s| {
        display_of(s, "alarm-1").as_deref() == Some("active_unacked")
            && s["engine"]["state"] == "running"
    })
    .await;
    assert_eq!(built.lock().unwrap().len(), 2, "タグが同じなら作り直さない");
    server.shutdown().await.unwrap();
}

/// 同じタグに `bit` のある定義を足す適用は断り、`bit` の無い適用中の警報を巻き込まない（#1620）。
#[tokio::test(flavor = "multi_thread")]
async fn mixing_a_word_bit_into_a_running_alarms_tag_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    definitions::seed(
        dir.path(),
        "hub-a",
        "project-a",
        1,
        &json!([bit("alarm-1", "T1")]),
    )
    .await
    .unwrap();
    // 0/1 を持つ整数のタグ。
    let word = |v: f64| TagReading {
        data_type: "u16".into(),
        ..reading("T1", v)
    };
    let (feed, rx) = watch::channel(up(vec![word(0.0)]));
    let factory: HubLinkFactory = Arc::new(move |_: &BTreeSet<String>| {
        Ok::<_, HubLinkError>(HubLink::new(rx.clone(), Arc::new(Probe)))
    });
    let server = start_with_hub_links(config(dir.path()), factory)
        .await
        .unwrap();
    let addr = server.local_addr();
    let (_admin, eng) = users(&server).await;
    eventually(addr, &eng, |s| {
        s["engine"]["state"] == "running" && display_of(s, "alarm-1").as_deref() == Some("normal")
    })
    .await;
    let before = call(addr, "GET", PATH, &eng, &[], None).await;
    let etag = before.etag().unwrap();

    let mut with_bit = bit("alarm-2", "T1");
    with_bit["source"]["bit"] = json!(0);
    let list = json!([bit("alarm-1", "T1"), with_bit]);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "invalid_definitions");
    assert_eq!(reply.body["problems"][0]["index"], 1);
    assert_eq!(reply.body["problems"][0]["field"], "source.bit");
    assert_eq!(reply.body["problems"][0]["code"], "conflict");

    let after = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(after.etag().unwrap(), etag);
    assert_eq!(after.body, before.body);

    // 適用中の警報はそのまま発報できる。
    feed.send(up(vec![word(1.0)])).unwrap();
    eventually(addr, &eng, |s| {
        display_of(s, "alarm-1").as_deref() == Some("active_unacked")
    })
    .await;
    server.shutdown().await.unwrap();
}

/// 照合（`hub_id` の応答）を `open` が真になるまで返さない口。
struct GatedProbe(watch::Receiver<bool>);

impl HubIdProbe for GatedProbe {
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        let mut open = self.0.clone();
        Box::pin(async move {
            open.wait_for(|open| *open)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Some("hub-a".to_owned()))
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rebuilding_the_subscription_first_makes_the_engine_disconnected_and_drops_the_old_delay() {
    let dir = tempfile::tempdir().unwrap();
    // alarm-1 は T1 が 1 の間、上限の遅延を待つ（試験の間は満了しない）。
    let mut delayed = bit("alarm-1", "T1");
    delayed["onDelayMs"] = json!(600_000);
    definitions::seed(
        dir.path(),
        "hub-a",
        "project-a",
        1,
        &json!([delayed.clone()]),
    )
    .await
    .unwrap();
    let (_feed, rx) = watch::channel(up(vec![reading("T1", 1.0), reading("T2", 0.0)]));
    // 2 つ目の購読（作り直した後）の照合は `gate` を開けるまで返さない。
    let (gate, gate_rx) = watch::channel(false);
    let built: Arc<Mutex<Vec<BTreeSet<String>>>> = Arc::default();
    let factory: HubLinkFactory = {
        let built = built.clone();
        Arc::new(move |tags: &BTreeSet<String>| {
            let mut built = built.lock().unwrap();
            built.push(tags.clone());
            let probe: Arc<dyn HubIdProbe> = if built.len() == 1 {
                Arc::new(Probe)
            } else {
                Arc::new(GatedProbe(gate_rx.clone()))
            };
            Ok::<_, HubLinkError>(HubLink::new(rx.clone(), probe))
        })
    };
    let server = start_with_hub_links(config(dir.path()), factory)
        .await
        .unwrap();
    let addr = server.local_addr();
    let (_admin, eng) = users(&server).await;
    eventually(addr, &eng, |s| {
        s["engine"]["state"] == "running" && condition(s, "alarm-1").unwrap()["delay"] == "on_delay"
    })
    .await;
    let etag = call(addr, "GET", PATH, &eng, &[], None)
        .await
        .etag()
        .unwrap();

    // T2 の警報を足す: 古い購読を閉じる前に Engine が未接続になり、alarm-1 の待ちは消える。
    // 新しい購読の照合が返らない間も未接続のまま（閉じた購読の値で判定を進めない）。
    let list = json!([delayed, bit("alarm-2", "T2")]);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let snap = eventually(addr, &eng, |s| {
        s["engine"]["state"] == "unavailable" && built.lock().unwrap().len() == 2
    })
    .await;
    assert_eq!(snap["engine"]["reason"], "disconnected", "{snap}");
    let alarm_1 = condition(&snap, "alarm-1").unwrap();
    assert_eq!(alarm_1["delay"], Value::Null, "{snap}");
    assert_eq!(display_of(&snap, "alarm-1").as_deref(), Some("normal"));
    assert!(
        !events(dir.path())
            .await
            .iter()
            .any(|(kind, _, _, _)| kind == "occurred"),
        "閉じた購読の値で発報しない"
    );

    // 新しい購読の照合が済んだら Live と今の値が入り、判定し直す（alarm-1 は待ちから）。
    gate.send_replace(true);
    let snap = eventually(addr, &eng, |s| {
        s["engine"]["state"] == "running" && condition(s, "alarm-1").unwrap()["delay"] == "on_delay"
    })
    .await;
    assert_eq!(display_of(&snap, "alarm-2").as_deref(), Some("normal"));
    let tags = |list: &[&str]| {
        list.iter()
            .map(|t| (*t).to_owned())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(*built.lock().unwrap(), [tags(&["T1"]), tags(&["T1", "T2"])]);
    server.shutdown().await.unwrap();
}

/// 1 回目は答え、2 回目からは `gate` を開けるまで返さない照合の口（前の購読の橋を照合の中で
/// 止めて、見張りが前の購読を閉じ終えるのを待たせる）。
struct GatedAfterFirst {
    calls: AtomicUsize,
    gate: watch::Receiver<bool>,
}

impl HubIdProbe for GatedAfterFirst {
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        let mut gate = self.gate.clone();
        Box::pin(async move {
            if !first {
                gate.wait_for(|open| *open)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok(Some("hub-a".to_owned()))
        })
    }
}

/// `check` が真になるまで待つ（上限つき）。
async fn wait_until(what: &str, check: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !check() {
        assert!(tokio::time::Instant::now() < deadline, "{what} にならない");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// PR #1490 のオーナーのレビュー: タグの集まりを変える適用は、確定する step で購読の世代を
/// 切り替える。前の購読の橋が閉じ終えるまでに送る `Live` と値は断り、新しい定義（既にある
/// タグに足した警報）は新しい購読の照合済みの初期値から判定する。
#[tokio::test(flavor = "multi_thread")]
async fn the_old_subscription_cannot_feed_the_new_definitions_while_it_closes() {
    let dir = tempfile::tempdir().unwrap();
    definitions::seed(
        dir.path(),
        "hub-a",
        "project-a",
        1,
        &json!([bit("alarm-1", "T1")]),
    )
    .await
    .unwrap();
    // T1 は 0、T2 は 1（足す alarm-2 が発報する値）。
    let readings = || vec![reading("T1", 0.0), reading("T2", 1.0)];
    let (feed, rx) = watch::channel(up(readings()));
    // 前の購読の 2 回目の照合は `old_gate`、新しい購読の照合は `new_gate` を開けるまで返さない。
    let (old_gate, old_gate_rx) = watch::channel(false);
    let (new_gate, new_gate_rx) = watch::channel(false);
    let built: Arc<Mutex<Vec<BTreeSet<String>>>> = Arc::default();
    let factory: HubLinkFactory = {
        let built = built.clone();
        Arc::new(move |tags: &BTreeSet<String>| {
            let mut built = built.lock().unwrap();
            built.push(tags.clone());
            let probe: Arc<dyn HubIdProbe> = if built.len() == 1 {
                Arc::new(GatedAfterFirst {
                    calls: AtomicUsize::new(0),
                    gate: old_gate_rx.clone(),
                })
            } else {
                Arc::new(GatedProbe(new_gate_rx.clone()))
            };
            Ok::<_, HubLinkError>(HubLink::new(rx.clone(), probe))
        })
    };
    let server = start_with_hub_links(config(dir.path()), factory)
        .await
        .unwrap();
    let addr = server.local_addr();
    let (_admin, eng) = users(&server).await;
    eventually(addr, &eng, |s| {
        s["engine"]["state"] == "running" && display_of(s, "alarm-1").as_deref() == Some("normal")
    })
    .await;
    let etag = call(addr, "GET", PATH, &eng, &[], None)
        .await
        .etag()
        .unwrap();

    // 前の購読を照合の中で止める（次の世代を見せる。橋は未接続を入れて照合を待つ）。橋は
    // 照合の応答まで止めの知らせを見ないので、見張りは前の購読を閉じ終えられない。
    feed.send_replace(up_in(2, readings()));
    eventually(addr, &eng, |s| s["engine"]["state"] == "unavailable").await;

    // T2 に警報を足す（タグの集まりが変わる）。
    let list = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(built.lock().unwrap().len(), 1, "前の購読はまだ閉じていない");

    // 前の購読の照合を返す: 前の橋は Live と今の値（T2 は 1）を前の世代で送ってから止まる。
    old_gate.send_replace(true);
    wait_until("新しい購読を作る", || {
        built.lock().unwrap().len() == 2
    })
    .await;
    // 前の橋が送った物を判定の task が処理し終えるまで待つ（同じ口の後ろに並べて待つ）。
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(u64::MAX, HubConnection::Live))
        .await
        .unwrap();
    let snap = snapshot(addr, &eng).await;
    assert_eq!(snap["engine"]["state"], "unavailable", "{snap}");
    assert_eq!(snap["engine"]["reason"], "disconnected", "{snap}");
    assert_eq!(display_of(&snap, "alarm-2").as_deref(), Some("normal"));
    assert!(
        !events(dir.path())
            .await
            .iter()
            .any(|(kind, _, _, _)| kind == "occurred"),
        "前の購読の値で新しい定義を発報しない"
    );

    // 新しい購読の照合が済んだら、その初期値から判定する（alarm-2 が発報）。
    new_gate.send_replace(true);
    eventually(addr, &eng, |s| {
        s["engine"]["state"] == "running"
            && display_of(s, "alarm-2").as_deref() == Some("active_unacked")
    })
    .await;
    assert!(events(dir.path())
        .await
        .iter()
        .any(|(kind, alarm, _, _)| kind == "occurred" && alarm.as_deref() == Some("alarm-2")));
    server.shutdown().await.unwrap();
}

/// PR #1490 の Codex の指摘: 見張りが最初に動く前に、タグの集まりを変える適用が処理されても、
/// 見張りは購読の世代の違いを見て購読を作る（起動のときに未適用なら最初の購読は無い）。
#[tokio::test(flavor = "multi_thread")]
async fn an_apply_handled_before_the_supervisor_starts_still_builds_the_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let pool = store::open(dir.path()).await.unwrap();
    let session = store::begin_session(&pool).await.unwrap();
    let clock = Clock::new();
    let rt = AlarmRuntime::start_applied(pool.clone(), "hub-a", &session, None, clock.now())
        .await
        .unwrap();
    // 起動のときに読んだ購読の世代（未適用なので購読は作らない）。
    let specs = rt.subscribe_specs();
    let first_subscription = specs.borrow().subscription;
    let (stop, stopped) = oneshot::channel::<()>();
    let (input, task) = runtime::spawn(rt, clock, stopped);

    // 見張りより先に適用を処理する。
    let list = vec![bit("alarm-1", "T1")];
    let outcome = input
        .apply_definitions(ApplyCommand {
            project_id: "project-a".into(),
            revision: 1,
            hash: definitions::definitions_hash(&list).unwrap(),
            body: definitions::canonical_json(&Value::Array(list.clone())).unwrap(),
            definitions: definitions::parse_definitions(&list).unwrap(),
            precondition: Precondition::NoneApplied,
            applier: Applier {
                username: "eng".into(),
                account_id: None,
                account_uid: "account-1".into(),
            },
            mode: ApplyMode::Apply,
        })
        .await
        .unwrap();
    assert_eq!(outcome.added, ["alarm-1"]);
    assert_ne!(input.subscription(), first_subscription);

    let (_feed, rx) = watch::channel(up(vec![reading("T1", 1.0)]));
    let built: Arc<Mutex<Vec<BTreeSet<String>>>> = Arc::default();
    let factory: HubLinkFactory = {
        let built = built.clone();
        Arc::new(move |tags: &BTreeSet<String>| {
            built.lock().unwrap().push(tags.clone());
            Ok::<_, HubLinkError>(HubLink::new(rx.clone(), Arc::new(Probe)))
        })
    };
    let supervisor = hub::spawn_supervisor(
        factory,
        None,
        first_subscription,
        "hub-a".into(),
        specs,
        input.clone(),
        Arc::new(watch::channel(None).0),
    );
    wait_until("購読を作る", || built.lock().unwrap().len() == 1).await;
    assert_eq!(*built.lock().unwrap(), [BTreeSet::from(["T1".to_owned()])]);
    // 作った購読の照合済みの値で判定する（alarm-1 が発報）。
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let occurred: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE kind = 'occurred'")
                .fetch_one(&pool)
                .await
                .unwrap();
        if occurred == 1 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "発報しない");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    supervisor.shutdown().await;
    let _ = stop.send(());
    task.await.unwrap();
    pool.close().await;
}

/// 適用の世代は DB の中の数なので、復元の後に同じ番号が別の適用に再び振られる。履歴の id を
/// `ETag` に含め、復元の前に見た `ETag` を通さない（PR #1490 のオーナーのレビュー）。
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_changes_the_etag_even_when_the_apply_generation_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let backups = tempfile::tempdir().unwrap();
    let backup = backups.path().join("alarm.db");
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let list = json!([bit("alarm-1", "T1")]);

    // 世代 1 を適用 → バックアップ → 同じ定義で revision だけ進める（世代 2）。
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let first_etag = reply.etag().unwrap();
    {
        let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
            .await
            .unwrap();
        let escaped = backup.to_string_lossy().replace('\'', "''");
        sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM INTO '{escaped}'")))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }
    let reply = put(
        addr,
        &eng,
        if_match(&first_etag),
        &body("project-a", 2, &list),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["applied"]["apply_generation"], 2);
    let before_restore = reply.etag().unwrap();
    server.shutdown().await.unwrap();

    // 戻す（世代 1 の DB）。同じ定義で revision をさらに進めると、世代は 2 の再利用になる。
    banto_alarm_server_core::restore::run_restore(dir.path(), &backup)
        .await
        .unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let eng = login(addr, "eng", "eng-password-1").await;
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    let restored_etag = reply.etag().unwrap();
    assert_ne!(restored_etag, first_etag, "履歴の id が新しい");
    let reply = put(
        addr,
        &eng,
        if_match(&restored_etag),
        &body("project-a", 12, &list),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(
        reply.body["applied"]["apply_generation"], 2,
        "世代が復元の前と同じ番号になる"
    );
    let after_restore = reply.etag().unwrap();
    assert_ne!(after_restore, before_restore);
    // 復元の前に見た ETag は、世代・hash が同じでも通らない。
    let reply = put(
        addr,
        &eng,
        if_match(&before_restore),
        &body("project-a", 13, &list),
    )
    .await;
    assert_eq!(reply.code, 412, "{}", reply.body);
    assert_eq!(reply.body["current_etag"], after_restore.as_str());
    server.shutdown().await.unwrap();
}

fn command(revision: u64, list: &Value, precondition: Precondition) -> ApplyCommand {
    let list = list.as_array().unwrap();
    ApplyCommand {
        project_id: "project-a".into(),
        revision,
        hash: definitions::definitions_hash(list).unwrap(),
        body: definitions::canonical_json(&Value::Array(list.clone())).unwrap(),
        definitions: definitions::parse_definitions(list).unwrap(),
        precondition,
        applier: Applier {
            username: "eng".into(),
            account_id: None,
            account_uid: "account-1".into(),
        },
        mode: ApplyMode::Apply,
    }
}

fn at(mono_ms: u64) -> banto_alarm::Now {
    banto_alarm::Now {
        mono_ms,
        wall_ms: 1_700_000_000_000 + i64::try_from(mono_ms).unwrap(),
    }
}

/// PR #1490 の Codex の指摘（P2）: タグの集まりを変えずに警報 A を変える適用の `step` が、
/// 再接続の後に始まった警報 B の遅延（満了済み）も確定する。B の発生には印が付くが、適用の
/// 後はふつうの入力と同じ後始末で B の印を外し、次の B の変化には印を付けない。時刻は
/// 判定の部分へ直接渡す（task の満了で先に確定させない）。
#[tokio::test(flavor = "multi_thread")]
async fn a_delay_settled_by_an_apply_drops_the_mark_of_the_other_alarm() {
    let dir = tempfile::tempdir().unwrap();
    let pool = store::open(dir.path()).await.unwrap();
    let session = store::begin_session(&pool).await.unwrap();
    let mut rt = AlarmRuntime::start_applied(pool.clone(), "hub-a", &session, None, at(0))
        .await
        .unwrap();
    let mut list = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    list[1]["onDelayMs"] = json!(100);
    rt.apply_definitions(at(0), command(1, &list, Precondition::NoneApplied))
        .await
        .unwrap();
    let history = store::history_id(&pool).await.unwrap();
    let etag = rt.applied().unwrap().etag(&history);
    let sub = rt.subscription();
    // 切断 → 再接続で全部の警報に印。alarm-1 は値で印が外れ、alarm-2 は遅延の間だけ保つ。
    for (ms, connection) in [(10, HubConnection::Disconnected), (20, HubConnection::Live)] {
        rt.apply(at(ms), &AlarmInput::connection(sub, connection))
            .await
            .unwrap();
    }
    rt.apply(at(30), &bit_value(sub, "T1", false))
        .await
        .unwrap();
    rt.apply(at(40), &bit_value(sub, "T2", true)).await.unwrap();

    // alarm-2 の遅延が満了した後に、タグを変えずに alarm-1 の発報極性だけ変える。
    list[0]["source"]["activeWhen"] = json!(false);
    rt.apply_definitions(at(500), command(2, &list, Precondition::Matches(etag)))
        .await
        .unwrap();
    assert_eq!(rt.subscription(), sub, "タグの集まりは変わらない");

    // alarm-2 の次の変化（復帰）は障害の間の変化ではない。
    rt.apply(at(600), &bit_value(sub, "T2", false))
        .await
        .unwrap();
    pool.close().await;

    let marks: Vec<(String, bool)> = events(dir.path())
        .await
        .into_iter()
        .filter(|(_, alarm, ..)| alarm.as_deref() == Some("alarm-2"))
        .filter(|(kind, ..)| matches!(kind.as_str(), "occurred" | "returned"))
        .map(|(kind, _, detail, _)| {
            let marked = detail.get("changedWhileUnavailable") == Some(&json!(true));
            (kind, marked)
        })
        .collect();
    assert_eq!(
        marks,
        [
            ("occurred".to_owned(), true),
            ("returned".to_owned(), false)
        ],
    );
}

async fn kinds_with_revision(dir: &Path) -> Vec<(String, Option<i64>)> {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows: Vec<(String, Option<i64>)> =
        sqlx::query_as("SELECT kind, project_revision FROM events ORDER BY seq")
            .fetch_all(&pool)
            .await
            .unwrap();
    pool.close().await;
    rows
}

/// PR #1491 のオーナーのレビュー（P2）: 終える警報の無い適用で、満了した待ちの確定が購読の
/// 切り替えの `step` に入ると新しい版で保存される。満了は適用の前に旧い版で済ませ、新しい版に
/// なるのは購読の切り替えの境目だけにする。
#[tokio::test(flavor = "multi_thread")]
async fn a_delay_expired_before_an_apply_stays_in_the_old_revision() {
    let dir = tempfile::tempdir().unwrap();
    let pool = store::open(dir.path()).await.unwrap();
    let session = store::begin_session(&pool).await.unwrap();
    let mut rt = AlarmRuntime::start_applied(pool.clone(), "hub-a", &session, None, at(0))
        .await
        .unwrap();
    let mut list = json!([bit("alarm-1", "T1")]);
    list[0]["onDelayMs"] = json!(100);
    rt.apply_definitions(at(0), command(1, &list, Precondition::NoneApplied))
        .await
        .unwrap();
    let history = store::history_id(&pool).await.unwrap();
    let etag = rt.applied().unwrap().etag(&history);
    let sub = rt.subscription();
    for (ms, connection) in [(10, HubConnection::Disconnected), (20, HubConnection::Live)] {
        rt.apply(at(ms), &AlarmInput::connection(sub, connection))
            .await
            .unwrap();
    }
    rt.apply(at(30), &bit_value(sub, "T1", false))
        .await
        .unwrap();
    rt.apply(at(40), &bit_value(sub, "T1", true)).await.unwrap();

    // 遅延が満了した後に、終える警報なしで別のタグの警報を足す（購読が切り替わる）。
    let mut next = list.clone();
    next.as_array_mut().unwrap().push(bit("alarm-2", "T2"));
    rt.apply_definitions(at(500), command(2, &next, Precondition::Matches(etag)))
        .await
        .unwrap();
    pool.close().await;

    let rows = kinds_with_revision(dir.path()).await;
    let revision_of = |kind: &str| {
        rows.iter()
            .rev()
            .find(|(k, _)| k == kind)
            .unwrap_or_else(|| panic!("{kind} が無い: {rows:?}"))
            .1
    };
    assert_eq!(revision_of("occurred"), Some(1), "{rows:?}");
    assert_eq!(revision_of("engineUnavailableStarted"), Some(2), "{rows:?}");
    assert_eq!(revision_of("definitionsApplied"), Some(2), "{rows:?}");
}

/// 引き継ぎでも、満了した待ちは旧い Project のイベントに入る。
#[tokio::test(flavor = "multi_thread")]
async fn a_delay_expired_before_a_takeover_stays_in_the_old_project() {
    let dir = tempfile::tempdir().unwrap();
    let pool = store::open(dir.path()).await.unwrap();
    let session = store::begin_session(&pool).await.unwrap();
    let mut rt = AlarmRuntime::start_applied(pool.clone(), "hub-a", &session, None, at(0))
        .await
        .unwrap();
    let mut list = json!([bit("alarm-1", "T1")]);
    list[0]["onDelayMs"] = json!(100);
    rt.apply_definitions(at(0), command(1, &list, Precondition::NoneApplied))
        .await
        .unwrap();
    let history = store::history_id(&pool).await.unwrap();
    let etag = rt.applied().unwrap().etag(&history);
    let sub = rt.subscription();
    for (ms, connection) in [(10, HubConnection::Disconnected), (20, HubConnection::Live)] {
        rt.apply(at(ms), &AlarmInput::connection(sub, connection))
            .await
            .unwrap();
    }
    rt.apply(at(30), &bit_value(sub, "T1", false))
        .await
        .unwrap();
    rt.apply(at(40), &bit_value(sub, "T1", true)).await.unwrap();

    let mut other = command(1, &list, Precondition::Matches(etag));
    other.project_id = "project-b".into();
    other.mode = ApplyMode::Takeover {
        from_project_id: "project-a".into(),
    };
    rt.apply_definitions(at(500), other).await.unwrap();
    pool.close().await;

    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT kind, project_id FROM events ORDER BY seq")
            .fetch_all(&pool)
            .await
            .unwrap();
    pool.close().await;
    let project_of = |kind: &str| {
        rows.iter()
            .rev()
            .find(|(k, _)| k == kind)
            .unwrap_or_else(|| panic!("{kind} が無い: {rows:?}"))
            .1
            .clone()
    };
    assert_eq!(
        project_of("occurred").as_deref(),
        Some("project-a"),
        "{rows:?}"
    );
    assert_eq!(
        project_of("projectTakenOver").as_deref(),
        Some("project-b"),
        "{rows:?}"
    );
}

// ---- 別の Project への引き継ぎ（P5b、設計 §6「P5b で決めたこと」） ----

const TAKEOVER: &str = "/api/v1/definitions/hub-a/takeover";

fn takeover_body(from: &str, project: &str, revision: u64, list: &Value) -> Value {
    let mut body = body(project, revision, list);
    body["from_project_id"] = json!(from);
    body
}

async fn takeover(addr: SocketAddr, token: &str, extra: &[(&str, &str)], body: &Value) -> Reply {
    call(addr, "POST", TAKEOVER, token, extra, Some(body)).await
}

/// 引き継ぎは、同じ id・同じ定義・同じタグでも前の Project の回を全部終え（発報中・未確認なら
/// `ended`〔`projectReplaced`〕）、新しい Project の定義で初期値待ちから始め、購読の世代を
/// 進めて前の世代の値と通信の状態を断る。履歴の id は変わらない。引き継いだ後は新しい Project
/// の `PUT` が通り、前の Project の `PUT` は `other_project`。再起動の後も新しい Project で
/// 判定が続く。
#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_ends_every_round_and_judges_the_new_project_from_initial_values() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let (list, etag) = two_active(&server, &eng).await;
    let history_before = current_history_id(dir.path()).await;
    let before = snapshot(addr, &eng).await;
    let old_round = condition(&before, "alarm-1").unwrap()["occurrence"].clone();
    assert!(old_round.is_string(), "{before}");
    let input = server.input().unwrap();
    let old_subscription = input.subscription();

    // 定義もタグも前と同じまま、別の Project として引き継ぐ。
    let reply = takeover(
        addr,
        &eng,
        &[if_match(&etag)],
        &takeover_body("project-a", "project-b", 7, &list),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["unchanged"], false);
    assert_eq!(reply.body["applied"]["project_id"], "project-b");
    assert_eq!(reply.body["applied"]["revision"], 7);
    assert_eq!(reply.body["applied"]["apply_generation"], 2);
    assert_eq!(reply.body["removed"], json!(["alarm-1", "alarm-2"]));
    assert_eq!(reply.body["added"], json!(["alarm-1", "alarm-2"]));
    assert_eq!(reply.body["ended"], json!(["alarm-1", "alarm-2"]));
    let new_etag = reply.etag().unwrap();
    assert_ne!(new_etag, etag);
    assert_eq!(current_history_id(dir.path()).await, history_before);

    // 購読の世代はタグの集まりが同じでも進む。
    let subscription = input.subscription();
    assert_eq!(subscription, old_subscription + 1);
    let after = snapshot(addr, &eng).await;
    assert_eq!(after["seq"], before["seq"].as_u64().unwrap() + 1);
    assert_eq!(after["applied"]["project_id"], "project-b");
    for id in ["alarm-1", "alarm-2"] {
        let c = condition(&after, id).unwrap();
        assert_eq!(c["display"], "normal", "{after}");
        assert_eq!(c["occurrence"], Value::Null, "{after}");
        assert_eq!(c["unavailable"], "initial_value", "{after}");
    }
    assert_eq!(after["engine"]["state"], "unavailable", "{after}");

    // 前の世代の通信の状態と値は断る。
    let _ = input
        .request(AlarmInput::connection(
            old_subscription,
            HubConnection::Live,
        ))
        .await;
    let _ = input.request(bit_value(old_subscription, "T1", true)).await;
    let snap = snapshot(addr, &eng).await;
    assert_eq!(snap["seq"], after["seq"], "{snap}");
    assert_eq!(snap["engine"]["state"], "unavailable", "{snap}");

    // 新しい世代の照合済みの初期値から判定する（新しい回）。
    input
        .request(AlarmInput::connection(subscription, HubConnection::Live))
        .await
        .unwrap();
    input
        .request(bit_value(subscription, "T1", true))
        .await
        .unwrap();
    let snap = snapshot(addr, &eng).await;
    let one = condition(&snap, "alarm-1").unwrap();
    assert_eq!(one["display"], "active_unacked", "{snap}");
    let new_round = one["occurrence"].clone();
    assert!(new_round.is_string());
    assert_ne!(new_round, old_round);

    // 引き継いだ後: 新しい Project の PUT は通り、前の Project の PUT は断る。
    let mut next = list.clone();
    next[1]["message"] = json!("新しい現場の文言");
    let reply = put(
        addr,
        &eng,
        if_match(&new_etag),
        &body("project-b", 8, &next),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let latest = reply.etag().unwrap();
    let reply = put(addr, &eng, if_match(&latest), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 409, "{}", reply.body);
    assert_eq!(reply.body["kind"], "other_project");
    assert_eq!(reply.body["current_project_id"], "project-b");
    server.shutdown().await.unwrap();

    // 引き継ぎのイベント: 前の回の `ended`（projectReplaced・未確認）の後に、押した人と前後の版。
    let rows: Vec<_> = events(dir.path())
        .await
        .into_iter()
        .filter(|(kind, ..)| kind == "ended" || kind == "projectTakenOver")
        .collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (row, id) in rows.iter().zip(["alarm-1", "alarm-2"]) {
        assert_eq!(row.0, "ended");
        assert_eq!(row.1.as_deref(), Some(id));
        assert_eq!(row.2["reason"], "projectReplaced");
        assert_eq!(row.2["unacked"], true);
    }
    let (kind, alarm, detail, actor) = &rows[2];
    assert_eq!(kind, "projectTakenOver");
    assert_eq!(alarm, &None);
    assert_eq!(actor.as_deref(), Some("eng"));
    assert_eq!(detail["kind"], "projectTakenOver");
    assert_eq!(detail["projectId"], "project-b");
    assert_eq!(detail["revision"], 7);
    assert_eq!(
        detail["hash"],
        definitions::definitions_hash(list.as_array().unwrap()).unwrap()
    );
    assert_eq!(detail["previous"]["projectId"], "project-a");
    assert_eq!(detail["previous"]["revision"], 1);
    assert_eq!(detail["previous"]["hash"], detail["hash"]);
    assert_eq!(detail["resubscribed"], true);
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let (account_id, account_uid): (Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT actor_account_id, actor_account_uid FROM events WHERE kind = 'projectTakenOver'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    assert_eq!(account_id, None);

    // 再起動の後も新しい Project の定義と回で判定が続く。
    let server = start(config(dir.path())).await.unwrap();
    assert_eq!(account_uid, server.issuer.account("eng").await.account_uid);
    let addr = server.local_addr();
    let eng = login(addr, "eng", "eng-password-1").await;
    let snap = snapshot(addr, &eng).await;
    assert_eq!(snap["applied"]["project_id"], "project-b", "{snap}");
    assert_eq!(snap["applied"]["revision"], 8);
    assert_eq!(
        condition(&snap, "alarm-1").unwrap()["occurrence"],
        new_round
    );
    assert_eq!(
        condition(&snap, "alarm-2").unwrap()["message"],
        "新しい現場の文言"
    );
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(
            input.subscription(),
            HubConnection::Live,
        ))
        .await
        .unwrap();
    input
        .request(bit_value(input.subscription(), "T1", false))
        .await
        .unwrap();
    let snap = snapshot(addr, &eng).await;
    assert_eq!(
        condition(&snap, "alarm-1").unwrap()["display"],
        "returned_unacked"
    );
    server.shutdown().await.unwrap();
}

/// 引き継ぎの口の断り方: 権限（API キー・`alarm.define` の無い利用者は 403）・版の前提（428・
/// 412、`If-None-Match: *` は 400）・未適用（409 `not_applied`）・引き継ぐ元の不一致（409）・
/// 同じ Project（400）・本文の形・hash・検査（400）。どれも何も変えない。
#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_is_refused_unless_it_names_the_current_project_and_etag() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let key = read_key(addr, &admin).await;
    let reader = user(&server, "reader", &["alarm.read"]).await;
    let list = json!([bit("alarm-1", "T1")]);
    let next = takeover_body("project-a", "project-b", 1, &list);

    // 未適用: 引き継ぐものが無い（最初は PUT）。
    let reply = takeover(addr, &eng, &[if_match("\"x\"")], &next).await;
    assert_eq!(reply.code, 409, "{}", reply.body);
    assert_eq!(reply.body["kind"], "not_applied");

    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    let ok = [if_match(&etag)];

    for token in [&key, &reader, &admin] {
        let reply = takeover(addr, token, &ok, &next).await;
        assert_eq!(reply.code, 403, "{}", reply.body);
    }
    let reply = request(addr, "POST", TAKEOVER, &[CSRF, ok[0]], Some(&next)).await;
    assert_eq!(reply.code, 401);

    let reply = takeover(addr, &eng, &[], &next).await;
    assert_eq!(reply.code, 428, "{}", reply.body);
    let reply = takeover(addr, &eng, &[FIRST], &next).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    let reply = takeover(addr, &eng, &[if_match("\"stale\"")], &next).await;
    assert_eq!(reply.code, 412, "{}", reply.body);
    assert_eq!(reply.body["current_etag"], etag.as_str());

    let wrong_from = takeover_body("project-z", "project-b", 1, &list);
    let reply = takeover(addr, &eng, &ok, &wrong_from).await;
    assert_eq!(reply.code, 409, "{}", reply.body);
    assert_eq!(reply.body["kind"], "from_project_mismatch");
    assert_eq!(reply.body["current_project_id"], "project-a");

    let same = takeover_body("project-a", "project-a", 2, &list);
    let reply = takeover(addr, &eng, &ok, &same).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "same_project");

    let mut bad_hash = next.clone();
    bad_hash["hash"] = json!("0".repeat(64));
    let reply = takeover(addr, &eng, &ok, &bad_hash).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "hash_mismatch");

    let mut broken = list.clone();
    broken[0]["severity"] = json!("urgent");
    let reply = takeover(
        addr,
        &eng,
        &ok,
        &takeover_body("project-a", "project-b", 1, &broken),
    )
    .await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    assert_eq!(reply.body["kind"], "invalid_definitions");

    let mut unknown = next.clone();
    unknown["extra"] = json!(1);
    let reply = takeover(addr, &eng, &ok, &unknown).await;
    assert_eq!(reply.code, 400, "{}", reply.body);
    let mut missing = next.clone();
    missing.as_object_mut().unwrap().remove("from_project_id");
    let reply = takeover(addr, &eng, &ok, &missing).await;
    assert_eq!(reply.code, 400, "{}", reply.body);

    // 何も変わっていない。
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.body["project_id"], "project-a");
    assert_eq!(reply.etag().as_deref(), Some(etag.as_str()));
    server.shutdown().await.unwrap();
    assert!(events(dir.path())
        .await
        .iter()
        .all(|(kind, ..)| kind != "projectTakenOver"));
}

/// 引き継ぎを保存できなければ、Engine・版・購読の世代は前のまま。書けるようになれば同じ要求が
/// 通る。
#[tokio::test(flavor = "multi_thread")]
async fn nothing_changes_when_the_takeover_cannot_be_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let (list, etag) = two_active(&server, &eng).await;
    let before = snapshot(addr, &eng).await;
    let input = server.input().unwrap();
    let subscription = input.subscription();

    sql(
        dir.path(),
        "CREATE TRIGGER refuse_apply BEFORE UPDATE ON applied_definitions \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .await;
    let next = takeover_body("project-a", "project-b", 1, &list);
    let reply = takeover(addr, &eng, &[if_match(&etag)], &next).await;
    assert_eq!(reply.code, 503, "{}", reply.body);
    assert_eq!(reply.body["kind"], "store_error");

    let after = snapshot(addr, &eng).await;
    assert_eq!(after["seq"], before["seq"], "Engine は前のまま");
    assert_eq!(after["applied"]["project_id"], "project-a");
    assert_eq!(after["conditions"], before["conditions"]);
    assert_eq!(input.subscription(), subscription, "購読の世代も前のまま");
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.etag().as_deref(), Some(etag.as_str()));
    assert!(events(dir.path())
        .await
        .iter()
        .all(|(kind, ..)| kind != "ended" && kind != "projectTakenOver"));

    sql(dir.path(), "DROP TRIGGER refuse_apply").await;
    let reply = takeover(addr, &eng, &[if_match(&etag)], &next).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["ended"], json!(["alarm-1", "alarm-2"]));
    assert_eq!(input.subscription(), subscription + 1);
    server.shutdown().await.unwrap();
}

/// 0107 より前の migration だけを当てた DB に、所属の欄が無い頃のイベントを 1 件書く。
async fn legacy_event(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let mut migrator = sqlx::migrate!("./migrations-joiner-sqlite");
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|migration| migration.version < 107)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    migrator.run(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO events (event_id, wall_time_ms, source, hub_id, kind, alarm_id, detail) \
         VALUES ('legacy-1', 1, 'alarmServer', 'hub-a', 'occurred', 'alarm-1', \
         '{\"kind\":\"occurred\"}')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

async fn history_of(addr: SocketAddr, token: &str, query: &str) -> Value {
    let reply = call(
        addr,
        "GET",
        &format!("/api/v1/alarms/history?{query}"),
        token,
        &[],
        None,
    )
    .await;
    assert_eq!(reply.code, 200, "{query}: {}", reply.body);
    reply.body
}

/// 各イベントの (種類, 所属の Project, revision)。
fn owners(events: &Value) -> Vec<(String, Value, Value)> {
    events
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["kind"].as_str().unwrap().to_owned(),
                e["project_id"].clone(),
                e["project_revision"].clone(),
            )
        })
        .collect()
}

/// 同じ警報の id（`alarm-1`）を使う Project A から B へ引き継いでも、警報ごとの履歴の各イベントの
/// `project_id` で両側を区別できる（2026-12-09、PR #1491 のオーナーのレビュー）。引き継ぎの
/// イベント（`alarm_id` が無い）が外れる絞り込み・小さい `limit` のページング・期間でも同じ。
/// A の回の `ended` は A、引き継ぎの未接続と `projectTakenOver` は B。`project=` で絞れる。
/// 追いつきの口にも出る。0107 より前の行は `null`（不明）のままで、今の Project で埋めない。
#[tokio::test(flavor = "multi_thread")]
async fn the_history_of_one_alarm_id_tells_the_projects_apart_across_a_takeover() {
    let dir = tempfile::tempdir().unwrap();
    legacy_event(dir.path()).await;
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let (list, etag) = two_active(&server, &eng).await;

    // A の回を ACK してから B へ引き継ぎ、B で同じ id を発報・復帰させる。
    let snap = snapshot(addr, &eng).await;
    let one = condition(&snap, "alarm-1").unwrap();
    let item = json!({ "id": "alarm-1", "occurrence": one["occurrence"], "recurrence": one["recurrence"] });
    let reply = call(
        addr,
        "POST",
        "/api/v1/alarms/ack",
        &eng,
        &[],
        Some(&json!({ "items": [item] })),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let reply = takeover(
        addr,
        &eng,
        &[if_match(&etag)],
        &takeover_body("project-a", "project-b", 7, &list),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let input = server.input().unwrap();
    let subscription = input.subscription();
    input
        .request(AlarmInput::connection(subscription, HubConnection::Live))
        .await
        .unwrap();
    for value in [true, false] {
        input
            .request(bit_value(subscription, "T1", value))
            .await
            .unwrap();
    }

    // 警報ごとの履歴（新しい順）: B の復帰・発報、A の ended・ACK・発報、所属不明の古い行。
    let a = (json!("project-a"), json!(1));
    let b = (json!("project-b"), json!(7));
    let unknown = (Value::Null, Value::Null);
    let expected: Vec<(String, Value, Value)> = [
        ("returned", &b),
        ("occurred", &b),
        ("ended", &a),
        ("acked", &a),
        ("occurred", &a),
        ("occurred", &unknown),
    ]
    .into_iter()
    .map(|(kind, (project, revision))| (kind.to_owned(), project.clone(), revision.clone()))
    .collect();
    let all = history_of(addr, &eng, "alarm=alarm-1").await;
    assert_eq!(owners(&all["events"]), expected, "{all}");
    let a_round = &all["events"][4]["occurrence"];
    let b_round = &all["events"][1]["occurrence"];
    assert_ne!(a_round, b_round);
    // 欄そのものは null でも必ず付く。
    assert!(all["events"][5]
        .as_object()
        .unwrap()
        .contains_key("project_id"));

    // 1 件ずつのページングでも各ページだけで所属が分かる。
    let mut paged = Vec::new();
    let mut before: Option<i64> = None;
    loop {
        let query = match before {
            Some(before) => format!("alarm=alarm-1&limit=1&before={before}"),
            None => "alarm=alarm-1&limit=1".to_owned(),
        };
        let page = history_of(addr, &eng, &query).await;
        paged.extend(owners(&page["events"]));
        match page["next_before"].as_i64() {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert_eq!(paged, expected);

    // 期間で引き継ぎより後だけを見ても、返る行は B と分かる（A の回と混ざらない）。
    let b_from = all["events"][1]["wall_time_ms"].as_i64().unwrap();
    let late = history_of(addr, &eng, &format!("alarm=alarm-1&from={b_from}")).await;
    let late = owners(&late["events"]);
    assert!(late.len() >= 2, "{late:?}");
    for row in &late[..2] {
        assert_eq!((&row.1, &row.2), (&b.0, &b.1), "{late:?}");
    }
    for row in &late {
        assert!(expected.contains(row), "{late:?}");
    }

    // `project=` の絞り込み（所属不明の行はどちらにも合わない）。
    let only_a = history_of(addr, &eng, "alarm=alarm-1&project=project-a").await;
    assert_eq!(owners(&only_a["events"]), expected[2..5].to_vec());
    let only_b = history_of(addr, &eng, "alarm=alarm-1&project=project-b").await;
    assert_eq!(owners(&only_b["events"]), expected[..2].to_vec());

    // 引き継ぎで同じトランザクションに書いたもの: A の回の ended は A、購読を切り替える未接続と
    // 引き継ぎのイベントは B。
    let switch = history_of(
        addr,
        &eng,
        "kind=ended,engineUnavailableStarted,projectTakenOver,definitionsApplied",
    )
    .await;
    let switch = owners(&switch["events"]);
    assert_eq!(
        switch[..4].to_vec(),
        vec![
            ("projectTakenOver".to_owned(), b.0.clone(), b.1.clone()),
            (
                "engineUnavailableStarted".to_owned(),
                b.0.clone(),
                b.1.clone()
            ),
            ("ended".to_owned(), a.0.clone(), a.1.clone()),
            ("ended".to_owned(), a.0.clone(), a.1.clone()),
        ],
        "{switch:?}"
    );
    // 最初の適用（未適用 → A）の未接続も、新しい購読の世代の始まりなので A。
    assert_eq!(
        switch[switch.len() - 2..].to_vec(),
        vec![
            ("definitionsApplied".to_owned(), a.0.clone(), a.1.clone()),
            (
                "engineUnavailableStarted".to_owned(),
                a.0.clone(),
                a.1.clone()
            ),
        ],
        "{switch:?}"
    );

    // 追いつきの口（古い順）にも同じ所属が出る。
    let reply = call(
        addr,
        "GET",
        "/api/v1/alarms/events?limit=1000",
        &eng,
        &[],
        None,
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let mut caught: Vec<_> = reply.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["alarm_id"] == "alarm-1")
        .map(|e| {
            (
                e["kind"].as_str().unwrap().to_owned(),
                e["project_id"].clone(),
                e["project_revision"].clone(),
            )
        })
        .collect();
    caught.reverse();
    assert_eq!(caught, expected);
    server.shutdown().await.unwrap();

    // 古い行は DB でも NULL のまま。
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let legacy: (Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT project_id, project_revision FROM events WHERE event_id = 'legacy-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    assert_eq!(legacy, (None, None));
}

// ---- snapshot の history_seq と配信の突き合わせ（#1659） ----

/// 最初の `snapshot` の後の `change` のイベントの通番が、`history_seq` の次から `last` まで
/// 欠けずに続く。
async fn assert_continues(client: &mut Stream, first: &Value, last: i64) {
    assert_eq!(first["type"], "snapshot", "{first}");
    let mut next = first["history_seq"].as_i64().unwrap() + 1;
    while next <= last {
        let (_, message) = next_json(client).await;
        match message["type"].as_str().unwrap() {
            "change" => {
                assert!(message.get("history_seq").is_none(), "{message}");
                for event in message["events"].as_array().unwrap() {
                    assert_eq!(event["seq"].as_i64(), Some(next), "{message}");
                    next += 1;
                }
            }
            "status" => assert!(message.get("history_seq").is_none(), "{message}"),
            other => panic!("{other}: {message}"),
        }
    }
    assert_eq!(next, last + 1);
}

/// 履歴の口の全件の通番（古い順）。1 から欠けていないことも確かめる。
async fn history_last(addr: SocketAddr, token: &str) -> i64 {
    let page = history_of(addr, token, "limit=1000").await;
    let mut seqs: Vec<i64> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    seqs.reverse();
    let last = i64::try_from(seqs.len()).unwrap();
    assert_eq!(seqs, (1..=last).collect::<Vec<_>>());
    last
}

#[tokio::test(flavor = "multi_thread")]
async fn the_snapshot_history_seq_joins_the_history_and_the_stream_without_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let (server, admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();

    // イベントが 1 件も無ければ 0。
    let mut early = default_stream(addr, &eng).await;
    let early_first = next_json(&mut early).await.1;
    assert_eq!(early_first["history_seq"], 0, "{early_first}");
    assert_eq!(
        early_first["history_id"],
        history_of(addr, &eng, "").await["history_id"]
    );

    let list = json!([bit("alarm-1", "T1")]);
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    connect_hub(&server).await;
    feed(&server, "T1", true).await;
    feed(&server, "T1", false).await;

    let mut middle = default_stream(addr, &eng).await;
    let middle_first = next_json(&mut middle).await.1;
    let joined = middle_first["history_seq"].as_i64().unwrap();
    assert!(joined > 0);
    assert_eq!(joined, history_last(addr, &eng).await);

    feed(&server, "T1", true).await;
    let current = snapshot(addr, &eng).await;
    let c = condition(&current, "alarm-1").unwrap();
    let ack = json!({ "items": [{
        "id": "alarm-1", "occurrence": c["occurrence"], "recurrence": c["recurrence"],
    }] });
    let reply = call(addr, "POST", ACK_PATH, &eng, &[], Some(&ack)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let list = json!([bit("alarm-1", "T1"), bit("alarm-2", "T2")]);
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    connect_hub(&server).await;
    feed(&server, "T2", true).await;

    let last = history_last(addr, &eng).await;
    assert!(last > joined);
    assert_eq!(snapshot(addr, &eng).await["history_seq"], last);
    assert_continues(&mut early, &early_first, last).await;
    assert_continues(&mut middle, &middle_first, last).await;
    drop((early, middle, admin));
    let history_id = early_first["history_id"].clone();
    server.shutdown().await.unwrap();

    // 再起動: 起動で書いたイベントも含めて続きの値。
    let server = start(config(dir.path())).await.unwrap();
    let (_admin, eng) = (
        login(server.local_addr(), issuer::OWNER, issuer::PASSWORD).await,
        user(&server, "eng2", &["alarm.read"]).await,
    );
    let restarted = snapshot(server.local_addr(), &eng).await;
    let after = history_last(server.local_addr(), &eng).await;
    assert!(after >= last);
    assert_eq!(restarted["history_seq"], after);
    assert_eq!(restarted["history_id"], history_id);
    server.shutdown().await.unwrap();

    // 行が消えても戻らない（`sqlite_sequence`）。判定しない起動（`hub_id` 無し）でも同じ。
    sql(dir.path(), "DELETE FROM events").await;
    for judging in [true, false] {
        let mut config = config(dir.path());
        if !judging {
            config.hub_id = None;
        }
        let server = start(config).await.unwrap();
        let reader = user(&server, &format!("reader-{judging}"), &["alarm.read"]).await;
        let now = snapshot(server.local_addr(), &reader).await;
        let seq = now["history_seq"].as_i64().unwrap();
        assert!(seq >= after, "{now}");
        server.shutdown().await.unwrap();
    }
}

// ---- 分類キー（labels、#1620） ----

fn labelled(id: &str, tag: &str, labels: Value) -> Value {
    let mut definition = bit(id, tag);
    definition["labels"] = labels;
    definition
}

async fn feed(server: &RunningServer, tag: &str, value: bool) {
    let input = server.input().unwrap();
    input
        .request(bit_value(input.subscription(), tag, value))
        .await
        .unwrap();
}

async fn connect_hub(server: &RunningServer) {
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(
            input.subscription(),
            HubConnection::Live,
        ))
        .await
        .unwrap();
}

/// 履歴の全部（古い順）の (種類, 警報の id, labels)。
async fn labels_of(addr: SocketAddr, token: &str) -> Vec<(String, Value, Value)> {
    let page = history_of(addr, token, "limit=1000").await;
    let mut rows: Vec<_> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["kind"].as_str().unwrap().to_owned(),
                e["alarm_id"].clone(),
                e["labels"].clone(),
            )
        })
        .collect();
    rows.reverse();
    rows
}

/// 警報 `id` の種類 `kind` のイベントの labels（古い順）。
fn labels_for(rows: &[(String, Value, Value)], kind: &str, id: &str) -> Vec<Value> {
    rows.iter()
        .filter(|(k, alarm, _)| k == kind && alarm == id)
        .map(|(.., labels)| labels.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn history_and_snapshot_are_filtered_by_labels() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let list = json!([
        labelled(
            "alarm-1",
            "T1",
            json!({ "process": "pretreat", "equipment": "A-01" })
        ),
        labelled(
            "alarm-2",
            "T2",
            json!({ "process": "pretreat", "equipment": "B,02" })
        ),
        labelled("alarm-3", "T3", json!({ "process": "焼成" })),
        bit("alarm-4", "T4"),
    ]);
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    connect_hub(&server).await;
    let now_ms = || std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    let started = now_ms() - 60_000;
    for tag in ["T1", "T2", "T3", "T4"] {
        feed(&server, tag, true).await;
    }
    feed(&server, "T1", false).await;

    let range = format!("from={started}&to={}", now_ms() + 60_000);
    let ids = |page: &Value| -> Vec<String> {
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["alarm_id"].as_str().unwrap().to_owned())
            .collect()
    };
    let pretreat = history_of(addr, &eng, &format!("label.process=pretreat&{range}")).await;
    assert_eq!(
        ids(&pretreat),
        ["alarm-1", "alarm-2", "alarm-1"],
        "{pretreat}"
    );
    let seqs: Vec<i64> = pretreat["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] > w[1]), "{seqs:?}");
    // 同じキーは OR、別のキーは AND。値は URL デコードの後の完全一致（カンマは区切らない）。
    let or = history_of(
        addr,
        &eng,
        "label.process=pretreat&label.process=%E7%84%BC%E6%88%90",
    )
    .await;
    assert_eq!(ids(&or), ["alarm-1", "alarm-3", "alarm-2", "alarm-1"]);
    let and = history_of(addr, &eng, "label.process=pretreat&label.equipment=B%2C02").await;
    assert_eq!(ids(&and), ["alarm-2"]);
    // limit=1 で続きを辿っても欠けと重なりが無い。
    let mut walked = Vec::new();
    let mut query = "label.process=pretreat&limit=1".to_owned();
    loop {
        let page = history_of(addr, &eng, &query).await;
        walked.extend(
            page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["seq"].as_i64().unwrap()),
        );
        let Some(before) = page["next_before"].as_i64() else {
            break;
        };
        query = format!("label.process=pretreat&limit=1&before={before}");
    }
    assert_eq!(walked, seqs);
    for none in [
        "label.process=pre".to_owned(),
        "label.Process=pretreat".to_owned(),
        "label.nothing=x".to_owned(),
        format!("label.process=pretreat&to={started}"),
    ] {
        let page = history_of(addr, &eng, &none).await;
        assert_eq!(page["events"], json!([]), "{none}");
        assert_eq!(page["next_before"], Value::Null, "{none}");
    }

    // snapshot は conditions だけが減る。
    let all = snapshot(addr, &eng).await;
    assert_eq!(condition(&all, "alarm-4").unwrap()["labels"], json!({}));
    let filtered = async |query: &str| {
        let path = format!("{}?{query}", alarms::SNAPSHOT_PATH);
        let reply = call(addr, "GET", &path, &eng, &[], None).await;
        assert_eq!(reply.code, 200, "{query}: {}", reply.body);
        reply.body
    };
    let one = filtered("label.equipment=B%2C02").await;
    assert_eq!(
        one["conditions"],
        json!([condition(&all, "alarm-2").unwrap()])
    );
    for field in ["seq", "version", "engine", "applied"] {
        assert_eq!(one[field], all[field], "{field}");
    }
    let or = filtered("label.equipment=A-01&label.equipment=B%2C02").await;
    assert_eq!(or["conditions"].as_array().unwrap().len(), 2);
    let none = filtered("label.equipment=A-01&label.process=%E7%84%BC%E6%88%90").await;
    assert_eq!(none["conditions"], json!([]));

    // `label_missing` はキーの無い行・`labels` が NULL の行に合う（#1659）。同じキーの値とは
    // OR、別のキーとは AND。
    let condition_ids = |snapshot: &Value| -> Vec<String> {
        snapshot["conditions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let missing = filtered("label_missing=equipment").await;
    assert_eq!(condition_ids(&missing), ["alarm-3", "alarm-4"]);
    for field in ["seq", "history_id", "history_seq", "applied"] {
        assert_eq!(missing[field], all[field], "{field}");
    }
    let either = filtered("label.equipment=A-01&label_missing=equipment").await;
    assert_eq!(condition_ids(&either), ["alarm-1", "alarm-3", "alarm-4"]);
    let both = filtered("label_missing=equipment&label_missing=process").await;
    assert_eq!(condition_ids(&both), ["alarm-4"]);
    let history = history_of(addr, &eng, "label_missing=equipment&limit=1000").await;
    let events = history["events"].as_array().unwrap();
    assert!(events.iter().all(|e| e["labels"]["equipment"].is_null()));
    assert!(events.iter().any(|e| e["labels"].is_null()), "{history}");
    assert!(
        events.iter().any(|e| e["alarm_id"] == "alarm-3"),
        "{history}"
    );
    let either = history_of(
        addr,
        &eng,
        "label.equipment=B%2C02&label_missing=equipment&label_missing=equipment&kind=occurred",
    )
    .await;
    assert_eq!(ids(&either), ["alarm-4", "alarm-3", "alarm-2"]);

    // 断る形。
    let sixty_four = vec!["label.a=b"; 64].join("&");
    history_of(addr, &eng, &sixty_four).await;
    filtered(&sixty_four).await;
    let bad = [
        "label.=x".to_owned(),
        "label.1a=x".to_owned(),
        "label.a.b=x".to_owned(),
        "label.a=".to_owned(),
        "label.a".to_owned(),
        format!("label.a={}", "x".repeat(65)),
        format!("{sixty_four}&label.a=b"),
        "label=x".to_owned(),
        "proces=x".to_owned(),
        "label_missing=".to_owned(),
        "label_missing".to_owned(),
        "label_missing=1a".to_owned(),
        "label_missing=a.b".to_owned(),
        format!("{sixty_four}&label_missing=a"),
        vec!["label_missing=a"; 65].join("&"),
    ];
    for path in [alarms::SNAPSHOT_PATH, "/api/v1/alarms/history"] {
        for query in &bad {
            let reply = call(addr, "GET", &format!("{path}?{query}"), &eng, &[], None).await;
            assert_eq!(reply.code, 400, "{path}?{query}");
        }
    }
    // snapshot は label. のほかの欄を受けない。history の欄の重複と、追いつきの絞り込みは 400。
    for path in [
        format!("{}?alarm=alarm-1", alarms::SNAPSHOT_PATH),
        "/api/v1/alarms/history?alarm=a&alarm=b&label.a=b".to_owned(),
        "/api/v1/alarms/events?label.process=pretreat".to_owned(),
    ] {
        let reply = call(addr, "GET", &path, &eng, &[], None).await;
        assert_eq!(reply.code, 400, "{path}");
    }
    // 追いつきの口にも labels が出る。
    let reply = call(addr, "GET", "/api/v1/alarms/events", &eng, &[], None).await;
    let events = reply.body["events"].as_array().unwrap();
    for event in events {
        let expected = match event["alarm_id"].as_str() {
            Some("alarm-3") => json!({ "process": "焼成" }),
            Some("alarm-4") => json!({}),
            Some(_) => continue,
            None => Value::Null,
        };
        assert_eq!(event.get("labels"), Some(&expected), "{event}");
    }
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn events_keep_the_labels_they_were_written_with() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let v = |n: u32| json!({ "v": n.to_string() });
    let list = |one: u32, two: u32, active_when: bool| {
        let mut list = json!([
            labelled("alarm-1", "T1", v(one)),
            labelled("alarm-2", "T2", v(two)),
        ]);
        list[0]["source"]["activeWhen"] = json!(active_when);
        list
    };
    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list(1, 1, true))).await;
    let etag = reply.etag().unwrap();
    connect_hub(&server).await;
    feed(&server, "T1", true).await;
    feed(&server, "T2", true).await;
    let round = condition(&snapshot(addr, &eng).await, "alarm-1").unwrap()["occurrence"].clone();

    // labels だけの変更: 回は続き、displayChanged に入る。
    let next = body("project-a", 2, &list(2, 2, true));
    let reply = put(addr, &eng, if_match(&etag), &next).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["display_changed"], json!(["alarm-1", "alarm-2"]));
    assert_eq!(reply.body["ended"], json!([]));
    let etag = reply.etag().unwrap();
    let snap = snapshot(addr, &eng).await;
    assert_eq!(condition(&snap, "alarm-1").unwrap()["occurrence"], round);
    assert_eq!(condition(&snap, "alarm-1").unwrap()["labels"], v(2));
    feed(&server, "T1", false).await;
    let ack = json!({ "items": [{ "id": "alarm-1", "occurrence": round, "recurrence": 0 }] });
    let reply = call(addr, "POST", "/api/v1/alarms/ack", &eng, &[], Some(&ack)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let rows = labels_of(addr, &eng).await;
    assert_eq!(labels_for(&rows, "occurred", "alarm-1"), [v(1)]);
    assert_eq!(labels_for(&rows, "returned", "alarm-1"), [v(2)]);
    assert_eq!(labels_for(&rows, "acked", "alarm-1"), [v(2)]);
    assert!(rows
        .iter()
        .filter(|(_, alarm, _)| alarm.is_null())
        .all(|(.., labels)| labels.is_null()));

    // 再起動の後のイベントにも付く。
    server.shutdown().await.unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let eng = login(addr, "eng", "eng-password-1").await;
    connect_hub(&server).await;
    feed(&server, "T1", true).await;
    let rows = labels_of(addr, &eng).await;
    assert_eq!(labels_for(&rows, "occurred", "alarm-1"), [v(1), v(2)]);

    // 評価に関わる変更（alarm-1）・削除（alarm-2）と同時なら、ended は適用の前の値。
    let only_one = json!([list(3, 3, false)[0].clone()]);
    let reply = put(
        addr,
        &eng,
        if_match(&etag),
        &body("project-a", 3, &only_one),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert_eq!(reply.body["ended"], json!(["alarm-1", "alarm-2"]));
    let etag = reply.etag().unwrap();
    let rows = labels_of(addr, &eng).await;
    assert_eq!(labels_for(&rows, "ended", "alarm-1"), [v(2)]);
    assert_eq!(labels_for(&rows, "ended", "alarm-2"), [v(2)]);

    // 別の Project への引き継ぎも、前の回は旧い Project の値。
    connect_hub(&server).await;
    feed(&server, "T1", false).await;
    let reply = takeover(
        addr,
        &eng,
        &[if_match(&etag)],
        &takeover_body("project-a", "project-b", 1, &list(4, 4, false)),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    connect_hub(&server).await;
    feed(&server, "T1", false).await;
    let rows = labels_of(addr, &eng).await;
    assert_eq!(labels_for(&rows, "ended", "alarm-1"), [v(2), v(3)]);
    assert_eq!(labels_for(&rows, "occurred", "alarm-1").last(), Some(&v(4)));
    server.shutdown().await.unwrap();
}

/// `count` 件の定義。`message` を省くので、snapshot には `name` が 2 回出る。
fn named_list(count: usize, name: &str) -> Value {
    Value::Array(
        (0..count)
            .map(|i| {
                let mut definition = bit(&format!("a{i}"), "T");
                definition["name"] = json!(name);
                definition
            })
            .collect(),
    )
}

fn estimate(list: &Value) -> usize {
    alarms::worst_snapshot_bytes(&definitions::parse_definitions(list.as_array().unwrap()).unwrap())
}

/// 本文の上限の内側でも、snapshot が配信の 1 通の上限を超える定義は適用しない。
#[tokio::test(flavor = "multi_thread")]
async fn definitions_too_large_to_deliver_are_refused_by_apply_and_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let large = named_list(definitions::MAX_DEFINITIONS, &"n".repeat(1919));
    let large_body = body("project-a", 2, &large);
    assert!(large_body.to_string().len() <= MAX_APPLY_BODY_BYTES);
    let refused = |reply: Reply| {
        assert_eq!(reply.code, 400, "{}", reply.body["kind"]);
        assert_eq!(reply.body["kind"], "delivery_too_large");
        assert_eq!(
            reply.body["limit_bytes"],
            alarms::MAX_STREAM_MESSAGE_BYTES as u64
        );
        assert_eq!(reply.body["estimated_bytes"], estimate(&large) as u64);
    };

    refused(put(addr, &eng, FIRST, &large_body).await);
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.code, 404, "{}", reply.body["kind"]);

    let reply = put(
        addr,
        &eng,
        FIRST,
        &body("project-a", 1, &named_list(1, "n")),
    )
    .await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let etag = reply.etag().unwrap();
    let before = snapshot(addr, &eng).await;
    refused(put(addr, &eng, if_match(&etag), &large_body).await);
    let mut takeover_body = body("project-b", 2, &large);
    takeover_body["from_project_id"] = json!("project-a");
    refused(takeover(addr, &eng, &[if_match(&etag)], &takeover_body).await);
    assert_eq!(snapshot(addr, &eng).await, before);
    let reply = call(addr, "GET", PATH, &eng, &[], None).await;
    assert_eq!(reply.etag().unwrap(), etag);
    server.shutdown().await.unwrap();
}

/// 適用の検査の見積もりは、実際の snapshot の JSON の長さ以上。
#[tokio::test(flavor = "multi_thread")]
async fn the_estimate_is_not_below_the_real_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let labels: serde_json::Map<String, Value> = (0..definitions::MAX_LABELS)
        .map(|i| (format!("key{i:02}"), json!("炉\"\\ 前".repeat(8))))
        .collect();
    let text = "炉 1 の\"異常\"\n\t\\\u{1}😀";
    let define = |id: &str, tag: &str| {
        let mut definition = bit(id, tag);
        definition["name"] = json!(text);
        definition
    };
    let mut pending = define("pending", "T1");
    pending["onDelayMs"] = json!(600_000);
    pending["labels"] = Value::Object(labels.clone());
    let mut active = define("active", "T1");
    active["message"] = json!(text.repeat(20));
    active["labels"] = Value::Object(labels);
    let returned = define("returned", "T2");
    let waiting = define("waiting", "T3");
    let bad = define("bad", "T4");
    let mut disabled = define("disabled", "T1");
    disabled["enabled"] = json!(false);
    let list = json!([pending, active, returned, waiting, bad, disabled]);
    let enabled = Value::Array(list.as_array().unwrap()[..5].to_vec());
    assert_eq!(estimate(&list), estimate(&enabled), "無効な定義は数えない");

    let reply = put(addr, &eng, FIRST, &body("project-a", 1, &list)).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    let input = server.input().unwrap();
    let subscription = input.subscription();
    for value in [
        AlarmInput::connection(subscription, HubConnection::Live),
        bit_value(subscription, "T1", true),
        bit_value(subscription, "T2", true),
        bit_value(subscription, "T2", false),
        AlarmInput::value(
            subscription,
            HubValue {
                tag: "T4".into(),
                value: Some(TagValue::Bool(true)),
                quality: Quality::Bad,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        ),
    ] {
        input.request(value).await.unwrap();
    }
    let snap = snapshot(addr, &eng).await;
    for (id, display) in [
        ("pending", "pending"),
        ("active", "active_unacked"),
        ("returned", "returned_unacked"),
    ] {
        assert_eq!(condition(&snap, id).unwrap()["display"], display, "{snap}");
    }
    assert_eq!(
        condition(&snap, "waiting").unwrap()["unavailable"],
        "initial_value"
    );
    assert_eq!(condition(&snap, "bad").unwrap()["unavailable"], "bad");
    assert_eq!(snap["conditions"].as_array().unwrap().len(), 5);
    assert!(
        snap.to_string().len() <= estimate(&list),
        "{} > {}",
        snap.to_string().len(),
        estimate(&list)
    );
    server.shutdown().await.unwrap();
}

type Stream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 上限を外さない（既定の設定の）受け手でつなぐ。
async fn default_stream(addr: SocketAddr, token: &str) -> Stream {
    let mut request = format!("ws://{addr}{}", alarms::STREAM_PATH)
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    request
        .headers_mut()
        .insert(CSRF.0, CSRF.1.parse().unwrap());
    tokio_tungstenite::connect_async(request).await.unwrap().0
}

/// ping を除いた次の 1 通。
async fn next_message(stream: &mut Stream) -> WsMessage {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(60), stream.next())
            .await
            .expect("通知が来ない")
            .expect("close の前に切れた")
            .expect("読めない");
        if !matches!(message, WsMessage::Ping(_) | WsMessage::Pong(_)) {
            return message;
        }
    }
}

async fn next_json(stream: &mut Stream) -> (usize, Value) {
    let message = next_message(stream).await;
    let text = message.into_text().unwrap();
    (text.len(), serde_json::from_str(&text).unwrap())
}

/// 上限のすぐ下の定義の snapshot は既定の受け手が読める。上限を超える `change` は
/// 送らずに取り直しを知らせて閉じる。
#[tokio::test(flavor = "multi_thread")]
async fn a_change_over_the_stream_limit_becomes_a_resync() {
    const LIMIT: usize = alarms::MAX_STREAM_MESSAGE_BYTES;
    let count = definitions::MAX_DEFINITIONS;
    let base = 1_000;
    let spare = LIMIT - estimate(&named_list(count, &"n".repeat(base)));
    // `name` の 1 文字は 1 件につき 2 バイト（`name` と `message`）。
    let length = base + spare / (2 * count);
    let list = named_list(count, &"n".repeat(length));
    assert!(estimate(&list) <= LIMIT && LIMIT - estimate(&list) < 2 * count);

    let dir = tempfile::tempdir().unwrap();
    let (server, _admin, eng) = setup(dir.path()).await;
    let addr = server.local_addr();
    let first = body("project-a", 1, &list);
    assert!(first.to_string().len() <= MAX_APPLY_BODY_BYTES);
    let reply = put(addr, &eng, FIRST, &first).await;
    assert_eq!(reply.code, 200, "{}", reply.body["kind"]);
    let etag = reply.etag().unwrap();
    // 受け手をつなぐ前に全件を発報させる。
    let input = server.input().unwrap();
    for value in [
        AlarmInput::connection(input.subscription(), HubConnection::Live),
        bit_value(input.subscription(), "T", true),
    ] {
        input.request(value).await.unwrap();
    }

    let mut stream = None;
    for _ in 0..2 {
        let mut connected = default_stream(addr, &eng).await;
        let (bytes, snap) = next_json(&mut connected).await;
        assert_eq!(snap["type"], "snapshot");
        assert_eq!(snap["conditions"].as_array().unwrap().len(), count);
        assert!(
            bytes > LIMIT * 9 / 10 && bytes <= estimate(&list),
            "{bytes}"
        );
        stream = Some(connected);
    }
    let mut stream = stream.unwrap();

    // 全件の表示と評価の内容を変える（全件の condition と `ended` が 1 通になる）。
    let mut next = named_list(count, &"m".repeat(length));
    for definition in next.as_array_mut().unwrap() {
        definition["ackMode"] = json!("autoOnReturn");
    }
    let reply = put(addr, &eng, if_match(&etag), &body("project-a", 2, &next)).await;
    assert_eq!(reply.code, 200, "{}", reply.body["kind"]);
    let (_, notice) = next_json(&mut stream).await;
    assert_eq!(notice, json!({ "type": "resync", "reason": "too_large" }));
    let WsMessage::Close(Some(frame)) = next_message(&mut stream).await else {
        panic!("close が来ない");
    };
    assert_eq!(u16::from(frame.code), alarms::CLOSE_RESYNC);

    let mut stream = default_stream(addr, &eng).await;
    let (_, snap) = next_json(&mut stream).await;
    assert_eq!(snap["type"], "snapshot");
    assert_eq!(snap["applied"]["revision"], 2);
    assert_eq!(snap["conditions"].as_array().unwrap().len(), count);
    drop(stream);
    server.shutdown().await.unwrap();
}
