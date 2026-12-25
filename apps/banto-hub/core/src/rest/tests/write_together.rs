//! #1668: `POST /api/v1/values/write-together` の REST の前段(認証・形・スコープ)と応答の形、
//! `GET /api/v1/tags` の `write_together`。本体は `write_path/tests/together.rs`、模擬 PLC までの
//! 一巡は host の試験にある。
use super::super::{ApiDoc, OpenApi};
use super::common::{
    admin_get, admin_post, issue_api_key, legacy_api_key, seed_scope_fixture, test_env,
    test_env_with_drivers, v1_get,
};
use crate::test_support::drivers_with_write_together;
use axum::http::StatusCode;
use serde_json::{json, Value};

const PATH: &str = "/api/v1/values/write-together";
const TEMP01: &str = "line1.fast.temp01";
const TEMP02: &str = "line1.fast.temp02";

fn two() -> Value {
    json!([{ "tag": TEMP01, "v": 1 }, { "tag": TEMP02, "v": 2 }])
}

#[tokio::test]
async fn the_shape_is_checked_before_scopes() {
    let env = test_env().await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    // スコープの無いキーでも、形の誤りは 403 でなく 422。
    let (_, key) = legacy_api_key(&env.pool, "reader", &["read"]).await;
    let key = key["key"].as_str().unwrap();
    let many: Vec<Value> = (0..65)
        .map(|i| json!({ "tag": format!("t{i}"), "v": 1 }))
        .collect();
    for (body, error) in [
        (json!({ "writes": [] }), "invalid_write_together"),
        (json!({ "writes": many }), "invalid_write_together"),
        (
            json!({ "writes": [{ "tag": TEMP01, "v": 1 }, { "tag": TEMP01, "v": 2 }] }),
            "duplicate_tag_in_batch",
        ),
        (
            json!({ "writes": two(), "correlation_id": "a b" }),
            "invalid_correlation_id",
        ),
        (
            json!({ "writes": two(), "on_behalf_of": "" }),
            "invalid_on_behalf_of",
        ),
    ] {
        let (status, reply) = admin_post(&env.router, PATH, key, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        assert_eq!(reply["error"], error);
    }
    // 知らない欄・足りない欄は、本文の読取りで断る。順番書きの条件は受けない。
    for body in [
        json!({}),
        json!({ "writes": two(), "only_if": { "tag": TEMP01, "v": 0 } }),
        json!({ "writes": [{ "tag": TEMP01, "v": 1, "bit": 3 }] }),
    ] {
        let (status, _) = admin_post(&env.router, PATH, key, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn keys_need_write_for_every_item() {
    let env = test_env().await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    let body = || json!({ "writes": two() });
    let (status, reply) = admin_post(&env.router, PATH, &env.admin_token, body()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["error"], "session_token_cannot_write");

    let scopes = [TEMP01, TEMP02].map(|tag| format!("write:{tag}"));
    let (_, partial) = legacy_api_key(&env.pool, "partial", &[&scopes[0]]).await;
    let partial = partial["key"].as_str().unwrap();
    let (status, reply) = admin_post(&env.router, PATH, partial, body()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply, json!({ "error": "missing_write_scope" }));

    // 権限が足りれば本体まで進む(`/values/{tag}` には落ちない)。タグは書込み可でないので、
    // 何も書かず 200 の rejected。
    let (_, full) = legacy_api_key(&env.pool, "full", &[&scopes[0], &scopes[1]]).await;
    let full = full["key"].as_str().unwrap();
    let (status, reply) = admin_post(&env.router, PATH, full, body()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        reply,
        json!({
            "outcome": "rejected",
            "writes": [
                { "tag": TEMP01, "error": "not_writable" },
                { "tag": TEMP02, "error": "not_writable" },
            ],
        })
    );

    // Hub の終了が切り離したタスクの受付を閉じた後は 503。
    env.manager.detached().close();
    let (status, reply) = admin_post(&env.router, PATH, full, body()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply["error"], "shutting_down");
}

/// 対応するドライバの接続の PLC タグだけが `true`(模擬の接続も接続の種類で決まる)。管理側の
/// 一覧も同じ値。
#[tokio::test]
async fn the_catalog_and_the_status_announce_the_support() {
    let env = test_env_with_drivers(drivers_with_write_together("slmp")).await;
    let admin = env.admin_token.as_str();
    for (name, protocol, simulation, tag) in [
        (
            "yes",
            "slmp",
            false,
            json!({ "address": "D0", "dataType": "u16" }),
        ),
        (
            "sim",
            "slmp",
            true,
            json!({ "address": "D0", "dataType": "u16" }),
        ),
        (
            "no",
            "modbus-tcp",
            false,
            json!({ "address": "40001", "dataType": "u16" }),
        ),
        (
            "mem",
            "virtual",
            false,
            json!({ "address": "", "dataType": "f32", "tagKind": "internal" }),
        ),
    ] {
        let settings = match protocol {
            "virtual" => json!({}),
            _ => json!({ "host": "127.0.0.1", "port": 5000 }),
        };
        let conn = json!({ "protocol": protocol, "name": name, "enabled": true,
            "simulation": simulation, "settings": settings });
        let (status, conn) = admin_post(&env.router, "/api/plc-connections", admin, conn).await;
        assert_eq!(status, StatusCode::OK, "{conn}");
        let group = json!({ "name": format!("g-{name}"), "plcConnectionId": conn["id"],
            "periodMs": 1000 });
        let (status, group) = admin_post(&env.router, "/api/collection-groups", admin, group).await;
        assert_eq!(status, StatusCode::OK, "{group}");
        let mut tag = tag;
        tag["name"] = "t".into();
        tag["collectionGroupId"] = group["id"].clone();
        let (status, reply) = admin_post(&env.router, "/api/tags", admin, tag).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    let (_, key) = issue_api_key(&env.router, admin, "reader", &[]).await;
    let (_, tags) = v1_get(&env.router, key["key"].as_str().unwrap(), "/api/v1/tags").await;
    let (_, admin_tags) = admin_get(&env.router, "/api/tag-catalog", admin).await;
    for (catalog, field) in [(tags, "write_together"), (admin_tags, "writeTogether")] {
        let mut found: Vec<(&str, bool)> = catalog["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["connection"].as_str().unwrap(),
                    t[field].as_bool().unwrap(),
                )
            })
            .collect();
        found.sort_unstable();
        assert_eq!(
            found,
            [("mem", false), ("no", false), ("sim", true), ("yes", true)]
        );
    }
    let (_, status) = admin_get(&env.router, "/api/v1/status", admin).await;
    assert!(status["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("write_together_v1")));
}

#[test]
fn the_together_schema_states_the_limit() {
    let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
    assert_eq!(
        doc["components"]["schemas"]["WriteTogetherRequest"]["properties"]["writes"]["maxItems"],
        crate::write_path::together::MAX_WRITE_TOGETHER
    );
}
