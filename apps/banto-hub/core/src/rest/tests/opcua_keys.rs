//! API キーでの OPC UA の利用者の照合と、使えなくなったキーの切断（#1017、段 3 の 1 本目）。
//! 本物の OPC UA サーバーとクライアントで確かめる。

use super::super::*;
use super::common::{admin_delete, admin_get, admin_post, issue_api_key, CLIENT_HEADER};
use super::opcua_certificates::{is_cut, Env, Peer};
use crate::opcua::tests::secure_only;
use crate::opcua::{start_gate, OpcUaState};
use crate::opcua_keys::StopPoint;
use crate::settings::{read_opcua_config, OpcUaSettings};
use axum::body::Body;
use axum::http::Request as HttpRequest;
use banto_opcua_client::{ConnectedClient, Error as ClientError, OpcUaClient};
use banto_opcua_server::model::MessageSecurityMode::{self, Sign, SignAndEncrypt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tower::ServiceExt;
use tracing::{field, span, Event, Level, Metadata, Subscriber};

struct Key {
    id: i64,
    name: String,
    text: String,
}

struct Rig {
    env: Env,
    peer: Peer,
}

impl Rig {
    /// API キーを求める（暗号化と署名だけを開いた）サーバーと、信頼した相手。
    async fn new(tag: &str) -> Self {
        Self::with(tag, |settings| settings.require_api_key = true).await
    }

    async fn with(tag: &str, change: impl FnOnce(&mut OpcUaSettings)) -> Self {
        let env = Env::new(tag).await;
        let mut settings = OpcUaSettings {
            sign_only_endpoint: true,
            ..secure_only(env.port)
        };
        change(&mut settings);
        env.save_settings(&settings).await;
        env.wait(OpcUaState::Running).await;
        let peer = Peer::new(&env.pki);
        assert_eq!(env.import(peer.der()).await.0, StatusCode::OK);
        Self { env, peer }
    }

    async fn key(&self, name: &str) -> Key {
        let (status, issued) =
            issue_api_key(&self.env.hub.router, &self.env.hub.admin_token, name, &[]).await;
        assert_eq!(status, StatusCode::CREATED, "{issued}");
        Key {
            id: issued["id"].as_i64().unwrap(),
            name: name.to_owned(),
            text: issued["key"].as_str().unwrap().to_owned(),
        }
    }

    async fn login_with(
        &self,
        mode: MessageSecurityMode,
        name: &str,
        text: &str,
    ) -> Result<ConnectedClient, ClientError> {
        let config = self.peer.config(self.env.port, mode);
        OpcUaClient::connect_with(config.with_user_name(name, text)).await
    }

    async fn login(&self, key: &Key) -> Result<ConnectedClient, ClientError> {
        self.login_with(SignAndEncrypt, &key.name, &key.text).await
    }

    async fn refuses(&self, name: &str, text: &str) {
        let refused = self.login_with(SignAndEncrypt, name, text).await;
        assert!(
            matches!(refused, Err(ClientError::UserRejected(_))),
            "{:?}",
            refused.err()
        );
    }

    async fn revoke(&self, key: &Key) -> serde_json::Value {
        let path = format!("/api/api-keys/{}/revoke", key.id);
        let hub = &self.env.hub;
        let (status, body) = admin_post(&hub.router, &path, &hub.admin_token, json!(null)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["revokedAt"].is_string(), "{body}");
        body
    }

    fn generation(&self) -> u64 {
        self.env.publisher.status().generation
    }

    async fn set(&self, key: &Key, change: &'static str) {
        sqlx::query(change)
            .bind(key.id)
            .execute(&self.env.hub.pool)
            .await
            .unwrap();
    }

    async fn events(&self) -> Vec<serde_json::Value> {
        let (status, body) =
            admin_get(&self.env.router, "/api/opcua-connections", &self.env.token).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["events"].as_array().unwrap().clone()
    }

    /// 監査の行（理由 → 対象と `detail`）。
    async fn denied(
        &self,
    ) -> std::collections::BTreeMap<String, (Option<String>, serde_json::Value)> {
        self.env.publisher.keys().flush_denials().await;
        let rows: Vec<(Option<String>, String)> = sqlx::query_as(
            "SELECT entity_id, detail FROM audit_log WHERE action = 'denied' AND origin = 'opcua'",
        )
        .fetch_all(&self.env.hub.pool)
        .await
        .unwrap();
        let count = rows.len();
        let rows: std::collections::BTreeMap<_, _> = rows
            .into_iter()
            .map(|(id, detail)| {
                let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
                (detail["reason"].as_str().unwrap().to_owned(), (id, detail))
            })
            .collect();
        assert_eq!(rows.len(), count, "理由ごとに 1 行");
        rows
    }
}

const REVOKE: &str = "UPDATE api_keys SET revoked_at = datetime('now') WHERE id = ?";
const TRIP: &str = "UPDATE api_keys SET tripped_at = datetime('now') WHERE id = ?";
const EXPIRE: &str = "UPDATE api_keys SET expires_at = '1' WHERE id = ?";
const LEGACY: &str = "UPDATE api_keys SET mode = 'legacy', scopes = '[\"read\"]' WHERE id = ?";

/// 正しい名前とキーだけが通る。断った記録は理由ごとに 1 行で、送られた名前とキーはどこにも
/// 残らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_right_name_and_key_are_accepted() {
    let rig = Rig::new("opcua-keys-accept").await;
    let key = rig.key("line-a").await;
    for mode in [SignAndEncrypt, Sign] {
        let client = rig
            .login_with(mode, &key.name, &key.text)
            .await
            .expect("accepted");
        assert_eq!(client.read_server_state().await.expect("read"), 0);
        client.disconnect().await.expect("disconnect");
        let anonymous = OpcUaClient::connect_with(rig.peer.config(rig.env.port, mode)).await;
        assert!(anonymous.is_err(), "{mode:?} の匿名は断る");
    }
    let accepted = &rig.events().await[0];
    assert_eq!(accepted["kind"], "user_accepted");
    assert_eq!(accepted["apiKeyName"], "line-a");
    let last_used: Option<String> =
        sqlx::query_scalar("SELECT last_used_at FROM api_keys WHERE id = ?")
            .bind(key.id)
            .fetch_one(&rig.env.hub.pool)
            .await
            .unwrap();
    assert!(last_used.is_some());

    // 名前の欄にキーを入れた相手と、でたらめなキー。
    let wrong = "bh_zzzzzzzz_not-a-key-of-this-hub";
    rig.refuses(&key.text, &key.text).await;
    rig.refuses("line-b", &key.text).await;
    rig.refuses("operator-typed-name", wrong).await;
    rig.refuses("operator-typed-name", wrong).await;
    let event = &rig.events().await[0];
    assert_eq!(event["kind"], "user_rejected");
    assert_eq!(event["reason"], "wrong_password");
    assert_eq!(event["apiKeyName"], json!(null));

    for (name, change, reason) in [
        ("revoked-key", REVOKE, "revoked"),
        ("tripped-key", TRIP, "tripped"),
        ("expired-key", EXPIRE, "expired"),
        ("legacy-key", LEGACY, "legacy_key"),
    ] {
        let dead = rig.key(name).await;
        rig.set(&dead, change).await;
        rig.refuses(&dead.name, &dead.text).await;
        assert_eq!(rig.events().await[0]["reason"], "not_permitted");
        let (id, detail) = rig.denied().await.remove(reason).expect(reason);
        assert_eq!(id, Some(dead.id.to_string()));
        assert_eq!(detail["name"], name);
    }
    let denied = rig.denied().await;
    assert_eq!(denied["name_mismatch"].0, Some(key.id.to_string()));
    assert_eq!(denied["name_mismatch"].1["name"], "line-a");
    assert_eq!(denied["name_mismatch"].1["count"], 2);
    assert_eq!(
        denied["unknown_key"],
        (
            None,
            json!({"reason": "unknown_key", "count": 2, "windowSeconds": 60})
        )
    );
    let audit: Vec<String> = sqlx::query_scalar("SELECT ifnull(detail, '') FROM audit_log")
        .fetch_all(&rig.env.hub.pool)
        .await
        .unwrap();
    let shown = format!("{audit:?}{:?}", rig.events().await);
    for secret in [key.text.as_str(), wrong, "operator-typed-name", "line-b"] {
        assert!(!shown.contains(secret), "{secret}");
    }
    rig.env.publisher.shutdown().await;
}

