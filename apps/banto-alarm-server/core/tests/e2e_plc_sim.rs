//! P6a の受入（設計 §10 の P6、§6「P6a で決めたこと」）: 模擬 PLC → 本物の Hub →
//! 警報サーバー → 試験の取り手（temp-scada の Runtime の代わり）の一巡。
//!
//! - 模擬 PLC は `banto-plc-sim` の SLMP（ループバック・ポート 0）。値は筋書き（周期 100 秒の
//!   中の秒で決まるビット 1 つと、`faults` の `hang` 1 つ）で決まり、試験が **時刻を選んで
//!   `Runtime::tick(t)` を呼ぶ**ことで置く（実時間の `serve_until_ctrl_c` は使わない）。同じ
//!   時刻からは同じ値になるので、いつビットが立つか・いつ答えなくなるかは試験が決める。
//! - Hub は tests/common の本物の Hub（組み込みのドライバ）。PLC の接続・収集グループ
//!   （100ms）・ビットのタグ 1 つを足し、製品と同じ `CollectionController` で収集を始める。
//! - 警報サーバーは本物の Hub に `banto-tagclient` でつなぐ。定義は公開の口
//!   `PUT /api/v1/definitions/{hubId}`（`alarm.define` のセッション）で 1 点だけ適用する。
//! - 取り手は公開の口だけを使う: `alarm.read` の API キーで WebSocket の配信（snapshot と
//!   change。連番の飛びは試験の失敗）・履歴・追いつき、`alarm.ack` のセッションで ACK。
//!
//! 受入の項目ごとに 1 本: a 発報・復帰・ACK と履歴、b PLC の通信断（`hang`）と戻った後、
//! c 取り手を閉じている間の判定と追いつき、d 警報サーバーの再起動の後の履歴と ACK。
//! 待ちはどれも上限つき（固定の sleep で結果を決めない）。

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use banto_alarm_server_core::ack::ACK_PATH;
use banto_alarm_server_core::alarms;
use banto_alarm_server_core::config::HubConfig;
use banto_alarm_server_core::definitions;
mod issuer;
use banto_alarm_server_core::history::{EVENTS_PATH, HISTORY_PATH};
use banto_alarm_server_core::hub::tagclient_factory;
use banto_alarm_server_core::Config;
use banto_hub_core::broker_glue::HubDrivers;
use banto_hub_core::controller::{CollectionController, CollectionState, RunMode};
use banto_plc_sim::{parse_plan, Clock, Runtime};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService,
};
use futures_util::StreamExt;
use issuer::{start_with_hub_links, RunningServer};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;
use common::{test_hub, TestHub};

const CSRF: (&str, &str) = ("X-Banto-Client", "banto");
/// 1 つの状態を待つ上限（来るはずのものが来ないときに試験を止めるため）。
const WAIT: Duration = Duration::from_secs(15);

/// Hub のタグの外部名（`接続.グループ.タグ`）。警報の定義はこれを見る。
const TAG: &str = "line1.fast.alarm";
const ALARM: &str = "alarm-1";

// 筋書きの時刻（周期 100 秒・起点 0 なので、UNIX 秒 = 周期の中の秒）。
/// ビットが落ちていて、答える。
const T_OFF: f64 = 5.0;
/// ビットが立っていて、答える（出来事 10〜20 秒）。
const T_ON: f64 = 15.0;
/// 答えない（`faults` の `hang` 50〜70 秒）。ビットは落ちている。
const T_HANG_OFF: f64 = 55.0;
/// 答えない間にビットが立つ（出来事 60〜70 秒）。
const T_HANG_ON: f64 = 65.0;

const SCENARIO: &str = r#"{
  "format": "banto-scenario",
  "version": 1,
  "cycleSec": 100,
  "epochSec": 0,
  "signals": { "Alarm": { "kind": "bit", "value": false } },
  "events": [
    { "atSec": 10, "durationSec": 10, "values": { "Alarm": true } },
    { "atSec": 60, "durationSec": 10, "values": { "Alarm": true } }
  ]
}"#;

