//! タグの管理の口の `writable`: 入力は受けず、応答は実効の書込み可否と印（`readOnlyMark`）
//! （docs/simple-tag-setup-design.md §4.3・§4.4・§7 の 4d）。MCP は
//! `apps/banto-hub/host/tests/mcp.rs`。

use super::common::*;
use axum::http::StatusCode;
use serde_json::{json, Value};

/// 表の 4 行。(名前, 番地, 許可するグループか, 印, 書けない理由)
const CASES: [(&str, &str, bool, bool, Option<&str>); 4] = [
    ("off", "40001", false, false, Some("group")),
    ("marked", "40002", true, true, Some("readOnlyMark")),
    ("input", "30001", true, false, Some("address")),
    ("ok", "40003", true, false, None),
];

/// 応答の (実効の可否, 印, 書けない理由)。
fn shown(tag: &Value) -> (&Value, &Value, &Value) {
    (
        &tag["writable"],
        &tag["readOnlyMark"],
        &tag["notWritableReason"],
    )
}

struct Fixture {
    env: TestEnv,
    on: i64,
    off: i64,
}

impl Fixture {
    /// 許可するグループと許可しないグループを 1 つずつ。
    async fn new() -> Self {
        let env = test_env().await;
        let conn = post(
            &env,
            "/api/plc-connections",
            json!({"protocol": "modbus-tcp", "name": "line",
                "settings": {"host": "127.0.0.1", "port": 15102}}),
        )
        .await;
        let group = async |name: &str, writable: bool| {
            post(
                &env,
                "/api/collection-groups",
                json!({"name": name, "plcConnectionId": conn["id"], "periodMs": 1000,
                    "writable": writable}),
            )
            .await["id"]
                .as_i64()
                .unwrap()
        };
        let (on, off) = (group("on", true).await, group("off", false).await);
        Self { env, on, off }
    }

    fn payload(&self, name: &str, address: &str, allowed: bool) -> Value {
        json!({"name": name, "address": address, "dataType": "u16",
            "collectionGroupId": if allowed { self.on } else { self.off }})
    }

    /// [`CASES`] の 4 本を作り、`marked` に DB で印を付ける（印は入力できない）。
    async fn create_cases(&self) -> Vec<Value> {
        let mut created = Vec::new();
        for (name, address, allowed, ..) in CASES {
            created.push(post(&self.env, "/api/tags", self.payload(name, address, allowed)).await);
        }
        sqlx::query("UPDATE tags SET writable = 0 WHERE name = 'marked'")
            .execute(&self.env.pool)
            .await
            .unwrap();
        created
    }

    async fn rows(&self) -> Vec<(String, bool, i64)> {
        sqlx::query_as("SELECT name, writable, revision FROM tags ORDER BY id")
            .fetch_all(&self.env.pool)
            .await
            .unwrap()
    }

    async fn pending_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM pending_changes")
            .fetch_one(&self.env.pool)
            .await
            .unwrap()
    }
}

