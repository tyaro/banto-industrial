//! 公開設定の管理 API と外部経路への適用。

use super::common::*;
use crate::db::Db;
use crate::hub::Route;
use crate::users::{Role, UsersService};
use axum::http::StatusCode;
use serde_json::{json, Value};

fn routes(rest: bool, mqtt: bool) -> Value {
    json!({"opcua": true, "rest": rest, "grpc": true, "mcp": true, "mqtt": mqtt})
}

#[tokio::test]
async fn mqtt_retain_pending_survives_rename_broker_change_and_repeated_visibility_changes() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let group = env
        .manager
        .tag_map()
        .get("line1.fast.temp01")
        .unwrap()
        .ids
        .1;
    sqlx::raw_sql(
        "INSERT OR REPLACE INTO settings(key, value) VALUES
         ('mqtt.enabled', 'true'), ('mqtt.host', 'current'), ('mqtt.prefix', 'hub');",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO hub_mqtt_retained_topics(host, port, prefix, topic, group_id) VALUES
         ('current', 1883, 'hub', 'hub/line1/fast/temp01', ?),
         ('former', 1883, 'hub', 'hub/line1/fast/temp01', ?)",
    )
    .bind(group)
    .bind(group)
    .execute(&env.pool)
    .await
    .unwrap();
    let put = async |mqtt: bool| {
        let (status, body) =
            admin_put(&env.router, &path, &env.admin_token, routes(true, mqtt)).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        body
    };
    let pending = async || {
        let (status, body) =
            admin_get(&env.router, "/api/mqtt-retain-deletions", &env.admin_token).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        body["deletions"].as_array().unwrap().clone()
    };
    let hidden = put(false).await;
    assert_eq!(hidden["mqttRetainedDeletionCount"], 2);
    assert_eq!(hidden["mqttRetainedUnavailableCount"], 1);
    let first = pending().await;
    let current_id = first[0]["id"].as_i64().unwrap();
    assert_eq!(first[0]["currentDestination"], true);
    assert_eq!(first[1]["currentDestination"], false);
    let open = put(true).await;
    assert_eq!(open["mqttRetainedDeletionCount"], 1);
    assert_eq!(put(false).await["mqttRetainedDeletionCount"], 2);
    let second = pending().await;
    let new_current_id = second[1]["id"].as_i64().unwrap();
    assert!(new_current_id > current_id);
    // 古い試行を指す PUBACK は公開し直した後の削除待ちには届かない。
    let obsolete_ack = sqlx::query(
        "DELETE FROM hub_mqtt_retained_topics WHERE id = ? AND pending_since IS NOT NULL",
    )
    .bind(current_id)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(obsolete_ack.rows_affected(), 0);
    let discard = async |id: i64, confirm: bool| {
        admin_post(
            &env.router,
            &format!("/api/mqtt-retain-deletions/{id}/discard"),
            &env.admin_token,
            json!({"confirm":confirm}),
        )
        .await
        .0
    };
    assert_eq!(discard(new_current_id, true).await, StatusCode::CONFLICT);
    let former_id = second[0]["id"].as_i64().unwrap();
    assert_eq!(
        discard(former_id, false).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(discard(former_id, true).await, StatusCode::NO_CONTENT);

    sqlx::query("UPDATE collection_groups SET name = 'renamed' WHERE id = ?")
        .bind(group)
        .execute(&env.pool)
        .await
        .unwrap();
    env.manager
        .commit_catalog(
            &banto_collect::RegistrySnapshot::load(&env.pool)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put(true).await["mqttRetainedDeletionCount"], 1);
    let renamed = pending().await;
    assert_eq!(renamed[0]["topic"], "hub/line1/fast/temp01");
    assert_eq!(renamed[0]["id"], new_current_id);
    env.manager
        .collection_groups()
        .cascade_delete(group)
        .await
        .unwrap();
    env.manager
        .commit_catalog(
            &banto_collect::RegistrySnapshot::load(&env.pool)
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pending().await, renamed);
}

