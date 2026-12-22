//! P2 の受入（設計 §10）: 起動して status を返して止まる・同じデータのフォルダの 2 つ目を
//! 断る・再起動で履歴の id は同じで session の世代は増える・ループバック以外の待ち受けを断る。
//! どれも一時のフォルダとポート 0（OS が空きを選ぶ）で動かす。

use std::net::SocketAddr;

use banto_alarm_server_core::config::ConfigError;
use banto_alarm_server_core::lock::LockError;
use banto_alarm_server_core::{start, Config, StartError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn config(dir: &std::path::Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config
}

/// `GET <path>` を HTTP/1.1 で投げ、状態の行と本文を返す（試験のためだけに依存を増やさない）。
async fn get(addr: SocketAddr, path: &str) -> (String, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").expect("ヘッダーと本文");
    (head.lines().next().unwrap().to_owned(), body.to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn it_starts_answers_status_and_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.hub_id = Some("hub-a".into());
    let server = start(config).await.unwrap();

    // 認証なしの status は版と `engine.state` だけ（P4a。詳細は tests/auth.rs）。
    let (line, body) = get(server.local_addr(), "/api/v1/status").await;
    assert!(line.contains("200"), "{line}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "version": banto_alarm_server_core::VERSION,
            "engine": { "state": "not_applied" },
        })
    );
    let status = server.status();
    assert_eq!(status.hub_id.as_deref(), Some("hub-a"));
    assert_eq!(status.session.generation, 1);

    let addr = server.local_addr();
    server.shutdown().await.unwrap();
    // 止まった後は待ち受けていない。
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_id_is_null_when_unset() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(config(dir.path())).await.unwrap();
    assert!(server.status().hub_id.is_none());
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_start_on_the_same_data_dir_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let first = start(config(dir.path())).await.unwrap();
    let err = start(config(dir.path())).await.unwrap_err();
    assert!(
        matches!(err, StartError::Lock(LockError::AlreadyHeld { .. })),
        "{err}"
    );
    first.shutdown().await.unwrap();

    // 放した後は同じフォルダで起動できる。
    let again = start(config(dir.path())).await.unwrap();
    again.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_keeps_the_history_id_and_advances_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let first = start(config(dir.path())).await.unwrap();
    let first_status = first.status().clone();
    first.shutdown().await.unwrap();

    let second = start(config(dir.path())).await.unwrap();
    let second_status = second.status().clone();
    second.shutdown().await.unwrap();

    assert_eq!(second_status.history_id, first_status.history_id);
    assert_eq!(
        second_status.session.generation,
        first_status.session.generation + 1
    );
    assert_ne!(second_status.session.id, first_status.session.id);

    // 別のデータのフォルダは別の履歴。
    let other = tempfile::tempdir().unwrap();
    let third = start(config(other.path())).await.unwrap();
    assert_ne!(third.status().history_id, first_status.history_id);
    assert_eq!(third.status().session.generation, 1);
    third.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_non_loopback_listen_is_refused_before_touching_the_data_dir() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let mut config = config(&data_dir);
    config.listen = "0.0.0.0:0".parse().unwrap();
    let err = start(config).await.unwrap_err();
    assert!(
        matches!(err, StartError::Config(ConfigError::NonLoopbackListen(_))),
        "{err}"
    );
    assert!(!data_dir.exists(), "断るときはデータのフォルダを作らない");
}

// ---- P3a: 判定の task（適用済みの定義・入力の口・status・再起動の後の復元） ----

use banto_alarm::{AckOutcome, Quality, TagValue};
use banto_alarm_server_core::api::EngineState;
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::runtime::{AckActor, AlarmInput, HubConnection, HubValue};

