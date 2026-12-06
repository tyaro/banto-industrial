//! `/api/tag-integration/*` の REST の経路（権限・監査・`409`・`422`・`404`・タグの
//! 削除との連動）。検証の総当たりは `crate::tag_integration` のテスト。

use crate::display_groups::tests::seed_tags;
use crate::rest::tests::router_with_role_tokens_and_pool;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn send(
    router: &Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("X-Banto-Client", "banto")
        .header("Authorization", format!("Bearer {token}"));
    let body = match body {
        Some(value) => {
            builder = builder.header("Content-Type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

/// `audit_log` の (action, result, origin, detail) を古い順に。
async fn audit_rows(pool: &sqlx::SqlitePool) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT action, result, origin, detail FROM audit_log \
         WHERE resource = 'tag_integration' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// 一巡: viewer は読めて書けない（403 + `denied`）、editor は保存できる（成功だけ
/// 監査）、古い版は `409`、不正な組み合わせは `422`、存在しないタグは `404`。設定の
/// 無いタグは `kind: "none"`・`revision: 0`。タグを消すと一覧からも消える。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_integration_routes_rbac_audit_conflict_and_cascade() {
    let (router, _admin, editor, viewer, pool) = router_with_role_tokens_and_pool().await;
    let (_tags, ids) = seed_tags(&pool, 2).await;
    let path = format!("/api/tag-integration/{}", ids[0]);

    let (status, unset) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::OK, "{unset}");
    assert_eq!(
        unset,
        json!({ "tagId": ids[0], "kind": "none", "ringSize": null, "rateUnit": null, "revision": 0 })
    );
    let (status, list) = send(&router, "GET", "/api/tag-integration", &viewer, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!([]));

    let body = json!({ "kind": "ringCounter", "ringSize": 1000.0, "expectedRevision": 0 });
    let (status, _) = send(&router, "PUT", &path, &viewer, Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, saved) = send(&router, "PUT", &path, &editor, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["kind"], "ringCounter");
    assert_eq!(saved["ringSize"], 1000.0);
    assert_eq!(saved["revision"], 1);

    // 読んだ応答を rate に直して送り返す形（`tagId`/`revision` は無視）。
    let mut echo = saved.clone();
    echo["kind"] = json!("rate");
    echo["ringSize"] = Value::Null;
    echo["rateUnit"] = json!("perHour");
    echo["expectedRevision"] = saved["revision"].clone();
    let (status, echoed) = send(&router, "PUT", &path, &editor, Some(echo)).await;
    assert_eq!(status, StatusCode::OK, "{echoed}");
    assert_eq!(echoed["revision"], 2);
    assert_eq!(echoed["rateUnit"], "perHour");

    // 古い版は 409（本文は検証エラーの形）。
    let (status, conflict) = send(
        &router,
        "PUT",
        &path,
        &editor,
        Some(json!({ "kind": "none", "expectedRevision": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["kind"], "validation");
    assert_eq!(conflict["field_errors"][0]["field"], "expectedRevision");
    let (_, reread) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(reread, echoed);

    // 不正な組み合わせは 422。
    let (status, invalid) = send(
        &router,
        "PUT",
        &path,
        &editor,
        Some(json!({ "kind": "ringCounter", "ringSize": 0.0, "expectedRevision": 2 })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
    assert_eq!(invalid["field_errors"][0]["field"], "ringSize");

    // 存在しないタグは 404。
    let (status, _) = send(&router, "GET", "/api/tag-integration/999999", &viewer, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(
        &router,
        "PUT",
        "/api/tag-integration/999999",
        &editor,
        Some(json!({ "kind": "none" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (_, list) = send(&router, "GET", "/api/tag-integration", &viewer, None).await;
    assert_eq!(list, json!([echoed]));

    // タグを消すと、設定も消える。
    let (status, _) = send(
        &router,
        "DELETE",
        &format!("/api/tags/{}", ids[0]),
        &editor,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = send(&router, "GET", "/api/tag-integration", &viewer, None).await;
    assert_eq!(list, json!([]));

    // 監査: 拒否 1 件と成功した保存 2 件だけ。
    let rows = audit_rows(&pool).await;
    let actions: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|(action, result, origin, _)| (action.as_str(), result.as_str(), origin.as_str()))
        .collect();
    assert_eq!(
        actions,
        [
            ("denied", "denied", "rest"),
            ("update", "ok", "rest"),
            ("update", "ok", "rest"),
        ]
    );
    let detail: Value = serde_json::from_str(rows[2].3.as_deref().unwrap()).unwrap();
    assert_eq!(
        detail,
        json!({ "name": "tag0", "kind": "rate", "ringSize": null, "rateUnit": "perHour" })
    );
}

/// 契約（owner review P2）: 積算の設定のあるタグを `PUT /api/tags/{id}` で bool へ
/// 変えると 422（`dataType`）で、型は変わらない。設定を `none` にすれば変えられる。
/// 設定を保ったまま数値型のまま他の項目を変えるのは通る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tag_update_to_bool_is_refused_while_an_integration_is_set() {
    let (router, _admin, editor, _viewer, pool) = router_with_role_tokens_and_pool().await;
    let (_tags, ids) = seed_tags(&pool, 1).await;
    let tag_path = format!("/api/tags/{}", ids[0]);
    let int_path = format!("/api/tag-integration/{}", ids[0]);

    let (status, saved) = send(
        &router,
        "PUT",
        &int_path,
        &editor,
        Some(json!({ "kind": "ringCounter", "ringSize": 1000.0, "expectedRevision": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    let (_, tag) = send(&router, "GET", &tag_path, &editor, None).await;
    let body_with = |data_type: &str, decimals: i64| {
        json!({
            "name": tag["name"], "collectionGroupId": tag["collectionGroupId"],
            "address": tag["address"], "dataType": data_type,
            "decimals": decimals, "enabled": true
        })
    };
    // 数値型のまま他の項目を変えるのは通る。
    let (status, ok) = send(
        &router,
        "PUT",
        &tag_path,
        &editor,
        Some(body_with("u16", 1)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ok}");

    for dt in ["bit", "bool"] {
        let (status, err) = send(&router, "PUT", &tag_path, &editor, Some(body_with(dt, 1))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{dt}: {err}");
        assert_eq!(err["field_errors"][0]["field"], "dataType", "{err}");
    }
    let (_, reread) = send(&router, "GET", &tag_path, &editor, None).await;
    assert_eq!(reread["dataType"], "u16", "{reread}");

    // 積算を「なし」にすれば型を変えられる（アドレスの検証は banto-tags 側）。
    let (status, _) = send(
        &router,
        "PUT",
        &int_path,
        &editor,
        Some(json!({ "kind": "none", "expectedRevision": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, changed) = send(
        &router,
        "PUT",
        &tag_path,
        &editor,
        Some(body_with("bit", 0)),
    )
    .await;
    // 通るか（OK）、banto-tags の別の検証（アドレスなど）で断られるかで、
    // 積算のガードの文言ではない。
    assert!(!changed.to_string().contains("積算"), "{status} {changed}");
}