const SIM: &str = r#"{
  "format": "banto-plc-sim",
  "version": 1,
  "protocol": "slmp",
  "listen": "127.0.0.1:0",
  "scenario": "plant.scenario.json",
  "periodMs": 100,
  "map": [{ "signal": "Alarm", "address": "M100" }],
  "faults": [{ "kind": "hang", "atSec": 50, "durationSec": 20 }]
}"#;

// ---- HTTP（tests/ack.rs と同じ手書きの HTTP/1.1） ----

/// 1 回の HTTP の呼び出し。応答が止まる回帰でも [`WAIT`] で試験を失敗させる
/// （ソケットを EOF まで読む待ちにも上限を当てる）。
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    tokio::time::timeout(WAIT, request_inner(addr, method, path, headers, body))
        .await
        .unwrap_or_else(|_| panic!("{method} {path} の応答が {WAIT:?} 来ない"))
}

async fn request_inner(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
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
    (code, serde_json::from_str(body).unwrap_or(Value::Null))
}

async fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    extra: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, Value) {
    let bearer = format!("Bearer {token}");
    let mut headers = vec![CSRF, ("Authorization", bearer.as_str())];
    headers.extend_from_slice(extra);
    request(addr, method, path, &headers, body).await
}

async fn get(addr: SocketAddr, token: &str, path: &str) -> Value {
    let (code, body) = call(addr, "GET", path, token, &[], None).await;
    assert_eq!(code, 200, "{path}: {body}");
    body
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
    body["token"].as_str().unwrap().to_owned()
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
    let (code, body) = call(
        addr,
        "POST",
        "/api/api-keys",
        admin,
        &[],
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    body["key"].as_str().unwrap().to_owned()
}

fn condition<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("{id} が snapshot に無い: {snapshot}"))
}

