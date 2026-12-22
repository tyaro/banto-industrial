//! 定義の件数を増やしたときの負荷の計測（#1620 の 4）。時間がかかり、合否ではなく数字を
//! 出すための受入の道具なので `#[ignore]`。
//!
//! ```text
//! SCALE_N=4000 cargo test --release -p banto-alarm-server-core --test scale -- --ignored --nocapture
//! ```
//!
//! - 件数は `SCALE_N`（既定 1000）。u16 のワード 1 タグに `source.bit` 0〜15 の 16 件。
//!   定義の上限（`MAX_DEFINITIONS` = 4096）を超える件数は失敗する。それより上を測るには、
//!   定数（本文が足りなければ `MAX_APPLY_BODY_BYTES` も）を一時的に上げる。
//! - 定義の確認の扱いは自動（`autoOnReturn`。復帰 1 件で `returned` と `autoAcked` の 2
//!   イベント）。`SCALE_ACK=manual` なら手動（`manual`）で、確認（ACK）の計測もする。
//! - 実サーバー（ループバックの HTTP・WebSocket、一時フォルダの SQLite）と偽の Hub の購読。
//!   実際の Hub・tagclient の受信と変換の時間は入らない。
//! - 結果は `SCALE<tab>件数<tab>項目<tab>値` の行で出す（時間は ms）。
//! - 1 つの処理が 60 秒を超えたら、その時点の件数（`*_at_60s`）を出す。
//! - 受け手は 1 通の上限を外している。それでも `change` が 15 MiB を超えると、サーバーは
//!   送らずに `resync` にする（数は配信の `resync` に出る）。
//! - 作業セットの最大は、サーバーと試験の受け手を含むこのプロセス全体の値。

use std::collections::{BTreeSet, HashSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use banto_alarm::Quality;
use banto_alarm_server_core::api::{EngineState, EngineStatus};
use banto_alarm_server_core::hub::{
    HubFeed, HubFeedState, HubIdProbe, HubLink, HubLinkError, HubLinkFactory, TagReading,
};
use banto_alarm_server_core::runtime::{AlarmInput, HubConnection};
use banto_alarm_server_core::{ack, alarms, definitions, store, Config};
mod issuer;
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const PATH: &str = "/api/v1/definitions/hub-a";
const BITS: usize = 16;
const CAP: Duration = Duration::from_secs(60);
/// これを超えて終わらなければ試験を止める。
const GIVE_UP: Duration = Duration::from_secs(900);

fn config(dir: &Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some("hub-a".into());
    config
}

struct Out(usize);

impl Out {
    fn put(&self, key: &str, value: impl std::fmt::Display) {
        println!("SCALE\t{}\t{key}\t{value}", self.0);
    }

    fn ms(&self, key: &str, value: Duration) {
        self.put(key, format!("{:.2}", value.as_secs_f64() * 1000.0));
    }
}

struct Reply {
    code: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn etag(&self) -> String {
        self.head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("etag")
                    .then(|| value.trim().to_owned())
            })
            .expect("ETag")
    }
}