/// `alarm-1`（T1）を hub-a に適用済みにする（DB に直接）。
async fn write_definitions(dir: &std::path::Path, on_delay_ms: u64) {
    definitions::seed(
        dir,
        "hub-a",
        "project-a",
        1,
        &serde_json::json!([{
            "id": "alarm-1", "name": "alarm-1", "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": "T1", "activeWhen": true },
            "onDelayMs": on_delay_ms, "ackMode": "manual",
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
            int_bits: None,
            source_timestamp_ms: None,
            resolved: true,
        },
    )
}

/// status の詳細の `engine`（HTTP の詳細は `alarm.read` が要るので、プロセス内の同じ値を
/// 読む。HTTP の詳細は tests/auth.rs）。
fn status_engine(server: &banto_alarm_server_core::RunningServer) -> serde_json::Value {
    serde_json::to_value(server.engine_status()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn applied_definitions_are_not_used_without_the_same_hub_id() {
    // 定義は hub_id に結ぶ: hub_id が無い・違う設定では判定しない（未適用）。
    let dir = tempfile::tempdir().unwrap();
    write_definitions(dir.path(), 0).await;
    let server = start(config(dir.path())).await.unwrap();
    assert!(
        server.input().is_none(),
        "hub_id が無ければ判定の task は無い"
    );
    assert_eq!(server.engine_status().state, EngineState::NotApplied);
    server.shutdown().await.unwrap();

    let mut other = config(dir.path());
    other.hub_id = Some("hub-b".into());
    let server = start(other).await.unwrap();
    assert_eq!(server.engine_status().state, EngineState::NotApplied);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_engine_runs_from_the_input_and_is_restored_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    write_definitions(dir.path(), 0).await;
    let mut cfg = config(dir.path());
    cfg.hub_id = Some("hub-a".into());

    let server = start(cfg.clone()).await.unwrap();
    // 起動の直後、Hub につながる前は Engine 単位の未接続（P3b）。
    assert_eq!(server.engine_status().state, EngineState::Unavailable);
    let engine = status_engine(&server);
    assert_eq!(engine["reason"], "disconnected", "{engine}");
    let input = server.input().expect("定義があれば入力の口がある");
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    // Live を保存しただけでは照合し終えていない（PR #1484 のレビュー）。
    let engine = status_engine(&server);
    assert_eq!(engine["state"], "reconciling", "{engine}");
    assert_eq!(engine["pending_reconcile"], 1, "{engine}");
    assert_eq!(
        engine["unavailable_conditions"]["initial_value"], 1,
        "{engine}"
    );
    input.request(bit_value(true)).await.unwrap();
    let engine = status_engine(&server);
    assert_eq!(engine["state"], "running", "{engine}");
    assert_eq!(engine["pending_reconcile"], 0, "{engine}");
    assert_eq!(
        engine["unavailable_conditions"]["initial_value"], 0,
        "{engine}"
    );
    input
        .request(AlarmInput::connection(0, HubConnection::Disconnected))
        .await
        .unwrap();
    let engine = status_engine(&server);
    assert_eq!(engine["state"], "unavailable", "{engine}");
    assert_eq!(engine["reason"], "disconnected", "{engine}");
    server.shutdown().await.unwrap();

    // 最後の状態の occurrence を DB から読む。
    let pool = banto_alarm_server_core::store::open(dir.path())
        .await
        .unwrap();
    let (occurrence, recurrence): (String, i64) = sqlx::query_as(
        "SELECT occurrence, recurrence FROM events WHERE kind = 'occurred' AND hub_id = 'hub-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;

    // 再起動: 通信の状態は持ち越さず、発報中・未確認の回は戻る（同じ回へ ACK が届く）。
    let server = start(cfg).await.unwrap();
    assert_eq!(server.status().session.generation, 2);
    assert_eq!(status_engine(&server)["state"], "unavailable");
    let input = server.input().unwrap();
    let ack = |recurrence: i64| AlarmInput::Ack {
        condition: "alarm-1".into(),
        occurrence: occurrence.clone(),
        recurrence: u32::try_from(recurrence).unwrap(),
        actor: AckActor::Session {
            user: "operator".into(),
            account_id: Some(1),
            account_uid: "0123456789abcdef0123456789abcdef".into(),
            terminal: None,
        }
        .into(),
        request_id: None,
    };
    assert_eq!(
        input.request(ack(recurrence + 1)).await.unwrap(),
        Some(AckOutcome::OtherOccurrence)
    );
    assert_eq!(
        input.request(ack(recurrence)).await.unwrap(),
        Some(AckOutcome::Accepted)
    );
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_task_fires_the_on_delay_timer_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    write_definitions(dir.path(), 100).await;
    let mut cfg = config(dir.path());
    cfg.hub_id = Some("hub-a".into());
    let server = start(cfg).await.unwrap();
    let input = server.input().unwrap();
    input
        .request(AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap();
    input.request(bit_value(true)).await.unwrap();

    let pool = banto_alarm_server_core::store::open(dir.path())
        .await
        .unwrap();
    let mut occurred = 0_i64;
    for _ in 0..100 {
        occurred = sqlx::query_scalar("SELECT COUNT(*) FROM events WHERE kind = 'occurred'")
            .fetch_one(&pool)
            .await
            .unwrap();
        if occurred > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    pool.close().await;
    assert_eq!(occurred, 1, "発生待ちの満了で発報する");
    server.shutdown().await.unwrap();
}
