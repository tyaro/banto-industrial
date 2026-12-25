//! #1669: `POST /api/v1/values/sequence` の REST の前段(認証・形・スコープ)と応答の形。
//! 本体は `write_path/tests/sequence.rs`、模擬 PLC までの一巡は host の試験にある。
use super::super::{ApiDoc, OpenApi};
use super::common::{
    admin_get, admin_post, issue_api_key, legacy_api_key, seed_scope_fixture, test_env,
};
use axum::http::StatusCode;
use serde_json::{json, Value};

const PATH: &str = "/api/v1/values/sequence";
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
    let many: Vec<Value> = (0..17)
        .map(|i| json!({ "tag": format!("t{i}"), "v": 1 }))
        .collect();
    for (body, error) in [
        (json!({ "writes": [] }), "invalid_sequence"),
        (json!({ "writes": many }), "invalid_sequence"),
        (
            json!({ "writes": [{ "tag": TEMP01, "v": 1 }, { "tag": TEMP01, "v": 2 }] }),
            "duplicate_tag_in_batch",
        ),
        (
            json!({ "writes": two(), "only_if": { "tag": TEMP01, "v": [1] } }),
            "unsupported_value_type",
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
    // 知らない欄・足りない欄は、本文の読取りで断る。
    for body in [
        json!({}),
        json!({ "writes": two(), "atomic": true }),
        json!({ "writes": [{ "tag": TEMP01, "v": 1, "x": 1 }] }),
        json!({ "writes": [{ "tag": TEMP01 }] }),
        json!({ "writes": two(), "only_if": { "tag": TEMP01, "v": 1, "op": "ne" } }),
    ] {
        let (status, _) = admin_post(&env.router, PATH, key, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn keys_need_write_for_every_item_and_read_for_the_condition() {
    let env = test_env().await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    let (status, reply) = admin_post(
        &env.router,
        PATH,
        &env.admin_token,
        json!({ "writes": two() }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(reply["error"], "session_token_cannot_write");

    let write = |tag: &str| format!("write:{tag}");
    let (_, partial) = legacy_api_key(&env.pool, "partial", &[&write(TEMP01)]).await;
    let (status, reply) = admin_post(
        &env.router,
        PATH,
        partial["key"].as_str().unwrap(),
        json!({ "writes": two() }),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_eq!(reply, json!({ "error": "missing_write_scope" }));

    let scopes = [write(TEMP01), write(TEMP02)];
    let (_, blind) = legacy_api_key(&env.pool, "blind", &[&scopes[0], &scopes[1]]).await;
    let blind = blind["key"].as_str().unwrap();
    let guarded = json!({ "writes": two(), "only_if": { "tag": TEMP01, "v": 0 } });
    let (status, _) = admin_post(&env.router, PATH, blind, guarded.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 権限が足りれば本体まで進む。タグは書込み可でないので、何も書かず 200 の rejected。
    let (_, open) = issue_api_key(&env.router, &env.admin_token, "open", &[]).await;
    for (key, body) in [
        (blind, json!({ "writes": two() })),
        (open["key"].as_str().unwrap(), guarded),
    ] {
        let (status, reply) = admin_post(&env.router, PATH, key, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(
            reply,
            json!({
                "outcome": "rejected",
                "writes": [
                    { "tag": TEMP01, "state": "not_sent", "error": "not_writable" },
                    { "tag": TEMP02, "state": "not_sent", "error": "not_writable" },
                ],
            })
        );
    }
}

/// Hub の終了が切り離したタスクの受付を閉じた後は 503 で、監査の行も作らない。
#[tokio::test]
async fn a_new_request_is_503_once_the_shutdown_started() {
    let env = test_env().await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    let (_, open) = issue_api_key(&env.router, &env.admin_token, "open", &[]).await;
    let send = || {
        admin_post(
            &env.router,
            PATH,
            open["key"].as_str().unwrap(),
            json!({ "writes": two() }),
        )
    };
    let rows = || async {
        env.write_audit.write_pending().await.unwrap();
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM hub_write_audit")
            .fetch_one(&env.pool)
            .await
            .unwrap()
    };
    // 終了の前は、書込み可でない 2 件の拒否が監査に残る。
    let (status, _) = send().await;
    assert_eq!((status, rows().await), (StatusCode::OK, 2));

    env.manager.detached().close();
    let (status, reply) = send().await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{reply}");
    assert_eq!(
        reply,
        json!({ "status": "unavailable", "reason": "hub is shutting down" })
    );
    // 別のキー(窓の中でまとめられない)でも行は増えない。
    let (_, other) = legacy_api_key(
        &env.pool,
        "other",
        &[&format!("write:{TEMP01}"), &format!("write:{TEMP02}")],
    )
    .await;
    let (status, _) = admin_post(
        &env.router,
        PATH,
        other["key"].as_str().unwrap(),
        json!({ "writes": two() }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(rows().await, 2);
}

#[tokio::test]
async fn status_announces_the_capability() {
    let env = test_env().await;
    let (_, status) = admin_get(&env.router, "/api/v1/status", &env.admin_token).await;
    assert!(status["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("write_sequence_v1")));
}

#[test]
fn the_sequence_schema_states_the_limit() {
    let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
    assert_eq!(
        doc["components"]["schemas"]["WriteSequenceRequest"]["properties"]["writes"]["maxItems"],
        crate::write_path::sequence::MAX_SEQUENCE_WRITES
    );
}
