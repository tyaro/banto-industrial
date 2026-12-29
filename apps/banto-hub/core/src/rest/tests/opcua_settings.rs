//! `GET`/`PUT /api/opcua-settings` の版の照合（#1017）。listener は起動しない（無効の
//! 設定だけを保存する）。

use super::super::*;
use super::common::{admin_get, audit_rows_for, put_opcua_settings, test_env, TestEnv};
use crate::opcua::OpcUaPublisher;
use crate::settings::{read_opcua_config, OpcUaSettings};
use crate::test_support::TempDir;
use axum::body::Body;
use axum::http::Request as HttpRequest;
use tokio::sync::broadcast as tokio_broadcast;
use tower::ServiceExt;

const PATH: &str = "/api/opcua-settings";

struct Env {
    hub: TestEnv,
    router: Router,
    publisher: Arc<OpcUaPublisher>,
    events: tokio_broadcast::Receiver<ServerEvent>,
    token: String,
    _root: TempDir,
}

impl Env {
    async fn new(tag: &str) -> Self {
        let hub = test_env().await;
        let root = TempDir::new(tag);
        let publisher = OpcUaPublisher::new(hub.manager.clone(), root.path().join("pki"), None);
        let users = UsersService::new(Db::Sqlite(hub.pool.clone()));
        let audit = AuditLogService::new(Db::Sqlite(hub.pool.clone()));
        let auth = user_auth_state(users, audit.clone());
        let token = auth.login("testadmin", "password123").await.unwrap();
        let (tx, events) = tokio_broadcast::channel(16);
        let router = opcua_settings_router(hub.manager.clone(), publisher.clone(), audit, auth, tx);
        Self {
            hub,
            router,
            publisher,
            events,
            token,
            _root: root,
        }
    }

    async fn get(&self) -> serde_json::Value {
        let (status, body) = admin_get(&self.router, PATH, &self.token).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn put(
        &self,
        if_match: Option<&str>,
        body: &serde_json::Value,
    ) -> (StatusCode, axum::http::HeaderMap, serde_json::Value) {
        put_opcua_settings(&self.router, &self.token, if_match, body).await
    }

    async fn audited(&self) -> usize {
        audit_rows_for(&self.hub.pool, "opcua_settings").await
    }
}

fn etag(body: &serde_json::Value) -> String {
    format!("\"{}\"", body["revision"].as_str().expect("revision"))
}

fn with_port(body: &serde_json::Value, port: u16) -> serde_json::Value {
    let mut changed = body.clone();
    changed["port"] = json!(port);
    changed
}

/// GET は版を本文と ETag で返し、本文をそのまま送り返せる。保存の応答は新しい版。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_revision_read_by_get_saves_and_returns_the_next_one() {
    let env = Env::new("opcua-settings-revision").await;
    let response = env
        .router
        .clone()
        .oneshot(
            HttpRequest::get(PATH)
                .header("Authorization", format!("Bearer {}", env.token))
                .header("X-Banto-Client", "banto")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let headers = response.headers().clone();
    let initial = env.get().await;
    assert_eq!(headers["etag"], etag(&initial));
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(initial["revision"], OpcUaSettings::default().revision());

    let (status, headers, same) = env.put(Some(&etag(&initial)), &initial).await;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same, initial, "same content, same revision");
    assert_eq!(headers["etag"], etag(&initial));
    assert_eq!(headers["cache-control"], "no-store");

    // 本文の `revision` は版として使わない。
    let mut changed = with_port(&initial, 14841);
    changed["revision"] = json!("stale");
    let (status, headers, saved) = env.put(Some(&etag(&initial)), &changed).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_ne!(saved["revision"], initial["revision"]);
    assert_eq!(headers["etag"], etag(&saved));
    assert_eq!(env.get().await, saved);
}

