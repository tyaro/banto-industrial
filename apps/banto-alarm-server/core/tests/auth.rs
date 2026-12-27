//! P4a の受入（設計 §10）: 認証なしの status は最小限だけで詳細は 401、`alarm.read` の
//! 無い利用者は 403、権限を付けたらログインで読める、発行元に届かなくても API キーで読める。
//! 認証と権限の層（`auth::protect`）が P4b・P4c の口に使えることを、試験だけの
//! ダミーの口で確かめる（ACK の押した人はセッションからだけ取る、読み取り専用キーでは ACK できない）。
//!
//! どれも一時のフォルダとポート 0。HTTP は試験のためだけに依存を増やさず手で書く。

use std::net::SocketAddr;
use std::path::Path;

use banto_alarm_server_core::auth::{self, AckOperator, Actor, AlarmPermission, Auth};
mod issuer;
use banto_alarm_server_core::{store, Config};
use issuer::start;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn config(dir: &Path) -> Config {
    let mut config = Config::with_data_dir(dir);
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some("hub-a".into());
    config
}

/// 1 本の HTTP/1.1 の要求。`(状態の番号, 本文)` を返す。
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
    // 1 回で送る。分けて送ると、本文を読まずに断る要求（401・403）ではサーバーが閉じた後に
    // 本文が届き、RST で応答ごと失われることがある（Os 10053・10054）。
    head.push_str(&body);
    stream.write_all(head.as_bytes()).await.unwrap();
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

const CSRF: (&str, &str) = ("X-Banto-Client", "banto");

/// セッションの要求（CSRF の印と bearer）。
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
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["success"], true, "{json}");
    json["token"].as_str().unwrap().to_owned()
}

