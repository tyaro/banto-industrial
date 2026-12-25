//! #1670: `POST /api/v1/values/read-now` の権限・形・関門・応答。機器は偽で、何を 1 回で
//! 読んだかを記録する。1 回にまとまるかの判断はドライバの試験、フレームの数は host の試験にある。
use super::super::{ApiDoc, OpenApi};
use super::common::{
    admin_get, admin_post, issue_api_key, legacy_api_key, test_env_with_drivers, v1_get, TestEnv,
};
use crate::test_support::{drivers_with_together, TogetherDevice};
use axum::http::StatusCode;
use banto_driver_api::{DeviceError, ItemError, Value as PlcValue};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

const PATH: &str = "/api/v1/values/read-now";
const AUTO: &str = "line.g.auto";
const MAN: &str = "line.g.man";
const SCALED: &str = "line.g.scaled";
const TEXT: &str = "line.g.text";
/// 別のグループのタグ(接続は同じ)。
const HIDDEN: &str = "line.other.state";

struct Env {
    env: TestEnv,
    device: Arc<TogetherDevice>,
    key: String,
    line: i64,
    other_group: i64,
    _socket: TcpListener,
}

async fn created(env: &TestEnv, path: &str, body: Value) -> i64 {
    let (status, reply) = admin_post(&env.router, path, &env.admin_token, body).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["id"].as_i64().unwrap()
}

fn canonical(address: &str) -> String {
    banto_plc::Address::parse(address).unwrap().to_string()
}

/// 接続 `line` だけがつながっていて、`far` にはセッションが無い。
async fn env() -> Env {
    let device = Arc::new(TogetherDevice::default());
    *device.fits.lock().unwrap() = Some(true);
    let env = test_env_with_drivers(drivers_with_together(device.clone())).await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let mut groups = std::collections::HashMap::new();
    let mut line = 0;
    for (conn, protocol, names) in [
        ("line", "modbus-tcp", vec!["g", "other"]),
        ("far", "modbus-tcp", vec!["h"]),
        ("mem", "virtual", vec!["m"]),
        ("calc", "virtual", vec!["c"]),
    ] {
        let settings = match protocol {
            "virtual" => json!({}),
            _ => json!({ "host": "127.0.0.1", "port": port }),
        };
        let id = created(
            &env,
            "/api/plc-connections",
            json!({ "protocol": protocol, "name": conn, "enabled": true, "settings": settings }),
        )
        .await;
        if conn == "line" {
            line = id;
        }
        for name in names {
            let body = json!({ "name": name, "plcConnectionId": id, "periodMs": 1000 });
            groups.insert(name, created(&env, "/api/collection-groups", body).await);
        }
    }
    let tags = [
        json!({ "name": "auto", "g": "g", "address": "40010.0", "dataType": "bit" }),
        json!({ "name": "man", "g": "g", "address": "40010.1", "dataType": "bit" }),
        json!({ "name": "scaled", "g": "g", "address": "40011", "dataType": "u16",
                "rawLo": 0.0, "rawHi": 1000.0, "engLo": 0.0, "engHi": 100.0 }),
        json!({ "name": "text", "g": "g", "address": "40012", "dataType": "string",
                "stringLength": 4 }),
        json!({ "name": "state", "g": "other", "address": "40013", "dataType": "u16" }),
        json!({ "name": "x", "g": "h", "address": "40001", "dataType": "u16" }),
        json!({ "name": "memo", "g": "m", "address": "", "dataType": "f32",
                "tagKind": "internal" }),
        json!({ "name": "sum", "g": "c", "address": "", "dataType": "f32",
                "tagKind": "computed", "expression": "1 + 1" }),
    ];
    for mut tag in tags {
        let group = tag.as_object_mut().unwrap().remove("g").unwrap();
        tag["collectionGroupId"] = groups[group.as_str().unwrap()].into();
        created(&env, "/api/tags", tag).await;
    }
    for (address, value) in [
        ("40010.0", PlcValue::Bit(true)),
        ("40010.1", PlcValue::Bit(false)),
        ("40011", PlcValue::F64(250.0)),
        ("40012", PlcValue::Str("AB".into())),
        ("40013", PlcValue::F64(3.0)),
    ] {
        let mut answers = device.answers.lock().unwrap();
        answers.insert(canonical(address), Ok(value));
    }
    let conn = env.manager.plc_connections().get(line).await.unwrap();
    let handle = env.manager.sessions().ensure_connection(&conn).unwrap();
    handle
        .status_watch()
        .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
        .await
        .unwrap();
    let (_, key) = issue_api_key(&env.router, &env.admin_token, "reader", &[]).await;
    Env {
        key: key["key"].as_str().unwrap().to_string(),
        env,
        device,
        line,
        other_group: groups["other"],
        _socket: socket,
    }
}

