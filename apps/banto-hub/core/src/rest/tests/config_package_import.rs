//! 構成パッケージの接続・グループ・タグをまとめて取り込む口
//! （docs/simple-tag-setup-design.md §4.5、§8 の 14・15）。

use super::common::*;
use super::group_write_permission::{
    drivers_with_read_only_twin, payload, queued_count, send, start, switch, tag_id, two_groups,
};
use crate::controller::{CollectionState, RunMode};
use axum::http::{Request as HttpRequest, StatusCode};
use banto_collect::RegistrySnapshot;
use serde_json::{json, Value};

const PATH: &str = "/api/config-package/registry";
const PASSWORD: &str = "s3cret-import";

async fn sql(env: &TestEnv, statement: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
        .execute(&env.pool)
        .await
        .unwrap();
}

/// 接続・グループ・タグの全部の行と、監査の件数。
async fn state(env: &TestEnv) -> Value {
    let rows = RegistrySnapshot::load(&env.pool).await.unwrap();
    json!([
        rows.connections,
        rows.groups,
        rows.tags,
        rows.tags
            .iter()
            .map(|t| t.stored_writable)
            .collect::<Vec<_>>(),
        rows.secrets.len(),
        audit_rows_for(&env.pool, "config_package").await,
    ])
}

async fn call(
    env: &TestEnv,
    dry_run: bool,
    expected: Option<&str>,
    package: &Value,
) -> (StatusCode, Value) {
    let mut body = package.clone();
    body["dryRun"] = json!(dry_run);
    send(
        env,
        HttpRequest::post(PATH),
        &env.admin_token,
        expected,
        body,
    )
    .await
}

/// 成功した dry run の応答。何も変えない。
async fn confirm(env: &TestEnv, package: &Value) -> Value {
    let before = state(env).await;
    let (status, reply) = call(env, true, None, package).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(reply.get("ids").is_none(), "{reply}");
    assert_eq!(state(env).await, before);
    reply
}

fn confirmation(shown: &Value) -> Option<&str> {
    Some(shown["newlyWritable"]["confirmation"].as_str().unwrap())
}

async fn save(env: &TestEnv, shown: &Value, package: &Value) -> Value {
    let (status, reply) = call(env, false, confirmation(shown), package).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["counts"], shown["counts"]);
    assert!(reply.get("newlyWritable").is_none(), "{reply}");
    reply
}

fn connection(name: &str, protocol: &str, settings: Value) -> Value {
    json!({"name": name, "protocol": protocol, "enabled": true, "simulation": false,
        "settings": settings})
}

fn modbus(name: &str) -> Value {
    connection(name, "modbus-tcp", json!({"host": "127.0.0.1", "port": 1}))
}

fn postgres(name: &str) -> Value {
    connection(
        name,
        "postgres",
        json!({"host": "127.0.0.1", "port": 1, "database": "erp", "username": "reader"}),
    )
}

fn push(name: &str, db: &str) -> Value {
    connection(
        name,
        "push",
        json!({"stale_timeout_ms": 5000, "bridge": {"kind": "db", "dbConnectionName": db,
            "queries": [{"name": "now", "period_ms": 1000, "sql": "SELECT temp FROM now",
                "columns": [{"column": "temp", "key": "temp"}]}]}}),
    )
}

fn group(connection: &str, name: &str, writable: bool) -> Value {
    json!({"plcConnectionName": connection, "name": name, "periodMs": 1000, "enabled": true,
        "writable": writable})
}

fn tag(connection: &str, group: &str, name: &str, address: &str) -> Value {
    json!({"plcConnectionName": connection, "collectionGroupName": group, "name": name,
        "comment": "", "address": address, "dataType": "u16", "stringLength": null,
        "stringEncoding": "utf8", "rawLo": null, "rawHi": null, "engLo": null, "engHi": null,
        "unit": null, "decimals": 0, "enabled": true, "writeKind": "normal", "tagKind": "plc",
        "expression": null, "retain": false})
}

fn package(connections: Value, groups: Value, tags: Value) -> Value {
    json!({"plcConnections": connections, "collectionGroups": groups, "tags": tags})
}

/// 空の Hub に入れるパッケージ。ブリッジの読む `erp` は、それを使う `feed` より後に書く。
fn full_package() -> Value {
    let mut query = group("erp", "orders", false);
    query["querySql"] = json!("SELECT qty FROM orders LIMIT 1");
    let mut qty = tag("erp", "orders", "qty", "qty");
    qty["tagKind"] = json!("db");
    qty["dataType"] = json!("f32");
    package(
        json!([push("feed", "erp"), postgres("erp"), modbus("press")]),
        json!([
            query,
            group("press", "fast", true),
            group("press", "locked", false)
        ]),
        json!([
            qty,
            tag("press", "fast", "speed", "40001"),
            tag("press", "fast", "sensor", "30001"),
            tag("press", "fast", "start", "40002"),
            tag("press", "locked", "speed", "40003"),
        ]),
    )
}

