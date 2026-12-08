//! P4a の受入（設計 §10）: 認証なしの status は最小限だけで詳細は 401、`alarm.read` の
//! 無い利用者は 403、権限を付けたらログインで読める、API キーで読める、`create-admin` が
//! 働く。認証と権限の層（`auth::protect`）が P4b・P4c の口に使えることを、試験だけの
//! ダミーの口で確かめる（ACK の押した人はセッションからだけ取る、キーでは ACK できない）。
//!
//! どれも一時のフォルダとポート 0。HTTP は試験のためだけに依存を増やさず手で書く。

use std::net::SocketAddr;
use std::path::Path;

use banto_admin_services::permissions::PermissionKey;
use banto_admin_services::users::Role;
use banto_alarm_server_core::auth::{self, AckOperator, Actor, AlarmPermission, Auth};
use banto_alarm_server_core::first_admin::{run_create_admin, NewAdmin};
use banto_alarm_server_core::{start, store, Config};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ADMIN: NewAdmin<'static> = NewAdmin {
    username: "owner",
    password: "owner-password-1",
    display_name: "管理者",
};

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
async fn create_admin_makes_an_admin_who_can_log_in() {
    let dir = tempfile::tempdir().unwrap();
    let user = run_create_admin(dir.path(), ADMIN).await.unwrap();
    assert_eq!(user.username, "owner");
    assert_eq!(user.role, Role::Admin);
    // CLI の監査（組み込みの admin が cli で作った）とログイン必須の行。
    let created = audit_rows(dir.path(), "create").await;
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(created[0].0, "users");
    assert_eq!(created[0].1.as_deref(), Some("admin"));
    assert_eq!(audit_rows(dir.path(), "settings_change").await.len(), 1);
    // 予約名 `admin` は作れない（何も書かない）。
    let refused = run_create_admin(
        dir.path(),
        NewAdmin {
            username: "admin",
            ..ADMIN
        },
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(audit_rows(dir.path(), "create").await.len(), 1);

    let server = start(config(dir.path())).await.unwrap();
    let addr = server.local_addr();
    let token = login(addr, "owner", "owner-password-1").await;
    let (code, body) = session_call(addr, "GET", "/api/auth/identity", &token, None).await;
    assert_eq!(code, 200, "{body}");
    assert!(body.contains("owner"), "{body}");
    // 動いている間は create-admin を断る（データのフォルダの排他）。
    let running = run_create_admin(
        dir.path(),
        NewAdmin {
            username: "second",
            ..ADMIN
        },
    )
    .await;
    assert!(running.is_err());
    server.shutdown().await.unwrap();
    // ログインは監査に残る。
    assert_eq!(audit_rows(dir.path(), "login").await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn status_detail_needs_alarm_read_and_a_session_or_key() {
    let dir = tempfile::tempdir().unwrap();
    run_create_admin(dir.path(), ADMIN).await.unwrap();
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

    // 運転員を作る → 権限なしは 403 → `alarm.read` を付けると同じセッションで読める。
    let (code, body) = session_call(
        addr,
        "POST",
        "/api/users",
        &admin,
        Some(&json!({
            "username": "op1", "password": "op1-password-1",
            "displayName": "運転員 1", "role": "viewer",
        })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    let op_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_i64()
        .unwrap();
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
    let (code, body) = session_call(
        addr,
        "PUT",
        &format!("/api/users/{op_id}"),
        &admin,
        Some(&json!({
            "displayName": "運転員 1", "role": "viewer", "permissions": ["alarm.read"],
        })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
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

    // API キー: `alarm.read` だけ発行できる（ACK のスコープは無い）。キーは CSRF の印が要らない。
    let (code, _) = session_call(
        addr,
        "POST",
        "/api/api-keys",
        &admin,
        Some(&json!({ "name": "bad", "scopes": ["alarm.ack"] })),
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
        "/api/users",
        &[CSRF, ("Authorization", &key_bearer)],
        None,
    )
    .await;
    assert_eq!(code, 401);
    let (code, _) = session_call(addr, "GET", "/api/users", &operator, None).await;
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
    axum::Json(json!({
        "pusher": operator.username,
        "accountId": operator.account_id,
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
    let pool = store::open(dir.path()).await.unwrap();
    let auth = Auth::open(&pool).await.unwrap();
    let ack_key = PermissionKey::parse("alarm.ack").unwrap();
    let read_key = PermissionKey::parse("alarm.read").unwrap();
    let pusher = auth
        .users
        .create_user("op-ack", "op-ack-password", "押す人", Role::Viewer)
        .await
        .unwrap();
    auth.users
        .set_permissions(pusher.id, &[ack_key, read_key], None, "owner")
        .await
        .unwrap();
    auth.users
        .create_user("op-none", "op-none-password", "権限なし", Role::Admin)
        .await
        .unwrap();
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
    let token = login(addr, "op-ack", "op-ack-password").await;
    let (code, body) = session_call(addr, "POST", "/dummy/ack", &token, Some(&claim)).await;
    assert_eq!(code, 200, "{body}");
    let acked: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(acked["pusher"], "op-ack");
    assert_eq!(acked["accountId"], pusher.id);
    assert_eq!(acked["claimed"], "someone-else");
    let (code, body) = session_call(addr, "GET", "/dummy/read", &token, None).await;
    assert_eq!(code, 200);
    assert!(body.contains("session"), "{body}");

    // 権限の無い利用者（管理者でも）は 403。
    let none = login(addr, "op-none", "op-none-password").await;
    let (code, _) = session_call(addr, "POST", "/dummy/ack", &none, Some(&claim)).await;
    assert_eq!(code, 403);
    // API キーは読めるが ACK はできない。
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