impl Env {
    async fn read(&self, tags: &[&str]) -> (StatusCode, Value) {
        self.read_as(&self.key, tags).await
    }

    async fn read_as(&self, key: &str, tags: &[&str]) -> (StatusCode, Value) {
        admin_post(&self.env.router, PATH, key, json!({ "tags": tags })).await
    }

    fn calls(&self) -> usize {
        self.device.calls.lock().unwrap().len()
    }

    fn answer(&self, address: &str, error: ItemError) {
        let mut answers = self.device.answers.lock().unwrap();
        answers.insert(canonical(address), Err(error));
    }

    async fn sql(&self, statement: &str) {
        sqlx::query(sqlx::AssertSqlSafe(statement.to_string()))
            .execute(&self.env.pool)
            .await
            .unwrap();
    }

    async fn commit(&self) {
        let snapshot = banto_collect::RegistrySnapshot::load(&self.env.pool)
            .await
            .unwrap();
        self.env.manager.commit_catalog(&snapshot).await.unwrap();
    }

    async fn hide(&self, group: i64) {
        let settings = serde_json::from_value(json!({
            "rest": false, "grpc": true, "mcp": true, "mqtt": true, "opcua": true,
        }));
        let actor = crate::audit::AuditActor::account("testadmin", 1, None, "admin");
        self.env
            .manager
            .replace_group_publication(group, settings.unwrap(), None, &actor)
            .await
            .unwrap();
    }

    /// 機器が読取りを受けた後、応答の前に `change` を行う。
    async fn read_while(
        &self,
        tags: &[&str],
        change: impl std::future::Future<Output = ()>,
    ) -> (StatusCode, Value) {
        let (reached, held) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        *self.device.hold.lock().unwrap() = Some((reached, resume));
        let (reply, ()) = tokio::join!(self.read(tags), async {
            held.await.expect("the read reaches the device");
            change.await;
            let _ = release.send(());
        });
        reply
    }
}

/// 要求の順で、値の形・スケーリング・文字列が単票と同じ。機器への読取りは 1 回だけ。
#[tokio::test]
async fn values_match_the_single_read_in_request_order_from_one_read() {
    let env = env().await;
    let tags = [TEXT, SCALED, MAN, AUTO, HIDDEN];
    for key in [&env.key, &env.env.admin_token] {
        let before = env.calls();
        let (status, reply) = env.read_as(key, &tags).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert!(reply["t"].as_i64().unwrap() > 0);
        assert_eq!(env.calls(), before + 1);
        let mut singles = Vec::new();
        for tag in tags {
            let path = format!("/api/v1/values/{tag}/read-now");
            let (status, single) = v1_get(&env.env.router, key, &path).await;
            assert_eq!(status, StatusCode::OK, "{single}");
            singles.push(json!({ "tag": tag, "v": single["v"] }));
        }
        assert_eq!(reply["values"], json!(singles));
    }
    let (_, reply) = env.read(&[SCALED, TEXT, AUTO]).await;
    assert_eq!(
        reply["values"],
        json!([
            { "tag": SCALED, "v": 25.0 },
            { "tag": TEXT, "v": "AB" },
            { "tag": AUTO, "v": true },
        ])
    );
    let addresses = ["40011", "40012", "40010.0"].map(canonical);
    assert_eq!(env.device.calls.lock().unwrap().last().unwrap(), &addresses);
}