async fn id_of(env: &TestEnv, table: &str, name: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM {table} WHERE name = ?"
    )))
    .bind(name)
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

/// 空の Hub への取り込み。dry run は名前と経路を示すだけ。確認の後に無関係な接続・グループ・タグが
/// できて ID がずれても保存でき、応答の ID は DB の行と合う。監査は 1 件。
#[tokio::test]
async fn an_empty_hub_receives_the_whole_package() {
    let env = test_env().await;
    let package = full_package();
    let shown = confirm(&env, &package).await;
    assert_eq!(
        shown["counts"],
        json!({"plcConnections": {"created": 3, "updated": 0},
            "collectionGroups": {"created": 3, "updated": 0},
            "tags": {"created": 5, "updated": 0}})
    );
    assert_eq!(
        shown["newlyWritable"]["groups"],
        json!([{"groupId": null, "connectionName": "press", "groupName": "fast",
            "tags": ["speed", "start"], "writeRoutes": ["rest", "grpc", "mcp"]}])
    );
    two_groups(&env).await;
    assert_eq!(
        confirm(&env, &package).await["newlyWritable"],
        shown["newlyWritable"]
    );

    let saved = save(&env, &shown, &package).await;
    let (erp, feed) = (
        id_of(&env, "plc_connections", "erp").await,
        id_of(&env, "plc_connections", "feed").await,
    );
    let bridge: i64 = sqlx::query_scalar(
        "SELECT json_extract(settings, '$.bridge.db_connection_id')
         FROM plc_connections WHERE name = 'feed'",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(bridge, erp);
    let press = id_of(&env, "plc_connections", "press").await;
    assert_eq!(
        saved["ids"]["plcConnections"],
        json!({"erp": erp, "feed": feed, "press": press})
    );
    let groups = saved["ids"]["collectionGroups"].as_array().unwrap();
    assert_eq!(groups.len(), 3, "{saved}");
    for (connection, group, tags) in [
        ("erp", "orders", vec!["qty"]),
        ("press", "fast", vec!["sensor", "speed", "start"]),
        ("press", "locked", vec!["speed"]),
    ] {
        let shown = groups
            .iter()
            .find(|g| g["plcConnectionName"] == connection && g["name"] == group)
            .unwrap();
        for name in &tags {
            let ids: (i64, i64) = sqlx::query_as(
                "SELECT g.id, t.id FROM tags t JOIN collection_groups g
                 ON g.id = t.collection_group_id JOIN plc_connections c
                 ON c.id = g.plc_connection_id WHERE c.name = ? AND g.name = ? AND t.name = ?",
            )
            .bind(connection)
            .bind(group)
            .bind(name)
            .fetch_one(&env.pool)
            .await
            .unwrap();
            assert_eq!(
                (&shown["id"], &shown["tags"][name]),
                (&json!(ids.0), &json!(ids.1))
            );
        }
        assert_eq!(shown["tags"].as_object().unwrap().len(), tags.len());
    }
    // 稼働中の catalog にも反映されている。
    let map = env.manager.tag_map();
    assert!(map.get("press.fast.speed").unwrap().writable);
    assert!(!map.get("press.locked.speed").unwrap().writable);

    let audits: Vec<(String, String)> =
        sqlx::query_as("SELECT action, detail FROM audit_log WHERE resource = 'config_package'")
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0].0, "import");
    assert_eq!(
        serde_json::from_str::<Value>(&audits[0].1).unwrap(),
        json!({"counts": shown["counts"],
            "newlyWritable": {"tagCount": 2, "writeRoutes": ["rest", "grpc", "mcp"]}})
    );

    // もう一度取り込むと、全部が更新で、新しく書けるようになるタグは無い。
    let again = confirm(&env, &package).await;
    assert_eq!(again["counts"]["tags"], json!({"created": 0, "updated": 5}));
    assert_eq!(again["newlyWritable"]["groups"], json!([]));
    let resaved = save(&env, &again, &package).await;
    assert_eq!(resaved["ids"], saved["ids"]);
}

