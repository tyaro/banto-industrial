//! 構成パッケージの書き出しが読む口（docs/simple-tag-setup-design.md §4.4）。

use super::super::*;
use super::common::{admin_get, admin_post, seed_scope_fixture, test_env};

const PATH: &str = "/api/config-package/registry";
const PASSWORD: &str = "s3cret-config-package";

/// 設定は一覧の口と同じ形・同じ順で、秘密の値を返さず、印のあるタグを理由つきで返す。
#[tokio::test]
async fn the_registry_matches_the_lists_and_names_the_blocked_tags() {
    let env = test_env().await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    let (status, pg) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({ "name": "pg", "protocol": "postgres", "settings": { "host": "127.0.0.1",
            "port": 1, "database": "erp", "username": "reader", "password": PASSWORD } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pg}");
    for (sql, count) in [
        ("UPDATE tags SET address = '30001' WHERE name = 'temp01'", 1),
        ("UPDATE tags SET address = 'bad' WHERE name = 'press01'", 1),
    ] {
        let done = sqlx::query(sql).execute(&env.pool).await.unwrap();
        assert_eq!(done.rows_affected(), count, "{sql}");
    }

    let (status, body) = admin_get(&env.router, PATH, &env.viewer_token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (key, list) in [
        ("plcConnections", "/api/plc-connections"),
        ("collectionGroups", "/api/collection-groups"),
        ("tags", "/api/tags"),
    ] {
        let (status, rows) = admin_get(&env.router, list, &env.viewer_token).await;
        assert_eq!(status, StatusCode::OK, "{rows}");
        assert!(rows.as_array().unwrap().len() > 1, "{rows}");
        assert_eq!(body[key], rows, "{key}");
    }

    let shown = body["plcConnections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|conn| conn["name"] == "pg")
        .unwrap();
    assert_eq!(shown["settings"]["password"], json!({ "$secret": "set" }));
    let stored: String = sqlx::query_scalar(
        "SELECT json_extract(settings, '$.password.\"$secret\"') \
             FROM plc_connections WHERE name = 'pg'",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let text = body.to_string();
    assert!(!text.contains(PASSWORD) && !text.contains(&stored));

    let tag = |name: &str| {
        let tags = body["tags"].as_array().unwrap();
        tags.iter().find(|tag| tag["name"] == name).unwrap().clone()
    };
    let blocked = |name: &str, connection: &str, group: &str, reason: &str| {
        json!({ "id": tag(name)["id"], "name": name, "groupId": tag(name)["collectionGroupId"],
            "connectionName": connection, "groupName": group, "reason": reason })
    };
    assert_eq!(
        body["blockedReadOnlyTags"],
        json!([
            blocked("temp02", "line1", "fast", "clearable"),
            blocked("press01", "line2", "slow", "unknown"),
        ])
    );

    let (status, _) = admin_get(&env.router, PATH, "bogus").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
