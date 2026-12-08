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

    let (line, body) = get(server.local_addr(), "/api/v1/status").await;
    assert!(line.contains("200"), "{line}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["version"], banto_alarm_server_core::VERSION);
    assert_eq!(json["hub_id"], "hub-a");
    assert_eq!(json["history_id"], server.status().history_id.as_str());
    assert_eq!(json["session"]["generation"], 1);
    assert_eq!(json["session"]["id"], server.status().session.id.as_str());
    assert_eq!(json["engine"]["state"], "not_applied");

    let addr = server.local_addr();
    server.shutdown().await.unwrap();
    // 止まった後は待ち受けていない。
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn hub_id_is_null_when_unset() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let (_, body) = get(server.local_addr(), "/api/v1/status").await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(json["hub_id"].is_null(), "{json}");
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