/// 求めないときは匿名が通る。送られてきた名前とキーが違えば断り、合っていれば通す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credentials_are_checked_even_when_they_are_not_required() {
    let rig = Rig::with("opcua-keys-optional", |_| {}).await;
    let key = rig.key("line-a").await;
    let anonymous = rig.peer.connect(rig.env.port).await.expect("anonymous");
    rig.refuses(&key.name, "bh_zzzzzzzz_wrong").await;
    let client = rig.login(&key).await.expect("accepted");
    // 使われたキーの失効は、匿名の接続も含めて全部を切る。匿名はつなぎ直せる。
    assert_eq!(rig.revoke(&key).await["opcuaRestart"]["result"], "running");
    assert!(is_cut(&client).await);
    assert!(is_cut(&anonymous).await);
    drop(rig.peer.connect(rig.env.port).await.expect("anonymous"));
    rig.env.publisher.shutdown().await;
}

/// 平文との併用は保存で断る。求めるように変えると、匿名の接続は切れる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requiring_a_key_refuses_plain_and_cuts_anonymous_peers() {
    let rig = Rig::with("opcua-keys-settings", |_| {}).await;
    let anonymous = rig.peer.connect(rig.env.port).await.expect("anonymous");
    let (_, current) = admin_get(&rig.env.router, "/api/opcua-settings", &rig.env.token).await;
    let revision = format!("\"{}\"", current["revision"].as_str().unwrap());
    let mut body = current.clone();
    body["requireApiKey"] = json!(true);
    body["plainEndpoint"] = json!(true);
    let put = |body: serde_json::Value| {
        let (router, token, revision) = (&rig.env.router, &rig.env.token, &revision);
        async move { super::common::put_opcua_settings(router, token, Some(revision), &body).await }
    };
    let (status, _, refused) = put(body.clone()).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert!(refused.to_string().contains("requireApiKey"), "{refused}");
    body["plainEndpoint"] = json!(false);
    let (status, _, saved) = put(body).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["requireApiKey"], true);
    assert!(is_cut(&anonymous).await);
    rig.env.wait(OpcUaState::Running).await;
    assert!(rig.peer.connect(rig.env.port).await.is_err());
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE resource = 'opcua_settings' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&rig.env.hub.pool)
    .await
    .unwrap();
    assert!(detail.contains("\"requireApiKey\":true"), "{detail}");
    rig.env.publisher.shutdown().await;
}

