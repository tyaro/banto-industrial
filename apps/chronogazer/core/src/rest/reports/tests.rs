//! `/api/reports/*` の REST の経路（権限・監査・`409`・`422`・`404`・写し・タグの削除の
//! 拒否）。検証の総当たりは `crate::reports` のテスト。

use crate::reports::tests::fixture_on;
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
         WHERE resource = 'reports' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// 一巡: viewer は読めて書けない（403 + `denied`）、editor は作成・更新・写し・削除ができ
/// （成功だけ監査）、古い版は `409`、検証エラーは `422` でどの項目か分かるパス、無い帳票は
/// `404`。帳票が使うタグの `DELETE /api/tags/{id}` は断られ、帳票の名前が並ぶ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_routes_rbac_audit_conflict_copy_and_tag_refusal() {
    let (router, _admin, editor, viewer, pool) = router_with_role_tokens_and_pool().await;
    let f = fixture_on(pool.clone()).await;
    let body = json!({
        "name": "日報1",
        "kind": "daily",
        "stampLabels": ["担当", "承認"],
        "pages": [{ "items": [
            { "tagId": f.numeric, "aggregation": "average" },
            { "tagId": f.rate, "aggregation": "integral", "unit": "m3" },
        ] }],
    });

    // viewer は書けない（403、`denied` を監査）。
    let (status, _) = send(&router, "POST", "/api/reports", &viewer, Some(body.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // editor は作れる。
    let (status, created) = send(&router, "POST", "/api/reports", &editor, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_i64().unwrap();
    assert_eq!(created["revision"], 1);
    assert_eq!(created["pages"][0]["items"][1]["tailSum"], true);
    assert_eq!(created["pages"][0]["items"][0]["tailSum"], false);

    // viewer は読める。
    let (status, list) = send(&router, "GET", "/api/reports", &viewer, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["name"], "日報1");
    assert_eq!(list[0]["itemCount"], 2);
    let path = format!("/api/reports/{id}");
    let (status, one) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one, created);
    let (status, _) = send(&router, "GET", "/api/reports/9999", &viewer, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 検証エラーは 422、どの項目か分かる field。積算の設定が none のタグは積算に選べない。
    let mut bad = created.clone();
    bad["pages"][0]["items"][0]["aggregation"] = json!("integral");
    bad["pages"][0]["items"][0]["unit"] = json!("m3");
    bad["expectedRevision"] = created["revision"].clone();
    let (status, err) = send(&router, "PUT", &path, &editor, Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["kind"], "validation");
    assert_eq!(
        err["field_errors"][0]["field"],
        "pages[0].items[0].aggregation"
    );

    // 更新（読んだ応答をそのまま送り返す）。viewer は 403。
    let mut edit = created.clone();
    edit["name"] = json!("日報1改");
    edit["expectedRevision"] = created["revision"].clone();
    let (status, _) = send(&router, "PUT", &path, &viewer, Some(edit.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, updated) = send(&router, "PUT", &path, &editor, Some(edit.clone())).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["revision"], 2);
    // 古い版は 409、本文は `expectedRevision` の検証エラー。
    edit["name"] = json!("古い版");
    let (status, conflict) = send(&router, "PUT", &path, &editor, Some(edit)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["kind"], "validation");
    assert_eq!(conflict["field_errors"][0]["field"], "expectedRevision");
    let (_, reread) = send(&router, "GET", &path, &editor, None).await;
    assert_eq!(reread, updated);
    // 版を付けない更新（`null`・欠落）は断られ、帳票は変わらない。
    let mut nover = updated.clone();
    nover["name"] = json!("版なし");
    nover["expectedRevision"] = serde_json::Value::Null;
    let (status, refused) = send(&router, "PUT", &path, &editor, Some(nover.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["field_errors"][0]["field"], "expectedRevision");
    nover.as_object_mut().unwrap().remove("expectedRevision");
    let (status, _) = send(&router, "PUT", &path, &editor, Some(nover)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, reread) = send(&router, "GET", &path, &editor, None).await;
    assert_eq!(reread, updated);

    // 写し（viewer は 403、同名は 422）。
    let dup = format!("{path}/duplicate");
    let (status, _) = send(
        &router,
        "POST",
        &dup,
        &viewer,
        Some(json!({ "name": "写し" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, err) = send(
        &router,
        "POST",
        &dup,
        &editor,
        Some(json!({ "name": "日報1改" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(err["field_errors"][0]["field"], "name");
    let (status, copy) = send(
        &router,
        "POST",
        &dup,
        &editor,
        Some(json!({ "name": "写し" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    assert_ne!(copy["id"], updated["id"]);
    assert_eq!(copy["revision"], 1);
    assert_eq!(copy["pages"], updated["pages"]);
    let (status, _) = send(
        &router,
        "POST",
        "/api/reports/9999/duplicate",
        &editor,
        Some(json!({ "name": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 帳票が使うタグは `DELETE /api/tags/{id}` で断られ、帳票の名前が並ぶ。
    let (status, refused) = send(
        &router,
        "DELETE",
        &format!("/api/tags/{}", f.numeric),
        &editor,
        None,
    )
    .await;
    assert!(status.is_client_error(), "{status}");
    let message = refused["field_errors"][0]["message"].as_str().unwrap();
    assert_eq!(refused["field_errors"][0]["field"], "reports");
    assert!(message.contains("「写し」「日報1改」"), "{message}");

    // 削除（viewer は 403、再度は 404）。
    let (status, _) = send(&router, "DELETE", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(&router, "DELETE", &path, &editor, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&router, "DELETE", &path, &editor, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 監査: 拒否（POST・PUT・duplicate・DELETE の viewer）と、成功した書き込みだけ。
    let rows = audit_rows(&pool).await;
    let summary: Vec<(&str, &str)> = rows
        .iter()
        .map(|(action, result, _, _)| (action.as_str(), result.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            ("denied", "denied"),
            ("create", "ok"),
            ("denied", "denied"),
            ("update", "ok"),
            ("denied", "denied"),
            ("create", "ok"),
            ("denied", "denied"),
            ("delete", "ok"),
        ]
        .map(|(a, r)| (a, r))
    );
    assert!(rows.iter().all(|(_, _, origin, _)| origin == "rest"));
    let copied: Value = serde_json::from_str(rows[5].3.as_deref().unwrap()).unwrap();
    assert_eq!(copied["copiedFrom"], id);
    assert_eq!(copied["items"], 2);
}
