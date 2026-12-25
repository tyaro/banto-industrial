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
    let (_, key) = issue_api_key(&env.router, &env.admin_token, "reader", &[]).await;
    let env = Env {
        key: key["key"].as_str().unwrap().to_string(),
        env,
        device,
        line,
        other_group: groups["other"],
        _socket: socket,
    };
    env.connect().await;
    env
}

impl Env {
    /// 今の DB の行で `line` のセッションを始め、つながるのを待つ。
    async fn connect(&self) {
        let manager = &self.env.manager;
        let conn = manager.plc_connections().get(self.line).await.unwrap();
        let handle = manager.sessions().ensure_connection(&conn).unwrap();
        handle
            .status_watch()
            .wait_for(|s| *s == banto_broker::BrokerConnectionStatus::Connected)
            .await
            .unwrap();
    }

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
    env.commit().await;
    // push のスケーリングは catalog に載らないが、未適用とは扱わない。
    for tag in [AUTO, SCALED] {
        check(&[tag], unsupported, "read_unsupported_protocol", None).await;
    }
}

const READ: [&str; 3] = [AUTO, SCALED, TEXT];

fn assert_changed((status, reply): (StatusCode, Value), context: &str) {
    assert_eq!(status, StatusCode::CONFLICT, "{context}: {reply}");
    assert_eq!(reply["error"], "read_target_changed", "{context}");
    assert!(reply["detail"].is_string() && reply.get("values").is_none());
}

/// DB に保存しただけの変更があれば、何も読まない。適用すれば、新しい定義で読める。
#[tokio::test]
async fn an_unapplied_change_reads_nothing_until_it_is_applied() {
    // (変更、適用した後の SCALED と TEXT の外部名、SCALED の値)。値が無ければ 404。
    for (change, scaled, text, value) in [
        (
            "UPDATE tags SET data_type = 'i16' WHERE name = 'scaled'",
            SCALED,
            TEXT,
            Some(25.0),
        ),
        (
            "UPDATE tags SET address = '40013' WHERE name = 'scaled'",
            SCALED,
            TEXT,
            Some(0.3),
        ),
        (
            "UPDATE tags SET eng_hi = 1000 WHERE name = 'scaled'",
            SCALED,
            TEXT,
            Some(250.0),
        ),
        (
            "UPDATE tags SET string_length = 6 WHERE name = 'text'",
            SCALED,
            TEXT,
            Some(25.0),
        ),
        (
            "UPDATE tags SET string_encoding = 'shift_jis' WHERE name = 'text'",
            SCALED,
            TEXT,
            Some(25.0),
        ),
        (
            "UPDATE tags SET collection_group_id = \
             (SELECT id FROM collection_groups WHERE name = 'other') WHERE name = 'scaled'",
            "line.other.scaled",
            TEXT,
            Some(25.0),
        ),
        (
            "UPDATE tags SET name = 'renamed' WHERE name = 'scaled'",
            "line.g.renamed",
            TEXT,
            Some(25.0),
        ),
        ("DELETE FROM tags WHERE name = 'scaled'", SCALED, TEXT, None),
    ] {
        let env = env().await;
        env.sql(change).await;
        assert_changed(env.read(&READ).await, change);
        assert_eq!(env.calls(), 0, "{change}");
        // 変わっていないタグだけなら読める。
        assert_eq!(env.read(&[AUTO]).await.0, StatusCode::OK, "{change}");

        env.commit().await;
        let (status, reply) = env.read(&[AUTO, scaled, text]).await;
        match value {
            Some(value) => {
                assert_eq!(status, StatusCode::OK, "{change}: {reply}");
                let got = reply["values"][1]["v"].as_f64().unwrap();
                assert!((got - value).abs() < 1e-9, "{change}: {got}");
            }
            None => assert_eq!(status, StatusCode::NOT_FOUND, "{change}: {reply}"),
        }
    }
}