#[tokio::test]
async fn mqtt_retain_upgrade_registers_stopped_groups_on_the_saved_broker_only_once() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let (status, body) = admin_put(&env.router, &path, &env.admin_token, routes(true, false)).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    sqlx::raw_sql(
        "DELETE FROM settings WHERE key = 'mqtt.retained_inventory_initialized';
         INSERT OR REPLACE INTO settings(key,value) VALUES
         ('mqtt.enabled','false'), ('mqtt.host','prior'), ('mqtt.port','1800'), ('mqtt.prefix','old');",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    let reload = async || {
        env.manager
            .commit_catalog(
                &banto_collect::RegistrySnapshot::load(&env.pool)
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
    };
    reload().await;
    let (status, group) = admin_get(&env.router, &path, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(group["tagCount"], 3);
    assert_eq!(group["mqttRetainedDeletionCount"], 3);
    assert_eq!(group["mqttRetainedUnavailableCount"], 3);
    sqlx::query("UPDATE settings SET value = 'new' WHERE key = 'mqtt.prefix'")
        .execute(&env.pool)
        .await
        .unwrap();
    reload().await;
    let (_, listed) = admin_get(&env.router, "/api/mqtt-retain-deletions", &env.admin_token).await;
    let rows = listed["deletions"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row["host"] == "prior"
        && row["port"] == 1800
        && row["topic"].as_str().unwrap().starts_with("old/")));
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
    assert_eq!(saved["writeFiltersApplied"], json!(["rest", "grpc", "mcp"]));
    assert_eq!(
        saved["filtersApplied"],
        json!({"opcua":true,"rest":true,"grpc":true,"mcp":true,"mqtt":true})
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

#[tokio::test]
async fn rest_publication_hides_names_values_and_events_but_not_from_sessions() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let (_, issued) = issue_api_key(&env.router, &env.admin_token, "read", &["read"]).await;
    let key = issued["key"].as_str().unwrap();
    let catalog = env.manager.tag_map();
    let hidden = catalog.get("line1.fast.temp01").unwrap();
    let shown = catalog.get("line2.slow.press01").unwrap();
    for entry in [shown, hidden] {
        sqlx::query("INSERT INTO collect_events(ts,kind,tag_key,value,detail) VALUES (1,'threshold_entered',?,42,'line1.fast.temp01')")
            .bind(&entry.tag_key).execute(&env.pool).await.unwrap();
    }
    assert_eq!(
        admin_put(&env.router, &path, &env.admin_token, routes(false, true))
            .await
            .0,
        StatusCode::OK
    );
    let filtered = env.manager.rest_catalog(true);
    assert_eq!(filtered.as_map().len(), 1);
    assert!(!filtered.as_map().is_empty());
    for name in ["tags", "values"] {
        let url = format!("/api/v1/{name}");
        let (status, body) = v1_get(&env.router, key, &url).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body[name].as_array().unwrap().len(), 1);
        assert!(body.to_string().contains("line2.slow.press01"));
        assert!(!body.to_string().contains("line1.fast"));
        assert_eq!(
            v1_get(&env.router, &env.admin_token, &url).await.1[name]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }
    for suffix in ["", "/read-now"] {
        let url = format!("/api/v1/values/line1.fast.temp01{suffix}");
        assert_eq!(
            v1_get(&env.router, key, &url).await.0,
            StatusCode::NOT_FOUND
        );
    }
    let (status, body) = v1_get(
        &env.router,
        key,
        "/api/v1/values?tags=line2.slow.press01,line1.fast.temp01",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        json!({"error":"unknown_tag","tags":["line1.fast.temp01"]})
    );
    let (_, events) = v1_get(&env.router, key, "/api/v1/events?limit=1").await;
    assert_eq!(events["events"].as_array().unwrap().len(), 1);
    assert_eq!(events["events"][0]["tag_key"], shown.tag_key);
    assert!(!events.to_string().contains("line1.fast"));
    assert!(v1_get(&env.router, &env.admin_token, "/api/v1/events")
        .await
        .1
        .to_string()
        .contains("line1.fast"));
}

#[tokio::test]
async fn live_subscription_drops_hidden_ids_and_refeeds_unchanged_values_after_republish() {
    use crate::subscribe_core::{self, Mode, Subscription, TagPattern};
    let env = test_env().await;
    let path = fixture(&env).await;
    let tag = "line1.fast.temp01";
    let id = env.manager.tag_map().get(tag).unwrap().ids.2;
    let store = env.manager.server_store();
    for pattern in [
        TagPattern::All,
        TagPattern::Ids([id].into()),
        TagPattern::Exact(tag.to_string()),
    ] {
        let mut sub = Subscription {
            patterns: vec![pattern],
            mode: Mode::OnChange,
            last: Default::default(),
            next_due_ms: 0,
        };
        let tick = |sub: &mut Subscription| {
            subscribe_core::evaluate(
                sub,
                env.manager.rest_catalog(true).as_map(),
                None,
                &store,
                100,
                None,
            )
        };
        assert!(tick(&mut sub).unwrap().iter().any(|v| v.id == id));
        assert_eq!(
            admin_put(&env.router, &path, &env.admin_token, routes(false, true))
                .await
                .0,
            StatusCode::OK
        );
        assert!(tick(&mut sub).is_none());
        assert!(!sub.last.contains_key(tag));
        assert_eq!(
            admin_put(&env.router, &path, &env.admin_token, routes(true, true))
                .await
                .0,
            StatusCode::OK
        );
        assert!(tick(&mut sub).unwrap().iter().any(|v| v.id == id));
        assert!(tick(&mut sub).is_none());
    }
}

#[tokio::test]
async fn publication_activity_is_route_wide_and_a_stale_confirmation_cannot_overwrite_a_change() {
    let env = test_env().await;
    let path = fixture(&env).await;
    let status = async || admin_get(&env.router, &path, &env.viewer_token).await.1;
    let initial = status().await;
    assert_eq!(initial["activity"]["websocketSubscriptions"], 0);
    assert_eq!(initial["activity"]["grpcSubscriptions"], 0);
    assert_eq!(initial["activity"]["restRecentKeys"]["count"], 0);
    assert_eq!(initial["activity"]["mqttConnected"], false);
    assert_eq!(initial["activity"]["grpcRunning"], false);
    let (_, issued) = issue_api_key(&env.router, &env.admin_token, "reader", &["read"]).await;
    let key = issued["key"].as_str().unwrap();
    for url in ["/api/v1/tags", "/api/v1/values"] {
        assert_eq!(v1_get(&env.router, key, url).await.0, StatusCode::OK);
    }
    {
        let activity = &env.manager.publication_activity;
        let mut ws = activity.websocket.track(1);
        ws.set(2);
        ws.set(2);
        let _grpc = activity.grpc.track(1);
        let now = &status().await["activity"];
        assert_eq!(now["websocketSubscriptions"], 2);
        assert_eq!(now["grpcSubscriptions"], 1);
        assert_eq!(now["restRecentKeys"]["count"], 1);
        assert_eq!(now["mcpRecentKeys"]["count"], 0);
    }
    let expected = json!({"configured":initial["configured"],"tagCount":3,"writableTagCount":1});
    let save = async |before: &Value, after: Value| {
        let mut request = session_request("PUT", &path, Some(&env.admin_token), Some(after));
        request.headers_mut().insert(
            "x-banto-expected-publication",
            before.to_string().parse().unwrap(),
        );
        session_call(&env.router, request).await.0
    };
    assert_eq!(save(&expected, routes(false, true)).await, StatusCode::OK);
    let rev = env.manager.revision();
    assert_eq!(
        save(&expected, routes(true, false)).await,
        StatusCode::CONFLICT
    );
    let mut wrong_count = expected;
    wrong_count["configured"] = routes(false, true);
    wrong_count["tagCount"] = json!(2);
    assert_eq!(
        save(&wrong_count, routes(true, true)).await,
        StatusCode::CONFLICT
    );
    let final_state = status().await;
    assert_eq!(final_state["configured"], routes(false, true));
    assert_eq!(final_state["activity"]["websocketSubscriptions"], 0);
    assert_eq!(final_state["activity"]["grpcSubscriptions"], 0);
    assert_eq!(env.manager.revision(), rev);
}
