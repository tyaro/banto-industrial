use super::common::{
    admin_get, admin_post, admin_put, issue_api_key, test_env, test_env_unlocked, v1_get, TestEnv,
    CLIENT_HEADER,
};
use super::db_resources_live::transition;
use crate::rest::{with_local_admin_boundary, DatasetTls};
use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Extension, Router,
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use tokio::time::{sleep, timeout, Duration};
use tower::ServiceExt;

pub(super) const CONTROL: &str = "/api/db-command-acceptance";
const CASES: &str = "/api/db-command-investigations";
pub(super) const LIST: &str = "/api/v1/db-commands";
pub(super) const SCHEMA: &str = "/api/v1/db-commands/save_batch/schema";
pub(super) const EXECUTE: &str = "/api/v1/db-commands/save_batch/execute";

pub(super) async fn call(
    app: &Router,
    token: Option<&str>,
    path: &str,
    body: impl Into<Body>,
) -> (StatusCode, Value) {
    let method = if path.ends_with("/execute") {
        "POST"
    } else {
        "GET"
    };
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "127.0.0.1");
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(req.body(body.into()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

pub(super) async fn publish(
    env: &TestEnv,
    connection_id: i64,
    schema: &str,
    local: bool,
    live: bool,
) -> Value {
    let (status,draft)=admin_post(&env.router,"/api/db-resources",&env.admin_token,json!({
        "name":"save_batch","kind":"command",
        "definition":{"connectionId":connection_id,"schema":schema,"table":"private_batches",
            "allowInsecureLoopback":local,"recordName":"line1","uniqueConstraint":"record_identity",
            "columns":[
                {"name":"record","column":"record_name","role":"recordName","dataType":"string","maxBytes":32,"nullable":false},
                {"name":"batch","column":"batch_id","role":"batchId","dataType":"string","maxBytes":64,"nullable":false},
                {"name":"trigger","column":"triggered_at","role":"triggeredAt","dataType":"timestamp","nullable":false},
                {"name":"weight","column":"gross_weight","role":"value","dataType":"decimal","precision":8,"scale":2,"nullable":true}
            ]}
    })).await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let validated = if live {
        transition(env, &draft, "validate").await
    } else {
        // 経路試験では外部接続を使わず、検証済みの下書きを準備する。
        sqlx::query("UPDATE hub_db_resource_versions SET validated=1 WHERE resource_id=?")
            .bind(draft["id"].as_i64().unwrap())
            .execute(&env.pool)
            .await
            .unwrap();
        draft
    };
    transition(env, &validated, "activate").await
}

pub(super) async fn issue(
    env: &TestEnv,
    active: &Value,
    name: &str,
    operations: &[&str],
) -> String {
    let (status,key)=admin_post(&env.router,"/api/db-keys",&env.admin_token,json!({
        "name":name,"expiresAt":"2099-01-01T00:00:00Z",
        "grants":[{"resourceId":active["id"],"contractVersion":active["contractVersion"],"operations":operations}]
    })).await;
    assert_eq!(status, StatusCode::CREATED);
    key["secret"].as_str().unwrap().to_owned()
}

pub(super) fn batch(version: &str, correlation: &str) -> Value {
    json!({"contractVersion":version,"correlationId":correlation,"recordName":"line1","batchId":"00042",
        "triggeredAt":"2026-12-19T01:00:00Z","values":{"weight":"11.25"}})
}

pub(super) fn enable() -> Value {
    json!({"enabled":true,"transactionsEnded":true,"replayPrevented":true})
}

#[tokio::test]
async fn command_admin_is_session_only_and_unresolved_cases_block_restart() {
    let env = test_env().await;
    let token = &env.admin_token;
    let (status, tag) = issue_api_key(&env.router, token, "tag-admin", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        v1_get(&env.router, token, CONTROL).await.0,
        StatusCode::FORBIDDEN
    );
    for (denied, expected) in [
        (env.viewer_token.as_str(), StatusCode::FORBIDDEN),
        (tag["key"].as_str().unwrap(), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(admin_get(&env.router, CONTROL, denied).await.0, expected);
        assert_eq!(
            admin_put(&env.router, CONTROL, denied, enable()).await.0,
            expected
        );
        assert_eq!(
            admin_post(&env.router, CASES, denied, json!({})).await.0,
            expected
        );
        assert_eq!(
            admin_post(&env.router, &format!("{CASES}/1/close"), denied, json!({}))
                .await
                .0,
            expected
        );
    }
    let (status, state) = admin_get(&env.router, CONTROL, token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["enabled"], false);
    assert_eq!(state["inFlight"], 0);
    let input = json!({"sourceId":"scada-1","correlationId":"run-1"});
    let (status, opened) = admin_post(&env.router, CASES, token, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let id = opened["investigations"][0]["id"].as_i64().unwrap();
    assert_eq!(opened["unresolved"], 1);
    let (_, again) = admin_post(&env.router, CASES, token, input).await;
    assert_eq!(again["unresolved"], 1);
    assert_eq!(
        admin_put(&env.router, CONTROL, token, enable()).await.0,
        StatusCode::CONFLICT
    );
    let (status,closed)=admin_post(&env.router,&format!("{CASES}/{id}/close"),token,json!({
        "transactionsEnded":true,"resolution":"unprovable","comparison":"unavailable","evidence":"none"
    })).await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["unresolved"], 0);
    assert_eq!(closed["enabled"], false);
    let (status, state) = admin_put(&env.router, CONTROL, token, enable()).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["enabled"], true);
    let (_, stopped) = admin_put(&env.router, CONTROL, token, json!({"enabled":false})).await;
    assert_eq!(stopped["enabled"], false);
}

/// #1710: 停止と応答喪失の報告は、順番を待つ間に接続が切れても効き、終了の途中でも断らない。
#[tokio::test]
async fn a_disconnected_stop_or_report_still_takes_effect() {
    let env = test_env().await;
    let token = &env.admin_token;
    let mut keep = enable();
    keep["autoResume"] = json!(true);
    for (path, method, body, unresolved) in [
        (CONTROL, "PUT", json!({"enabled":false}), 0),
        (
            CASES,
            "POST",
            json!({"sourceId":"scada-1","correlationId":"run-1"}),
            1,
        ),
    ] {
        let (status, state) = admin_put(&env.router, CONTROL, token, keep.clone()).await;
        assert_eq!(status, StatusCode::OK, "{state}");
        let detached = env.manager.detached();
        assert!(detached.wait(Duration::from_secs(30)).await);
        let entrance = env.manager.command_state.lock().await;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("Authorization", format!("Bearer {token}"))
            .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
            .body(Body::from(body.to_string()))
            .unwrap();
        let handler = tokio::spawn(env.router.clone().oneshot(request));
        // 切り離したタスクができた（ロックは試験が持つので、必ずそこで待つ）。
        timeout(Duration::from_secs(30), async {
            while detached.pending() == 0 {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("要求が届かない");
        handler.abort();
        assert!(handler.await.unwrap_err().is_cancelled());
        drop(entrance);
        assert!(detached.wait(Duration::from_secs(30)).await);
        let (_, state) = admin_get(&env.router, CONTROL, token).await;
        assert_eq!(state["enabled"], false, "{path}");
        assert_eq!(state["autoResume"], false);
        assert_eq!(state["stopUnsaved"], false);
        assert_eq!(state["unresolved"], unresolved);
    }
    env.manager.detached().close();
    let stop = json!({"enabled":false});
    let (status, state) = admin_put(&env.router, CONTROL, token, stop).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(
        admin_put(&env.router, CONTROL, token, keep).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn command_lan_requires_tls_and_separate_db_grants() {
    let env = test_env_unlocked().await;
    let (status, conn) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({
            "name":"writer","protocol":"postgres","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":5432,"database":"erp","username":"writer"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let active = publish(
        &env,
        conn["id"].as_i64().unwrap(),
        "private_schema",
        false,
        false,
    )
    .await;
    let version = active["contractVersion"].as_str().unwrap();
    let reader = issue(&env, &active, "schema", &["schema"]).await;
    let writer = issue(&env, &active, "writer", &["execute"]).await;
    let (_, tag) = issue_api_key(&env.router, &env.admin_token, "owner", &["admin"]).await;
    let app = with_local_admin_boundary(env.router.clone(), env.local.clone());
    let peer = SocketAddr::from(([192, 168, 1, 2], 3000));
    let plain = app.clone().layer(Extension(ConnectInfo(peer)));
    let untracked = plain.clone().layer(Extension(DatasetTls));
    let tls = untracked.clone().layer(Extension(
        crate::runtime::connections::Connections::test_peer(peer),
    ));
    let key = Some(writer.as_str());
    let (status, body) = call(&untracked, key, EXECUTE, "{}").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body,
        json!({"code":"client_disconnected","outcome":"failed","started":false})
    );
    let schema = Some(reader.as_str());
    for path in [LIST, SCHEMA, EXECUTE] {
        let (status, body) = call(&plain, key, path, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["code"], "https_required");
        for denied in [
            None,
            Some(env.admin_token.as_str()),
            Some(tag["key"].as_str().unwrap()),
        ] {
            let (status, body) = call(&tls, denied, path, "").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            if path == EXECUTE {
                assert_eq!(
                    body,
                    json!({"outcome":"failed","code":"unauthorized","started":false})
                );
            }
        }
    }
    assert_eq!(
        admin_get(&tls, CONTROL, &env.admin_token).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        admin_put(&env.router, CONTROL, &writer, enable()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(call(&tls, key, LIST, "").await.1, json!([]));
    assert_eq!(call(&tls, key, SCHEMA, "").await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        call(&tls, schema, LIST, "").await.1,
        json!([{"name":"save_batch","contractVersion":version}])
    );
    let (status, contract) = call(&tls, schema, SCHEMA, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(contract["recordName"], "line1");
    assert_eq!(contract["batchId"]["type"], "string");
    assert_eq!(contract["values"][0]["name"], "weight");
    assert!(!contract.to_string().contains("private"));
    assert!(!contract.to_string().contains("gross_weight"));
    assert_eq!(
        call(&tls, schema, EXECUTE, "{}").await.0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = call(&tls, key, EXECUTE, vec![b' '; 1024 * 1024 + 1]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["started"], false);
    let invalid = batch(version, "bad").to_string().replace(
        r#""weight":"11.25""#,
        r#""weight":"11.25","weight":"12.00""#,
    );
    assert_eq!(
        call(&tls, key, EXECUTE, invalid).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, body) = call(&tls, key, EXECUTE, batch("obsolete", "stale").to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "contract_changed");
    let (status, body) = call(&tls, key, EXECUTE, batch(version, "stopped").to_string()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["outcome"], "failed");
    assert_eq!(body["code"], "registration_stopped");
    assert_eq!(body["correlationId"], "stopped");
}

/// 本物の待受へ 1 回だけ送り、状態・ヘッダ（小文字）・JSON の本文を生のまま返す。
async fn raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: &str,
) -> (u16, String, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (
        status,
        head.to_ascii_lowercase(),
        serde_json::from_str(body).unwrap(),
    )
}

/// #1692: 利用側の SDK（`banto_tagclient::DbClient`）を、本物の待受とルーターにつなぐ。
/// PostgreSQL には届かない場面（権限なし・版違い・入力不正・受付停止）で、契約の読み方をそろえる。
#[tokio::test]
async fn tagclient_reads_the_answers_of_the_real_routes() {
    use banto_server::{ServerConfig, WriteLedger};
    use banto_tagclient::{
        DbApiKey, DbBatchId, DbClient, DbCommandRequest, DbExecuteOutcome, DbValue, Endpoint,
        ErrorKind,
    };

    let env = test_env().await;
    let (status, conn) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({
            "name":"writer","protocol":"postgres","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":5432,"database":"erp","username":"writer"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = conn["id"].as_i64().unwrap();
    let active = publish(&env, id, "private_schema", false, false).await;
    let version = active["contractVersion"].as_str().unwrap();
    let writes = WriteLedger::new();
    let server = crate::runtime::serve_plain(
        ServerConfig {
            bind: "127.0.0.1".into(),
            port: 0,
        },
        with_local_admin_boundary(env.router.clone(), env.local.clone()),
        &writes,
    )
    .await
    .unwrap();
    let client = |secret: String| {
        let endpoint = Endpoint::new(format!("http://{}", server.local_addr())).unwrap();
        DbClient::new(endpoint, DbApiKey::new(secret).unwrap()).unwrap()
    };
    let issue_secret = issue(&env, &active, "writer", &["schema", "execute"]).await;
    let writer = client(issue_secret.clone());
    let reader = client(issue(&env, &active, "reader", &["schema"]).await);
    let stranger = client(format!("bdb_{}", "0".repeat(64)));

    let list = writer.list_commands().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].contract_version, version);
    let schema = writer.command_schema("save_batch").await.unwrap();
    assert_eq!(schema.contract_version, version);
    assert_eq!(schema.record_name, "line1");
    assert_eq!(schema.batch_id.data_type, "string");
    assert_eq!(schema.batch_id.name, None);
    assert_eq!(schema.values[0].name.as_deref(), Some("weight"));
    assert_eq!(schema.values[0].scale, Some(2));
    // 名前が無いことは 404 でなく 403 で返る（SDK の「対応していない」と紛れない）。
    let error = writer.command_schema("missing").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DbCommandForbidden);
    let error = stranger.list_commands().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unauthorized);

    let request = |version: &str, weight: &str| DbCommandRequest {
        contract_version: version.into(),
        correlation_id: "run-1".into(),
        record_name: "line1".into(),
        batch_id: DbBatchId::string("00042").unwrap(),
        triggered_at: "2026-12-19T01:00:00Z".into(),
        values: vec![("weight".into(), DbValue::Decimal(weight.into()))],
    };
    let good = request(version, "11.25");
    let failed = |code: &str| DbExecuteOutcome::Failed { code: code.into() };
    let rejected = |code: &str| DbExecuteOutcome::Rejected { code: code.into() };
    for (client, request, expected) in [
        (&stranger, &good, rejected("unauthorized")),
        (&reader, &good, rejected("forbidden")),
        (
            &writer,
            &request("obsolete", "11.25"),
            failed("contract_changed"),
        ),
        (
            &writer,
            &request(version, "11.255"),
            failed("invalid_request"),
        ),
        (&writer, &good, failed("registration_stopped")),
    ] {
        let outcome = client
            .execute("save_batch", request, || std::future::ready(true))
            .await;
        assert_eq!(outcome, expected);
    }

    // 設定の一括適用の再反映待ち。execute だけは「登録は始めていない」の形で断る。
    env.manager.set_bundle_pending(true);
    let addr = server.local_addr();
    let secret = issue_secret.as_str();
    let (status, headers, body) = raw(addr, "POST", EXECUTE, secret, "{}").await;
    assert_eq!(status, 503, "{body}");
    assert!(headers.contains("cache-control: no-store"), "{headers}");
    assert_eq!(
        body,
        json!({"code":"reflection_pending","outcome":"failed","started":false})
    );
    let outcome = writer
        .execute("save_batch", &good, || std::future::ready(true))
        .await;
    assert_eq!(outcome, rejected("reflection_pending"));
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM hub_db_audit WHERE category='dataset' AND action='execute'
          AND result='rejected' AND reason='reflection_pending'",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(audited, 2);
    // 形の悪いキーは、再反映待ちより先の検査で断る。
    let (status, _, body) = raw(addr, "POST", EXECUTE, "bdb_short", "{}").await;
    assert_eq!(status, 401);
    assert_eq!(
        body,
        json!({"code":"unauthorized","outcome":"failed","started":false})
    );
    for (method, path) in [
        ("GET", LIST),
        ("GET", SCHEMA),
        ("GET", EXECUTE),
        ("POST", "/api/v1/datasets/x/rows"),
    ] {
        let (status, _, body) = raw(addr, method, path, secret, "").await;
        assert_eq!(status, 409, "{method} {path}");
        assert_eq!(body["kind"], "reflectionPending", "{method} {path}: {body}");
    }
    env.manager.set_bundle_pending(false);
    let outcome = writer
        .execute("save_batch", &good, || std::future::ready(true))
        .await;
    assert_eq!(outcome, failed("registration_stopped"));
}