/// 使っているキーの失効・削除で切れて戻れない。使っていないキーでは起動し直さない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_a_used_key_cuts_the_connections() {
    let rig = Rig::new("opcua-keys-revoke").await;
    let hub = &rig.env.hub;
    let (used, kept, unused) = (
        rig.key("used").await,
        rig.key("kept").await,
        rig.key("unused").await,
    );
    let client = rig.login(&used).await.expect("accepted");
    let other = rig.login(&kept).await.expect("accepted");
    let generation = rig.generation();
    assert_eq!(rig.revoke(&unused).await["opcuaRestart"], json!(null));
    assert_eq!(rig.generation(), generation);
    assert_eq!(client.read_server_state().await.expect("still up"), 0);

    let body = rig.revoke(&used).await;
    assert_eq!(body["name"], "used");
    assert_eq!(
        body["opcuaRestart"],
        json!({"result": "running", "error": null})
    );
    assert!(is_cut(&client).await);
    assert!(is_cut(&other).await);
    rig.refuses(&used.name, &used.text).await;
    let other = rig.login(&kept).await.expect("reconnects");
    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_log WHERE action = 'revoke' AND entity_id = ?",
    )
    .bind(used.id.to_string())
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    assert!(detail.contains("\"running\""), "{detail}");

    // もう切ってあるので、2 度目の失効と削除では起動し直さない。
    let generation = rig.generation();
    assert_eq!(rig.revoke(&used).await["opcuaRestart"], json!(null));
    let delete = |id: i64| async move {
        let path = format!("/api/api-keys/{id}");
        admin_delete(&hub.router, &path, &hub.admin_token).await.0
    };
    assert_eq!(delete(used.id).await, StatusCode::NO_CONTENT);
    assert_eq!(rig.generation(), generation);

    // DB を直接書き換えて失効させたキーを、点検より先に削除した。
    rig.set(&kept, REVOKE).await;
    assert_eq!(delete(kept.id).await, StatusCode::NO_CONTENT);
    assert!(is_cut(&other).await);
    rig.env.publisher.shutdown().await;
}

