//! タグの追加・編集・移動で新しく書けるようになるタグの一覧と、確認の値の照合
//! （docs/simple-tag-setup-design.md §4.5、§8 の 15）。

use super::common::*;
use super::group_write_permission::{
    payload, queued_count, send, start, switch, tag_id, tag_rows, two_groups,
};
use axum::http::{Request as HttpRequest, StatusCode};
use serde_json::{json, Value};

const PORTS: [&str; 4] = ["create", "update", "batch", "batch-update"];

async fn sql(env: &TestEnv, statement: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(&env.pool)
        .await
        .unwrap();
}

/// 許可した `fast`、許可していない `slow`・`mid`。`slow` に印の無い `mover`・`mover2` がある。
struct Fixture {
    env: TestEnv,
    fast: i64,
    mid: i64,
    slow: i64,
    mover: i64,
}

impl Fixture {
    async fn new() -> Self {
        let env = test_env().await;
        let (fast, slow, slow_path) = two_groups(&env).await;
        assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
        let line1: i64 =
            sqlx::query_scalar("SELECT plc_connection_id FROM collection_groups WHERE id = ?")
                .bind(fast)
                .fetch_one(&env.pool)
                .await
                .unwrap();
        let (status, mid) = admin_post(
            &env.router,
            "/api/collection-groups",
            &env.admin_token,
            json!({"name": "mid", "plcConnectionId": line1, "periodMs": 1000, "writable": false}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{mid}");
        for (name, address) in [("mover", "40030"), ("mover2", "40031")] {
            let body = payload(name, slow, address, "normal");
            let (status, reply) =
                admin_post(&env.router, "/api/tags", &env.admin_token, body).await;
            assert_eq!(status, StatusCode::OK, "{reply}");
        }
        Self {
            fast,
            slow,
            mid: mid["id"].as_i64().unwrap(),
            mover: tag_id(&env, "mover").await,
            env,
        }
    }

    /// `port` の 1 件の行。追加は新しいタグ、編集は `mover` の `group` への移動。
    fn row(&self, port: &str, group: i64, address: &str) -> Value {
        if port.ends_with("update") {
            let mut row = payload("mover", group, address, "normal");
            row["id"] = json!(self.mover);
            row
        } else {
            payload(&format!("new-{port}"), group, address, "normal")
        }
    }

    /// dry run の `newlyWritable`。1 件の口も、一括の口の dry run で確かめる。
    async fn confirm(&self, port: &str, rows: &[Value]) -> Value {
        let path = if port.ends_with("update") {
            "/api/tags/batch-update"
        } else {
            "/api/tags/batch"
        };
        let body = json!({"dryRun": true, "tags": rows});
        let (status, reply) = admin_post(&self.env.router, path, &self.env.admin_token, body).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["ok"], true, "{reply}");
        reply["newlyWritable"].clone()
    }

    async fn save(&self, port: &str, expected: Option<&str>, row: Value) -> (StatusCode, Value) {
        let (request, body) = match port {
            "create" => (HttpRequest::post("/api/tags"), row),
            "update" => (HttpRequest::put(format!("/api/tags/{}", self.mover)), row),
            _ => (
                HttpRequest::post(format!("/api/tags/{port}")),
                json!({ "tags": [row] }),
            ),
        };
        send(&self.env, request, &self.env.admin_token, expected, body).await
    }

    async fn apply(&self, queued: &Value) -> (StatusCode, Value) {
        let id = queued["pending"]["id"].as_i64().unwrap();
        let path = format!("/api/pending-changes/{id}/apply");
        admin_post(&self.env.router, &path, &self.env.admin_token, json!({})).await
    }
}

fn confirmation(newly: &Value) -> Option<&str> {
    Some(newly["confirmation"].as_str().unwrap())
}

/// dry run は、新しく書けるようになるタグの名前と、書込みを受ける公開中の経路だけを示し、
/// 何も保存しない。応答に接続の設定は入らない。
#[tokio::test]
async fn a_dry_run_lists_the_newly_writable_tags_and_the_open_routes() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    sql(
        env,
        "INSERT INTO hub_group_publication (group_id, route)
         SELECT id, route FROM collection_groups, (SELECT 'grpc' AS route UNION SELECT 'mqtt')
         WHERE name = 'fast'",
    )
    .await;
    let before = tag_rows(env).await;
    let fast = |tags: Value| {
        json!([{"groupId": fx.fast, "connectionName": "line1", "groupName": "fast",
            "tags": tags, "writeRoutes": ["rest", "mcp"]}])
    };