/// 今ある構成の更新は、グループの許可・タグの印・接続の秘密を保ち、パッケージに無いものに触らない。
#[tokio::test]
async fn an_update_keeps_the_permission_the_mark_and_the_secret() {
    let env = test_env().await;
    let (_, _, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    let mut pg = postgres("pg");
    pg["settings"]["password"] = json!(PASSWORD);
    let (status, pg) = admin_post(&env.router, "/api/plc-connections", &env.admin_token, pg).await;
    assert_eq!(status, StatusCode::OK, "{pg}");
    let (pg_id, temp02) = (pg["id"].as_i64().unwrap(), tag_id(&env, "temp02").await);

    let mut pg = postgres("pg");
    pg["enabled"] = json!(false);
    let mut line1 = modbus("line1");
    line1["settings"]["port"] = json!(1502);
    let mut fast = group("line1", "fast", false);
    fast["periodMs"] = json!(500);
    let mut temp01 = tag("line1", "fast", "temp01", "40001");
    temp01["comment"] = json!("更新");
    let package = package(
        json!([pg, line1]),
        json!([fast, group("line2", "slow", true)]),
        json!([
            temp01,
            tag("line1", "fast", "added", "40050"),
            tag("line2", "slow", "denied", "40051"),
        ]),
    );
    let shown = confirm(&env, &package).await;
    let fast_id = id_of(&env, "collection_groups", "fast").await;
    assert_eq!(
        shown["newlyWritable"]["groups"],
        json!([{"groupId": fast_id, "connectionName": "line1", "groupName": "fast",
            "tags": ["added"], "writeRoutes": ["rest", "grpc", "mcp"]}])
    );
    let saved = save(&env, &shown, &package).await;
    assert_eq!(
        saved["counts"],
        json!({"plcConnections": {"created": 0, "updated": 2},
            "collectionGroups": {"created": 0, "updated": 2},
            "tags": {"created": 2, "updated": 1}})
    );

    let after = RegistrySnapshot::load(&env.pool).await.unwrap();
    let permissions: Vec<_> = after
        .groups
        .iter()
        .map(|g| (g.name.as_str(), g.writable, g.period_ms))
        .collect();
    assert_eq!(permissions, [("fast", true, 500), ("slow", false, 1000)]);
    let tag = |name: &str| after.tags.iter().find(|t| t.name == name).unwrap();
    assert!(!tag("temp01").stored_writable);
    assert_eq!(tag("temp01").comment, "更新");
    assert!(tag("added").stored_writable);
    assert_eq!(tag("temp02").id, temp02);
    let pg = after.connections.iter().find(|c| c.id == pg_id).unwrap();
    assert!(!pg.enabled);
    assert_eq!(
        stored_password(&env.pool, pg_id).await.as_deref(),
        Some(PASSWORD)
    );
    let audits: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_log WHERE resource = 'config_package'")
            .fetch_all(&env.pool)
            .await
            .unwrap();
    for text in [shown.to_string(), saved.to_string(), audits.concat()] {
        assert!(
            !text.contains(PASSWORD) && !text.contains("$secret"),
            "{text}"
        );
    }
}

/// 受入 14 と項目の誤り: 1 つでも誤りがあれば、dry run も保存も同じ誤りを返し、同じパッケージの
/// 正しい接続・グループ・タグも入れない。
#[tokio::test]
async fn acceptance_14_any_error_refuses_the_whole_package() {
    let env = test_env_with_drivers(drivers_with_read_only_twin()).await;
    let (fast, _, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    let alive = payload("alive", fast, "40009", "heartbeat");
    let (status, body) = admin_post(&env.router, "/api/tags", &env.admin_token, alive).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = state(&env).await;

    let with = |mut row: Value, field: &str, value: Value| {
        row[field] = value;
        row
    };
    let heartbeat = |row: Value| with(row, "writeKind", json!("heartbeat"));
    let mut secret = postgres("erp");
    secret["settings"]["password"] = json!(PASSWORD);
    let mut cleared = postgres("erp");
    cleared["settings"]["password"] = json!(null);
    let mut by_id = push("feed", "line1");
    by_id["settings"]["bridge"]["db_connection_id"] = json!(1);
    let mut shapeless = modbus("odd");
    shapeless["settings"] = json!(PASSWORD);
    let mut no_permission = group("line1", "new", true);
    no_permission.as_object_mut().unwrap().remove("writable");

    let alive_message = "生存信号のタグ（line1.fast.alive）";
    // （どこに足すか、足す行、種類、名前の組、欄、文の一部）
    type Case<'a> = (
        &'a str,
        Vec<Value>,
        &'a str,
        &'a [&'a str],
        &'a str,
        &'a str,
    );
    let cases: Vec<Case> = vec![
        // 番地・接続のドライバの変更で、生存信号に書けなくなる。
        (
            "tags",
            vec![heartbeat(tag("line1", "fast", "alive", "30009"))],
            "configuration",
            &[],
            "configuration",
            alive_message,
        ),
        (
            "plcConnections",
            vec![connection(
                "line1",
                "modbus-ro",
                json!({"host": "127.0.0.1", "port": 1}),
            )],
            "configuration",
            &[],
            "configuration",
            alive_message,
        ),
        // `off` は許可の無い新しいグループ。
        (
            "tags",
            vec![heartbeat(tag("extra", "off", "beat", "40001"))],
            "configuration",
            &[],
            "configuration",
            "生存信号のタグ（extra.off.beat）",
        ),
        (
            "tags",
            vec![tag("extra", "on", "a", "40009")],
            "tag",
            &["extra", "on", "a"],
            "name",
            "重複",
        ),
        (
            "plcConnections",
            vec![modbus(" extra ")],
            "plcConnection",
            &["extra"],
            "name",
            "重複",
        ),
        (
            "collectionGroups",
            vec![group("missing", "g", true)],
            "collectionGroup",
            &["missing", "g"],
            "plcConnectionName",
            "見つかりません",
        ),
        (
            "tags",
            vec![tag("line2", "fast", "t", "40001")],
            "tag",
            &["line2", "fast", "t"],
            "collectionGroupName",
            "見つかりません",
        ),
        (
            "plcConnections",
            vec![push("feed", "missing")],
            "plcConnection",
            &["feed"],
            "settings.bridge.dbConnectionName",
            "見つかりません",
        ),
        (
            "plcConnections",
            vec![by_id],
            "plcConnection",
            &["feed"],
            "settings.bridge.db_connection_id",
            "知らない欄",
        ),
        (
            "tags",
            vec![tag("line1", "fast", "t", "bogus")],
            "tag",
            &["line1", "fast", "t"],
            "address",
            "",
        ),
        (
            "plcConnections",
            vec![connection("v", "virtual", json!({}))],
            "plcConnection",
            &["v"],
            "protocol",
            "仮想",
        ),
        (
            "plcConnections",
            vec![with(modbus("odd"), "host", json!("h"))],
            "plcConnection",
            &["odd"],
            "host",
            "知らない欄",
        ),
        (
            "plcConnections",
            vec![shapeless],
            "plcConnection",
            &["odd"],
            "settings",
            "形",
        ),
        (
            "plcConnections",
            vec![secret],
            "plcConnection",
            &["erp"],
            "settings.password",
            "秘密",
        ),
        (
            "plcConnections",
            vec![cleared],
            "plcConnection",
            &["erp"],
            "settings.password",
            "秘密",
        ),
        (
            "collectionGroups",
            vec![no_permission],
            "collectionGroup",
            &["line1", "new"],
            "writable",
            "指定",
        ),
        (
            "collectionGroups",
            vec![with(group("line1", "g", true), "plcConnectionId", json!(1))],
            "collectionGroup",
            &["line1", "g"],
            "plcConnectionId",
            "知らない欄",
        ),
        (
            "tags",
            vec![with(
                tag("line1", "fast", "t", "40001"),
                "writable",
                json!(null),
            )],
            "tag",
            &["line1", "fast", "t"],
            "writable",
            "writable を省いて",
        ),
        (
            "tags",
            vec![with(
                tag("line1", "fast", "t", "40001"),
                "expectedRevision",
                json!(1),
            )],
            "tag",
            &["line1", "fast", "t"],
            "expectedRevision",
            "知らない欄",
        ),
        (
            "tags",
            vec![with(
                tag("line1", "fast", "t", "40001"),
                "decimals",
                json!("x"),
            )],
            "tag",
            &["line1", "fast", "t"],
            "decimals",
            "形",
        ),
    ];
    for (part, rows, kind, names, field, message) in cases {
        let mut package = package(
            json!([modbus("extra")]),
            json!([group("extra", "on", true), group("extra", "off", false)]),
            json!([tag("extra", "on", "a", "40001")]),
        );
        package[part].as_array_mut().unwrap().extend(rows.clone());
        let label = format!("{part} {rows:?}");
        let (status, shown) = call(&env, true, None, &package).await;
        assert_eq!(status, StatusCode::OK, "{label}: {shown}");
        assert_eq!(shown["ok"], false, "{label}: {shown}");
        assert_eq!(shown["counts"]["plcConnections"]["created"], 0, "{shown}");
        assert!(shown.get("newlyWritable").is_none(), "{label}: {shown}");
        let error = shown["errors"].as_array().unwrap().last().unwrap();
        let mut expected = [Value::Null, Value::Null, Value::Null];
        for (at, name) in names.iter().enumerate() {
            expected[at] = json!(name);
        }
        assert_eq!(
            [
                &error["kind"],
                &error["plcConnectionName"],
                &error["collectionGroupName"],
                &error["tagName"]
            ],
            [&json!(kind), &expected[0], &expected[1], &expected[2]],
            "{label}: {shown}"
        );
        assert_eq!(
            error["index"].is_null(),
            names.is_empty(),
            "{label}: {shown}"
        );
        let found = &error["fieldErrors"][0];
        assert_eq!(found["field"], field, "{label}: {shown}");
        assert!(
            found["message"].as_str().unwrap().contains(message),
            "{label}: {shown}"
        );
        assert!(!shown.to_string().contains(PASSWORD), "{label}: {shown}");

        let (status, saved) = call(&env, false, Some("any"), &package).await;
        assert_eq!(status, StatusCode::OK, "{label}: {saved}");
        assert_eq!(saved["errors"], shown["errors"], "{label}");
        assert_eq!(state(&env).await, before, "{label}");
    }
}