/// MCP の失効も同じに切り、結果を返す。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revoking_through_mcp_cuts_the_connections() {
    let rig = Rig::new("opcua-keys-mcp").await;
    let hub = &rig.env.hub;
    let key = rig.key("line-a").await;
    let (status, admin) = issue_api_key(&hub.router, &hub.admin_token, "mcp", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    let client = rig.login(&key).await.expect("accepted");
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "revoke_api_key", "arguments": {"id": key.id, "confirm": true}},
    });
    let response = hub
        .router
        .clone()
        .oneshot(
            HttpRequest::post("/mcp")
                .header(
                    "Authorization",
                    format!("Bearer {}", admin["key"].as_str().unwrap()),
                )
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .header("content-type", "application/json")
                .body(Body::from(call.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(
        body.contains("opcuaRestart") && body.contains("running"),
        "{body}"
    );
    assert!(is_cut(&client).await);
    rig.refuses(&key.name, &key.text).await;
    rig.env.publisher.shutdown().await;
}

/// 照合が DB を見た後・覚える前、または覚えた後・答える前に失効が来ても、接続は残らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_during_the_login_leaves_no_connection() {
    for point in [StopPoint::BeforeRemember, StopPoint::BeforeReply] {
        let rig = Rig::new("opcua-keys-race").await;
        let key = rig.key("line-a").await;
        let generation = rig.generation();
        let stopped = rig.env.publisher.keys().stop_at(point);
        let login = rig.login(&key);
        let revoke = async {
            let release = stopped.reached().await;
            let revoke = rig.revoke(&key);
            tokio::pin!(revoke);
            if point == StopPoint::BeforeRemember {
                // 失効は保存できても、照合が覚え終わるまで先へ進めない。
                let early =
                    tokio::time::timeout(std::time::Duration::from_millis(500), &mut revoke);
                assert!(early.await.is_err());
                assert_eq!(rig.generation(), generation);
                let _ = release.send(());
                revoke.await
            } else {
                // 答えを待っている接続ごと切る。
                let body = revoke.await;
                let _ = release.send(());
                body
            }
        };
        let (client, body) = tokio::join!(login, revoke);
        assert_eq!(
            body["opcuaRestart"]["result"], "running",
            "{point:?}: {body}"
        );
        assert!(rig.generation() > generation);
        if let Ok(client) = client {
            assert!(is_cut(&client).await, "{point:?}");
        }
        rig.refuses(&key.name, &key.text).await;
        rig.env.publisher.shutdown().await;
    }
}

/// 起動し直しに失敗しても失効は残り、サーバーは止まったまま。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_restart_keeps_the_revocation() {
    let rig = Rig::new("opcua-keys-restart-fails").await;
    let key = rig.key("line-a").await;
    let client = rig.login(&key).await.expect("accepted");
    let gate = start_gate::hold(rig.env.port);
    let take = async {
        rig.env.wait(OpcUaState::Starting).await;
        let taken = std::net::TcpListener::bind(("127.0.0.1", rig.env.port)).expect("port");
        drop(gate);
        taken
    };
    let (body, taken) = tokio::join!(rig.revoke(&key), take);
    assert_eq!(body["opcuaRestart"]["result"], "failed", "{body}");
    assert!(body["opcuaRestart"]["error"].is_string());
    assert_eq!(rig.env.publisher.status().state, OpcUaState::Failed);
    assert!(is_cut(&client).await);
    drop(taken);
    rig.env.publisher.shutdown().await;
}