    let added = fx
        .confirm(
            "batch",
            &[
                payload("b", fx.fast, "40011", "normal"),
                payload("input", fx.fast, "30011", "normal"),
                payload("a", fx.fast, "40012", "normal"),
                payload("denied", fx.slow, "40013", "normal"),
            ],
        )
        .await;
    assert_eq!(added["groups"], fast(json!(["b", "a"])));
    assert_eq!(added.as_object().unwrap().len(), 2, "{added}");
    let moved = fx
        .confirm("batch-update", &[fx.row("batch-update", fx.fast, "40030")])
        .await;
    assert_eq!(moved["groups"], fast(json!(["mover"])));
    assert_ne!(added["confirmation"], moved["confirmation"]);

    // 増えないときは空で、確認の値はどの変更でも同じ。
    let mut output = payload("output2", fx.fast, "40005", "normal");
    output["id"] = json!(tag_id(env, "output").await);
    let mut marked = payload("temp01", fx.fast, "40077", "normal");
    marked["id"] = json!(tag_id(env, "temp01").await);
    let none = fx.confirm("batch", &[]).await;
    assert_eq!(none["groups"], json!([]));
    assert_eq!(none["confirmation"].as_str().unwrap().len(), 64);
    for (port, rows) in [
        ("batch", vec![payload("x", fx.slow, "40013", "normal")]),
        ("batch-update", vec![]),
        ("batch-update", vec![output, marked]),
    ] {
        assert_eq!(fx.confirm(port, &rows).await, none, "{port}");
    }
    assert_eq!(tag_rows(env).await, before);

    // 保存の応答と、断った dry run には無い。
    let (_, saved) = fx
        .save("batch", None, payload("saved", fx.fast, "40014", "normal"))
        .await;
    assert_eq!(saved["ok"], true, "{saved}");
    assert!(saved.get("newlyWritable").is_none(), "{saved}");
    let body = json!({"dryRun": true, "tags": [payload("saved", fx.fast, "40014", "normal")]});
    let (_, refused) = admin_post(&env.router, "/api/tags/batch", &env.admin_token, body).await;
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(refused.get("newlyWritable").is_none(), "{refused}");
}

/// 受入 15: 確認の後に、書けるようになるタグ・公開の経路・送り先が変わったら、どの口でも 409 で
/// 何も保存しない。
#[tokio::test]
async fn acceptance_15_a_save_after_a_relevant_change_is_a_conflict() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    let host = |host: &str| {
        format!(
            "UPDATE plc_connections SET settings = json_set(settings, '$.host', '{host}')
             WHERE name = 'line1'"
        )
    };
    let old_host: String = sqlx::query_scalar(
        "SELECT json_extract(settings, '$.host') FROM plc_connections WHERE name = 'line1'",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let hide = "INSERT INTO hub_group_publication (group_id, route)
                SELECT id, 'grpc' FROM collection_groups WHERE name = 'fast'";
    let open = "DELETE FROM hub_group_publication";
    sql(env, hide).await;
    for port in PORTS {
        for (case, group, address, change, undo) in [
            // 番地だけを替えた、同じ数・同じ名前の行。
            ("番地", fx.fast, "40041", String::new(), String::new()),
            (
                "許可",
                fx.mid,
                "40040",
                "UPDATE collection_groups SET writable = 1 WHERE name = 'mid'".into(),
                "UPDATE collection_groups SET writable = 0 WHERE name = 'mid'".into(),
            ),
            ("経路", fx.fast, "40040", open.into(), hide.into()),
            (
                "送り先",
                fx.fast,
                "40040",
                host("192.0.2.9"),
                host(&old_host),
            ),
        ] {
            let shown = fx.confirm(port, &[fx.row(port, group, "40040")]).await;
            assert_eq!(shown["groups"] == json!([]), group == fx.mid, "{shown}");
            sql(env, &change).await;
            let before = tag_rows(env).await;
            let (status, body) = fx
                .save(port, confirmation(&shown), fx.row(port, group, address))
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{port} {case}: {body}");
            assert_eq!(body["kind"], "conflict", "{port} {case}: {body}");
            assert!(body.get("error").is_none(), "{port} {case}: {body}");
            assert_eq!(tag_rows(env).await, before, "{port} {case}");
            sql(env, &undo).await;
        }
        // 読めない値も合わない。
        let row = fx.row(port, fx.fast, "40040");
        let (status, _) = fx.save(port, Some("bogus"), row).await;
        assert_eq!(status, StatusCode::CONFLICT, "{port}");
    }
}

