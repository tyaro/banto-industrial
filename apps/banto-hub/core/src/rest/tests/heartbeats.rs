use super::super::*;
use super::common::{admin_get, admin_post, issue_api_key, test_env, v1_get};
use tower::ServiceExt;

// --- #1502 段 1b（docs/hub/hub-heartbeat-write-design.md §6.2・U1）: `GET /api/heartbeats` ---

/// admin のセッションは生存信号のタグを全部（まだ書かれていないタグも null の行で）、API キーは
/// `write:{外部名}` をちょうど持つタグだけを読める。通常のタグは出ない。admin でないセッションは
/// 403、トークンが無ければ 401。
#[tokio::test]
async fn heartbeats_list_is_all_for_admin_and_scope_filtered_for_api_keys() {
    let env = test_env().await;
    let (router, token) = (&env.router, env.admin_token.as_str());
    let (status, conn) = admin_post(
        router,
        "/api/plc-connections",
        token,
        json!({ "protocol": "modbus-tcp", "name": "hb-line", "settings": { "host": "127.0.0.1", "port": 15101 } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{conn:?}");
    let (status, group) = admin_post(
        router,
        "/api/collection-groups",
        token,
        json!({ "name": "g", "plcConnectionId": conn["id"], "periodMs": 1000 }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group:?}");
    for (name, address, write_kind) in [
        ("alive1", "40001", "heartbeat"),
        ("alive2", "40002", "heartbeat"),
        ("level", "40003", "normal"),
    ] {
        let (status, tag) = admin_post(
            router,
            "/api/tags",
            token,
            json!({
                "name": name, "collectionGroupId": group["id"], "address": address,
                "dataType": "u16", "writable": true, "writeKind": write_kind,
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{tag:?}");
    }

    let (status, all) = admin_get(router, "/api/heartbeats", token).await;
    assert_eq!(status, StatusCode::OK, "{all:?}");
    let names: Vec<&str> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["externalName"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["hb-line.g.alive1", "hb-line.g.alive2"]);
    let row = &all[0];
    assert!(row["tagId"].as_i64().is_some());
    assert_eq!(row["okCount"], 0);
    assert_eq!(row["consecutiveFailures"], 0);
    // 今の送り先の種類(状態はこの送り先へ書いたものだけ、PR #1524 のレビュー P2)。
    assert_eq!(row["target"], "plc");
    for field in [
        "writer",
        "firstOkAt",
        "lastOkAt",
        "lastValue",
        "lastFailure",
        "secondsSinceLastOk",
    ] {
        assert!(row[field].is_null(), "{field}: {row}");
    }

    let (status, scoped) = super::common::legacy_api_key(
        &env.pool,
        "scada",
        &["read", "write:hb-line.g.alive2", "write:hb-line.g.level"],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{scoped:?}");
    let (status, seen) = v1_get(router, scoped["key"].as_str().unwrap(), "/api/heartbeats").await;
    assert_eq!(status, StatusCode::OK, "{seen:?}");
    let names: Vec<&str> = seen
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["externalName"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["hb-line.g.alive2"]);

    let (status, reader) = super::common::legacy_api_key(&env.pool, "reader", &["read"]).await;
    assert_eq!(status, StatusCode::CREATED, "{reader:?}");
    let (status, none) = v1_get(router, reader["key"].as_str().unwrap(), "/api/heartbeats").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none, json!([]));
    let (status, fresh) = issue_api_key(router, token, "fresh", &[]).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, visible) = v1_get(router, fresh["key"].as_str().unwrap(), "/api/heartbeats").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(visible, all);

    let (status, _) = admin_get(router, "/api/heartbeats", &env.viewer_token).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = v1_get(router, "bh_ZZZZZZZZ_unknown", "/api/heartbeats").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let response = router
        .clone()
        .oneshot(
            axum::http::Request::get("/api/heartbeats")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let path = format!("/api/collection-groups/{}/publication", group["id"]);
    let (status, _) = super::common::admin_put(
        router,
        &path,
        token,
        json!({"rest":false,"grpc":true,"mcp":true,"mqtt":true,"opcua":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        v1_get(router, scoped["key"].as_str().unwrap(), "/api/heartbeats")
            .await
            .1,
        json!([])
    );
    assert_eq!(admin_get(router, "/api/heartbeats", token).await.1, all);

    // 公開停止後も write スコープが足りなければ、存在の照合より前に拒否する。
    for (url, body) in [
        ("/api/v1/values/hb-line.g.alive2", json!({"v":1})),
        (
            "/api/v1/values/batch",
            json!({"writes":[{"tag":"hb-line.g.alive2","v":1}]}),
        ),
        (
            "/api/v1/values/sequence",
            json!({"writes":[{"tag":"hb-line.g.alive2","v":1}]}),
        ),
        (
            "/api/v1/values/write-together",
            json!({"writes":[{"tag":"hb-line.g.alive2","v":1}]}),
        ),
    ] {
        let (status, result) = admin_post(router, url, reader["key"].as_str().unwrap(), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{result}");
        assert_eq!(result["error"], "missing_write_scope");
    }
}