/// 期限切れと DB の直接の変更は、点検で見つけて切る。DB が読めない間は、つながっている相手は
/// そのままで、新しい照合は断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_periodic_check_finds_expired_and_edited_keys() {
    let rig = Rig::new("opcua-keys-check").await;
    let publisher = &rig.env.publisher;
    for change in [
        EXPIRE,
        REVOKE,
        TRIP,
        LEGACY,
        "DELETE FROM api_keys WHERE id = ?",
    ] {
        let key = rig.key("line-a").await;
        let client = rig.login(&key).await.expect("accepted");
        assert!(publisher.check_keys().await.is_none(), "{change}");
        rig.set(&key, change).await;
        let restart = json!(publisher.check_keys().await);
        assert_eq!(restart["result"], "running", "{change}");
        assert!(is_cut(&client).await, "{change}");
        assert!(publisher.check_keys().await.is_none(), "切るのは 1 回だけ");
        rig.set(&key, "DELETE FROM api_keys WHERE id = ?").await;
    }

    let key = rig.key("line-a").await;
    let client = rig.login(&key).await.expect("accepted");
    let generation = rig.generation();
    rig.env.sql("ALTER TABLE api_keys RENAME TO hidden").await;
    assert!(publisher.check_keys().await.is_none());
    rig.refuses(&key.name, &key.text).await;
    assert_eq!(rig.events().await[0]["reason"], "internal");
    assert_eq!(rig.denied().await["unavailable"].0, None);
    assert_eq!(client.read_server_state().await.expect("still up"), 0);
    assert_eq!(rig.generation(), generation);
    rig.env.sql("ALTER TABLE hidden RENAME TO api_keys").await;

    // 止まっているときは何もしない。
    rig.env.stop().await;
    rig.set(&key, REVOKE).await;
    assert!(publisher.check_keys().await.is_none());
    assert_eq!(publisher.status().state, OpcUaState::Stopped);
    publisher.shutdown().await;
}

/// 監査の書込みだけが詰まっていても、周期の点検は期限切れのキーを見つけて切る。終了では点検も
/// 書き出しも終わり、たまっていた記録を書く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_audit_write_does_not_delay_the_periodic_check() {
    let rig = Rig::new("opcua-keys-stalled-audit").await;
    let publisher = &rig.env.publisher;
    let period = Duration::from_millis(50);
    let mut watch = publisher.spawn_key_watch_every(period);
    let mut writer = publisher.keys().spawn_denial_writer(period);
    let key = rig.key("line-a").await;
    let client = rig.login(&key).await.expect("accepted");
    let generation = rig.generation();

    let stalled = publisher.keys().stall_denial_writes().await;
    rig.refuses("nobody", "bh_zzzzzzzz_wrong").await;
    // 書き出しのタスクが詰まった番に入るまで、周期を何度か過ぎさせる。
    tokio::time::sleep(period * 6).await;
    assert_eq!(rig.generation(), generation, "使えるキーでは切らない");
    rig.set(&key, EXPIRE).await;
    let cut = tokio::time::timeout(Duration::from_secs(30), async {
        while rig.generation() == generation {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    assert!(cut.await.is_ok(), "点検が期限切れを見つけない");
    assert!(is_cut(&client).await);
    rig.env.wait(OpcUaState::Running).await;
    assert_eq!(publisher.denials_left(), (0, 1), "まだ書けていない");

    drop(stalled);
    publisher.shutdown().await;
    assert!(watch.stop_and_join(Duration::from_secs(30)).await);
    assert!(writer.stop_and_join(Duration::from_secs(30)).await);
    assert_eq!(publisher.denials_left(), (0, 0));
    assert_eq!(rig.denied().await["unknown_key"].1["count"], 1);
}

/// 保存された `opcua.require_api_key` が壊れていたら匿名を断り、平文も開く組み合わせなら起動しない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_choice_does_not_let_anonymous_peers_in() {
    let rig = Rig::with("opcua-keys-unreadable", |_| {}).await;
    let publisher = &rig.env.publisher;
    let key = rig.key("line-a").await;
    drop(rig.peer.connect(rig.env.port).await.expect("anonymous"));
    let reload = || async {
        let config = read_opcua_config(&rig.env.hub.pool).await.unwrap();
        publisher.apply(&config).await;
    };

    rig.env
        .sql("UPDATE settings SET value = 'tru' WHERE key = 'opcua.require_api_key'")
        .await;
    reload().await;
    rig.env.wait(OpcUaState::Running).await;
    assert!(rig.peer.connect(rig.env.port).await.is_err());
    drop(rig.login(&key).await.expect("accepted"));

    rig.env
        .sql("UPDATE settings SET value = 'true' WHERE key = 'opcua.plain_endpoint'")
        .await;
    reload().await;
    rig.env.wait(OpcUaState::Failed).await;
    let reason = publisher.status().error.expect("reason");
    assert!(
        reason.contains("requireApiKey") && reason.contains("平文"),
        "{reason}"
    );
    publisher.shutdown().await;
}

const LOG_CHILD: &str = "BANTO_TEST_OPCUA_KEYS_LOG";
const LOGGED_NAME: &str = "dummy-name-7c1f-from-the-peer";
const LOGGED_KEY: &str = "bh_dummy7c1_dummy-key-from-the-peer";

/// 断った相手が送った名前とキーは、Hub のログに出ない。ログの向け先はプロセスに 1 つなので、
/// 断るのは子プロセス（下の試験）で行う。本物の Hub は tracing の受け手を入れないので、土台の
/// 行はどこにも出ない。受け手を足しても出ないように、子プロセスでは [`PrintTracing`] で出させて見る。
#[test]
fn refused_names_and_keys_do_not_reach_the_hub_log() {
    let dir = crate::test_support::TempDir::new("opcua-keys-log");
    let log = dir.path().join("hub.log");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "rest::tests::opcua_keys::refusals_in_a_child_process",
            "--ignored",
            "--nocapture",
        ])
        .env(LOG_CHILD, &log)
        .output()
        .unwrap();
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{printed}");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("断った記録を監査に書けません"),
        "ログを捕まえていない: {logged}"
    );
    assert!(
        printed.contains("OPC UA の利用者の照合で断りました"),
        "土台の行を捕まえていない: {printed}"
    );
    for secret in [LOGGED_NAME, LOGGED_KEY] {
        assert!(!logged.contains(secret), "{logged}");
        assert!(!printed.contains(secret), "{printed}");
    }
}