/// `group` の `routes`（JSON の配列）の公開を止める。
async fn stop_routes(env: &TestEnv, group: &str, routes: &str) {
    sql(
        env,
        &format!(
            "INSERT INTO hub_group_publication (group_id, route)
             SELECT g.id, r.value FROM collection_groups g, json_each('{routes}') r
             WHERE g.name = '{group}'"
        ),
    )
    .await;
}

/// `slow` を許可して公開を全部止める。`mover` は前から実効で書けるが、外からは書けない。
async fn allowed_but_unpublished_slow() -> Fixture {
    let fx = Fixture::new().await;
    sql(
        &fx.env,
        "UPDATE collection_groups SET writable = 1 WHERE name = 'slow'",
    )
    .await;
    let all = r#"["opcua", "rest", "grpc", "mcp", "mqtt"]"#;
    stop_routes(&fx.env, "slow", all).await;
    fx
}

/// 公開を全部止めた許可済みのグループから公開中のグループへの移動は、前から書けるタグでも数える。
#[tokio::test]
async fn a_move_of_a_writable_tag_to_a_published_group_is_listed() {
    let fx = allowed_but_unpublished_slow().await;
    stop_routes(&fx.env, "fast", r#"["grpc", "mcp"]"#).await;
    let row = fx.row("batch-update", fx.fast, "40030");
    let shown = fx.confirm("batch-update", &[row]).await;
    assert_eq!(
        shown["groups"],
        json!([{"groupId": fx.fast, "connectionName": "line1", "groupName": "fast",
            "tags": ["mover"], "writeRoutes": ["rest"]}])
    );
}

/// 経路の増えない移動は数えず、確認の後に移動先の経路が増えたら 409 で何も保存しない。
#[tokio::test]
async fn a_route_opened_after_confirming_a_move_is_a_conflict() {
    let fx = allowed_but_unpublished_slow().await;
    let env = &fx.env;
    for port in ["update", "batch-update"] {
        stop_routes(env, "fast", r#"["rest", "grpc", "mcp"]"#).await;
        let row = fx.row(port, fx.fast, "40030");
        let shown = fx.confirm(port, std::slice::from_ref(&row)).await;
        assert_eq!(shown["groups"], json!([]), "{port}");
        sql(
            env,
            "DELETE FROM hub_group_publication
             WHERE group_id = (SELECT id FROM collection_groups WHERE name = 'fast')",
        )
        .await;
        let before = tag_rows(env).await;
        let (status, body) = fx.save(port, confirmation(&shown), row).await;
        assert_eq!(status, StatusCode::CONFLICT, "{port}: {body}");
        assert_eq!(body["kind"], "conflict", "{port}: {body}");
        assert_eq!(tag_rows(env).await, before, "{port}");
    }
}

/// 複数のグループが混ざる一括追加の確認の値は、行の順によらない。同じ件数で 1 行を別のタグに
/// 入れ替えると変わる。
#[tokio::test]
async fn the_confirmation_depends_on_the_tags_and_not_on_the_row_order() {
    let fx = Fixture::new().await;
    sql(
        &fx.env,
        "UPDATE collection_groups SET writable = 1 WHERE name = 'mid'",
    )
    .await;
    let row = |name: &str, group: i64, address: &str| payload(name, group, address, "normal");
    let mut rows = vec![
        row("a", fx.fast, "40040"),
        row("b", fx.mid, "40041"),
        row("c", fx.fast, "40042"),
        row("d", fx.mid, "40043"),
    ];
    let shown = fx.confirm("batch", &rows).await;
    assert_eq!(shown["groups"].as_array().unwrap().len(), 2, "{shown}");
    for order in [[3, 2, 1, 0], [2, 0, 3, 1]] {
        let reordered = order.map(|i: usize| rows[i].clone());
        let again = fx.confirm("batch", &reordered).await;
        assert_eq!(again["confirmation"], shown["confirmation"], "{order:?}");
    }
    rows[2] = row("e", fx.fast, "40042");
    let swapped = fx.confirm("batch", &rows).await;
    assert_ne!(swapped["confirmation"], shown["confirmation"]);
}

/// 確認の後に無関係な所（別のグループのタグ、接続名・グループ名・周期・説明）が変わっても
/// 保存できる。ヘッダが無ければ、書けるタグが増えても今までどおり保存する。
#[tokio::test]
async fn an_unrelated_change_or_no_header_does_not_block_a_save() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    let back = format!(
        "UPDATE tags SET collection_group_id = {} WHERE name = 'mover'",
        fx.slow
    );
    for (n, port) in PORTS.into_iter().enumerate() {
        let row = fx.row(port, fx.fast, &format!("4005{n}"));
        let shown = fx.confirm(port, std::slice::from_ref(&row)).await;
        let other = payload(&format!("other{n}"), fx.slow, "40060", "normal");
        assert_eq!(fx.save("create", None, other).await.0, StatusCode::OK);
        sql(
            env,
            &format!(
                "UPDATE collection_groups SET name = 'fast{n}',
                 period_ms = CASE period_ms WHEN 500 THEN 1000 ELSE 500 END
                 WHERE id = {};
                 UPDATE plc_connections SET name = 'line-{n}'
                 WHERE id = (SELECT plc_connection_id FROM collection_groups WHERE id = {});
                 UPDATE tags SET comment = 'c{n}' WHERE name = 'mover';",
                fx.fast, fx.fast
            ),
        )
        .await;
        let (status, body) = fx.save(port, confirmation(&shown), row).await;
        assert_eq!(status, StatusCode::OK, "{port}: {body}");
        assert_ne!(body["ok"], false, "{port}: {body}");
        sql(env, &back).await;
    }
    let row = fx.row("update", fx.fast, "40030");
    let (status, body) = fx.save("update", None, row).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["writable"], true, "{body}");
}