/// 版が無い・違う・形が違う PUT は、DB・listener・監査・SSE のどれも変えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_without_the_current_revision_changes_nothing() {
    let mut env = Env::new("opcua-settings-refused").await;
    let initial = env.get().await;
    let changed = with_port(&initial, 14842);
    let current = etag(&initial);
    let other = format!("\"{}\"", "0".repeat(64));
    let weak = format!("W/{current}");
    let list = format!("{current}, {other}");
    let bare = initial["revision"].as_str().unwrap().to_owned();
    let generation = env.publisher.status().generation;

    let (status, _, body) = env.put(None, &changed).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
    assert_eq!(body["error"], "if_match_required");
    assert!(body["message"].is_string());

    let (status, _, body) = env.put(Some(&other), &changed).await;
    assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{body}");
    assert_eq!(body["error"], "opcua_settings_changed");

    for invalid in ["*", "\"1\"", &weak, &list, &bare] {
        let (status, _, body) = env.put(Some(invalid), &changed).await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{invalid}");
        assert_eq!(body["error"], "invalid_etag", "{invalid}");
    }
    // ヘッダーが 2 つ。
    let response = env
        .router
        .clone()
        .oneshot(
            HttpRequest::put(PATH)
                .header("Authorization", format!("Bearer {}", env.token))
                .header("X-Banto-Client", "banto")
                .header("content-type", "application/json")
                .header("If-Match", &current)
                .header("If-Match", &current)
                .body(Body::from(changed.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);

    assert_eq!(env.get().await, initial);
    assert_eq!(env.publisher.status().generation, generation);
    assert_eq!(env.audited().await, 0);
    assert!(env.events.try_recv().is_err());
}

/// 同じ版を読んだ 2 つの保存が並んでも、通るのは片方だけ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_one_of_two_puts_with_the_same_revision_succeeds() {
    let env = Env::new("opcua-settings-race").await;
    let initial = env.get().await;
    let current = etag(&initial);
    let (first, second) = (with_port(&initial, 14843), with_port(&initial, 14844));
    let (first, second) = tokio::join!(
        env.put(Some(&current), &first),
        env.put(Some(&current), &second)
    );
    let (won, lost) = if first.0 == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(won.0, StatusCode::OK, "{}", won.2);
    assert_eq!(lost.0, StatusCode::PRECONDITION_FAILED, "{}", lost.2);
    assert_eq!(lost.2["error"], "opcua_settings_changed");
    assert_eq!(env.get().await, won.2);
    assert_eq!(env.audited().await, 1);
}

/// 更新の前からの DB（エンドポイントの 3 キー無し）でも、GET の版で保存できる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_without_endpoint_keys_has_one_revision_for_get_and_put() {
    let env = Env::new("opcua-settings-old").await;
    let settings = SettingsService::new(Db::Sqlite(env.hub.pool.clone()));
    settings.set("opcua.enabled", "true").await.unwrap();
    let initial = env.get().await;
    assert_eq!(initial["plainEndpoint"], true, "{initial}");
    assert_eq!(initial["secureEndpoint"], false, "{initial}");

    // listener を起動しないように、無効にして保存する。
    let mut disabled = initial.clone();
    disabled["enabled"] = json!(false);
    let (status, _, saved) = env.put(Some(&etag(&initial)), &disabled).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let stored = read_opcua_config(&env.hub.pool).await.unwrap();
    assert_eq!(saved["revision"], stored.revision());
}

/// 未ログインと admin 以外は、版があっても使えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_admin_may_read_or_save_the_settings() {
    let env = Env::new("opcua-settings-roles").await;
    let initial = env.get().await;
    let users = UsersService::new(Db::Sqlite(env.hub.pool.clone()));
    users
        .create_user("editor1", "password123", "編集者", Role::Editor)
        .await
        .unwrap();
    let audit = AuditLogService::new(Db::Sqlite(env.hub.pool.clone()));
    let auth = user_auth_state(users, audit.clone());
    let editor = auth.login("editor1", "password123").await.unwrap();
    let (tx, _rx) = tokio_broadcast::channel(16);
    let router = opcua_settings_router(
        env.hub.manager.clone(),
        env.publisher.clone(),
        audit,
        auth,
        tx,
    );
    let changed = with_port(&initial, 14845);
    for (token, expected) in [
        ("nobody", StatusCode::UNAUTHORIZED),
        (editor.as_str(), StatusCode::FORBIDDEN),
    ] {
        assert_eq!(admin_get(&router, PATH, token).await.0, expected);
        let current = etag(&initial);
        let (status, _, _) = put_opcua_settings(&router, token, Some(&current), &changed).await;
        assert_eq!(status, expected);
    }
    assert_eq!(env.get().await, initial);
}