/// 項目の誤りはまとめて返す。誤りのある接続・グループの子は、親の誤りだけを返す。
#[tokio::test]
async fn the_errors_of_every_item_are_returned_without_their_children() {
    let env = test_env().await;
    let package = package(
        json!([
            connection("broken", "no-such-driver", json!({})),
            modbus("good"),
            push("feed", "broken"),
            7,
        ]),
        json!([
            group("broken", "g", true),
            group("good", "g", true),
            json!({"plcConnectionName": "good", "name": "bad", "periodMs": 1, "enabled": true,
                "writable": true}),
        ]),
        json!([
            tag("broken", "g", "child", "40001"),
            tag("good", "bad", "child", "40001"),
            tag("good", "g", "bad1", "bogus"),
            tag("good", "g", "fine", "40002"),
            tag("good", "g", "bad2", "bogus"),
        ]),
    );
    let (status, shown) = call(&env, true, None, &package).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    let found: Vec<_> = shown["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["kind"].as_str().unwrap(), e["index"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("plcConnection", 0),
            ("plcConnection", 3),
            ("collectionGroup", 2),
            ("tag", 2),
            ("tag", 4)
        ],
        "{shown}"
    );
}

/// 受入 15: 確認の後に、公開の経路・今あるグループの許可・送り先が変わったら 409。ヘッダが無ければ
/// 428。どちらも何も保存しない。無関係な接続・グループ・タグができても通る。
#[tokio::test]
async fn acceptance_15_a_save_after_a_relevant_change_is_a_conflict() {
    let env = test_env().await;
    let (_, _, slow_path) = two_groups(&env).await;
    assert_eq!(switch(&env, &slow_path, false).await.0, StatusCode::OK);
    let hide = "INSERT INTO hub_group_publication (group_id, route)
                SELECT id, 'grpc' FROM collection_groups WHERE name = 'fast'";
    sql(&env, hide).await;
    // `line1`・`line2` の接続はパッケージに入れない（入れると、送り先はパッケージの値になる）。
    let package = package(
        json!([modbus("fresh")]),
        json!([
            group("line1", "fast", true),
            group("line1", "more", true),
            group("fresh", "g", true)
        ]),
        json!([
            tag("line1", "fast", "added", "40040"),
            tag("line1", "more", "m", "40041"),
            tag("line2", "slow", "s", "40042"),
            tag("fresh", "g", "f", "40043"),
        ]),
    );
    let shown = confirm(&env, &package).await;
    for (case, change, undo) in [
        (
            "経路",
            "DELETE FROM hub_group_publication".to_string(),
            hide.to_string(),
        ),
        (
            "許可",
            "UPDATE collection_groups SET writable = 1 WHERE name = 'slow'".into(),
            "UPDATE collection_groups SET writable = 0 WHERE name = 'slow'".into(),
        ),
        (
            "送り先",
            "UPDATE plc_connections SET settings = json_set(settings, '$.port', 9)
             WHERE name = 'line1'"
                .into(),
            "UPDATE plc_connections SET settings = json_set(settings, '$.port', 15101)
             WHERE name = 'line1'"
                .into(),
        ),
        (
            "同じ名前の接続",
            "INSERT INTO plc_connections (name, protocol, settings)
             SELECT 'fresh', protocol, settings FROM plc_connections WHERE name = 'line2'"
                .into(),
            "DELETE FROM plc_connections WHERE name = 'fresh'".into(),
        ),
    ] {
        sql(&env, &change).await;
        let before = state(&env).await;
        let (status, body) = call(&env, false, confirmation(&shown), &package).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        assert_eq!(body["kind"], "conflict", "{case}: {body}");
        assert_eq!(state(&env).await, before, "{case}");
        sql(&env, &undo).await;
    }
    let before = state(&env).await;
    let (status, body) = call(&env, false, None, &package).await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
    assert_eq!(body["error"], "confirmation_required", "{body}");
    assert_eq!(state(&env).await, before);

    // 無関係な行で、新しい接続・グループ・タグの ID がずれる。
    let unrelated = json!({"plcConnections": [modbus("other")],
        "collectionGroups": [group("other", "g", true)],
        "tags": [tag("other", "g", "t", "40001")]});
    let other = confirm(&env, &unrelated).await;
    assert_ne!(confirmation(&other), confirmation(&shown));
    save(&env, &other, &unrelated).await;
    save(&env, &shown, &package).await;
}