/// 反映待ち: 積む時に合わなければ積まない。積んだ値は、適用の時にもう一度照合する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_change_is_confirmed_when_queued_and_again_when_applied() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    start(env).await;
    let mid_path = format!("/api/collection-groups/{}/write-permission", fx.mid);
    let before = tag_rows(env).await;
    for port in PORTS {
        let row = fx.row(port, fx.fast, "40040");
        let stale = fx.confirm(port, &[fx.row(port, fx.fast, "40041")]).await;
        let (status, body) = fx.save(port, confirmation(&stale), row).await;
        assert_eq!(status, StatusCode::CONFLICT, "{port}: {body}");
        assert_eq!(body["kind"], "conflict", "{port}: {body}");
        assert_eq!(queued_count(env).await, 0, "{port}");
    }

    // 増えないと確認して積んだ後に、グループを許可する。
    let mut queued = Vec::new();
    for port in PORTS {
        let row = fx.row(port, fx.mid, "40040");
        let shown = fx.confirm(port, std::slice::from_ref(&row)).await;
        let (status, body) = fx.save(port, confirmation(&shown), row).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{port}: {body}");
        assert_eq!(
            body["pending"]["payload"]["expectedWritePermission"], shown["confirmation"],
            "{body}"
        );
        queued.push(body);
    }
    // 値の無いもの（前の版が積んだもの・ヘッダを送らない利用者）は照合しない。
    let plain = payload("plain", fx.mid, "40045", "normal");
    let (status, plain) = fx.save("create", None, plain).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{plain}");
    let sent = &plain["pending"]["payload"];
    assert!(sent.get("expectedWritePermission").is_none(), "{sent}");

    assert_eq!(switch(env, &mid_path, true).await.0, StatusCode::OK);
    for pending in &queued {
        let (status, body) = fx.apply(pending).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], "pending_apply_unconfirmed", "{body}");
        let (state, reason): (String, String) =
            sqlx::query_as("SELECT state, failure_reason FROM pending_changes WHERE id = ?")
                .bind(pending["pending"]["id"].as_i64().unwrap())
                .fetch_one(&env.pool)
                .await
                .unwrap();
        assert_eq!(state, "failed");
        assert!(reason.contains("破棄"), "{reason}");
    }
    assert_eq!(tag_rows(env).await, before);
    let (status, body) = fx.apply(&plain).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    env.manager.shutdown().await;
}

