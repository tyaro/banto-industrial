//! 段 1a: 公開設定の管理 API。外部の経路への適用は後続の段で確かめる。

use super::common::*;
use crate::db::Db;
use crate::hub::Route;
use crate::users::{Role, UsersService};
use axum::http::StatusCode;
use serde_json::{json, Value};

fn routes(rest: bool, mqtt: bool) -> Value {
    json!({"opcua": true, "rest": rest, "grpc": true, "mcp": true, "mqtt": mqtt})
}

async fn fixture(env: &TestEnv) -> String {
    seed_scope_fixture(&env.router, &env.admin_token).await;
    let id = env
        .manager
        .tag_map()
        .get("line1.fast.temp01")
        .unwrap()
        .ids
        .1;
    let (status, body) = admin_post(
        &env.router, "/api/tags", &env.admin_token,
        json!({"name":"output", "address":"40005", "dataType":"i16", "collectionGroupId":id, "writable": true}),
    ).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    format!("/api/collection-groups/{id}/publication")
}

#[tokio::test]
async fn editor_replaces_publication_once_without_rebuilding_the_collection() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let (status, original) = admin_get(&env.router, &path, &env.viewer_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(original["configured"], routes(true, true));
    assert_eq!(original["tagCount"], 3);
    assert_eq!(original["writableTagCount"], 1);

    UsersService::new(Db::Sqlite(env.pool.clone()))
        .create_user("editor1", "password123", "編集者", Role::Editor)
        .await
        .unwrap();
    let (status, login) = admin_post(
        &env.router,
        "/api/auth/login",
        &env.admin_token,
        json!({"username":"editor1","password":"password123"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let editor = login["token"].as_str().unwrap();

    let before = env.manager.revision();
    let running = env.manager.running_revision();
    let epoch = env.manager.write_target_epoch();
    let mut revisions = env.manager.subscribe_revision();
    let requested = routes(false, false);
    let (status, saved) = admin_put(&env.router, &path, editor, requested.clone()).await;
    assert_eq!(status, StatusCode::OK, "{saved:?}");
    assert_eq!(saved["configured"], requested);
    assert_eq!(
        saved["filtersApplied"],
        json!({"opcua":false,"rest":false,"grpc":false,"mcp":false,"mqtt":false})
    );
    assert_eq!(admin_get(&env.router, &path, editor).await.1, saved);
    assert_eq!(*revisions.borrow_and_update(), before + 1);
    assert_eq!(env.manager.running_revision(), running);
    assert_eq!(env.manager.write_target_epoch(), epoch);
    assert!(env.manager.tag_map().get("line1.fast.output").is_some());
    assert!(env
        .manager
        .published(Route::Rest)
        .get("line1.fast.output")
        .is_none());
    assert!(env
        .manager
        .published(Route::Mqtt)
        .get("line1.fast.output")
        .is_none());
    assert!(env
        .manager
        .published(Route::Mcp)
        .get("line1.fast.output")
        .is_some());

    // 同じ PUT は監査・通知・版を増やさない。
    assert_eq!(
        admin_put(&env.router, &path, editor, requested.clone())
            .await
            .1,
        saved
    );
    assert_eq!(env.manager.revision(), before + 1);
    assert!(!revisions.has_changed().unwrap());
    let rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT actor_username, entity_id, detail FROM audit_log WHERE resource='group_publication' AND result='ok'",
    ).fetch_all(&env.pool).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "editor1");
    assert_eq!(rows[0].1, saved["groupId"].to_string());
    let detail: Value = serde_json::from_str(&rows[0].2).unwrap();
    assert_eq!(detail["before"], original["configured"]);
    assert_eq!(detail["after"], requested);
    assert_eq!(detail["changedRoutes"], json!(["rest", "mqtt"]));
    assert_eq!(detail["tagCount"], 3);
    assert_eq!(detail["writableTagCount"], 1);

    assert_eq!(
        admin_put(&env.router, &path, editor, routes(true, true))
            .await
            .1,
        original
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM hub_group_publication")
            .fetch_one(&env.pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(env.manager.revision(), before + 2);
}

#[tokio::test]
async fn publication_requires_a_session_and_all_five_routes() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let before = env.manager.revision();
    let (status, issued) =
        issue_api_key(&env.router, &env.admin_token, "admin-api", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    for token in ["expired", issued["key"].as_str().unwrap()] {
        assert_eq!(
            admin_get(&env.router, &path, token).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            admin_put(&env.router, &path, token, routes(false, false))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        admin_put(&env.router, &path, &env.viewer_token, routes(false, false))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let mut extra = routes(false, false);
    extra["ws"] = json!(false);
    for invalid in [json!({"rest":false}), extra] {
        assert_eq!(
            admin_put(&env.router, &path, &env.admin_token, invalid)
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let missing = "/api/collection-groups/99999/publication";
    assert_eq!(
        admin_get(&env.router, missing, &env.admin_token).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        admin_put(&env.router, missing, &env.admin_token, routes(false, false))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(env.manager.revision(), before);
    assert_eq!(
        admin_get(&env.router, &path, &env.admin_token).await.1["configured"],
        routes(true, true)
    );
}

#[tokio::test]
async fn publication_and_audit_roll_back_together() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let before = env.manager.revision();
    sqlx::query(
        "CREATE TRIGGER fail_publication BEFORE INSERT ON audit_log
        WHEN NEW.resource = 'group_publication' BEGIN SELECT RAISE(ABORT,'test'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    let (status, _) = admin_put(&env.router, &path, &env.admin_token, routes(false, false)).await;
    assert!(status.is_server_error(), "{status}");
    assert_eq!(env.manager.revision(), before);
    assert!(env
        .manager
        .published(Route::Rest)
        .get("line1.fast.output")
        .is_some());
    assert_eq!(
        admin_get(&env.router, &path, &env.admin_token).await.1["configured"],
        routes(true, true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_publication_updates_preserve_commit_order_and_delete_leaves_no_orphans() {
    let dir = tempfile::tempdir().unwrap();
    let env = test_env_on_file_db(&dir.path().join("registry.sqlite3")).await;
    let path = fixture(&env).await;
    let before = env.manager.revision();
    let put = |settings| admin_put(&env.router, &path, &env.admin_token, settings);
    let (a, b) = tokio::join!(put(routes(false, true)), put(routes(true, false)));
    assert_eq!(a.0, StatusCode::OK);
    assert_eq!(b.0, StatusCode::OK);
    assert_eq!(env.manager.revision(), before + 2);
    let saved = admin_get(&env.router, &path, &env.admin_token).await.1;
    assert!(saved == a.1 || saved == b.1);
    for (route, name) in [(Route::Rest, "rest"), (Route::Mqtt, "mqtt")] {
        assert_eq!(
            env.manager
                .published(route)
                .get("line1.fast.output")
                .is_some(),
            saved["configured"][name]
        );
    }
    let group_path = path.strip_suffix("/publication").unwrap();
    let (put_result, delete_result) = tokio::join!(
        put(routes(false, false)),
        admin_delete(&env.router, group_path, &env.admin_token)
    );
    assert_eq!(delete_result.0, StatusCode::NO_CONTENT, "{delete_result:?}");
    assert!(
        matches!(put_result.0, StatusCode::OK | StatusCode::NOT_FOUND),
        "{put_result:?}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM hub_group_publication")
            .fetch_one(&env.pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        admin_get(&env.router, &path, &env.admin_token).await.0,
        StatusCode::NOT_FOUND
    );
}