async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nX-Banto-Client: banto\r\n",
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
    Reply {
        code: head
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("状態の番号"),
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

async fn login(addr: SocketAddr, username: &str) -> String {
    let body = json!({ "username": username, "password": format!("{username}-password-1") });
    let reply = request(addr, "POST", "/api/auth/login", &[], &body.to_string()).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    reply.json()["token"].as_str().unwrap().to_owned()
}

fn tag(word: usize) -> String {
    format!("W{word:04}")
}

fn alarm_id(index: usize) -> String {
    format!("alm-{index:05}")
}

fn definition_list(n: usize, manual: bool) -> Vec<Value> {
    let ack_mode = if manual { "manual" } else { "autoOnReturn" };
    (0..n)
        .map(|i| {
            json!({
                "id": alarm_id(i),
                "name": format!("前処理炉 {i} 番の異常"),
                "enabled": true,
                "severity": "high",
                "source": { "kind": "bit", "tag": tag(i / BITS), "bit": i % BITS, "activeWhen": true },
                "labels": { "process": "pretreat", "equipment": format!("furnace-{:04}", i / BITS) },
                "message": "炉の温度が上限を超えました確認せよ",
                "onDelayMs": 0,
                "ackMode": ack_mode,
            })
        })
        .collect()
}

/// `PUT` の本文。
fn apply_body(revision: u64, list: &[Value]) -> String {
    let hash = definitions::definitions_hash(list).unwrap();
    json!({ "project_id": "project-a", "revision": revision, "hash": hash, "definitions": list })
        .to_string()
}

fn state(generation: u64, words: &[u16]) -> HubFeedState {
    HubFeedState {
        connection: "live".into(),
        last_error: None,
        feed: HubFeed::Up {
            generation,
            readings: words
                .iter()
                .enumerate()
                .map(|(i, v)| TagReading {
                    tag: tag(i),
                    resolved: true,
                    data_type: "u16".into(),
                    v: Some(f64::from(*v)),
                    quality: Quality::Good,
                    t: Some(1_700_000_000_000),
                })
                .collect(),
        },
    }
}

struct Probe;

impl HubIdProbe for Probe {
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        Box::pin(async { Ok(Some("hub-a".to_owned())) })
    }
}

fn factory(rx: watch::Receiver<HubFeedState>) -> HubLinkFactory {
    Arc::new(move |_: &BTreeSet<String>| {
        Ok::<_, HubLinkError>(HubLink::new(rx.clone(), Arc::new(Probe)))
    })
}