/// 先に積んだ無関係な変更を適用した後でも、確認した変更は通る。今は当てられない変更（名前の
/// 重複）は、照合せずに値を残して積む。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_queued_change_survives_earlier_applied_changes() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    start(env).await;
    let mut queued = Vec::new();
    for (port, address) in [("create", "40050"), ("batch", "40051"), ("update", "40052")] {
        let row = fx.row(port, fx.fast, address);
        let shown = fx.confirm(port, std::slice::from_ref(&row)).await;
        assert_ne!(shown["groups"], json!([]), "{shown}");
        let (status, body) = fx.save(port, confirmation(&shown), row).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{port}: {body}");
        queued.push(body);
    }
    let (status, renamed) = admin_put(
        &env.router,
        &format!("/api/collection-groups/{}", fx.fast),
        &env.admin_token,
        json!({"name": "fast", "plcConnectionId": sqlx::query_scalar::<_, i64>(
            "SELECT plc_connection_id FROM collection_groups WHERE id = ?")
            .bind(fx.fast).fetch_one(&env.pool).await.unwrap(),
            "periodMs": 2000, "enabled": true, "querySql": null}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{renamed}");
    for pending in std::iter::once(&renamed).chain(&queued) {
        let (status, body) = fx.apply(pending).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let duplicate = payload("output", fx.fast, "40053", "normal");
    let (status, body) = fx.save("create", Some("kept"), duplicate).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(
        body["pending"]["payload"]["expectedWritePermission"],
        "kept"
    );
    env.manager.shutdown().await;
}

/// 確認の値の材料にする registry の行と dry run の応答に、接続の秘密の値は入らない。
#[tokio::test]
async fn a_secret_value_never_reaches_the_confirmation() {
    let fx = Fixture::new().await;
    let env = &fx.env;
    let (status, body) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({"name": "erp", "protocol": "postgres", "settings": {"host": "127.0.0.1",
            "port": 1, "database": "erp", "username": "reader", "password": "s3cret-value"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let snapshot = banto_collect::RegistrySnapshot::load(&env.pool)
        .await
        .unwrap();
    let rows = json!([snapshot.connections, snapshot.groups, snapshot.tags]).to_string();
    assert!(rows.contains("$secret"), "{rows}");
    assert!(!rows.contains("s3cret-value"), "{rows}");
    let row = fx.row("batch", fx.fast, "40040");
    let shown = fx.confirm("batch", &[row]).await.to_string();
    assert!(!shown.contains("cret"), "{shown}");
}