/// 種類と警報の id で並べた、履歴の口（新しい順）の 1 ページを古い順にしたもの。
async fn history_kinds(addr: SocketAddr, key: &str) -> Vec<String> {
    let page = get(
        addr,
        key,
        &format!("{HISTORY_PATH}?alarm={ALARM}&kind=occurred,reoccurred,returned,acked"),
    )
    .await;
    let mut kinds: Vec<String> = page["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    kinds.reverse();
    kinds
}

// ---- 取り手（Runtime の代わり） ----

type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 配信を受けて手元の写しを保つ取り手。設計 §6 の受け手の規則のうち、同じ世代・同じ
/// session で連番がちょうど 1 つずつ進むことを確かめる（飛び・取り直しは試験の失敗）。
struct Taker {
    client: Client,
    generation: u64,
    session_id: String,
    seq: u64,
    engine: Value,
    conditions: BTreeMap<String, Value>,
    /// change で受けたイベント（受けた順）。
    events: Vec<Value>,
    /// 直近の change に含まれるイベントの開始位置。
    last_change_start: usize,
}

impl Taker {
    async fn connect(addr: SocketAddr, key: &str) -> Self {
        let mut request = format!("ws://{addr}{}", alarms::STREAM_PATH)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("Authorization", format!("Bearer {key}").parse().unwrap());
        let (mut client, _) = tokio::time::timeout(WAIT, tokio_tungstenite::connect_async(request))
            .await
            .unwrap_or_else(|_| panic!("WebSocket の接続が {WAIT:?} 終わらない"))
            .unwrap();
        let snapshot = next_json(&mut client, WAIT).await.expect("snapshot");
        assert_eq!(snapshot["type"], "snapshot", "{snapshot}");
        Self {
            client,
            generation: snapshot["generation"].as_u64().unwrap(),
            session_id: snapshot["session_id"].as_str().unwrap().to_owned(),
            seq: snapshot["seq"].as_u64().unwrap(),
            engine: snapshot["engine"].clone(),
            conditions: snapshot["conditions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c["id"].as_str().unwrap().to_owned(), c.clone()))
                .collect(),
            events: Vec::new(),
            last_change_start: 0,
        }
    }

    fn condition(&self, id: &str) -> &Value {
        self.conditions
            .get(id)
            .unwrap_or_else(|| panic!("{id} が取り手の写しに無い: {:?}", self.conditions))
    }

    fn apply(&mut self, message: Value) {
        match message["type"].as_str() {
            Some("change") => {
                assert_eq!(message["generation"], self.generation, "{message}");
                assert_eq!(message["session_id"], self.session_id.as_str());
                assert_eq!(
                    message["seq"].as_u64(),
                    Some(self.seq + 1),
                    "連番が飛んだ: {message}"
                );
                self.seq += 1;
                self.engine = message["engine"].clone();
                for c in message["conditions"].as_array().unwrap() {
                    self.conditions
                        .insert(c["id"].as_str().unwrap().to_owned(), c.clone());
                }
                for id in message["removed"].as_array().unwrap() {
                    self.conditions.remove(id.as_str().unwrap());
                }
                self.last_change_start = self.events.len();
                self.events
                    .extend(message["events"].as_array().unwrap().iter().cloned());
            }
            Some("status") => {
                assert_eq!(message["generation"], self.generation, "{message}");
                self.engine = message["engine"].clone();
            }
            _ => panic!("取り手が想定しない通知: {message}"),
        }
    }

    /// `check` が真になるまで配信を受けて当てる（上限 [`WAIT`]）。
    async fn until(&mut self, what: &str, check: impl Fn(&Taker) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !check(self) {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match next_json(&mut self.client, left).await {
                Some(message) => self.apply(message),
                None => panic!(
                    "{what} にならない: engine {}, conditions {:?}",
                    self.engine, self.conditions
                ),
            }
        }
    }

    /// 今届いている配信を全部読み進めて当てる（待たない）。連番の飛び・`resync` などは
    /// [`Taker::apply`] で失敗する。
    async fn drain(&mut self) {
        while let Some(message) = next_json(&mut self.client, Duration::ZERO).await {
            self.apply(message);
        }
    }

    fn display(&self) -> &str {
        self.condition(ALARM)["display"].as_str().unwrap()
    }

    async fn close(mut self) {
        let _ = self.client.close(None).await;
    }
}

/// 次の JSON の通知（ping・pong は飛ばす）。`left` の間に来なければ・閉じたら `None`。
async fn next_json(client: &mut Client, left: Duration) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + left;
    loop {
        let message = tokio::time::timeout_at(deadline, client.next())
            .await
            .ok()?;
        match message {
            Some(Ok(WsMessage::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => return None,
            Some(Ok(_)) => continue,
        }
    }
}

// ---- 一巡の仕掛け ----

struct Plant {
    plc: Option<Runtime>,
    hub: Option<TestHub>,
    controller: Arc<CollectionController>,
    /// 警報サーバーのデータのフォルダ（再起動しても同じ）。
    dir: tempfile::TempDir,
    server: Option<RunningServer>,
    /// `alarm.read`＋`alarm.ack` の運転員のセッション。
    op: String,
    /// `alarm.read` の API キー（取り手の読み）。
    key: String,
    _plc_dir: tempfile::TempDir,
}

impl Plant {
    /// 模擬 PLC（ビットは落ちている）→ Hub の収集 → 警報サーバー（定義を PUT で適用）を
    /// 立て、警報が「照合し終えて正常」になるまで待つ。
    async fn new() -> Self {
        let plc_dir = tempfile::tempdir().unwrap();
        std::fs::write(plc_dir.path().join("plant.scenario.json"), SCENARIO).unwrap();
        let plan = parse_plan(SIM, plc_dir.path()).unwrap();
        let plc = Runtime::start(plan, None, Clock::Fixed(T_OFF))
            .await
            .unwrap();

        let hub = test_hub(builtin_drivers()).await;
        let controller = Arc::new(CollectionController::new(hub.manager.clone()));
        add_plc_and_tag(&hub, plc.addr().port()).await;
        controller
            .commit_catalog_and_apply_live()
            .await
            .expect("catalog を確定できる");
        let status = controller.start(RunMode::Configured).await.unwrap();
        assert_eq!(status.state, CollectionState::Running, "{status:?}");

        let dir = tempfile::tempdir().unwrap();
        let server = start_alarm(dir.path(), &hub).await;
        let addr = server.local_addr();
        let admin = login(addr, issuer::OWNER, issuer::PASSWORD).await;
        let eng = user(&server, "eng", &["alarm.read", "alarm.define"]).await;
        let op = user(&server, "op1", &["alarm.read", "alarm.ack"]).await;
        let key = read_key(addr, &admin).await;

        let list = json!([{
            "id": ALARM, "name": "炉 1 異常", "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": TAG, "activeWhen": true },
            "ackMode": "manual",
        }]);
        let hash = definitions::definitions_hash(list.as_array().unwrap()).unwrap();
        let (code, body) = call(
            addr,
            "PUT",
            &format!("/api/v1/definitions/{}", hub.hub_id),
            &eng,
            &[("If-None-Match", "*")],
            Some(&json!({
                "project_id": "project-a", "revision": 1, "hash": hash, "definitions": list,
            })),
        )
        .await;
        assert_eq!(code, 200, "{body}");

        let plant = Self {
            plc: Some(plc),
            hub: Some(hub),
            controller,
            dir,
            server: Some(server),
            op,
            key,
            _plc_dir: plc_dir,
        };
        plant
            .wait_snapshot("照合し終えて正常", |s| {
                s["engine"]["state"] == "running"
                    && condition(s, ALARM)["display"] == "normal"
                    && condition(s, ALARM)["unavailable"].is_null()
            })
            .await;
        plant
    }

    fn addr(&self) -> SocketAddr {
        self.server.as_ref().unwrap().local_addr()
    }

    fn hub(&self) -> &TestHub {
        self.hub.as_ref().unwrap()
    }

    /// 模擬 PLC の値を筋書きの時刻 `t` のものに置く（`faults` の中なら答えなくなる）。
    fn plc_at(&mut self, t: f64) {
        let warnings = self.plc.as_mut().unwrap().tick(t);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    async fn snapshot(&self) -> Value {
        get(self.addr(), &self.key, alarms::SNAPSHOT_PATH).await
    }

    /// REST の snapshot が `check` を満たすまで待つ（上限 [`WAIT`]）。
    async fn wait_snapshot(&self, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let snapshot = tokio::time::timeout(left, self.snapshot())
                .await
                .unwrap_or_else(|_| panic!("{what} を待つ間に snapshot の応答が止まった"));
            if check(&snapshot) {
                return snapshot;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{what} にならない: {snapshot}, hub {:?}",
                self.server.as_ref().unwrap().hub_status()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Hub の収集が最後に試みた時刻（UTC ms）。断の間も失敗した試行のたびに進む
    /// （`CurrentSample::ptime_ms` は Bad でも最新の試行の時刻）。タグ 1 つだけの Hub。
    fn hub_last_attempt_ms(&self) -> Option<i64> {
        let values = self.hub().manager.current_values()?;
        values.snapshot().values().map(|s| s.ptime_ms).max()
    }

    /// Hub の収集の試行が、今から数えて `n` 回進むまで待つ（上限 [`WAIT`]）。その間、
    /// 毎回 snapshot で `during` が成り立ち続けること・履歴に出来事が無いことを確かめ、
    /// 取り手の配信も毎回読み進める（待ちの間に届いたものを取りこぼさない）。
    async fn wait_hub_attempts(
        &self,
        taker: &mut Taker,
        n: usize,
        during: impl Fn(&Value) -> bool,
    ) {
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut last = self.hub_last_attempt_ms().expect("Hub の収集の現在値");
        let mut seen = 0;
        while seen < n {
            taker.drain().await;
            let snapshot = self.snapshot().await;
            assert!(during(&snapshot), "断の間に状態が変わった: {snapshot}");
            assert!(
                history_kinds(self.addr(), &self.key).await.is_empty(),
                "断の間に出来事が起きた: {snapshot}"
            );
            let now = self.hub_last_attempt_ms().expect("Hub の収集の現在値");
            if now > last {
                seen += 1;
                last = now;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Hub の収集の試行が {n} 回進まない（{seen} 回）: {snapshot}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 見ている回（`snapshot` の今の回）を ACK し、結果を返す。
    async fn ack_viewed(&self, viewed: &Value) -> String {
        let item = json!({
            "id": ALARM, "occurrence": viewed["occurrence"], "recurrence": viewed["recurrence"],
        });
        let (code, body) = call(
            self.addr(),
            "POST",
            ACK_PATH,
            &self.op,
            &[],
            Some(&json!({ "items": [item] })),
        )
        .await;
        assert_eq!(code, 200, "{body}");
        body["results"][0]["result"].as_str().unwrap().to_owned()
    }

    /// 警報サーバーだけを止めて、同じデータのフォルダで立て直す（PLC と Hub はそのまま）。
    async fn restart_alarm_server(&mut self) {
        self.server.take().unwrap().shutdown().await.unwrap();
        let server = start_alarm(self.dir.path(), self.hub()).await;
        self.server = Some(server);
        // ログインのセッションは警報サーバーのメモリにだけある（banto の `AuthState`。Hub と
        // 同じ）ので、再起動で前のトークンは 401。取り手はログインし直す（API キーは続く）。
        let (code, _) = call(
            self.addr(),
            "GET",
            alarms::SNAPSHOT_PATH,
            &self.op,
            &[],
            None,
        )
        .await;
        assert_eq!(code, 401, "再起動の前のセッション");
        self.op = login(self.addr(), "op1", "op1-password-1").await;
    }

    async fn shutdown(mut self) {
        if let Some(server) = self.server.take() {
            server.shutdown().await.unwrap();
        }
        let _ = self.controller.stop().await;
        if let Some(hub) = self.hub.take() {
            hub.shutdown().await;
        }
        if let Some(plc) = self.plc.take() {
            plc.stop();
        }
    }
}

fn builtin_drivers() -> HubDrivers {
    HubDrivers::new(Arc::new(banto_drivers::builtin().registry))
}

/// 警報サーバーを起動する。同じ PC の Hub への平文 http は製品の設定が断るので（P7b-1）、
/// 試験では設定に `[hub]` を置かず、購読を作る口（`tagclient_factory`）に同じ接続先を渡す
/// （製品の設定の検証を弱めない）。
async fn start_alarm(dir: &Path, hub: &TestHub) -> RunningServer {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some(hub.hub_id.clone());
    let factory = tagclient_factory(HubConfig {
        url: hub.url(),
        api_key: hub.api_key.clone(),
        tls_pinned_certs: Vec::new(),
    });
    start_with_hub_links(config, factory).await.unwrap()
}

/// Hub に模擬 PLC の接続（SLMP）・収集グループ（100ms）・ビットのタグ `M100` を足す。
async fn add_plc_and_tag(hub: &TestHub, port: u16) {
    let connection = PlcConnectionService::new(hub.pool.clone())
        .create(PlcConnectionInput {
            name: "line1".into(),
            protocol: "slmp".into(),
            host: "127.0.0.1".into(),
            port: i64::from(port),
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".into(),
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
            name: "fast".into(),
            plc_connection_id: connection.id,
            period_ms: 100,
            enabled: true,
            default_writable: false,
            query_sql: None,
        })
        .await
        .unwrap();
    TagService::new(hub.pool.clone())
        .create(TagInput {
            comment: None,
            name: "alarm".into(),
            collection_group_id: group.id,
            address: "M100".into(),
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
            tag_kind: "plc".into(),
            expression: None,
            retain: false,
            expected_revision: None,
        })
        .await
        .unwrap();
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter(|e| e["alarm_id"] == ALARM)
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}

/// 発報・復帰・ACK の順を比べるときの種類の並び。混んだ PC では Hub の値が stale になり、
/// 評価不能の知らせが挟まる（決まりどおりの動き）ので、その 2 種類だけを除く。
fn judged_kinds(events: &[Value]) -> Vec<&str> {
    let mut kinds = kinds(events);
    kinds.retain(|k| !matches!(*k, "unavailableStarted" | "unavailableEnded"));
    kinds
}

// ---- a. 発報・復帰・ACK と履歴 ----

#[tokio::test(flavor = "multi_thread")]
async fn a_bit_from_the_plc_occurs_returns_and_is_acknowledged_with_its_history() {
    let mut plant = Plant::new().await;
    let addr = plant.addr();
    let mut taker = Taker::connect(addr, &plant.key).await;
    assert_eq!(taker.display(), "normal");

    // ビットを立てる → 発報（change と snapshot）。
    plant.plc_at(T_ON);
    taker
        .until("発報", |t| t.display() == "active_unacked")
        .await;
    let snapshot = plant.snapshot().await;
    let viewed = condition(&snapshot, ALARM).clone();
    assert_eq!(viewed["display"], "active_unacked", "{snapshot}");
    assert_eq!(viewed["occurrence"], taker.condition(ALARM)["occurrence"]);
    let occurred = taker.events.iter().find(|e| e["kind"] == "occurred");
    let occurred = occurred.expect("発報のイベントが change に乗る");
    assert_eq!(occurred["value"], json!(true), "{occurred}");

    // 落とす → 復帰（未確認のまま）。
    plant.plc_at(T_OFF);
    taker
        .until("復帰", |t| t.display() == "returned_unacked")
        .await;

    // 見ている回を ACK → 確認済み（正常）。
    let viewed = condition(&plant.snapshot().await, ALARM).clone();
    assert_eq!(plant.ack_viewed(&viewed).await, "accepted");
    taker.until("確認済み", |t| t.display() == "normal").await;
    assert_eq!(
        judged_kinds(&taker.events),
        ["occurred", "returned", "acked"]
    );
    let acked = taker.events.iter().find(|e| e["kind"] == "acked").unwrap();
    assert_eq!(acked["actor"], "op1");
    assert_eq!(acked["occurrence"], viewed["occurrence"]);

    // 履歴にも発報・復帰・ACK が順に残る。
    assert_eq!(
        history_kinds(addr, &plant.key).await,
        ["occurred", "returned", "acked"]
    );
    taker.close().await;
    plant.shutdown().await;
}

// ---- b. PLC の通信断（hang）と戻った後 ----

#[tokio::test(flavor = "multi_thread")]
async fn a_plc_that_stops_answering_makes_the_alarm_unavailable_and_it_resumes_after() {
    let mut plant = Plant::new().await;
    let addr = plant.addr();
    let mut taker = Taker::connect(addr, &plant.key).await;

    // 答えなくなる → condition 単位の評価不能（Hub の品質が good でなくなる）。
    plant.plc_at(T_HANG_OFF);
    taker
        .until("評価不能", |t| {
            !t.condition(ALARM)["unavailable"].is_null()
        })
        .await;
    let reason = taker.condition(ALARM)["unavailable"].clone();
    assert!(
        reason == "bad" || reason == "stale",
        "PLC の通信断は bad か stale: {reason}"
    );
    assert_eq!(taker.display(), "normal", "直前の状態を持つ");

    // 答えない間にビットが立つ（Hub は読めない）。評価不能のまま、発報しない。
    plant.plc_at(T_HANG_ON);
    // 断のまま Hub の収集の試行が 2 回進むのを観測し、その間も評価不能・未発報・履歴に
    // 出来事なしであることを確かめてから戻す（試行が無いまま戻して区別できなくなるのを防ぐ）。
    // 待ちの間、取り手の配信も毎回読み進める。
    plant
        .wait_hub_attempts(&mut taker, 2, |s| {
            condition(s, ALARM)["display"] == "normal"
                && !condition(s, ALARM)["unavailable"].is_null()
        })
        .await;
    // 復旧の前に、届いている配信を読み切ってから検査する（待ちの前の分だけを見ない）。
    // 断の理由が stale → bad に移る間は unavailableEnded → unavailableStarted(bad) が
    // 来うる（評価不能の知らせであって発報・復帰ではない）ので、評価不能の知らせだけを許す。
    taker.drain().await;
    let during = plant.snapshot().await;
    assert_eq!(condition(&during, ALARM)["display"], "normal", "{during}");
    assert!(!condition(&during, ALARM)["unavailable"].is_null());
    assert!(
        kinds(&taker.events)
            .iter()
            .all(|k| matches!(*k, "unavailableStarted" | "unavailableEnded")),
        "断の間の配信に発報などが乗った（読み切った後）: {:?}",
        taker.events
    );

    // 答えるようになる（ビットは立ったまま）→ 最初の good の値で判定し直して発報。
    plant.plc_at(T_ON);
    taker
        .until("戻った後の発報", |t| {
            t.condition(ALARM)["unavailable"].is_null() && t.display() == "active_unacked"
        })
        .await;
    let occurred = taker
        .events
        .iter()
        .find(|e| e["kind"] == "occurred")
        .expect("発報のイベント")
        .clone();
    // PLC の通信断（Hub が品質で知らせる condition 単位の評価不能）の間に変わった値なので、
    // 戻った後の発報に印が付く（2026-12-09 オーナー決定。runtime.rs のモジュール doc
    // 「評価不能の間に変わった印」）。
    assert_eq!(
        occurred["detail"]["changedWhileUnavailable"], true,
        "{occurred}"
    );
    // Engine 単位では動作中のまま（Hub とはつながっている）。
    assert_eq!(taker.engine["state"], "running", "{}", taker.engine);

    // 判定は続く: 落とすと復帰。
    plant.plc_at(T_OFF);
    taker
        .until("復帰", |t| t.display() == "returned_unacked")
        .await;
    assert_eq!(
        history_kinds(addr, &plant.key).await,
        ["occurred", "returned"]
    );
    // 負荷の高い runner では PLC が答えていても Good の更新間隔が延び、stale に
    // 入り直すことがある。復帰が評価不能の解消と同じ change で届いたかを配信から
    // 照合する（途中で Good に戻っただけの change で解消した場合には印は付かない）。
    let returned = taker.events[taker.last_change_start..]
        .iter()
        .find(|e| e["kind"] == "returned")
        .expect("復帰のイベント");
    let ended = taker.events[taker.last_change_start..].iter().find(|e| {
        e["alarm_id"] == ALARM
            && e["kind"] == "unavailableEnded"
            && e["seq"].as_u64().unwrap() < returned["seq"].as_u64().unwrap()
    });
    if let Some(ended) = ended {
        assert!(
            taker.events.iter().any(|e| {
                e["alarm_id"] == ALARM
                    && e["kind"] == "unavailableStarted"
                    && e["seq"].as_u64().unwrap() > occurred["seq"].as_u64().unwrap()
                    && e["seq"].as_u64().unwrap() < ended["seq"].as_u64().unwrap()
            }),
            "発報の後で再び評価不能に入った通知がない: {:?}",
            taker.events
        );
        assert_eq!(
            returned["detail"]["changedWhileUnavailable"], true,
            "{returned}"
        );
    } else {
        assert!(
            returned["detail"].get("changedWhileUnavailable").is_none(),
            "{returned}"
        );
    }
    taker.close().await;
    plant.shutdown().await;
}

// ---- c. 取り手を閉じている間 ----

#[tokio::test(flavor = "multi_thread")]
async fn a_taker_that_was_closed_catches_up_with_the_snapshot_and_the_events() {
    let mut plant = Plant::new().await;
    let addr = plant.addr();
    let taker = Taker::connect(addr, &plant.key).await;
    // 閉じる前の追いつきのカーソル（履歴の id ＋ 通番）。
    let before = get(addr, &plant.key, EVENTS_PATH).await;
    let mut cursor = before["next"].as_str().unwrap().to_owned();
    let mut more = before["more"] == true;
    while more {
        let page = get(addr, &plant.key, &format!("{EVENTS_PATH}?after={cursor}")).await;
        cursor = page["next"].as_str().unwrap().to_owned();
        more = page["more"] == true;
    }
    taker.close().await;

    // 閉じている間に発報して復帰する。警報サーバーは判定と履歴を続ける。
    plant.plc_at(T_ON);
    plant
        .wait_snapshot("発報", |s| {
            condition(s, ALARM)["display"] == "active_unacked"
        })
        .await;
    plant.plc_at(T_OFF);
    plant
        .wait_snapshot("復帰", |s| {
            condition(s, ALARM)["display"] == "returned_unacked"
        })
        .await;

    // つなぎ直した取り手: snapshot で今の状態、追いつきの口で閉じていた間のイベントを
    // 欠けなく古い順に受ける。
    let taker = Taker::connect(addr, &plant.key).await;
    assert_eq!(taker.display(), "returned_unacked");
    let page = get(addr, &plant.key, &format!("{EVENTS_PATH}?after={cursor}")).await;
    assert_eq!(page["reset"], false, "{page}");
    assert_eq!(page["gap"], Value::Null, "{page}");
    assert_eq!(page["more"], false, "{page}");
    let events = page["events"].as_array().unwrap();
    assert_eq!(judged_kinds(events), ["occurred", "returned"], "{page}");
    let start: i64 = cursor.rsplit_once(':').unwrap().1.parse().unwrap();
    let seqs: Vec<i64> = events.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    assert_eq!(
        seqs,
        (start + 1..=start + seqs.len() as i64).collect::<Vec<_>>(),
        "通番が欠けずに続く"
    );
    // snapshot の回と追いつきの回が同じ。
    let occurred = events.iter().find(|e| e["kind"] == "occurred").unwrap();
    assert_eq!(occurred["occurrence"], taker.condition(ALARM)["occurrence"]);
    taker.close().await;
    plant.shutdown().await;
}

// ---- d. 警報サーバーの再起動の後 ----

#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_the_history_and_the_unacknowledged_occurrence_remain_and_can_be_acked() {
    let mut plant = Plant::new().await;
    plant.plc_at(T_ON);
    let before = plant
        .wait_snapshot("発報", |s| {
            condition(s, ALARM)["display"] == "active_unacked"
        })
        .await;
    let occurrence = condition(&before, ALARM)["occurrence"].clone();

    plant.restart_alarm_server().await;
    let addr = plant.addr();
    // 再起動の後: 同じ回のまま（値はまだ発報なので新しいイベントは書かない）。
    let after = plant
        .wait_snapshot("再起動の後に照合し終える", |s| {
            s["engine"]["state"] == "running" && condition(s, ALARM)["unavailable"].is_null()
        })
        .await;
    assert_eq!(
        after["generation"],
        before["generation"].as_u64().unwrap() + 1
    );
    assert_eq!(
        condition(&after, ALARM)["display"],
        "active_unacked",
        "{after}"
    );
    assert_eq!(condition(&after, ALARM)["occurrence"], occurrence);
    assert_eq!(history_kinds(addr, &plant.key).await, ["occurred"]);

    // 前の回を ACK できる。履歴に続けて残る。
    let mut taker = Taker::connect(addr, &plant.key).await;
    let viewed = condition(&after, ALARM).clone();
    assert_eq!(plant.ack_viewed(&viewed).await, "accepted");
    taker
        .until("確認済み", |t| t.display() == "active_acked")
        .await;
    plant.plc_at(T_OFF);
    taker.until("復帰", |t| t.display() == "normal").await;
    assert_eq!(
        history_kinds(addr, &plant.key).await,
        ["occurred", "acked", "returned"]
    );
    taker.close().await;
    plant.shutdown().await;
}