async fn wait_status(
    what: &str,
    status: impl Fn() -> EngineStatus,
    check: impl Fn(&EngineStatus) -> bool,
) {
    let start = Instant::now();
    loop {
        let now = status();
        if check(&now) {
            return;
        }
        assert!(start.elapsed() < GIVE_UP, "{what}: {now:?}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn settled(status: &EngineStatus) -> bool {
    status.state == EngineState::Running
        && status.pending_reconcile.unwrap_or(0) == 0
        && status
            .unavailable_conditions
            .is_none_or(|u| u == Default::default())
}

// ---- WebSocket の受け手 ----

#[derive(Default, Clone)]
struct Stats {
    changes: usize,
    conditions: usize,
    resyncs: usize,
    closes: usize,
    max_change_bytes: usize,
    apply_change_bytes: usize,
    snapshot_bytes: usize,
    last_change: Option<Instant>,
    /// 届いた `change` で `active` だった警報。
    active: HashSet<String>,
}

struct Reader {
    stats: Arc<Mutex<Stats>>,
    ids: mpsc::UnboundedReceiver<(Instant, Vec<String>)>,
    task: tokio::task::JoinHandle<()>,
}

/// 読み続ける受け手。`resync` などで閉じられたらつなぎ直す（画面の受け手と同じ）。
async fn reader(addr: SocketAddr, token: String) -> Reader {
    let stats: Arc<Mutex<Stats>> = Arc::default();
    let (tx, ids) = mpsc::unbounded_channel();
    let (ready, opened) = tokio::sync::oneshot::channel();
    let shared = stats.clone();
    let task = tokio::spawn(async move {
        let mut ready = Some(ready);
        loop {
            let mut request = format!("ws://{addr}{}", alarms::STREAM_PATH)
                .into_client_request()
                .unwrap();
            request
                .headers_mut()
                .insert("Authorization", format!("Bearer {token}").parse().unwrap());
            request
                .headers_mut()
                .insert("X-Banto-Client", "banto".parse().unwrap());
            let limits = WebSocketConfig::default()
                .max_frame_size(None)
                .max_message_size(None);
            let mut client =
                match tokio_tungstenite::connect_async_with_config(request, Some(limits), false)
                    .await
                {
                    Ok((client, _)) => client,
                    Err(err) => {
                        eprintln!("受け手がつながりません: {err}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
            while let Some(Ok(message)) = client.next().await {
                let WsMessage::Text(text) = message else {
                    continue;
                };
                let at = Instant::now();
                if text.starts_with(r#"{"type":"snapshot""#) {
                    shared.lock().unwrap().snapshot_bytes = text.len();
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(());
                    }
                } else if text.starts_with(r#"{"type":"resync""#) {
                    shared.lock().unwrap().resyncs += 1;
                } else if text.starts_with(r#"{"type":"change""#) {
                    let change: Value = serde_json::from_str(&text).unwrap();
                    let conditions = change["conditions"].as_array().unwrap();
                    let mut ids = Vec::with_capacity(conditions.len());
                    let mut stats = shared.lock().unwrap();
                    stats.changes += 1;
                    stats.conditions += conditions.len();
                    stats.last_change = Some(at);
                    stats.max_change_bytes = stats.max_change_bytes.max(text.len());
                    if change.get("applied").is_some() {
                        stats.apply_change_bytes = stats.apply_change_bytes.max(text.len());
                    }
                    for condition in conditions {
                        let id = condition["id"].as_str().unwrap().to_owned();
                        if condition["active"] == true {
                            stats.active.insert(id.clone());
                        }
                        ids.push(id);
                    }
                    drop(stats);
                    let _ = tx.send((at, ids));
                }
            }
            shared.lock().unwrap().closes += 1;
        }
    });
    tokio::time::timeout(CAP, opened).await.unwrap().unwrap();
    Reader { stats, ids, task }
}

impl Reader {
    fn reset(&self) {
        let mut stats = self.stats.lock().unwrap();
        *stats = Stats {
            snapshot_bytes: stats.snapshot_bytes,
            apply_change_bytes: stats.apply_change_bytes,
            ..Stats::default()
        };
    }

    fn get(&self) -> Stats {
        self.stats.lock().unwrap().clone()
    }

    /// 受け手が静かになるまで待つ。
    async fn quiet(&mut self) {
        while tokio::time::timeout(Duration::from_millis(1500), self.ids.recv())
            .await
            .is_ok_and(|m| m.is_some())
        {}
    }
}

fn sizes(out: &Out, dir: &Path, at: &str) {
    let len = |name: String| std::fs::metadata(dir.join(name)).map_or(0, |m| m.len());
    out.put(
        &format!("db_bytes_{at}"),
        len(store::DB_FILE_NAME.to_owned()),
    );
    out.put(
        &format!("wal_bytes_{at}"),
        len(format!("{}-wal", store::DB_FILE_NAME)),
    );
}

/// 一斉の変化（全ワードの全ビットを 1 回の更新で変える）。全件のイベント（1 件につき
/// `per_alarm` 個）が書かれるまで。
#[allow(clippy::too_many_arguments)]
async fn burst(
    out: &Out,
    name: &str,
    addr: SocketAddr,
    feed: &watch::Sender<HubFeedState>,
    words: &[u16],
    pool: &sqlx::SqlitePool,
    reader: &mut Reader,
    per_alarm: usize,
) {
    let expected = out.0 * per_alarm;
    let base: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM events")
        .fetch_one(pool)
        .await
        .unwrap();
    reader.quiet().await;
    reader.reset();
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let poll = tokio::spawn(async move {
        let mut max = Duration::ZERO;
        loop {
            let start = Instant::now();
            let reply = request(addr, "GET", "/api/v1/status", &[], "").await;
            assert_eq!(reply.code, 200);
            max = max.max(start.elapsed());
            tokio::select! {
                _ = &mut stopped => return max,
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    });
    let start = Instant::now();
    feed.send(state(1, words)).unwrap();
    let mut capped = false;
    loop {
        let done: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE seq > ? AND alarm_id IS NOT NULL",
        )
        .bind(base)
        .fetch_one(pool)
        .await
        .unwrap();
        if done as usize >= expected {
            break;
        }
        if !capped && start.elapsed() >= CAP {
            capped = true;
            out.put(&format!("{name}_at_60s"), done as usize / per_alarm);
        }
        assert!(
            start.elapsed() < GIVE_UP,
            "{name}: {done}/{expected} イベント"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    out.ms(&format!("{name}_ms"), start.elapsed());
    stop.send(()).unwrap();
    out.ms(&format!("{name}_status_max_ms"), poll.await.unwrap());
    reader.quiet().await;
    let written: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE seq > ? AND alarm_id IS NOT NULL")
            .bind(base)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(written as usize, expected, "{name}: 1 件あたりのイベント数");
    let stats = reader.get();
    out.put(&format!("{name}_ws_changes"), stats.changes);
    out.put(&format!("{name}_ws_conditions"), stats.conditions);
    out.put(&format!("{name}_ws_resyncs"), stats.resyncs);
    out.put(&format!("{name}_ws_active"), stats.active.len());
    out.put(&format!("{name}_ws_closes"), stats.closes);
    out.put(
        &format!("{name}_ws_max_change_bytes"),
        stats.max_change_bytes,
    );
    if let Some(last) = stats.last_change {
        out.ms(&format!("{name}_ws_last_change_ms"), last - start);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "件数を増やしたときの負荷の計測（SCALE_N、--release --ignored --nocapture）"]
async fn measure_the_load_of_many_definitions() {
    let n: usize = std::env::var("SCALE_N").map_or(1000, |v| v.parse().unwrap());
    assert!(
        n <= definitions::MAX_DEFINITIONS,
        "SCALE_N={n} は定義の上限 {} を超えます（それより上を測るには定数を一時的に上げる）",
        definitions::MAX_DEFINITIONS
    );
    let manual = match std::env::var("SCALE_ACK").ok().as_deref() {
        None | Some("auto") => false,
        Some("manual") => true,
        Some(other) => panic!("SCALE_ACK は auto か manual です: {other}"),
    };
    let out = Out(n);
    let tags = n.div_ceil(BITS);
    let dir = tempfile::tempdir().unwrap();
    let mut words = vec![0u16; tags];
    let (feed, rx) = watch::channel(state(1, &words));
    let server = issuer::start_with_hub_links(config(dir.path()), factory(rx.clone()))
        .await
        .unwrap();
    let addr = server.local_addr();
    server
        .issuer
        .create("eng", &["alarm.read", "alarm.ack", "alarm.define"])
        .await;
    let eng = login(addr, "eng").await;
    let bearer = format!("Bearer {eng}");
    let auth = ("Authorization", bearer.as_str());
    let input = server.input().unwrap();
    let mut reader = reader(addr, eng.clone()).await;

    // ---- 適用 ----
    let mut list = definition_list(n, manual);
    let body = apply_body(1, &list);
    out.put("put_body_bytes", body.len());
    let start = Instant::now();
    let reply = request(addr, "PUT", PATH, &[auth, ("If-None-Match", "*")], &body).await;
    out.ms("apply_first_ms", start.elapsed());
    assert_eq!(reply.code, 200, "{}", reply.body);
    let mut etag = reply.etag();
    wait_status("first", || server.engine_status(), settled).await;
    out.ms("apply_first_settled_ms", start.elapsed());

    // 全件の labels を変える／1 件だけ変える。
    for (name, revision, count) in [("apply_all_labels", 2, n), ("apply_one_label", 3, 1)] {
        for (i, definition) in list.iter_mut().enumerate().take(count) {
            definition["labels"]["equipment"] = json!(format!("r{revision}-{:04}", i / BITS));
        }
        let body = apply_body(revision, &list);
        reader.quiet().await;
        let start = Instant::now();
        let reply = request(addr, "PUT", PATH, &[auth, ("If-Match", &etag)], &body).await;
        out.ms(&format!("{name}_ms"), start.elapsed());
        assert_eq!(reply.code, 200, "{}", reply.body);
        etag = reply.etag();
        // 橋が入れ直す今の値の後ろに並ぶ何もしない入力で、当て終わりを待つ。
        tokio::time::sleep(Duration::from_millis(10)).await;
        input
            .request(AlarmInput::connection(
                input.subscription(),
                HubConnection::Live,
            ))
            .await
            .unwrap();
        out.ms(&format!("{name}_drained_ms"), start.elapsed());
    }

    // ---- ふだんの 1 ビットの変化 ----
    for (name, word, count) in [
        ("change_last_word", tags - 1, 50),
        ("change_first_word", 0, 10),
    ] {
        let target = alarm_id(word * BITS);
        let mut samples = Vec::new();
        for _ in 0..count {
            // 捨てるのは送る直前。先に捨てると、待ちの間に届いた前の回の分を今回の分と
            // 取り違え、以降の回がすべて 0 ms になる。
            tokio::time::sleep(Duration::from_millis(20)).await;
            while reader.ids.try_recv().is_ok() {}
            words[word] ^= 1;
            let start = Instant::now();
            feed.send(state(1, &words)).unwrap();
            loop {
                let (at, ids) = tokio::time::timeout(CAP, reader.ids.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if ids.contains(&target) {
                    samples.push(at - start);
                    break;
                }
            }
        }
        samples.sort();
        out.ms(&format!("{name}_median_ms"), samples[samples.len() / 2]);
        out.ms(&format!("{name}_p95_ms"), samples[samples.len() * 95 / 100]);
        out.ms(&format!("{name}_max_ms"), *samples.last().unwrap());
    }

    // ---- 一斉発報・一斉復帰 ----
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let all = vec![u16::MAX; tags];
    // 端数のワードは定義の無いビットも立つ（警報にはならない）。
    burst(&out, "fire_all", addr, &feed, &all, &pool, &mut reader, 1).await;
    sizes(&out, dir.path(), "after_fire");
    words.fill(0);
    // 自動の確認は復帰と同じ確定で `autoAcked` も書く。
    let per_return = if manual { 1 } else { 2 };
    burst(
        &out,
        "return_all",
        addr,
        &feed,
        &words,
        &pool,
        &mut reader,
        per_return,
    )
    .await;
    burst(&out, "refire_all", addr, &feed, &all, &pool, &mut reader, 1).await;

    // ---- snapshot ----
    let mut times = Vec::new();
    let mut snapshot = Value::Null;
    for _ in 0..5 {
        let start = Instant::now();
        let reply = request(addr, "GET", alarms::SNAPSHOT_PATH, &[auth], "").await;
        times.push(start.elapsed());
        assert_eq!(reply.code, 200);
        out.put("snapshot_bytes", reply.body.len());
        snapshot = reply.json();
    }
    times.sort();
    out.ms("snapshot_ms", times[2]);

    let conditions = snapshot["conditions"].as_array().unwrap();
    assert_eq!(conditions.len(), n);
    // 再発報の後はどちらの扱いでも全件が発報中で未確認。
    assert!(conditions
        .iter()
        .all(|c| c["active"] == true && c["acked"] == false));

    // ---- 確認（手動のときだけ） ----
    if manual {
        let items: Vec<Value> = conditions
            .iter()
            .filter(|c| c["active"] == true)
            .map(|c| {
                json!({ "id": c["id"], "occurrence": c["occurrence"], "recurrence": c["recurrence"] })
            })
            .collect();
        out.put("active_before_ack", items.len());
        reader.quiet().await;
        reader.reset();
        let start = Instant::now();
        let mut acked = 0;
        let mut first_batch = true;
        for batch in items.chunks(ack::MAX_ITEMS) {
            let body = json!({ "items": batch }).to_string();
            let batch_start = Instant::now();
            let reply = request(addr, "POST", ack::ACK_PATH, &[auth], &body).await;
            assert_eq!(reply.code, 200, "{}", reply.body);
            if std::mem::take(&mut first_batch) {
                out.put("ack_batch_items", batch.len());
                out.put("ack_request_bytes", body.len());
                out.put("ack_response_bytes", reply.body.len());
                out.ms("ack_first_batch_ms", batch_start.elapsed());
            }
            let results = reply.json();
            acked += results["results"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["result"] == "accepted")
                .count();
            if start.elapsed() >= CAP && acked < items.len() {
                out.put("ack_at_60s", acked);
                break;
            }
        }
        out.put("acked", acked);
        out.ms("ack_ms", start.elapsed());
        reader.quiet().await;
        out.put("ack_ws_resyncs", reader.get().resyncs);
        sizes(&out, dir.path(), "after_ack");
    }

    // ---- Hub の切断と再接続 ----
    reader.reset();
    let start = Instant::now();
    feed.send(HubFeedState {
        connection: "down".into(),
        last_error: None,
        feed: HubFeed::Down,
    })
    .unwrap();
    wait_status(
        "down",
        || server.engine_status(),
        |s| s.state == EngineState::Unavailable,
    )
    .await;
    out.ms("disconnect_ms", start.elapsed());
    reader.quiet().await;
    reader.reset();
    let start = Instant::now();
    feed.send(state(2, &all)).unwrap();
    wait_status("reconnect", || server.engine_status(), settled).await;
    out.ms("reconnect_ms", start.elapsed());
    reader.quiet().await;
    out.put("reconnect_ws_resyncs", reader.get().resyncs);
    out.put("reconnect_ws_changes", reader.get().changes);

    // ---- 全件発報中の DB で起動し直す ----
    sizes(&out, dir.path(), "before_restart");
    reader.task.abort();
    pool.close().await;
    drop(input);
    server.shutdown().await.unwrap();
    sizes(&out, dir.path(), "after_shutdown");
    let (_feed2, rx) = watch::channel(state(1, &all));
    let (_issuer, identity) = issuer::Issuer::prepare(dir.path()).await;
    let start = Instant::now();
    let server = banto_alarm_server_core::start_with_identity(
        config(dir.path()),
        Some(factory(rx)),
        None,
        Some(identity),
    )
    .await
    .unwrap();
    out.ms("restart_listen_ms", start.elapsed());
    wait_status("restart", || server.engine_status(), settled).await;
    out.ms("restart_running_ms", start.elapsed());
    let addr = server.local_addr();
    let eng = login(addr, "eng").await;
    let bearer = format!("Bearer {eng}");
    let auth = ("Authorization", bearer.as_str());
    let reply = request(addr, "GET", alarms::SNAPSHOT_PATH, &[auth], "").await;
    let snapshot = reply.json();
    let conditions = snapshot["conditions"].as_array().unwrap();
    assert_eq!(conditions.len(), n);
    assert!(conditions
        .iter()
        .all(|c| c["active"] == true && c["acked"] == manual));
    let etag = request(addr, "GET", PATH, &[auth], "").await.etag();

    // ---- 発報中の全件を終える適用 ----
    let reader = self::reader(addr, eng.clone()).await;
    for definition in &mut list {
        definition["source"]["activeWhen"] = json!(false);
    }
    let body = apply_body(4, &list);
    let start = Instant::now();
    let reply = request(addr, "PUT", PATH, &[auth, ("If-Match", &etag)], &body).await;
    out.ms("apply_end_all_ms", start.elapsed());
    assert_eq!(reply.code, 200, "{}", reply.body);
    out.put(
        "apply_end_all_ended",
        reply.json()["ended"].as_array().unwrap().len(),
    );
    wait_status("end_all", || server.engine_status(), settled).await;
    out.ms("apply_end_all_settled_ms", start.elapsed());
    tokio::time::sleep(Duration::from_secs(3)).await;
    out.put("apply_change_bytes", reader.get().apply_change_bytes);
    out.put("apply_end_all_ws_resyncs", reader.get().resyncs);
    sizes(&out, dir.path(), "after_end_all");

    let memory = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id()),
        ])
        .output();
    if let Ok(memory) = memory {
        out.put(
            "peak_working_set_bytes",
            String::from_utf8_lossy(&memory.stdout).trim(),
        );
    }
    reader.task.abort();
    server.shutdown().await.unwrap();
}