async fn audit_rows(dir: &Path, action: &str) -> Vec<(String, Option<String>, Option<String>)> {
    let pool = banto_storage::connect_sqlite(dir.join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let rows = sqlx::query_as(
        "SELECT resource, actor_username, detail FROM audit_log WHERE action = ? ORDER BY id",
    )
    .bind(action)
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    rows
}

#[tokio::test(flavor = "multi_thread")]
async fn issuer_admin_can_manage_keys_without_local_accounts_and_keys_survive_offline() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let token = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let (code, body) = session_call(addr, "GET", "/api/auth/identity", &token, None).await;
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("owner"), "{body}");
    let (code, _) = session_call(addr, "GET", "/api/users", &token, None).await;
    assert_eq!(code, 404);
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        &token,
        Some(&json!({"name":"offline","scopes":["alarm.read"]})),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let key = serde_json::from_str::<Value>(&body).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    server.shutdown().await.unwrap();

    let server = banto_alarm_server_core::start_with_identity(config(dir.path()), None, None, None)
        .await
        .unwrap();
    let addr = server.local_addr();
    let (code, body) = request(
        addr,
        "POST",
        "/api/auth/login",
        &[("X-Banto-Client", "banto")],
        Some(&json!({"username": issuer::OWNER, "password": issuer::PASSWORD})),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let refused: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(refused["success"], false);
    assert!(refused["token"].is_null());
    let (code, _) = session_call(addr, "GET", "/api/api-keys", &token, None).await;
    assert_eq!(code, 401);
    let bearer = format!("Bearer {key}");
    let (code, _) = request(
        addr,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200);
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn status_detail_needs_alarm_read_and_a_session_or_key() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();

    // 認証なし: 最小限は 200、詳細は 401。
    let (code, body) = request(addr, "GET", "/api/v1/status", &[], None).await;
    assert_eq!(code, 200);
    let public: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(public["engine"]["state"], "not_applied");
    assert!(public.get("hub_id").is_none(), "{public}");
    assert!(public.get("hub").is_none(), "{public}");
    let (code, _) = request(addr, "GET", "/api/v1/status/detail", &[], None).await;
    assert_eq!(code, 401);
    let (code, _) = session_call(addr, "GET", "/api/v1/status/detail", "not-a-token", None).await;
    assert_eq!(code, 401);

    // 管理者でも `alarm.read` が無ければ 403（権限はロールから出ない、banto#697）。
    let admin = login(addr, "owner", "owner-password-1").await;
    let (code, _) = session_call(addr, "GET", "/api/v1/status/detail", &admin, None).await;
    assert_eq!(code, 403);

    // 発行元で作成した運転員にまだ alarm.read は無い。
    let op = server.issuer.create("op1", &[]).await;
    let operator = login(addr, "op1", "op1-password-1").await;
    let (code, _) = session_call(addr, "GET", "/api/v1/status/detail", &operator, None).await;
    assert_eq!(code, 403);
    let denied = audit_rows(dir.path(), "denied").await;
    assert!(
        denied
            .iter()
            .any(|(resource, actor, detail)| resource == "alarms"
                && actor.as_deref() == Some("op1")
                && detail.as_deref().is_some_and(|d| d.contains("alarm.read"))),
        "{denied:?}"
    );
    // 権限の更新は見直し、または次のログインで届く。
    server.issuer.grant(op.id, &["alarm.read"]).await;
    let operator = login(addr, "op1", "op1-password-1").await;
    let (code, body) = session_call(addr, "GET", "/api/v1/status/detail", &operator, None).await;
    assert_eq!(code, 200, "{body}");
    let detail: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(detail["hub_id"], "hub-a");
    assert_eq!(detail["history_id"], server.status().history_id.as_str());
    assert_eq!(detail["session"]["generation"], 1);
    assert_eq!(detail["engine"]["state"], "not_applied");
    // セッションの要求は CSRF の印が要る。
    let bearer = format!("Bearer {operator}");
    let (code, _) = request(
        addr,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &bearer)],
        None,
    )
    .await;
    assert_eq!(code, 403);

    // API キーには定義の適用のスコープは無い。キーは CSRF の印が要らない。
    let (code, _) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        &admin,
        Some(&json!({ "name": "bad", "scopes": ["alarm.define"] })),
    )
    .await;
    assert_eq!(code, 422);
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        &admin,
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let issued: Value = serde_json::from_str(&body).unwrap();
    let key = issued["key"].as_str().unwrap().to_owned();
    assert!(key.starts_with("al_"), "{key}");
    let key_bearer = format!("Bearer {key}");
    let (code, body) = request(
        addr,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200, "{body}");
    // キーで管理の口は使えない（セッションとして照合して 401）。運転員のセッションも admin の口は 403。
    let (code, _) = request(
        addr,
        "GET",
        "/api/api-keys",
        &[CSRF, ("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 401);
    let (code, _) = session_call(addr, "GET", "/api/api-keys", &operator, None).await;
    assert_eq!(code, 403);
    // ほかのアプリのキーの形は 401。
    let (code, _) = request(
        addr,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", "Bearer bh_abcdefgh_secret")],
        None,
    )
    .await;
    assert_eq!(code, 401);
    // 失効したキーは 401。
    let key_id = issued["id"].as_i64().unwrap();
    let (code, _) = session_call(
        addr,
        "POST",
        &format!("/api/api-keys/{key_id}/revoke"),
        &admin,
        None,
    )
    .await;
    assert_eq!(code, 200);
    let (code, _) = request(
        addr,
        "GET",
        "/api/v1/status/detail",
        &[("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 401);

    server.shutdown().await.unwrap();
}

/// ダミーの ACK の口: 押した人は [`AckOperator`]（セッション）からだけ取り、本文の名前は使わない。
async fn dummy_ack(
    operator: AckOperator,
    axum::Json(body): axum::Json<Value>,
) -> axum::Json<Value> {
    let AckOperator::Session {
        username,
        account_uid,
    } = operator
    else {
        panic!("unexpected SCADA key")
    };
    axum::Json(json!({
        "pusher": username,
        "accountId": null,
        "sub": account_uid,
        "claimed": body["username"],
    }))
}

/// ダミーの読む口: 主体を受け取れる。
async fn dummy_read(actor: Actor) -> axum::Json<Value> {
    let kind = match actor {
        Actor::Session { .. } => "session",
        Actor::ApiKey { .. } => "api_key",
    };
    axum::Json(json!({ "kind": kind }))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_guard_layer_serves_later_routes_and_ack_takes_the_pusher_from_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let (issuer, identity) = issuer::Issuer::prepare(dir.path()).await;
    let pool = store::open(dir.path()).await.unwrap();
    let auth = Auth::open_with_identity(&pool, Some(identity))
        .await
        .unwrap();
    let pusher = issuer.create("op-ack", &["alarm.read", "alarm.ack"]).await;
    let key = auth
        .api_keys
        .issue("scada", vec!["alarm.read".into()], None)
        .await
        .unwrap()
        .key;

    let app = axum::Router::new()
        .merge(auth::protect(
            axum::Router::new().route("/dummy/ack", axum::routing::post(dummy_ack)),
            AlarmPermission::Ack,
            &auth,
        ))
        .merge(auth::protect(
            axum::Router::new().route("/dummy/read", axum::routing::get(dummy_read)),
            AlarmPermission::Read,
            &auth,
        ))
        .merge(auth::admin_router(&auth));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serve = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });

    let claim = json!({ "username": "someone-else" });
    let token = login(addr, "op-ack", "op-ack-password-1").await;
    let (code, body) = session_call(addr, "POST", "/dummy/ack", &token, Some(&claim)).await;
    assert_eq!(code, 200, "{body}");
    let acked: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(acked["pusher"], "op-ack");
    assert_eq!(acked["accountId"], Value::Null);
    assert_eq!(acked["sub"], pusher.account_uid.unwrap());
    assert_eq!(acked["claimed"], "someone-else");
    let (code, body) = session_call(addr, "GET", "/dummy/read", &token, None).await;
    assert_eq!(code, 200);
    assert!(body.contains("session"), "{body}");

    // 権限の無い利用者（管理者でも）は 403。
    let none = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let (code, _) = session_call(addr, "POST", "/dummy/ack", &none, Some(&claim)).await;
    assert_eq!(code, 403);
    // 読み取り専用キーで ACK はできない。
    let key_bearer = format!("Bearer {key}");
    let (code, _) = request(
        addr,
        "POST",
        "/dummy/ack",
        &[("Authorization", &key_bearer)],
        Some(&claim),
    )
    .await;
    assert_eq!(code, 403);
    let (code, body) = request(
        addr,
        "GET",
        "/dummy/read",
        &[("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert!(body.contains("api_key"), "{body}");
    // 認証なしは 401。
    let (code, _) = request(addr, "POST", "/dummy/ack", &[CSRF], Some(&claim)).await;
    assert_eq!(code, 401);

    serve.abort();
    pool.close().await;
    let denied = audit_rows(dir.path(), "denied").await;
    let ack_denials = denied
        .iter()
        .filter(|(resource, _, detail)| {
            resource == "alarms" && detail.as_deref().is_some_and(|d| d.contains("alarm.ack"))
        })
        .count();
    assert_eq!(ack_denials, 2, "{denied:?}");
}

/// Codex の P1（PR #1486）: 書き込みの口（ここでは API キーの失効）を呼んだ相手が途中で
/// 接続を切っても、変更と監査の行の両方が残る。待ち受けは banto の `BoundServer::serve` で、
/// 一番外の層（`detach_writes`、ADR-0035）が書き込みを応答の future から切り離す。
///
/// 時間に頼らない形（`docs/implementation-checklist.md` の切断の項）: DB の書き込みの
/// lock を外から持って handler を決定的に止める → 要求を送り、書き込みが走り出した
/// （`RunningServer::running_writes`）のを待って書き込み側を閉じる → 応答なしで閉じられた
/// （サーバーが切断を読んだ）のを確かめる → lock を放す → 結果を上限つきで
/// 待つ。素の `axum::serve` なら切断で future が捨てられ、失効も監査も残らずに上限の待ちで
/// 落ちる。lock を持つのは sqlx の既定の busy_timeout（5 秒）より十分短い間だけ。
#[tokio::test(flavor = "multi_thread")]
async fn a_write_finishes_with_its_audit_row_even_if_the_client_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let admin = login(addr, issuer::OWNER, issuer::PASSWORD).await;
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        &admin,
        Some(&json!({ "name": "scada-1", "scopes": ["alarm.read"] })),
    )
    .await;
    assert_eq!(code, 201, "{body}");
    let key_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();

    // 書き込みの lock を外から持つ。
    let hold = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let mut conn = hold.acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .unwrap();

    // 失効を送り、応答を待たずに書き込み側を閉じる。
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST /api/api-keys/{key_id}/revoke HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 0\r\n{}: {}\r\nAuthorization: Bearer {admin}\r\n\r\n",
        CSRF.0, CSRF.1
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    // 書き込みが handler に入る（lock の待ちで止まる）まで待ってから切る。先に切ると
    // hyper が handler を呼ぶ前に接続を捨て、何も起きない（それは不整合ではない）。
    let entered = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while server.running_writes() == 0 {
        assert!(tokio::time::Instant::now() < entered, "書き込みが始まる");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    stream.shutdown().await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.read_to_end(&mut raw),
    )
    .await
    .expect("サーバーが切断を読んで接続を閉じる")
    .unwrap();
    assert!(
        raw.is_empty(),
        "応答なしで閉じられる: {}",
        String::from_utf8_lossy(&raw)
    );

    // lock を放す → 切り離した書き込みが最後まで走る。
    sqlx::query("COMMIT").execute(&mut *conn).await.unwrap();
    drop(conn);
    hold.close().await;

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let revoked = audit_rows(dir.path(), "revoke").await;
        if !revoked.is_empty() {
            assert_eq!(revoked.len(), 1, "{revoked:?}");
            assert_eq!(revoked[0].0, "api_keys");
            assert_eq!(revoked[0].1.as_deref(), Some(issuer::OWNER));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "切断の後も失効の監査の行が残る"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let pool = banto_storage::connect_sqlite(dir.path().join(store::DB_FILE_NAME))
        .await
        .unwrap();
    let revoked_at: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ?")
            .bind(key_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    assert!(revoked_at.is_some(), "失効も残る");

    server.shutdown().await.unwrap();
}