/// 権限は今の編集と同じ。ロックダウン済みで収集中なら、積まずに断る（dry run は通す）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewer_an_api_key_and_a_running_collection_are_refused() {
    let env = test_env().await;
    two_groups(&env).await;
    let package = full_package();
    let shown = confirm(&env, &package).await;
    let (_, key) = issue_api_key(&env.router, &env.admin_token, "client", &[]).await;
    let key = key["key"].as_str().unwrap();
    let rows = async || {
        let rows = RegistrySnapshot::load(&env.pool).await.unwrap();
        json!([rows.connections, rows.groups, rows.tags])
    };
    let before = rows().await;
    for (token, expected) in [
        (env.viewer_token.as_str(), StatusCode::FORBIDDEN),
        (key, StatusCode::UNAUTHORIZED),
    ] {
        for dry_run in [true, false] {
            let mut body = package.clone();
            body["dryRun"] = json!(dry_run);
            let request = HttpRequest::post(PATH);
            let (status, body) = send(&env, request, token, confirmation(&shown), body).await;
            assert_eq!(status, expected, "{body}");
        }
    }
    assert_eq!(rows().await, before);

    start(&env).await;
    let (status, body) = call(&env, false, confirmation(&shown), &package).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "collection_running", "{body}");
    assert!(body.get("kind").is_none(), "{body}");
    assert_eq!(queued_count(&env).await, 0);
    let again = confirm(&env, &package).await;
    assert_eq!(again["newlyWritable"], shown["newlyWritable"]);
    assert_eq!(rows().await, before);
    env.manager.shutdown().await;
}