/// グループと接続の変更は、そのグループ・接続の全部のタグに効く。
#[tokio::test]
async fn an_unapplied_group_or_connection_change_reads_nothing() {
    for change in [
        "UPDATE collection_groups SET name = 'renamed' WHERE name = 'g'",
        "UPDATE plc_connections SET name = 'renamed' WHERE name = 'line'",
        "UPDATE plc_connections SET simulation = 1 WHERE name = 'line'",
    ] {
        let env = env().await;
        env.sql(change).await;
        assert_changed(env.read(&[AUTO]).await, change);
        assert_eq!(env.calls(), 0, "{change}");
    }
}

/// 接続の設定は、catalog に適用しても、生きたセッションが前の設定のままなら読まない。
#[tokio::test]
async fn a_session_with_other_settings_is_not_read() {
    for (key, value) in [("host", "'localhost'"), ("unit_id", "2")] {
        let env = env().await;
        env.sql(&format!(
            "UPDATE plc_connections SET settings = json_set(settings, '$.{key}', {value}) \
             WHERE name = 'line'"
        ))
        .await;
        assert_changed(env.read(&READ).await, key);
        env.commit().await;
        assert_changed(env.read(&READ).await, key);
        assert_eq!(env.calls(), 0, "{key}");

        let sessions = env.env.manager.sessions();
        assert!(sessions.stop_and_join(env.line).await);
        env.connect().await;
        let (status, reply) = env.read(&READ).await;
        assert_eq!(status, StatusCode::OK, "{key}: {reply}");
    }
}

/// 読取りに効かない欄だけの変更では断らない。
#[tokio::test]
async fn an_unapplied_display_change_does_not_refuse() {
    let env = env().await;
    env.sql("UPDATE tags SET comment = 'c', unit = 'V', decimals = 1, revision = revision + 1")
        .await;
    let (status, reply) = env.read(&READ).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
}

/// DB 側だけ非公開のグループへ移ったタグは、ほかのタグが未適用でも 404。
#[tokio::test]
async fn a_tag_moved_to_a_hidden_group_is_not_found() {
    let env = env().await;
    env.hide(env.other_group).await;
    env.sql(&format!(
        "UPDATE tags SET collection_group_id = {} WHERE name = 'scaled'",
        env.other_group
    ))
    .await;
    env.sql("DELETE FROM tags WHERE name = 'auto'").await;
    let (status, reply) = env.read(&READ).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    assert_eq!(reply, json!({ "error": "not_found", "tag": SCALED }));
    assert_eq!(env.calls(), 0);
}

/// 読む間に DB だけが変わっても、照合を通った 1 組の型・スケーリングで値を作る。
#[tokio::test]
async fn a_save_during_the_read_does_not_mix_into_the_values() {
    let env = env().await;
    let save = env.sql(
        "UPDATE tags SET data_type = 'i16', address = '40013', eng_hi = 1000 \
         WHERE name = 'scaled'",
    );
    let (status, reply) = env.read_while(&[AUTO, SCALED], save).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["values"][1], json!({ "tag": SCALED, "v": 25.0 }));
    assert_changed(env.read(&[AUTO, SCALED]).await, "saved");
    assert_eq!(env.calls(), 1);
}

/// 接続の模擬でも、試運転の全部模擬でも読める(機器の偽物は呼ばれない)。
#[tokio::test]
async fn simulated_connections_are_read() {
    for (simulated, start) in [
        (true, "/api/collection/start"),
        (false, "/api/collection/start-all-simulation"),
    ] {
        let env = env().await;
        if simulated {
            env.sql("UPDATE plc_connections SET simulation = 1 WHERE name = 'line'")
                .await;
            env.commit().await;
        }
        let (status, reply) =
            admin_post(&env.env.router, start, &env.env.admin_token, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        let mut last = Value::Null;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let (status, reply) = env.read(&[AUTO, MAN, SCALED]).await;
                last = reply;
                if status == StatusCode::OK {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{start}: {last}"));
        assert_eq!(last["values"].as_array().unwrap().len(), 3);
        assert_eq!(env.calls(), 0, "{start}");
        // 模擬のセッションでも、未適用の変更は断る。
        env.sql("UPDATE tags SET eng_hi = 1000 WHERE name = 'scaled'")
            .await;
        assert_changed(env.read(&[SCALED]).await, start);
    }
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
    assert_changed(env.read_while(&[AUTO], env.commit()).await, "commit");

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