#[tokio::test]
async fn the_shape_is_checked_first() {
    let env = env().await;
    let many = |n: usize| (0..n).map(|i| format!("a.b.t{i}")).collect::<Vec<_>>();
    for body in [
        json!({ "tags": [] }),
        json!({ "tags": many(65) }),
        json!({ "tags": [AUTO, MAN, AUTO] }),
        json!({ "tags": [AUTO], "atomic": true }),
        json!({ "tags": [1] }),
        json!({}),
        // 口の無い古い Hub が受ける、単票の書込みの形。
        json!({ "v": 1 }),
    ] {
        let (status, reply) = admin_post(&env.env.router, PATH, &env.key, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {reply}");
        assert_eq!(reply["error"], "invalid_read_tags", "{body}");
        assert!(reply["detail"].is_string());
    }
    // 1 件と 64 件は形としてはよい。
    let (status, _) = env.read(&[AUTO]).await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({ "tags": many(64) });
    let (status, reply) = admin_post(&env.env.router, PATH, &env.key, body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(reply, json!({ "error": "not_found", "tag": "a.b.t0" }));
}

/// POST でも読取りの口: 読取りの権限で通り、書込みの権限だけでは値を返さない。
#[tokio::test]
async fn it_needs_read_for_every_tag_and_write_does_not_help() {
    let env = env().await;
    let write = [format!("write:{AUTO}"), format!("write:{MAN}")];
    let partial = [
        format!("read:{AUTO}"),
        format!("write:{AUTO}"),
        write[1].clone(),
    ];
    for (name, scopes, expected) in [
        ("write-only", write.to_vec(), StatusCode::FORBIDDEN),
        ("partial", partial.to_vec(), StatusCode::FORBIDDEN),
        ("group", vec!["read:line.g.*".into()], StatusCode::OK),
        ("bare", vec!["read".into()], StatusCode::OK),
    ] {
        let scopes: Vec<&str> = scopes.iter().map(String::as_str).collect();
        let (_, issued) = legacy_api_key(&env.env.pool, name, &scopes).await;
        let key = issued["key"].as_str().unwrap();
        let before = env.calls();
        let (status, reply) = env.read_as(key, &[AUTO, MAN]).await;
        assert_eq!(status, expected, "{name}: {reply}");
        assert_eq!(
            env.calls() - before,
            usize::from(expected == StatusCode::OK)
        );
        if name == "write-only" {
            // 読取りの権限が無いキーは、本文の形も見ずに断る。
            let (status, _) = admin_post(&env.env.router, PATH, key, json!({})).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
    }
    // 画面のセッションは、単票と同じく読める。書込みの口は断るまま。
    let viewer = env.env.viewer_token.as_str();
    assert_eq!(env.read_as(viewer, &[AUTO]).await.0, StatusCode::OK);
    let (status, reply) = admin_post(
        &env.env.router,
        &format!("/api/v1/values/{AUTO}"),
        viewer,
        json!({ "v": true }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["error"], "session_token_cannot_write");
    let (status, _) = env.read_as("bh_bad", &[AUTO]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// 読む前に断る理由と、そのとき何も読まないこと。
#[tokio::test]
async fn refusals_read_nothing() {
    let env = env().await;
    let check = async |tags: &[&str], status: StatusCode, error: &str, tag: Option<&str>| {
        let (got, reply) = env.read(tags).await;
        assert_eq!(got, status, "{reply}");
        assert_eq!(reply["error"], error, "{reply}");
        assert_eq!(reply["tag"].as_str(), tag, "{reply}");
        assert_eq!(reply["detail"].is_string(), error != "not_found", "{reply}");
        assert!(reply.get("values").is_none());
        assert_eq!(env.calls(), 0, "{error}");
    };
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    let absent = "line.g.absent";
    check(
        &[AUTO, absent],
        StatusCode::NOT_FOUND,
        "not_found",
        Some(absent),
    )
    .await;
    for virtual_tag in ["mem.m.memo", "calc.c.sum"] {
        check(
            &[AUTO, virtual_tag],
            unprocessable,
            "not_plc_backed",
            Some(virtual_tag),
        )
        .await;
    }
    check(
        &[AUTO, "far.h.x"],
        unprocessable,
        "different_connections",
        None,
    )
    .await;
    check(
        &["far.h.x"],
        StatusCode::SERVICE_UNAVAILABLE,
        "no_session",
        None,
    )
    .await;

    *env.device.fits.lock().unwrap() = Some(false);
    check(&[AUTO, MAN], unprocessable, "not_one_request", None).await;
    *env.device.fits.lock().unwrap() = None;
    let unsupported = StatusCode::NOT_IMPLEMENTED;
    check(&[AUTO], unsupported, "read_together_unsupported", None).await;
    *env.device.fits.lock().unwrap() = Some(true);

    env.hide(env.other_group).await;
    check(
        &[AUTO, HIDDEN],
        StatusCode::NOT_FOUND,
        "not_found",
        Some(HIDDEN),
    )
    .await;

    // ドライバが読めない番地(無効なタグなので catalog には入る)。
    env.sql("UPDATE tags SET address = 'Z1' WHERE name = 'man'")
        .await;
    env.commit().await;
    check(&[AUTO, MAN], unprocessable, "invalid_address", Some(MAN)).await;

    let push = format!(
        "UPDATE plc_connections SET protocol = 'push' WHERE id = {}",
        env.line
    );
    env.sql(&push).await;
    check(&[AUTO], unsupported, "read_unsupported_protocol", None).await;
}

/// 1 件でも読めなければ値を返さない。`tag` は原因が 1 件のときだけ。
#[tokio::test]
async fn one_failed_tag_fails_the_whole_read() {
    let env = env().await;
    let refused = || ItemError::Device(DeviceError::new(2, "偽: 断りました"));
    env.answer("40010.1", refused());
    let failed = async |tag: Option<&str>| {
        let (status, reply) = env.read(&[AUTO, MAN, SCALED]).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{reply}");
        assert_eq!(reply["error"], "read_failed");
        assert_eq!(reply["tag"].as_str(), tag, "{reply}");
        assert!(reply.get("values").is_none());
    };
    failed(Some(MAN)).await;
    // ほかのタグのせいで送っていない件は、原因に数えない。
    env.answer("40010.0", ItemError::Rejected("偽: 送っていない".into()));
    failed(Some(MAN)).await;
    env.answer("40011", refused());
    failed(None).await;
}

/// 読む間に変わったときは、読めていても値を返さない。
#[tokio::test]
async fn a_change_during_the_read_withholds_the_values() {
    let env = env().await;
    let changed = |(status, reply): (StatusCode, Value)| {
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply["error"], "read_target_changed");
        assert!(reply["detail"].is_string() && reply.get("values").is_none());
    };
    changed(env.read_while(&[AUTO], env.commit()).await);

    // 関係の無いグループの公開の停止では断らず、読んでいるタグなら 404。
    let (status, reply) = env.read_while(&[AUTO], env.hide(env.other_group)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let group = env.env.manager.tag_map().get(AUTO).unwrap().ids.1;
    let (status, reply) = env.read_while(&[AUTO, MAN], env.hide(group)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(reply, json!({ "error": "not_found", "tag": AUTO }));
}

/// 収集の停止は読取りの終わりを待つので、読めてはいるが、運転が変わったとして返さない。
#[tokio::test]
async fn a_stop_during_the_read_withholds_the_values() {
    let env = env().await;
    let router = env.env.router.clone();
    let token = env.env.admin_token.clone();
    let (status, reply) = admin_post(&router, "/api/collection/start", &token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    // 開始の直後はつながるのを待つ。
    tokio::time::timeout(Duration::from_secs(10), async {
        while env.read(&[AUTO]).await.0 != StatusCode::OK {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the session connects");

    let stop = tokio::sync::Mutex::new(None);
    let (status, reply) = env
        .read_while(&[AUTO], async {
            let (router, token) = (router.clone(), token.clone());
            *stop.lock().await = Some(tokio::spawn(async move {
                admin_post(&router, "/api/collection/stop", &token, json!({})).await
            }));
            while admin_get(&env.env.router, "/api/v1/status", &env.env.admin_token)
                .await
                .1["collection_state"]
                == "running"
            {
                tokio::task::yield_now().await;
            }
        })
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply["error"], "read_target_changed");
    let (status, _) = stop.into_inner().unwrap().await.unwrap();
    assert_eq!(status, StatusCode::OK);
}

/// 外部名は必ず 2 つの `.` を含むので、`read-now` という名前のタグでもこの口と衝突しない。
#[tokio::test]
async fn the_path_does_not_shadow_a_tag_and_the_capability_is_announced() {
    let env = env().await;
    let body = json!({ "name": "read-now", "collectionGroupId": env.other_group,
        "address": "40020", "dataType": "u16" });
    created(&env.env, "/api/tags", body).await;
    let single = "/api/v1/values/line.other.read-now";
    let (status, reply) = v1_get(&env.env.router, &env.key, &format!("{single}/read-now")).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, reply) = env.read(&["line.other.read-now"]).await;
    assert_eq!(status, StatusCode::OK, "{reply}");

    let (_, status) = admin_get(&env.env.router, "/api/v1/status", &env.key).await;
    assert!(status["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("read_now_together_v1")));
}

#[test]
fn the_schema_states_the_limit() {
    let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
    assert_eq!(
        doc["components"]["schemas"]["ReadTogetherRequest"]["properties"]["tags"]["maxItems"],
        crate::read_path::together::MAX_READ_TOGETHER_TAGS
    );
}