/// 接続の変更で書けるようになる、パッケージに無いタグも一覧に入る。
#[tokio::test]
async fn a_tag_outside_the_package_is_listed_when_its_connection_changes() {
    let env = test_env_with_drivers(drivers_with_read_only_twin()).await;
    let settings = json!({"host": "127.0.0.1", "port": 1});
    let first = package(
        json!([connection("ro", "modbus-ro", settings)]),
        json!([group("ro", "g", true)]),
        json!([tag("ro", "g", "outside", "40001")]),
    );
    let shown = confirm(&env, &first).await;
    assert_eq!(shown["newlyWritable"]["groups"], json!([]));
    save(&env, &shown, &first).await;

    let change = package(json!([modbus("ro")]), json!([]), json!([]));
    let shown = confirm(&env, &change).await;
    let id = id_of(&env, "collection_groups", "g").await;
    assert_eq!(
        shown["newlyWritable"]["groups"],
        json!([{"groupId": id, "connectionName": "ro", "groupName": "g",
            "tags": ["outside"], "writeRoutes": ["rest", "grpc", "mcp"]}])
    );
    save(&env, &shown, &change).await;
    assert!(env.manager.tag_map().get("ro.g.outside").unwrap().writable);
}

/// 1 回に渡す行の上限（500）を超えるタグも、名前と ID がずれない。
#[tokio::test]
async fn more_tags_than_one_chunk_are_saved_with_their_own_ids() {
    let env = test_env().await;
    let tags: Vec<Value> = (0..1201)
        .map(|n| {
            let group = if n % 2 == 0 { "a" } else { "b" };
            let mut row = tag("big", group, &format!("t{n}"), &(40001 + n).to_string());
            row["enabled"] = json!(n % 3 != 0);
            row
        })
        .collect();
    let package = package(
        json!([modbus("big")]),
        json!([group("big", "a", true), group("big", "b", true)]),
        json!(tags),
    );
    for counts in [
        json!({"created": 1201, "updated": 0}),
        json!({"created": 0, "updated": 1201}),
    ] {
        let shown = confirm(&env, &package).await;
        assert_eq!(shown["counts"]["tags"], counts);
        let saved = save(&env, &shown, &package).await;
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT g.name, t.name, t.id FROM tags t
             JOIN collection_groups g ON g.id = t.collection_group_id",
        )
        .fetch_all(&env.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1201);
        let groups = saved["ids"]["collectionGroups"].as_array().unwrap();
        for (group, name, id) in rows {
            let ids = groups.iter().find(|g| g["name"] == group.as_str()).unwrap();
            assert_eq!(ids["tags"][&name], id, "{name}");
        }
    }
}