async fn post(env: &TestEnv, path: &str, body: Value) -> Value {
    let (status, body) = admin_post(&env.router, path, &env.admin_token, body).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

async fn get(env: &TestEnv, path: &str) -> Value {
    let (status, body) = admin_get(&env.router, path, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body
}

/// `tags` の各要素が [`CASES`] の実効の可否と印になっている。
#[track_caller]
fn assert_cases(tags: &Value, route: &str) {
    let tags = tags.as_array().unwrap();
    assert_eq!(tags.len(), CASES.len(), "{route}: {tags:?}");
    for (tag, (name, _, _, mark, reason)) in tags.iter().zip(CASES) {
        assert_eq!(tag["name"], name, "{route}");
        assert_eq!(
            shown(tag),
            (&json!(reason.is_none()), &json!(mark), &json!(reason)),
            "{route}: {name}"
        );
    }
}

/// タグを返す REST の口は、どれも実効の可否と印を返す。
#[tokio::test]
async fn every_tag_response_has_the_effective_writable_and_the_mark() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    let created = fx.create_cases().await;
    // 作成の応答: 印の無いタグ（印の付くタグの写しもこれと同じ）。
    for (tag, (name, _, _, mark, reason)) in created.iter().zip(CASES) {
        let reason = reason.filter(|_| !mark);
        assert_eq!(
            shown(tag),
            (&json!(reason.is_none()), &json!(false), &json!(reason)),
            "create: {name}"
        );
    }

    assert_cases(&get(env, "/api/tags").await, "GET /api/tags");
    let listed = post(env, "/api/tags/list", json!({})).await;
    assert_eq!(listed["totalCount"], 4);
    assert_cases(&listed["rows"], "POST /api/tags/list");
    let package = get(env, "/api/config-package/registry").await;
    assert_cases(&package["tags"], "config-package");
    // 中身も順も一覧（id 順）と同じ。
    assert_eq!(get(env, "/api/tags").await, package["tags"]);
    // 印の判断は保存値のまま。
    assert_eq!(
        package["blockedReadOnlyTags"].as_array().unwrap().len(),
        1,
        "{package}"
    );

    let mut one = Vec::new();
    let mut updated = Vec::new();
    let mut rows = Vec::new();
    for (tag, (name, address, allowed, ..)) in created.iter().zip(CASES) {
        let id = tag["id"].as_i64().unwrap();
        let url = format!("/api/tags/{id}");
        one.push(get(env, &url).await);
        let mut body = fx.payload(name, address, allowed);
        let (status, reply) = admin_put(&env.router, &url, &env.admin_token, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        updated.push(reply);
        body["id"] = json!(id);
        rows.push(body);
    }
    assert_cases(&json!(one), "GET /api/tags/{id}");
    assert_cases(&json!(updated), "PUT /api/tags/{id}");
    let batch = post(env, "/api/tags/batch-update", json!({"tags": rows})).await;
    assert_cases(&batch["tags"], "batch-update");

    for (row, stale) in rows.iter().zip(one) {
        let mut body = row.clone();
        body["expectedRevision"] = stale["revision"].clone();
        let url = format!("/api/tags/{}", stale["id"]);
        let (status, reply) = admin_put(&env.router, &url, &env.admin_token, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(shown(&reply["tag"]), shown(&stale), "409: {reply}");
    }

    // 一括作成。印の付いたタグの写し（`marked2`）は、許可したグループの書ける番地なら書ける。
    let copies: Vec<Value> = [
        ("off2", "40001", false),
        ("marked2", "40002", true),
        ("input2", "30001", true),
    ]
    .into_iter()
    .map(|(name, address, allowed)| fx.payload(name, address, allowed))
    .collect();
    let batch = post(env, "/api/tags/batch", json!({"tags": copies})).await;
    for (tag, writable) in batch["tags"]
        .as_array()
        .unwrap()
        .iter()
        .zip([false, true, false])
    {
        assert_eq!(
            (&tag["writable"], &tag["readOnlyMark"]),
            (&json!(writable), &json!(false)),
            "batch: {tag}"
        );
        let read_back = get(env, &format!("/api/tags/{}", tag["id"])).await;
        assert_eq!(read_back["writable"], writable, "{read_back}");
    }
}

/// `writable` の絞り込み・並べ替えは、保存の列と応答が食い違うので断る。
#[tokio::test]
async fn the_list_query_refuses_writable() {
    let env = test_env().await;
    for params in [
        json!({"filters": [{"field": "writable", "op": "eq", "value": true}]}),
        json!({"sort": [{"field": "writable", "direction": "asc"}]}),
    ] {
        let (status, body) =
            admin_post(&env.router, "/api/tags/list", &env.admin_token, params).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["field_errors"][0]["field"], "writable", "{body}");
    }
}

/// `writable` は値（`null` を含む）によらず 4 つの口で断り、何も保存せず、反映待ちにも積まない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writable_in_a_tag_input_is_refused_before_saving_or_queueing() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    let id = post(env, "/api/tags", fx.payload("t", "40001", true)).await["id"].clone();
    let url = format!("/api/tags/{id}");
    let before = fx.rows().await;
    for running in [false, true] {
        if running {
            post(env, "/api/collection/start", json!({})).await;
        }
        for value in [json!(true), json!(false), Value::Null] {
            let mut new = fx.payload("new", "40002", true);
            new["writable"] = value.clone();
            let mut change = fx.payload("renamed", "40001", true);
            change["writable"] = value.clone();
            for (status, body) in [
                admin_post(&env.router, "/api/tags", &env.admin_token, new.clone()).await,
                admin_put(&env.router, &url, &env.admin_token, change.clone()).await,
            ] {
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}: {body}");
                assert_eq!(body["field_errors"][0]["field"], "writable", "{body}");
            }
            change["id"] = id.clone();
            for dry_run in [true, false] {
                for (path, row) in [
                    ("/api/tags/batch", &new),
                    ("/api/tags/batch-update", &change),
                ] {
                    let body = post(env, path, json!({"dryRun": dry_run, "tags": [row]})).await;
                    assert_eq!(body["ok"], false, "{value}: {body}");
                    assert_eq!(body["errors"][0]["fieldErrors"][0]["field"], "writable");
                }
            }
        }
    }
    assert_eq!(fx.rows().await, before);
    assert_eq!(fx.pending_count().await, 0);
    env.manager.shutdown().await;
}

