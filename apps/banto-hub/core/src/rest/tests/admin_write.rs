//! #1280 PR1b(docs/hub/hub-manual-write-design.md §4.1・§4.3・§9): 管理画面からの手動書き込みの
//! 口(`GET /api/tags/{id}/write-target`・`POST /api/tags/{id}/write`)の認可・関門・監査の列。
//! 書き込み先の照合の境界(送る先の機器まで)は `crate::write_path` の
//! `admin_ui_target_tests`(届いた先を記録する偽の Modbus のセッション)にある。
use super::super::*;
use super::common::{
    admin_get, admin_post, issue_api_key, test_env, test_env_unlocked, CLIENT_HEADER,
};
use axum::body::Body;
use axum::http::Request as HttpRequest;
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService, MEM_CONNECTION_NAME, VIRTUAL_PROTOCOL,
};
use serde_json::json;
use tower::ServiceExt;

/// internal タグを 2 本(書ける `a`・書けない `ro`)作って catalog に入れ、ID を返す。
async fn seed(pool: &sqlx::SqlitePool, manager: &CollectorManager) -> (i64, i64) {
    let mem = PlcConnectionService::new(pool.clone())
        .create(PlcConnectionInput {
            name: MEM_CONNECTION_NAME.to_string(),
            protocol: VIRTUAL_PROTOCOL.to_string(),
            host: String::new(),
            port: 0,
            unit_id: 1,
            enabled: true,
            simulation: false,
            word_order: "low_high".to_string(),
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .unwrap();
    let group = CollectionGroupService::new(pool.clone())
        .create(CollectionGroupInput {
            name: "g".into(),
            plc_connection_id: mem.id,
            period_ms: 1_000,
            enabled: true,
            default_writable: true,
            query_sql: None,
        })
        .await
        .unwrap();
    let tag = |name: &str, writable: bool| TagInput {
        comment: None,
        name: name.into(),
        collection_group_id: group.id,
        address: String::new(),
        data_type: "u16".into(),
        string_length: None,
        string_encoding: "utf8".into(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: 0,
        enabled: true,
        writable,
        write_kind: None,
        tag_kind: "internal".into(),
        expression: None,
        retain: false,
        expected_revision: None,
    };
    let tags = TagService::new(pool.clone());
    let a = tags.create(tag("a", true)).await.unwrap();
    let ro = tags.create(tag("ro", false)).await.unwrap();
    manager
        .commit_catalog(&banto_collect::RegistrySnapshot::load(pool).await.unwrap())
        .await
        .unwrap();
    (a.id, ro.id)
}

async fn enable_writes(router: &Router, token: &str) {
    let (status, body) = admin_post(router, "/api/write-control/enable", token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// 監査の行の(口, 結果, 操作者, 認証の方式, API キー, detail)。
async fn last_row(
    pool: &sqlx::SqlitePool,
) -> (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
) {
    sqlx::query_as(
        "SELECT channel, result, actor_username, actor_kind, api_key_id, detail \
         FROM hub_write_audit ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn rows(pool: &sqlx::SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM hub_write_audit")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn api_keys_and_viewers_are_refused_on_both_routes() {
    let env = test_env().await;
    let (a, _) = seed(&env.pool, &env.manager).await;
    let (status, issued) = issue_api_key(
        &env.router,
        &env.admin_token,
        "writer",
        &[&format!("write:{MEM_CONNECTION_NAME}.g.a")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{issued}");
    let key = issued["key"].as_str().unwrap().to_string();

    let target_path = format!("/api/tags/{a}/write-target");
    let write_path = format!("/api/tags/{a}/write");
    let body = json!({ "v": 1, "expectedTarget": "x" });

    let (status, body_get) = admin_get(&env.router, &target_path, &key).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body_get}");
    assert_eq!(body_get["error"], "api_key_cannot_use_admin_write");
    let (status, body_post) = admin_post(&env.router, &write_path, &key, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body_post}");
    assert_eq!(body_post["error"], "api_key_cannot_use_admin_write");

    let (status, _) = admin_get(&env.router, &target_path, &env.viewer_token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = admin_post(&env.router, &write_path, &env.viewer_token, body).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    assert_eq!(rows(&env.pool).await, 0, "nothing was audited as a write");
}

#[tokio::test]
async fn a_login_session_reads_the_target_then_writes_and_is_audited_as_the_account() {
    let env = test_env().await;
    let (a, ro) = seed(&env.pool, &env.manager).await;
    let target_path = format!("/api/tags/{a}/write-target");
    let write_path = format!("/api/tags/{a}/write");

    // 書き込みの受付が切れている: 書けない理由が出る。
    let (status, view) = admin_get(&env.router, &target_path, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["writable"], false);
    assert_eq!(view["reason"], "writes_disabled");
    assert_eq!(view["tag"], format!("{MEM_CONNECTION_NAME}.g.a"));
    assert_eq!(view["destination"], serde_json::Value::Null);

    enable_writes(&env.router, &env.admin_token).await;
    let (status, view) = admin_get(&env.router, &target_path, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["writable"], true, "{view}");
    assert!(view.get("reason").is_none(), "{view}");
    let target = view["target"].as_str().unwrap().to_string();

    // 書ける。
    let (status, ok) = admin_post(
        &env.router,
        &write_path,
        &env.admin_token,
        json!({ "v": 7, "expectedTarget": target, "correlationId": "ui-1" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    assert_eq!(ok["tagId"], a);
    assert_eq!(ok["result"], "ok");
    assert_eq!(ok["correlationId"], "ui-1");
    assert!(ok["auditId"].as_i64().unwrap() > 0, "{ok}");
    assert!(
        ok.get("target").is_none(),
        "internal タグは送り先の種類を持たない: {ok}"
    );
    assert_eq!(
        last_row(&env.pool).await,
        (
            "admin_ui".into(),
            "ok".into(),
            Some("testadmin".into()),
            Some("account".into()),
            None,
            None
        )
    );

    // 確認した書き込み先と違う: 409、`rejected` の行。
    let (status, stale) = admin_post(
        &env.router,
        &write_path,
        &env.admin_token,
        json!({ "v": 7, "expectedTarget": "stale" }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"], "write_target_changed");
    assert_eq!(stale["tagId"], a);
    assert!(stale.get("auditId").is_none(), "{stale}");
    let row = last_row(&env.pool).await;
    assert_eq!(
        (row.1.as_str(), row.5.as_deref()),
        ("rejected", Some("write_target_changed"))
    );

    // 成功も拒否も認可時の UID を持つ。書き込み一覧・統合ログから同じ人の操作を追える。
    let uid: String =
        sqlx::query_scalar("SELECT account_uid FROM users WHERE username = 'testadmin'")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let (status, list) = admin_post(
        &env.router,
        "/api/write-audit/list",
        &env.admin_token,
        json!({ "filters": [{"field":"actorUid", "op":"eq", "value":uid}] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["totalCount"], 2, "{list}");
    let writes = list["rows"].as_array().unwrap();
    assert_eq!(writes.len(), 2);
    assert!(writes.iter().all(|row| row["actorUid"] == uid));
    let (status, feed) = admin_get(&env.router, "/api/log-feed", &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{feed}");
    let entries = feed["entries"].as_array().unwrap();
    for row in writes {
        assert!(
            entries.iter().any(|entry| entry["source"] == "write"
                && entry["id"] == row["id"]
                && entry["actor_uid"] == uid),
            "{feed}"
        );
    }
    // 受付を有効にした操作の監査にも同じ UID が入っている。
    assert!(
        entries.iter().any(|entry| entry["source"] == "operation"
            && entry["resource"] == "write_control"
            && entry["action"] == "enable"
            && entry["actor_username"] == "testadmin"
            && entry["actor_uid"] == uid),
        "{feed}"
    );

    // 関門(書き込み不可)は外部の口と同じコードと状態。GET は理由を出す。
    let (status, view) = admin_get(
        &env.router,
        &format!("/api/tags/{ro}/write-target"),
        &env.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["reason"], "not_writable");
    let (status, refused) = admin_post(
        &env.router,
        &format!("/api/tags/{ro}/write"),
        &env.admin_token,
        json!({ "v": 1, "expectedTarget": view["target"] }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"], "not_writable");

    // 型の合わない値は 422。
    let (status, refused) = admin_post(
        &env.router,
        &write_path,
        &env.admin_token,
        json!({ "v": true, "expectedTarget": target }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["error"], "unsupported_value_type");

    // `on_behalf_of` は受けない(操作者はセッションそのもの)。
    let (status, _) = admin_post(
        &env.router,
        &write_path,
        &env.admin_token,
        json!({ "v": 1, "expectedTarget": target, "on_behalf_of": "誰か" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // 無い ID は 404。
    let (status, _) = admin_get(
        &env.router,
        "/api/tags/999999/write-target",
        &env.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = admin_post(
        &env.router,
        "/api/tags/999999/write",
        &env.admin_token,
        json!({ "v": 1, "expectedTarget": target }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_rate_limit_is_shared_but_never_trips_an_api_key() {
    let env = test_env().await;
    let (a, _) = seed(&env.pool, &env.manager).await;
    enable_writes(&env.router, &env.admin_token).await;
    let (_, issued) = issue_api_key(
        &env.router,
        &env.admin_token,
        "writer",
        &[&format!("write:{MEM_CONNECTION_NAME}.g.a")],
    )
    .await;
    let (_, view) = admin_get(
        &env.router,
        &format!("/api/tags/{a}/write-target"),
        &env.admin_token,
    )
    .await;
    let body = json!({ "v": 1, "expectedTarget": view["target"] });
    let per_tag = crate::write_rate::WriteRateLimitConfig::default().per_tag_max;
    for _ in 0..per_tag {
        let (status, ok) = admin_post(
            &env.router,
            &format!("/api/tags/{a}/write"),
            &env.admin_token,
            body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{ok}");
    }
    let (status, limited) = admin_post(
        &env.router,
        &format!("/api/tags/{a}/write"),
        &env.admin_token,
        body,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{limited}");
    assert_eq!(limited["error"], "rate_limited");
    let row = last_row(&env.pool).await;
    assert_eq!(
        (row.0.as_str(), row.1.as_str()),
        ("admin_ui", "suppressed_rate_limited")
    );
    let tripped: Option<String> =
        sqlx::query_scalar("SELECT tripped_at FROM api_keys WHERE id = ?")
            .bind(issued["id"].as_i64().unwrap())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(tripped, None);
}

/// grant(同じ PC のローカル管理)の書き込みは、組み込みの `admin` に結びつき、認証の方式は
/// `grant:localAdmin`(§5.1)。
#[tokio::test]
async fn a_local_admin_grant_writes_as_the_builtin_admin() {
    let env = test_env_unlocked().await;
    let (a, _) = seed(&env.pool, &env.manager).await;
    let loopback =
        std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 40000);
    let mut request = HttpRequest::post("/api/auth/grant/localAdmin")
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(loopback));
    let response = env.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let grant: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let token = grant["token"].as_str().unwrap().to_string();

    enable_writes(&env.router, &token).await;
    let (status, view) =
        admin_get(&env.router, &format!("/api/tags/{a}/write-target"), &token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (status, ok) = admin_post(
        &env.router,
        &format!("/api/tags/{a}/write"),
        &token,
        json!({ "v": 3, "expectedTarget": view["target"] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");
    let row = last_row(&env.pool).await;
    assert_eq!(
        (row.0.as_str(), row.2.as_deref(), row.3.as_deref(), row.4),
        ("admin_ui", Some("admin"), Some("grant:localAdmin"), None)
    );
}