/// 本文の上限は、この口の保存・dry run だけ 16 MiB。ほかの一括の口は 2 MiB のまま。
#[tokio::test]
async fn only_the_package_import_accepts_a_body_over_two_mib() {
    const TWO_MIB: usize = 2 * 1024 * 1024;
    let env = test_env().await;
    let groups = ["a", "b", "c", "d", "e"];
    let tags: Vec<Value> = (0..8000)
        .map(|n| {
            let name = format!("t{n}");
            tag("big", groups[n % 5], &name, &(40001 + n).to_string())
        })
        .collect();
    let package = package(
        json!([modbus("big")]),
        json!(groups.map(|name| group("big", name, false))),
        json!(tags),
    );
    assert!(package.to_string().len() > TWO_MIB);

    let mut too_large = package.clone();
    too_large["tags"][0]["comment"] = json!("x".repeat(8 * TWO_MIB));
    let before = state(&env).await;
    for dry_run in [true, false] {
        let (status, _) = call(&env, dry_run, Some("unused"), &too_large).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }
    let (status, _) = send(
        &env,
        HttpRequest::post("/api/tags/batch"),
        &env.admin_token,
        None,
        package.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(state(&env).await, before);

    let shown = confirm(&env, &package).await;
    let saved = save(&env, &shown, &package).await;
    assert_eq!(
        saved["counts"]["tags"],
        json!({"created": 8000, "updated": 0})
    );
}

fn line_package() -> Value {
    package(
        json!([modbus("fresh")]),
        json!([group("fresh", "g", true)]),
        json!([tag("fresh", "g", "t", "40001")]),
    )
}

/// 保存が停止を保持している間の開始は、確定まで終わらず、取り込んだ構成で動く。DB の書込みロックを
/// 別に持って保存を取引の手前で止め、1 スレッドで順に進めるので、時間に頼らない。
#[tokio::test]
async fn a_start_during_the_save_waits_and_runs_the_imported_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env_on_file_db(&dir.path().join("hub.sqlite3")).await;
    let package = line_package();
    let shown = confirm(&env, &package).await;
    let before = state(&env).await;

    let writer = env.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let mut saving = std::pin::pin!(save(&env, &shown, &package));
    while !env.controller.has_waitable_hold_for_test() {
        assert!(futures_util::poll!(saving.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    let mut starting = std::pin::pin!(env.controller.start(RunMode::Configured));
    assert!(futures_util::poll!(starting.as_mut()).is_pending());
    assert_eq!(env.controller.status().state, CollectionState::Stopped);
    assert_eq!(state(&env).await, before);
    writer.rollback().await.unwrap();

    let started = async {
        let status = starting.await.unwrap();
        // 開始そのものが読んだ構成（保存の後の反映は、まだ進めていない）。
        (status, env.manager.diagnostic_registry_snapshot().1)
    };
    let (_, (status, running)) = tokio::join!(saving, started);
    assert_eq!(status.state, CollectionState::Running);
    assert_eq!(status.run_id, Some(1));
    let names: Vec<_> = running.tags.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["t"]);
    assert!(env.manager.tag_map().get("fresh.g.t").is_some());
    assert_eq!(env.controller.status().state, CollectionState::Running);
    env.manager.shutdown().await;
}

/// 停止を保持できなければ、理由を分けた 409 で断り、設定も監査も変えない。
#[tokio::test]
async fn a_save_is_refused_while_the_stopped_state_cannot_be_held() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env_on_file_db(&dir.path().join("hub.sqlite3")).await;
    let package = line_package();
    let shown = confirm(&env, &package).await;
    let before = state(&env).await;
    let refused = async |error: &str| {
        let (status, body) = call(&env, false, confirmation(&shown), &package).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"], error, "{body}");
        assert_eq!(state(&env).await, before, "{error}");
    };

    let other = env.controller.try_hold_stopped().unwrap();
    refused("collection_busy").await;
    drop(other);

    // 構成が空だと開始はすぐ終わりうるので、構成の鍵を握って「開始中」で止めておく。
    let rebuilding = env.manager.lock_publication_update().await;
    let mut starting = std::pin::pin!(env.controller.start(RunMode::Configured));
    assert!(futures_util::poll!(starting.as_mut()).is_pending());
    assert_eq!(env.controller.status().state, CollectionState::Starting);
    refused("collection_running").await;
    drop(rebuilding);
    assert_eq!(starting.await.unwrap().state, CollectionState::Running);
    refused("collection_running").await;

    assert_eq!(env.controller.stop().await.state, CollectionState::Stopped);
    save(&env, &shown, &package).await;
    env.manager.shutdown().await;
}

/// ロックダウンしていなければ、収集中でも保存し、止めずに反映する。
#[tokio::test]
async fn an_unlocked_hub_saves_while_collecting() {
    let env = test_env_unlocked().await;
    env.controller.start(RunMode::Configured).await.unwrap();
    let package = line_package();
    let shown = confirm(&env, &package).await;
    save(&env, &shown, &package).await;
    let status = env.controller.status();
    assert_eq!(
        (status.state, status.run_id),
        (CollectionState::Running, Some(1))
    );
    let running = env.manager.diagnostic_registry_snapshot().1;
    assert_eq!(running.tags.len(), 1);
    env.manager.shutdown().await;
}

/// 未ロックダウンで受け付けた保存より先にロックダウンが確定したら、何も変えずに断る。
#[tokio::test]
async fn a_lock_down_committed_before_the_save_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env_on_file_db_with_lock(&dir.path().join("hub.sqlite3"), false).await;
    env.controller.start(RunMode::Configured).await.unwrap();
    let package = line_package();
    let shown = confirm(&env, &package).await;
    let before = state(&env).await;

    let mut writer = env.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let mut saving = std::pin::pin!(call(&env, false, confirmation(&shown), &package));
    // 保存のタスクは入口の判定の後にしか接続を取らないので、2 本目が使われれば取引の手前にいる。
    let detached = env.manager.detached();
    while detached.pending() == 0 || env.pool.size() as usize - env.pool.num_idle() < 2 {
        assert!(futures_util::poll!(saving.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    // プロセス内の値は未ロックダウンのまま（`lock_down` が DB を保存した直後と同じ）。
    sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, 'true')")
        .bind(crate::local_admin::KEY_LOCKED_DOWN)
        .execute(&mut *writer)
        .await
        .unwrap();
    writer.commit().await.unwrap();

    let (status, body) = saving.await;
    assert!(!env.local.is_locked_down());
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "collection_running", "{body}");
    assert_eq!(state(&env).await, before);
    env.manager.shutdown().await;
}

/// 秘密を持つ接続の種類は変えられない（保存済みの秘密が消えるため）。持たない接続は変えられる。
#[tokio::test]
async fn a_protocol_change_that_would_erase_a_secret_is_refused() {
    let env = test_env().await;
    let mut pg = postgres("pg");
    pg["settings"]["password"] = json!(PASSWORD);
    let (status, pg) = admin_post(&env.router, "/api/plc-connections", &env.admin_token, pg).await;
    assert_eq!(status, StatusCode::OK, "{pg}");
    let pg_id = pg["id"].as_i64().unwrap();
    let plain = package(json!([postgres("plain")]), json!([]), json!([]));
    let shown = confirm(&env, &plain).await;
    save(&env, &shown, &plain).await;

    let before = state(&env).await;
    let change = package(json!([modbus("plain"), modbus("pg")]), json!([]), json!([]));
    for (dry_run, expected) in [(true, None), (false, Some("unused"))] {
        let (status, body) = call(&env, dry_run, expected, &change).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], false, "{body}");
        let errors = body["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{body}");
        assert_eq!(errors[0]["kind"], "plcConnection", "{body}");
        assert_eq!(errors[0]["index"], 1, "{body}");
        assert_eq!(errors[0]["plcConnectionName"], "pg", "{body}");
        assert_eq!(errors[0]["fieldErrors"][0]["field"], "protocol", "{body}");
        assert_eq!(state(&env).await, before);
        assert_eq!(
            stored_password(&env.pool, pg_id).await.as_deref(),
            Some(PASSWORD)
        );
    }

    let change = package(json!([modbus("plain")]), json!([]), json!([]));
    let shown = confirm(&env, &change).await;
    save(&env, &shown, &change).await;
    let rows = RegistrySnapshot::load(&env.pool).await.unwrap();
    let plain = rows.connections.iter().find(|c| c.name == "plain").unwrap();
    assert_eq!(plain.protocol, "modbus-tcp");
}
