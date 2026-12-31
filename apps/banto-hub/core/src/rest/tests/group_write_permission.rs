//! グループの書込みの許可の管理 API と、ほかの口・反映待ちでは変えられないこと
//! （docs/simple-tag-setup-design.md §8 の 4・5・12・15）。

use super::common::*;
use super::group_publication::fixture;
use crate::db::Db;
use crate::users::{Role, UsersService};
use axum::body::Body;
use axum::http::{Request as HttpRequest, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const HEADER: &str = "x-banto-expected-write-permission";

/// `line1.fast` の ID と、専用の口のパス。
async fn group(env: &TestEnv) -> (i64, String) {
    fixture(env).await;
    let id = env
        .manager
        .tag_map()
        .get("line1.fast.output")
        .unwrap()
        .ids
        .1;
    (id, format!("/api/collection-groups/{id}/write-permission"))
}

async fn put(
    env: &TestEnv,
    path: &str,
    token: &str,
    expected: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    send(env, HttpRequest::put(path), token, expected, body).await
}

/// 印を外す口。`path` は許可の口のパス。
async fn clear(
    env: &TestEnv,
    path: &str,
    token: &str,
    expected: Option<&str>,
    ids: &[i64],
) -> (StatusCode, Value) {
    let request = HttpRequest::post(format!("{path}/clear-read-only"));
    send(env, request, token, expected, json!({ "tagIds": ids })).await
}

pub(super) async fn send(
    env: &TestEnv,
    request: axum::http::request::Builder,
    token: &str,
    expected: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = request
        .header("Authorization", format!("Bearer {token}"))
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
        .header("content-type", "application/json");
    if let Some(expected) = expected {
        request = request.header(HEADER, expected);
    }
    let response = env
        .router
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn show(env: &TestEnv, path: &str) -> Value {
    let (status, body) = admin_get(&env.router, path, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

pub(super) async fn switch(env: &TestEnv, path: &str, writable: bool) -> (StatusCode, Value) {
    let shown = show(env, path).await;
    put(
        env,
        path,
        &env.admin_token,
        shown["confirmation"].as_str(),
        json!({ "writable": writable }),
    )
    .await
}

fn writable(env: &TestEnv, tag: &str) -> bool {
    env.manager.tag_map().get(tag).unwrap().writable
}

async fn stored(env: &TestEnv, id: i64) -> (bool, i64) {
    sqlx::query_as("SELECT writable, period_ms FROM collection_groups WHERE id = ?")
        .bind(id)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

async fn audits(env: &TestEnv) -> Vec<(String, String, Value)> {
    sqlx::query_as::<_, (String, String, String)>(
        "SELECT actor_username, entity_id, detail FROM audit_log
         WHERE resource = 'group_write_permission' AND result = 'ok' ORDER BY id",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(a, b, c)| (a, b, serde_json::from_str(&c).unwrap()))
    .collect()
}

/// ロックダウンの後の編集者が、確認してから切り替える。監査は変えたときに 1 行だけ。
#[tokio::test]
async fn an_editor_switches_the_permission_after_confirming() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let publication = path.replace("write-permission", "publication");
    let hide = json!({"opcua": true, "rest": true, "grpc": false, "mcp": true, "mqtt": true});
    let (status, _) = admin_put(&env.router, &publication, &env.admin_token, hide.clone()).await;
    assert_eq!(status, StatusCode::OK);
    UsersService::new(Db::Sqlite(env.pool.clone()))
        .create_user("editor1", "password123", "編集者", Role::Editor)
        .await
        .unwrap();
    let (_, login) = admin_post(
        &env.router,
        "/api/auth/login",
        &env.admin_token,
        json!({"username":"editor1","password":"password123"}),
    )
    .await;
    let editor = login["token"].as_str().unwrap();

    let shown = show(&env, &path).await;
    let output = env
        .manager
        .tag_map()
        .get("line1.fast.output")
        .unwrap()
        .ids
        .2;
    // temp01・temp02 は印が 0（「以前の設定で読み取り専用」）のタグ。
    assert_eq!(
        shown,
        json!({
            "groupId": id, "writable": true, "applied": true, "held": false, "tagCount": 3,
            "switchedTags": [{"id": output, "name": "output"}],
            "readOnlyTags": [
                {"id": tag_id(&env, "temp01").await, "name": "temp01"},
                {"id": tag_id(&env, "temp02").await, "name": "temp02"},
            ],
            "heartbeatTags": [], "writeRoutes": ["rest", "mcp"],
            "confirmation": shown["confirmation"],
        })
    );
    let confirmation = shown["confirmation"].as_str();
    let off = json!({ "writable": false });
    assert_eq!(
        put(&env, &path, &env.viewer_token, confirmation, off.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = put(&env, &path, editor, None, off.clone()).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
    for bad in [json!({}), json!({"writable": false, "rest": true})] {
        assert_eq!(
            put(&env, &path, editor, confirmation, bad).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert!(writable(&env, "line1.fast.output"));

    let running = env.manager.running_revision();
    let (status, saved) = put(&env, &path, editor, confirmation, off.clone()).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        (&saved["writable"], &saved["applied"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(saved["switchedTags"], shown["switchedTags"]);
    assert_eq!(show(&env, &path).await, saved);
    assert!(!writable(&env, "line1.fast.output"));
    assert_eq!(env.manager.running_revision(), running);
    assert_eq!(show(&env, &publication).await["writableTagCount"], 0);

    // 同じ確認の値はもう使えない。同じ値への変更は何も残さない。
    assert_eq!(
        put(&env, &path, editor, confirmation, off.clone()).await.0,
        StatusCode::CONFLICT
    );
    let again = put(&env, &path, editor, saved["confirmation"].as_str(), off).await;
    assert_eq!(again, (StatusCode::OK, saved));
    assert_eq!(
        audits(&env).await,
        [(
            "editor1".to_string(),
            id.to_string(),
            json!({
                "before": {"writable": true, "writableTagCount": 1},
                "after": {"writable": false, "writableTagCount": 0},
                "publication": hide,
            })
        )]
    );
    assert_eq!(
        admin_get(
            &env.router,
            "/api/collection-groups/99999/write-permission",
            &env.admin_token
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

/// 受入 15（専用の口の分）: 確認の後に、対象のタグ・印・番地・名前・接続先・公開の設定が
/// 変わったら 409 で、何も保存しない。
#[tokio::test]
async fn acceptance_15_a_change_after_the_confirmation_is_a_conflict() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let settings: String = sqlx::query_scalar(
        "SELECT c.settings FROM plc_connections c
         JOIN collection_groups g ON g.plc_connection_id = c.id WHERE g.id = ?",
    )
    .bind(id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let restore = format!(
        "UPDATE plc_connections SET settings = '{}'
         WHERE id = (SELECT plc_connection_id FROM collection_groups WHERE name = 'fast')",
        settings.replace('\'', "''")
    );
    for (change, undo) in [
        // 同じ ID のタグの改名・別の書ける番地・接続先の変更（可否は変わらない）。
        (
            "UPDATE tags SET name = 'output2' WHERE name = 'output'",
            "UPDATE tags SET name = 'output' WHERE name = 'output2'",
        ),
        (
            "UPDATE tags SET address = '40006' WHERE name = 'output'",
            "UPDATE tags SET address = '40005' WHERE name = 'output'",
        ),
        (
            "UPDATE plc_connections SET settings = json_set(settings, '$.host', '192.0.2.9')
             WHERE id = (SELECT plc_connection_id FROM collection_groups WHERE name = 'fast')",
            restore.as_str(),
        ),
        // 同じ数の別のタグに入れ替わる。
        (
            "UPDATE tags SET writable = (name = 'temp01') WHERE name IN ('output', 'temp01')",
            "UPDATE tags SET writable = (name = 'output') WHERE name IN ('output', 'temp01')",
        ),
        (
            "UPDATE tags SET address = '30005' WHERE name = 'output'",
            "UPDATE tags SET address = '40005' WHERE name = 'output'",
        ),
        (
            "INSERT INTO hub_group_publication (group_id, route)
             SELECT id, 'rest' FROM collection_groups WHERE name = 'fast'",
            "DELETE FROM hub_group_publication",
        ),
    ] {
        let shown = show(&env, &path).await;
        sqlx::query(sqlx::AssertSqlSafe(change))
            .execute(&env.pool)
            .await
            .unwrap();
        let (status, body) = put(
            &env,
            &path,
            &env.admin_token,
            shown["confirmation"].as_str(),
            json!({ "writable": false }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{change}: {body}");
        sqlx::query(sqlx::AssertSqlSafe(undo))
            .execute(&env.pool)
            .await
            .unwrap();
        assert_eq!(show(&env, &path).await, shown, "{change}");
    }
    assert!(stored(&env, id).await.0);
    assert_eq!(audits(&env).await, []);
}

/// 受入 5: 生存信号のタグがあるグループはオフにできず、タグの名前を示す。
#[tokio::test]
async fn acceptance_5_a_group_with_a_heartbeat_tag_cannot_be_switched_off() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let (status, body) = admin_post(
        &env.router,
        "/api/tags",
        &env.admin_token,
        json!({"name": "alive", "address": "40009", "dataType": "u16",
            "collectionGroupId": id, "writeKind": "heartbeat"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(show(&env, &path).await["heartbeatTags"], json!(["alive"]));
    let (status, body) = switch(&env, &path, false).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let message = body["field_errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("alive"), "{message}");
    assert!(stored(&env, id).await.0);
    assert!(writable(&env, "line1.fast.alive"));
}

/// 受入 4: 入力（`1xxxx`・`3xxxx`）のタグは、印が残っていても、許可したグループで書けない。
#[tokio::test]
async fn acceptance_4_input_addresses_stay_read_only_in_an_allowed_group() {
    let env = test_env().await;
    let (_, path) = group(&env).await;
    sqlx::raw_sql(
        "UPDATE tags SET address = '30001', writable = 1 WHERE name = 'temp01';
         UPDATE tags SET address = '10001', data_type = 'bit', writable = 1
         WHERE name = 'temp02';",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    for on in [false, true] {
        let (status, body) = switch(&env, &path, on).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["switchedTags"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(writable(&env, "line1.fast.output"), on);
        assert!(!writable(&env, "line1.fast.temp01"));
        assert!(!writable(&env, "line1.fast.temp02"));
    }
}

/// 反映に失敗したら 500 で、その後に同じ口でやり直せる（関門の側は
/// `crate::write_path` の `acceptance_13_*`）。
#[tokio::test]
async fn acceptance_13_a_failed_switch_is_not_reported_as_a_success() {
    let env = test_env().await;
    let (_, path) = group(&env).await;
    env.manager.fail_next_permission_for_test();
    let (status, body) = switch(&env, &path, false).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["error"], "write_permission_not_applied");
    let held = show(&env, &path).await;
    assert_eq!(
        (&held["held"], &held["applied"]),
        (&json!(true), &json!(false))
    );
    assert!(!writable(&env, "line1.fast.output"));
    let (status, body) = switch(&env, &path, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["applied"], true);
    assert!(writable(&env, "line1.fast.output"));
}

/// 止めている間は `held` が真で、同じ値の PUT で解ける。画面が再開の前に示せるように、
/// `switchedTags` は止まっていても DB で書けるタグ（生存信号も）を返す。
#[tokio::test]
async fn a_held_group_is_shown_with_its_writable_tags_until_the_same_value_is_put() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let (status, body) = admin_post(
        &env.router,
        "/api/tags",
        &env.admin_token,
        json!({"name": "alive", "address": "40009", "dataType": "u16",
            "collectionGroupId": id, "writeKind": "heartbeat"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // 許可は外せないグループなので、印を外す操作の確定を失敗させて止める。
    let shown = show(&env, &path).await;
    assert_eq!(shown["held"], false);
    env.manager.fail_next_permission_for_test();
    let (status, body) = clear(
        &env,
        &path,
        &env.admin_token,
        shown["confirmation"].as_str(),
        &[tag_id(&env, "temp01").await],
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");

    let held = show(&env, &path).await;
    assert_eq!(
        (&held["held"], &held["applied"], &held["writable"]),
        (&json!(true), &json!(false), &json!(true))
    );
    assert_eq!(held["heartbeatTags"], json!(["alive"]));
    let mut names: Vec<_> = held["switchedTags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| tag["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["alive", "output", "temp01"]);
    for name in &names {
        assert!(!writable(&env, &format!("line1.fast.{name}")), "{name}");
    }

    let (status, body) = switch(&env, &path, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["held"], &body["applied"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(show(&env, &path).await, body);
    for name in &names {
        assert!(writable(&env, &format!("line1.fast.{name}")), "{name}");
    }
}

/// 作成では許可を選べる（省くと許可）。更新では変えられず、前の版の名前はどちらでも断る。
#[tokio::test]
async fn only_a_new_group_takes_the_permission_from_its_body() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let (_, current) = admin_get(
        &env.router,
        &format!("/api/collection-groups/{id}"),
        &env.admin_token,
    )
    .await;
    assert_eq!(current["writable"], true);
    assert_eq!(current.get("defaultWritable"), None);
    let body = |name: &str, extra: Value| {
        let mut body = json!({"name": name, "plcConnectionId": current["plcConnectionId"],
            "periodMs": 500});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    let create = async |extra: Value| {
        admin_post(
            &env.router,
            "/api/collection-groups",
            &env.admin_token,
            body("new", extra),
        )
        .await
    };
    let update = async |extra: Value| {
        admin_put(
            &env.router,
            &format!("/api/collection-groups/{id}"),
            &env.admin_token,
            body("fast", extra),
        )
        .await
    };
    for old in ["defaultWritable", "default_writable"] {
        for value in [json!(true), Value::Null] {
            for (status, body) in [
                create(json!({ old: value })).await,
                update(json!({ old: value })).await,
            ] {
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
                let message = body["field_errors"][0]["message"].as_str().unwrap();
                assert!(message.contains("write-permission"), "{message}");
            }
        }
    }
    assert_eq!(
        create(json!({"writable": null})).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for value in [true, false] {
        let (status, body) = update(json!({ "writable": value })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["field_errors"][0]["field"], "writable");
    }
    assert_eq!(stored(&env, id).await, (true, 100));

    for (extra, expected) in [
        (json!({"writable": false}), false),
        (json!({"writable": true}), true),
        (json!({}), true),
    ] {
        let (status, created) = create(extra).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["writable"], expected);
        let path = format!("/api/collection-groups/{}", created["id"]);
        admin_delete(&env.router, &path, &env.admin_token).await;
    }

    // 受入 12 の後半: 欄を省いた更新は、オフのまま。
    assert_eq!(switch(&env, &path, false).await.0, StatusCode::OK);
    let (status, updated) = update(json!({})).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["writable"], false);
    assert_eq!(stored(&env, id).await, (false, 500));
    assert!(!writable(&env, "line1.fast.output"));
}

/// 通常の更新と切り替えを同時に行っても、更新が読んだ古い許可で上書きしない。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_racing_with_the_switch_never_restores_the_permission() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env_on_file_db(&dir.path().join("hub.sqlite3")).await;
    let (id, path) = group(&env).await;
    let url = format!("/api/collection-groups/{id}");
    let (_, current) = admin_get(&env.router, &url, &env.admin_token).await;
    for (round, period) in [200, 500, 1000, 2000, 5000, 10000, 60000, 100]
        .into_iter()
        .enumerate()
    {
        let on = round % 2 == 1;
        let shown = show(&env, &path).await;
        let update = json!({"name": "fast", "plcConnectionId": current["plcConnectionId"],
            "periodMs": period});
        let (saved, (status, body)) = tokio::join!(
            admin_put(&env.router, &url, &env.admin_token, update),
            put(
                &env,
                &path,
                &env.admin_token,
                shown["confirmation"].as_str(),
                json!({ "writable": on })
            )
        );
        assert_eq!(saved.0, StatusCode::OK, "{saved:?}");
        // 更新が先に確定したら、確認した内容が変わっているので 409。読み直してやり直す。
        if status == StatusCode::CONFLICT {
            let (status, body) = switch(&env, &path, on).await;
            assert_eq!(status, StatusCode::OK, "{body}");
        } else {
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(stored(&env, id).await, (on, period));
        assert_eq!(writable(&env, "line1.fast.output"), on, "round {round}");
    }
}

pub(super) async fn start(env: &TestEnv) {
    let (status, body) = admin_post(
        &env.router,
        "/api/collection/start",
        &env.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// 受入 12: 周期の変更を反映待ちに積んだ後に専用の口でオフにしても、適用は通り、オフのまま。
/// 切り替えは収集中・ロックダウンの後でも反映待ちに入らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_12_applying_a_queued_update_keeps_the_group_off() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let url = format!("/api/collection-groups/{id}");
    let (_, current) = admin_get(&env.router, &url, &env.admin_token).await;
    start(&env).await;
    let queue = async |period: i64| {
        let (status, body) = admin_put(
            &env.router,
            &url,
            &env.admin_token,
            json!({"name": "fast", "plcConnectionId": current["plcConnectionId"],
                "periodMs": period}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["pending"]["payload"]["input"].get("writable"), None);
        body["pending"]["id"].as_i64().unwrap()
    };
    let apply = async |pending: i64| {
        admin_post(
            &env.router,
            &format!("/api/pending-changes/{pending}/apply"),
            &env.admin_token,
            json!({}),
        )
        .await
    };
    let pending = queue(500).await;
    let (status, body) = switch(&env, &path, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = apply(pending).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored(&env, id).await, (false, 500));
    assert!(!writable(&env, "line1.fast.output"));

    // 許可のほかが変わっていれば、今までどおり適用を断る。
    let pending = queue(200).await;
    sqlx::query("UPDATE collection_groups SET period_ms = 1000 WHERE id = ?")
        .bind(id)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_eq!(apply(pending).await.0, StatusCode::CONFLICT);
    assert_eq!(stored(&env, id).await, (false, 1000));
    env.manager.shutdown().await;
}

/// 受入 17: 前の版の形で積まれたグループの変更は適用されず、理由と共に一覧に残り、取り消せる。
/// 入れ直しても適用されない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_17_an_old_queued_group_change_is_refused_and_can_be_canceled() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    assert_eq!(switch(&env, &path, false).await.0, StatusCode::OK);
    let conn = env
        .manager
        .tag_map()
        .get("line1.fast.output")
        .unwrap()
        .ids
        .0;
    let count = "SELECT count(*) FROM collection_groups";
    let before: i64 = sqlx::query_scalar(count)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    for (source, payload) in [
        (
            "collection_groups.update",
            json!({"id": id, "input": {"name": "fast", "plcConnectionId": conn,
                "periodMs": 900, "enabled": true, "defaultWritable": true}}),
        ),
        // 前の版でも欄を省けたので、欄の有無では見分けない。
        (
            "collection_groups.create",
            json!({"input": {"name": "old", "plcConnectionId": conn, "periodMs": 900}}),
        ),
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
        for again in [false, true] {
            if again {
                let (status, body) = admin_post(
                    &env.router,
                    &format!("/api/pending-changes/{pending}/requeue"),
                    &env.admin_token,
                    json!({}),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{body}");
            }
            let (status, body) = admin_post(
                &env.router,
                &format!("/api/pending-changes/{pending}/apply"),
                &env.admin_token,
                json!({}),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["message"], crate::rest::OLD_QUEUED_CHANGE_MESSAGE);
        }
        let row: (String, String) =
            sqlx::query_as("SELECT state, failure_reason FROM pending_changes WHERE id = ?")
                .bind(pending)
                .fetch_one(&env.pool)
                .await
                .unwrap();
        assert_eq!(
            row,
            (
                "failed".into(),
                crate::rest::OLD_QUEUED_CHANGE_MESSAGE.into()
            )
        );
        let (status, body) = admin_post(
            &env.router,
            &format!("/api/pending-changes/{pending}/cancel"),
            &env.admin_token,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(stored(&env, id).await, (false, 100));
    let after: i64 = sqlx::query_scalar(count)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

/// 前の版で積んだグループの削除は、許可（`defaultWritable`）を含む行の JSON を元の行として
/// 持つ。行がそのままなら適用でき、変わっていれば今までどおり断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_delete_queued_by_the_previous_version_still_applies() {
    let env = test_env().await;
    let (id, _) = group(&env).await;
    let row = banto_tags::CollectionGroupService::new(env.pool.clone())
        .get(id)
        .await
        .unwrap();
    // 前の版の struct の欄の順。
    let old = |name: &str| {
        format!(
            r#"{{"id":{id},"name":"{name}","plcConnectionId":{},"periodMs":{},"enabled":true,"defaultWritable":true,"querySql":null}}"#,
            row.plc_connection_id, row.period_ms
        )
    };
    for (name, expected) in [
        ("renamed", StatusCode::CONFLICT),
        (row.name.as_str(), StatusCode::OK),
    ] {
        let pending: i64 = sqlx::query_scalar(
            "INSERT INTO pending_changes
             (state, source, payload, base_configured_revision, base_fingerprint)
             VALUES ('pending', 'collection_groups.delete', ?, 0, ?) RETURNING id",
        )
        .bind(json!({ "id": id }).to_string())
        .bind(old(name))
        .fetch_one(&env.pool)
        .await
        .unwrap();
        let (status, body) = admin_post(
            &env.router,
            &format!("/api/pending-changes/{pending}/apply"),
            &env.admin_token,
            json!({}),
        )
        .await;
        assert_eq!(status, expected, "{name}: {body}");
    }
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM collection_groups WHERE id = ?")
        .bind(id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// `line1.fast`（許可）と `line2.slow` の ID。`slow` は呼び手がオフにする。
pub(super) async fn two_groups(env: &TestEnv) -> (i64, i64, String) {
    let (fast, _) = group(env).await;
    let slow = env
        .manager
        .tag_map()
        .get("line2.slow.press01")
        .unwrap()
        .ids
        .1;
    (
        fast,
        slow,
        format!("/api/collection-groups/{slow}/write-permission"),
    )
}

/// タグの全部の行。断った変更が何も保存していないことを比べる。
pub(super) async fn tag_rows(env: &TestEnv) -> Vec<(i64, String, i64, String, String, i64)> {
    sqlx::query_as(
        "SELECT id, name, collection_group_id, address, write_kind, revision
         FROM tags ORDER BY id",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

pub(super) fn payload(name: &str, group: i64, address: &str, write_kind: &str) -> Value {
    json!({"name": name, "collectionGroupId": group, "address": address, "dataType": "u16",
        "writeKind": write_kind})
}

pub(super) async fn tag_id(env: &TestEnv, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM tags WHERE name = ?")
        .bind(name)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

fn refused(status: StatusCode, body: &Value, name: &str) {
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["field_errors"][0]["field"], "configuration", "{body}");
    let message = body["field_errors"][0]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("生存信号のタグ（{name}）")),
        "{message}"
    );
}

/// 受入 14: 書けない生存信号が生まれる追加・移動・一括の操作・種類や番地の変更は、全件を断る。
#[tokio::test]
async fn acceptance_14_a_change_that_makes_an_unwritable_heartbeat_is_refused_whole() {
    let env = test_env().await;
    let (fast, slow, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    let (status, body) = admin_post(
        &env.router,
        "/api/tags",
        &env.admin_token,
        payload("alive", fast, "40009", "heartbeat"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alive = format!("/api/tags/{}", body["id"]);
    let alive_id = body["id"].as_i64().unwrap();
    let press = tag_id(&env, "press01").await;
    let temp = tag_id(&env, "temp01").await;
    let before = tag_rows(&env).await;
    let post =
        async |path: &str, body: Value| admin_post(&env.router, path, &env.admin_token, body).await;
    let put =
        async |path: &str, body: Value| admin_put(&env.router, path, &env.admin_token, body).await;

    let new = payload("hb", slow, "40010", "heartbeat");
    let (status, body) = post("/api/tags", new.clone()).await;
    refused(status, &body, "line2.slow.hb");
    let (status, body) = put(&alive, payload("alive", slow, "40009", "heartbeat")).await;
    refused(status, &body, "line2.slow.alive");
    // 無効にしても同じ。
    let mut disabled = payload("alive", slow, "40009", "heartbeat");
    disabled["enabled"] = json!(false);
    let (status, body) = put(&alive, disabled).await;
    refused(status, &body, "line2.slow.alive");
    for dry_run in [true, false] {
        let (status, body) = post(
            "/api/tags/batch",
            json!({"dryRun": dry_run,
                "tags": [payload("ok", fast, "40011", "normal"), new.clone()]}),
        )
        .await;
        refused(status, &body, "line2.slow.hb");
        let mut renamed = payload("renamed", fast, "40001", "normal");
        renamed["id"] = json!(temp);
        let mut moved = payload("alive", slow, "40009", "heartbeat");
        moved["id"] = json!(alive_id);
        let (status, body) = post(
            "/api/tags/batch-update",
            json!({"dryRun": dry_run, "tags": [renamed, moved]}),
        )
        .await;
        refused(status, &body, "line2.slow.alive");
    }
    let (status, body) = put(
        &format!("/api/tags/{press}"),
        payload("press01", slow, "40001", "heartbeat"),
    )
    .await;
    refused(status, &body, "line2.slow.press01");
    // 読み取り専用の番地。タグの検査は断らず、ここで断る。
    let (status, body) = put(&alive, payload("alive", fast, "30009", "heartbeat")).await;
    refused(status, &body, "line1.fast.alive");
    assert_eq!(tag_rows(&env).await, before);
}

/// 受入 14: 前から書けない生存信号がある DB でも、無関係な編集とそれを直す編集は通る。
#[tokio::test]
async fn acceptance_14_an_already_unwritable_heartbeat_does_not_block_other_edits() {
    let env = test_env().await;
    let (fast, slow, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    sqlx::raw_sql("UPDATE tags SET write_kind = 'heartbeat', writable = 1 WHERE name = 'press01'")
        .execute(&env.pool)
        .await
        .unwrap();
    let press = format!("/api/tags/{}", tag_id(&env, "press01").await);
    let temp = format!("/api/tags/{}", tag_id(&env, "temp01").await);
    for (path, body) in [
        (&temp, payload("renamed", fast, "40001", "normal")),
        (&press, payload("press02", slow, "40001", "heartbeat")),
        (&press, payload("press02", fast, "40021", "heartbeat")),
    ] {
        let (status, reply) = admin_put(&env.router, path, &env.admin_token, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    // 直した後は、戻せない。
    let before = tag_rows(&env).await;
    let (status, body) = admin_put(
        &env.router,
        &press,
        &env.admin_token,
        payload("press02", slow, "40001", "heartbeat"),
    )
    .await;
    refused(status, &body, "line2.slow.press02");
    assert_eq!(tag_rows(&env).await, before);
}

/// 反映待ちの件数（状態を問わない）。
pub(super) async fn queued_count(env: &TestEnv) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pending_changes")
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

/// 接続とグループの全部の行。
async fn owner_rows(env: &TestEnv) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT name, protocol, settings FROM plc_connections
         UNION ALL SELECT name, CAST(plc_connection_id AS TEXT), period_ms || '/' || writable
         FROM collection_groups ORDER BY 1, 2",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

const PENDING_HINT: &str = "反映待ちの変更が関わる場合は、先に適用してください。";

/// 書込みの能力が無い `modbus-ro`（番地の書き方は `modbus-tcp` と同じ）を足したドライバ。
pub(super) fn drivers_with_read_only_twin() -> crate::broker_glue::HubDrivers {
    use crate::test_support::FakePlcDriver;
    let mut registry = banto_driver_api::DriverRegistry::new();
    for driver in [
        FakePlcDriver::new("modbus-tcp"),
        FakePlcDriver::new("slmp"),
        FakePlcDriver::with_grammar("modbus-ro", "modbus-tcp").read_only(),
    ] {
        registry
            .register(banto_driver_api::DriverEntry::session(std::sync::Arc::new(
                driver,
            )))
            .unwrap();
    }
    crate::host_provided::register_host_provided(&mut registry).unwrap();
    crate::broker_glue::HubDrivers::new(std::sync::Arc::new(registry))
}

/// 受入 14: 書けない生存信号が生まれる変更は、反映待ちに積む前に断り、何も残さない。
/// 生存信号の理由でない変更は、当てられないものも積む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_14_an_unwritable_heartbeat_is_refused_before_it_is_queued() {
    let env = test_env_with_drivers(drivers_with_read_only_twin()).await;
    let (fast, slow, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    let post =
        async |path: &str, body: Value| admin_post(&env.router, path, &env.admin_token, body).await;
    let put =
        async |path: &str, body: Value| admin_put(&env.router, path, &env.admin_token, body).await;
    let connection = |name: &str, protocol: &str| {
        json!({"name": name, "protocol": protocol,
            "settings": {"host": "127.0.0.1", "port": 1}})
    };
    let (status, body) = post("/api/tags", payload("alive", fast, "40009", "heartbeat")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alive_id = body["id"].as_i64().unwrap();
    let alive = format!("/api/tags/{alive_id}");
    let (status, body) = post("/api/plc-connections", connection("ro", "modbus-ro")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let read_only = body["id"].as_i64().unwrap();
    let line1: i64 =
        sqlx::query_scalar("SELECT plc_connection_id FROM collection_groups WHERE id = ?")
            .bind(fast)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let temp = tag_id(&env, "temp01").await;
    start(&env).await;
    let before = (
        tag_rows(&env).await,
        owner_rows(&env).await,
        env.manager.configured_revision(),
    );

    let mut moved = payload("alive", slow, "40009", "heartbeat");
    moved["id"] = json!(alive_id);
    let mut renamed = payload("renamed", fast, "40001", "normal");
    renamed["id"] = json!(temp);
    let created = payload("hb", slow, "40010", "heartbeat");
    for (is_put, path, body, name) in [
        (
            true,
            alive.clone(),
            payload("alive", fast, "30009", "heartbeat"),
            "line1.fast.alive",
        ),
        (
            true,
            alive.clone(),
            payload("alive", slow, "40009", "heartbeat"),
            "line2.slow.alive",
        ),
        (false, "/api/tags".into(), created.clone(), "line2.slow.hb"),
        (
            false,
            "/api/tags/batch".into(),
            json!({"dryRun": false,
                "tags": [payload("ok", fast, "40011", "normal"), created.clone()]}),
            "line2.slow.hb",
        ),
        (
            false,
            "/api/tags/batch-update".into(),
            json!({"dryRun": false, "tags": [renamed, moved]}),
            "line2.slow.alive",
        ),
        (
            true,
            format!("/api/plc-connections/{line1}"),
            connection("line1", "modbus-ro"),
            "line1.fast.alive",
        ),
        (
            true,
            format!("/api/collection-groups/{fast}"),
            json!({"name": "fast", "plcConnectionId": read_only, "periodMs": 100,
                "enabled": true, "querySql": null}),
            "ro.fast.alive",
        ),
    ] {
        let (status, reply) = if is_put {
            put(&path, body).await
        } else {
            post(&path, body).await
        };
        refused(status, &reply, name);
        assert!(!reply.to_string().contains(PENDING_HINT), "{reply}");
        assert_eq!(queued_count(&env).await, 0, "{path}");
    }
    let after = (
        tag_rows(&env).await,
        owner_rows(&env).await,
        env.manager.configured_revision(),
    );
    assert_eq!(after, before);

    // 関係ない変更と、ほかの理由（名前の重複・版の食い違い）で今は当てられない変更は積む。
    let mut stale = payload("temp01", fast, "40001", "normal");
    stale["expectedRevision"] = json!(999);
    for (is_put, path, body) in [
        (
            false,
            "/api/tags".into(),
            payload("fine", fast, "40012", "heartbeat"),
        ),
        (
            false,
            "/api/tags".into(),
            payload("alive", fast, "40013", "normal"),
        ),
        (true, format!("/api/tags/{temp}"), stale),
    ] {
        let (status, reply) = if is_put {
            put(&path, body).await
        } else {
            post(&path, body).await
        };
        assert_eq!(status, StatusCode::ACCEPTED, "{reply}");
    }
    assert_eq!(queued_count(&env).await, 3);
    assert_eq!(tag_rows(&env).await, before.0);

    // 反映待ちがあるときだけ、先に適用する案内を付ける（取り消した変更は数えない）。
    let (status, reply) = post("/api/tags", created.clone()).await;
    refused(status, &reply, "line2.slow.hb");
    assert!(reply.to_string().contains(PENDING_HINT), "{reply}");
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM pending_changes")
        .fetch_all(&env.pool)
        .await
        .unwrap();
    for id in ids {
        let (status, reply) = post(&format!("/api/pending-changes/{id}/cancel"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    let (status, reply) = post("/api/tags", created).await;
    refused(status, &reply, "line2.slow.hb");
    assert!(!reply.to_string().contains(PENDING_HINT), "{reply}");
    env.manager.shutdown().await;
}

/// 積む前の検査: 前から書けない生存信号に関わる変更は積める。検査で DB を読めないときは積まない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_14_queueing_keeps_old_unwritable_heartbeats_and_stops_on_a_db_error() {
    let env = test_env().await;
    let (_, slow, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    sqlx::raw_sql("UPDATE tags SET write_kind = 'heartbeat', writable = 1 WHERE name = 'press01'")
        .execute(&env.pool)
        .await
        .unwrap();
    let press = format!("/api/tags/{}", tag_id(&env, "press01").await);
    start(&env).await;
    let rename = async || {
        admin_put(
            &env.router,
            &press,
            &env.admin_token,
            payload("press02", slow, "40001", "heartbeat"),
        )
        .await
    };
    let (status, reply) = rename().await;
    assert_eq!(status, StatusCode::ACCEPTED, "{reply}");

    let table = async |from: &str, to: &str| {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {from} RENAME TO {to}"
        )))
        .execute(&env.pool)
        .await
        .unwrap();
    };
    table("tags", "tags_away").await;
    let (status, reply) = rename().await;
    table("tags_away", "tags").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{reply}");
    assert_eq!(queued_count(&env).await, 1);
    env.manager.shutdown().await;
}

/// 受入 14: 反映待ちは、適用する時の構成でもう一度確かめる。積んだ後にグループをオフにすると
/// 断られ、理由にタグ名が出て一覧に残る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_14_a_queued_heartbeat_is_checked_again_when_applied() {
    let env = test_env().await;
    let (_, slow, slow_path) = two_groups(&env).await;
    start(&env).await;
    let before = tag_rows(&env).await;
    let (status, body) = admin_post(
        &env.router,
        "/api/tags",
        &env.admin_token,
        payload("hb", slow, "40010", "heartbeat"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let pending = body["pending"]["id"].as_i64().unwrap();
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    let (status, body) = admin_post(
        &env.router,
        &format!("/api/pending-changes/{pending}/apply"),
        &env.admin_token,
        json!({}),
    )
    .await;
    refused(status, &body, "line2.slow.hb");
    assert_eq!(tag_rows(&env).await, before);
    let (state, reason): (String, String) =
        sqlx::query_as("SELECT state, failure_reason FROM pending_changes WHERE id = ?")
            .bind(pending)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(state, "failed");
    assert!(reason.contains("line2.slow.hb"), "{reason}");
    env.manager.shutdown().await;
}

/// 作成は印なし（許可したグループの書ける番地は書ける）、更新は今の印を保つ
/// （docs/simple-tag-setup-design.md §7 の 4）。反映待ちを経ても同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_tag_has_no_mark_and_an_update_keeps_the_mark() {
    let env = test_env().await;
    let (fast, _) = group(&env).await;
    let without = |name: &str, address: &str| {
        json!({"name": name, "collectionGroupId": fast, "address": address, "dataType": "u16",
            "enabled": true})
    };
    let post = async |body: Value| {
        let (status, reply) = admin_post(&env.router, "/api/tags", &env.admin_token, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        reply["id"].as_i64().unwrap()
    };
    post(without("plain", "40050")).await;
    post(without("input", "30050")).await;
    let marked_id = post(without("marked", "40051")).await;
    assert!(writable(&env, "line1.fast.plain"));
    assert!(!writable(&env, "line1.fast.input"));
    assert!(writable(&env, "line1.fast.marked"));
    sqlx::query("UPDATE tags SET writable = 0 WHERE id = ?")
        .bind(marked_id)
        .execute(&env.pool)
        .await
        .unwrap();

    let url = format!("/api/tags/{marked_id}");
    let (status, reply) = admin_put(
        &env.router,
        &url,
        &env.admin_token,
        without("renamed", "40051"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(!writable(&env, "line1.fast.renamed"));

    // 印のあるタグは生存信号にできない（更新は印を保つ）。
    let mut heartbeat = without("renamed", "40051");
    heartbeat["writeKind"] = json!("heartbeat");
    let (status, reply) = admin_put(&env.router, &url, &env.admin_token, heartbeat).await;
    refused(status, &reply, "line1.fast.renamed");
    let message = reply["field_errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("以前の設定で読み取り専用"), "{message}");

    // 反映待ちに積んで適用しても同じ。
    start(&env).await;
    let (status, queued) = admin_put(
        &env.router,
        &url,
        &env.admin_token,
        without("queued", "40051"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
    let pending = queued["pending"]["id"].as_i64().unwrap();
    let (status, reply) = admin_post(
        &env.router,
        &format!("/api/pending-changes/{pending}/apply"),
        &env.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let stored: (String, bool) = sqlx::query_as("SELECT name, writable FROM tags WHERE id = ?")
        .bind(marked_id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(stored, ("queued".to_string(), false));
    env.manager.shutdown().await;
}

/// 設計 §4.4: 収集中・ロックダウンの後に、確認した印だけを外せる。すぐ効き、反映待ちの適用・
/// 失敗した適用の巻き戻し・収集の再起動の後も保つ。古い版のままのタグの保存は断られる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clearing_a_read_only_mark_takes_effect_and_survives_later_changes() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let (temp01, temp02) = (tag_id(&env, "temp01").await, tag_id(&env, "temp02").await);
    let url = format!("/api/tags/{temp01}");
    let (_, opened) = admin_get(&env.router, &url, &env.admin_token).await;
    start(&env).await;
    let assert_kept = |step: &str| {
        assert!(writable(&env, "line1.fast.temp01"), "{step}");
        assert!(!writable(&env, "line1.fast.temp02"), "{step}");
        assert!(writable(&env, "line1.fast.output"), "{step}");
    };

    let shown = show(&env, &path).await;
    let confirmation = shown["confirmation"].as_str();
    let token = env.admin_token.as_str();
    let (status, _) = clear(&env, &path, &env.viewer_token, confirmation, &[temp01]).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = clear(&env, &path, token, None, &[temp01]).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
    assert_eq!(show(&env, &path).await, shown);

    let running = env.manager.running_revision();
    // 重複した ID は 1 つと数える。
    let (status, saved) = clear(&env, &path, token, confirmation, &[temp01, temp01]).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_kept("外した直後");
    assert_eq!(env.manager.running_revision(), running);
    assert_eq!(saved["applied"], true);
    assert_eq!(
        saved["readOnlyTags"],
        json!([{"id": temp02, "name": "temp02"}])
    );
    assert_eq!(saved["switchedTags"].as_array().unwrap().len(), 2);
    assert_eq!(show(&env, &path).await, saved);
    assert_eq!(
        clear(&env, &path, token, confirmation, &[temp02]).await.0,
        StatusCode::CONFLICT
    );
    let all = json!({"opcua": true, "rest": true, "grpc": true, "mcp": true, "mqtt": true});
    assert_eq!(
        audits(&env).await,
        [(
            "testadmin".to_string(),
            id.to_string(),
            json!({
                "before": {"writable": true, "writableTagCount": 1},
                "after": {"writable": true, "writableTagCount": 2},
                "clearedReadOnlyTags": [{"id": temp01, "name": "temp01"}],
                "publication": all,
            })
        )]
    );

    let apply = async |body: Value| {
        let (status, queued) = admin_put(&env.router, &url, token, body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{queued}");
        let pending = queued["pending"]["id"].as_i64().unwrap();
        let path = format!("/api/pending-changes/{pending}/apply");
        admin_post(&env.router, &path, token, json!({})).await
    };
    // 外す前に開いた編集の画面の保存は、印を戻さない。
    let (status, body) = apply(edit_body(&opened, "stale")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["field_errors"][0]["field"], "expectedRevision");
    assert_kept("古い版の保存の後");

    let (_, current) = admin_get(&env.router, &url, token).await;
    env.manager.fail_next_apply_for_test();
    assert!(apply(edit_body(&current, "comment 1"))
        .await
        .0
        .is_server_error());
    assert_kept("失敗した適用の巻き戻しの後");
    let (_, current) = admin_get(&env.router, &url, token).await;
    assert_eq!(
        apply(edit_body(&current, "comment 2")).await.0,
        StatusCode::OK
    );
    assert_kept("別の変更の適用の後");
    let (status, body) = admin_post(&env.router, "/api/collection/stop", token, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    start(&env).await;
    assert_kept("収集の再起動の後");
    env.manager.shutdown().await;
}

/// 編集の画面が送る形（開いたときの版を送り返す）で、説明だけを変える。
fn edit_body(opened: &Value, comment: &str) -> Value {
    json!({"name": opened["name"], "collectionGroupId": opened["collectionGroupId"],
        "address": opened["address"], "dataType": opened["dataType"],
        "comment": comment,
        "expectedRevision": opened["revision"]})
}

/// タグの一覧の `readOnlyMark` と `notWritableReason` から数えた、グループの外せる印の
/// タグの名前（画面の件数）。
async fn clearable_names(env: &TestEnv, group: i64) -> Vec<Value> {
    let (_, tags) = admin_get(&env.router, "/api/tags", &env.admin_token).await;
    let reason = |tag: &Value| tag["notWritableReason"].as_str().map(str::to_string);
    tags.as_array()
        .unwrap()
        .iter()
        .filter(|tag| {
            tag["collectionGroupId"] == group
                && tag["readOnlyMark"] == true
                && matches!(reason(tag).as_deref(), Some("group" | "readOnlyMark"))
        })
        .map(|tag| tag["name"].clone())
        .collect()
}

/// 一覧に出ないタグ（番地の種類で書けない・解釈できない・印が無い・別のグループ・知らない
/// ID）が 1 つでもあれば、空の指定と同じく 422 で、何も変えない。
#[tokio::test]
async fn only_the_listed_read_only_tags_can_be_cleared() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let mut other = Vec::new();
    for (name, address) in [("input", "30050"), ("broken", "40050")] {
        let body = payload(name, id, address, "normal");
        let (status, reply) = admin_post(&env.router, "/api/tags", &env.admin_token, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        other.push(reply["id"].as_i64().unwrap());
    }
    sqlx::raw_sql(
        "UPDATE tags SET writable = 0 WHERE name IN ('input', 'broken');
         UPDATE tags SET address = 'bad' WHERE name = 'broken';",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    for name in ["output", "press01"] {
        other.push(tag_id(&env, name).await);
    }
    other.push(99_999);

    let temp01 = tag_id(&env, "temp01").await;
    let shown = show(&env, &path).await;
    let names: Vec<_> = shown["readOnlyTags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| tag["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["temp01", "temp02"]);
    assert_eq!(clearable_names(&env, id).await, names);
    let rows = tag_rows(&env).await;
    let mut requests: Vec<Vec<i64>> = other.iter().map(|id| vec![temp01, *id]).collect();
    requests.extend(other.iter().map(|id| vec![*id]));
    requests.push(vec![]);
    for ids in requests {
        let (status, body) = clear(
            &env,
            &path,
            &env.admin_token,
            shown["confirmation"].as_str(),
            &ids,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{ids:?}: {body}");
        assert_eq!(body["field_errors"][0]["field"], "tagIds", "{body}");
    }
    assert_eq!(show(&env, &path).await, shown);
    assert_eq!(tag_rows(&env).await, rows);
    assert_eq!(audits(&env).await, []);
    assert!(!writable(&env, "line1.fast.temp01"));
}

/// 確認の後に、印のあるタグの番地・名前・印が変わったら 409 で、何も保存しない。
#[tokio::test]
async fn a_change_after_the_confirmation_keeps_the_read_only_marks() {
    let env = test_env().await;
    let (_, path) = group(&env).await;
    let (temp01, temp02) = (tag_id(&env, "temp01").await, tag_id(&env, "temp02").await);
    for change in [
        "UPDATE tags SET address = '40077' WHERE name = 'temp01'",
        "UPDATE tags SET name = 'temp03' WHERE name = 'temp01'",
        "UPDATE tags SET address = '30077' WHERE name = 'temp03'",
        "UPDATE tags SET writable = 1 WHERE name = 'temp03'",
    ] {
        let shown = show(&env, &path).await;
        sqlx::query(change).execute(&env.pool).await.unwrap();
        let (status, body) = clear(
            &env,
            &path,
            &env.admin_token,
            shown["confirmation"].as_str(),
            &[temp02],
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{change}: {body}");
    }
    let marks: Vec<(i64, bool)> =
        sqlx::query_as("SELECT id, writable FROM tags WHERE id IN (?, ?) ORDER BY id")
            .bind(temp01)
            .bind(temp02)
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert_eq!(marks, [(temp01, true), (temp02, false)]);
    assert_eq!(audits(&env).await, []);
}

/// 許可していないグループでも印は外せるが、許可するまで書けない。
#[tokio::test]
async fn a_cleared_tag_in_a_denied_group_is_writable_only_after_the_switch() {
    let env = test_env().await;
    let (id, path) = group(&env).await;
    let temp01 = tag_id(&env, "temp01").await;
    let (_, off) = switch(&env, &path, false).await;
    assert_eq!(off["readOnlyTags"].as_array().unwrap().len(), 2);
    assert_eq!(clearable_names(&env, id).await, ["temp01", "temp02"]);
    let confirmation = off["confirmation"].as_str();
    let (status, body) = clear(&env, &path, &env.admin_token, confirmation, &[temp01]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["writable"], false);
    assert_eq!(body["switchedTags"].as_array().unwrap().len(), 2, "{body}");
    assert_eq!(show(&env, &path).await, body);
    assert!(!writable(&env, "line1.fast.temp01"));
    assert_eq!(switch(&env, &path, true).await.0, StatusCode::OK);
    assert!(writable(&env, "line1.fast.temp01"));
    assert!(!writable(&env, "line1.fast.temp02"));
}