/// 反映待ち: 前の版の形（番号なし）の `writable` 付き・`null` は適用しない。今の形は適用でき、
/// 印のあるタグの更新を適用しても印が残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_current_form_of_a_queued_tag_change_is_applied() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    let id = fx.create_cases().await[1]["id"].clone();
    let before = fx.rows().await;
    let apply = async |pending: i64| {
        admin_post(
            &env.router,
            &format!("/api/pending-changes/{pending}/apply"),
            &env.admin_token,
            json!({}),
        )
        .await
    };
    for value in [json!(true), json!(false), Value::Null] {
        let mut input = fx.payload("old", "40002", true);
        input["writable"] = value;
        let mut row = input.clone();
        row["id"] = id.clone();
        for (source, payload) in [
            ("tags.create", json!({"input": input})),
            ("tags.update", json!({"id": id, "input": input})),
            (
                "tags.batch_create",
                json!({"dryRun": false, "tags": [input]}),
            ),
            ("tags.batch_update", json!({"dryRun": false, "tags": [row]})),
        ] {
            let pending: i64 = sqlx::query_scalar(
                "INSERT INTO pending_changes (state, source, payload, base_configured_revision)
                 VALUES ('pending', ?, ?, 0) RETURNING id",
            )
            .bind(source)
            .bind(payload.to_string())
            .fetch_one(&env.pool)
            .await
            .unwrap();
            let (status, body) = apply(pending).await;
            assert_eq!(status, StatusCode::CONFLICT, "{source}: {body}");
            assert_eq!(body["message"], crate::rest::OLD_QUEUED_CHANGE_MESSAGE);
        }
    }
    assert_eq!(fx.rows().await, before);

    post(env, "/api/collection/start", json!({})).await;
    let mut row = fx.payload("batched", "40002", true);
    row["id"] = id.clone();
    let url = format!("/api/tags/{id}");
    for (step, expected) in ["updated", "batched", "added", "batch-added"]
        .into_iter()
        .enumerate()
    {
        let (status, body) = match step {
            0 => {
                let body = fx.payload(expected, "40002", true);
                admin_put(&env.router, &url, &env.admin_token, body).await
            }
            1 => {
                let body = json!({"tags": [row]});
                admin_post(
                    &env.router,
                    "/api/tags/batch-update",
                    &env.admin_token,
                    body,
                )
                .await
            }
            2 => {
                let body = fx.payload(expected, "40010", true);
                admin_post(&env.router, "/api/tags", &env.admin_token, body).await
            }
            _ => {
                let body = json!({"tags": [fx.payload(expected, "40011", true)]});
                admin_post(&env.router, "/api/tags/batch", &env.admin_token, body).await
            }
        };
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let (status, body) = apply(body["pending"]["id"].as_i64().unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mark: bool = sqlx::query_scalar("SELECT writable FROM tags WHERE name = ?")
            .bind(expected)
            .fetch_one(&env.pool)
            .await
            .unwrap();
        assert_eq!(mark, step >= 2, "{expected}");
    }
    env.manager.shutdown().await;
}