/// info 以上の tracing の行と span の欄を、target を問わず標準出力へ出す。
struct PrintTracing(AtomicU64);

struct PrintFields;

impl field::Visit for PrintFields {
    fn record_debug(&mut self, field: &field::Field, value: &dyn std::fmt::Debug) {
        print!("{}={value:?};", field.name());
    }
}

impl Subscriber for PrintTracing {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::INFO
    }
    fn new_span(&self, attributes: &span::Attributes<'_>) -> span::Id {
        attributes.record(&mut PrintFields);
        println!();
        span::Id::from_u64(self.0.fetch_add(1, Ordering::Relaxed) + 1)
    }
    fn record(&self, _: &span::Id, values: &span::Record<'_>) {
        values.record(&mut PrintFields);
        println!();
    }
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        event.record(&mut PrintFields);
        println!();
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "refused_names_and_keys_do_not_reach_the_hub_log が子プロセスで走らせる"]
async fn refusals_in_a_child_process() {
    let Some(log) = std::env::var_os(LOG_CHILD) else {
        return;
    };
    tracing::subscriber::set_global_default(PrintTracing(AtomicU64::new(0))).unwrap();
    crate::hub_log::enable_service_log_file(std::path::Path::new(&log)).unwrap();
    let rig = Rig::new("opcua-keys-log-child").await;
    rig.env
        .sql("CREATE TRIGGER refuse BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'x'); END")
        .await;
    rig.refuses(LOGGED_NAME, LOGGED_KEY).await;
    rig.refuses(LOGGED_KEY, LOGGED_KEY).await;
    rig.env.publisher.keys().flush_denials().await;
    rig.env.sql("DROP TRIGGER refuse").await;
    assert_eq!(rig.denied().await["unknown_key"].1["count"], 2);
    let audit: Vec<String> = sqlx::query_scalar(
        "SELECT ifnull(actor_username, '') || ifnull(entity_id, '') || ifnull(detail, '') \
         FROM audit_log",
    )
    .fetch_all(&rig.env.hub.pool)
    .await
    .unwrap();
    let events = rig.events().await;
    assert_eq!(events[0]["kind"], "user_rejected");
    let shown = format!("{audit:?}{events:?}");
    for secret in [LOGGED_NAME, LOGGED_KEY] {
        assert!(!shown.contains(secret), "監査か接続の記録に出ている");
    }
    rig.env.publisher.shutdown().await;
}
