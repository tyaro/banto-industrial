//! `/api/reports/*` の REST の経路（権限・監査・`409`・`422`・`404`・写し・タグの削除の
//! 拒否）。検証の総当たりは `crate::reports` のテスト。

use crate::reports::test_support::fixture_on;
use crate::rest::actor::{api_key_gate, ApiKeyGate};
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
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

/// `api_router` と同じキーの照合の層を被せ、`read` だけのキーを発行して返す。
async fn with_read_key(
    router: Router,
    pool: sqlx::SqlitePool,
    audit: crate::audit::AuditLogService,
) -> (Router, String) {
    let api_keys = crate::api_keys::ApiKeysService::new(pool);
    let issued = api_keys
        .issue("reader", vec!["read".to_string()], None)
        .await
        .expect("issue");
    let gate = ApiKeyGate { api_keys, audit };
    let router = router.layer(axum::middleware::from_fn_with_state(gate, api_key_gate));
    (router, issued.key)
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

/// `GET /api/reports/{id}/daily`（#1232 段 2c-1）: viewer で読める・表の形が返る（データの
/// 無い日は全部「記録なし」）・定義が無いと 404・日報でない / 日付の誤りは 422。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daily_route_returns_the_table_and_maps_request_errors() {
    let (router, _admin, editor, viewer, pool) = router_with_role_tokens_and_pool().await;
    let f = fixture_on(pool.clone()).await;
    let daily = json!({
        "name": "日報1",
        "kind": "daily",
        "stampLabels": ["担当"],
        "pages": [{ "items": [{ "tagId": f.numeric, "aggregation": "average", "tailAvg": true }] }],
    });
    let (status, created) = send(&router, "POST", "/api/reports", &editor, Some(daily)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_i64().unwrap();

    // 表示グループから直接集計する旧経路は廃止。日報は定義 ID を指定する。
    assert_eq!(
        send(&router, "GET", "/api/collect/daily-report", &viewer, None)
            .await
            .0,
        StatusCode::NOT_FOUND,
    );
    // viewer で読める。表の形（camelCase）。
    let path = format!("/api/reports/{id}/daily?date=2026-12-01");
    let (status, table) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    assert_eq!(table["reportId"], id);
    assert_eq!(table["date"], "2026-12-01");
    let rows = table["rows"].as_array().unwrap().len();
    assert!((23..=25).contains(&rows), "{rows}");
    let item = &table["pages"][0]["items"][0];
    assert_eq!(item["cells"].as_array().unwrap().len(), rows);
    // 固定の今は 2026-12-08 12:00 JST。2026-12-01 の行は全部過ぎていて記録が無い。
    assert!(
        item["cells"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["state"] == "noRecord"),
        "{item}"
    );
    assert!(item["tail"]["avg"].is_object());
    assert_eq!(item["tail"]["avg"]["outOfRange"], false);

    // 日付の誤り・欠落。
    for bad in ["2026-13-01", "2026-02-30", "20261201", "abc", ""] {
        let path = format!("/api/reports/{id}/daily?date={bad}");
        let (status, err) = send(&router, "GET", &path, &viewer, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {err}");
        assert_eq!(err["field_errors"][0]["field"], "date", "{bad}");
    }
    let path = format!("/api/reports/{id}/daily");
    let (status, err) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "date が無い: {err}"
    );
    assert_eq!(err["field_errors"][0]["field"], "date", "date が無い");

    // 定義が無い。
    let (status, _) = send(
        &router,
        "GET",
        "/api/reports/9999/daily?date=2026-12-01",
        &viewer,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 日報でない帳票（月報）は 422。
    let monthly = json!({
        "name": "月報1",
        "kind": "monthly",
        "pages": [{ "items": [{ "tagId": f.numeric, "aggregation": "average" }] }],
    });
    let (status, created) = send(&router, "POST", "/api/reports", &editor, Some(monthly)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let path = format!("/api/reports/{}/daily?date=2026-12-01", created["id"]);
    let (status, err) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
    assert_eq!(err["field_errors"][0]["field"], "reportId");
}

/// 同じ日の「正常に読めて記録が無い」と「読めない元がある」の違い（#1232 段 2c-1）。
/// 記録の無い日は 200 で欄が `noRecord`。同じ日に 2 段目の成果物が欠けて SQLite も無いと、
/// 表は返さず 422（`date`、`REPORT_UNREADABLE_MESSAGE`）。
///
/// REST は OS のタイムゾーンで日を切るので、どのずれでも対象の日の窓に掛かるよう、UTC の
/// 06:00 と 12:00 に値を置く（窓は 24 時間なので、どちらかが必ず入る）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daily_route_tells_no_record_from_an_unreadable_source() {
    use crate::reports::compute::REPORT_UNREADABLE_MESSAGE;
    use crate::reports::ReportService;
    use crate::rest::tests::router_with_role_tokens_pool_and_auth;
    use banto_tstore::{DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
    use std::sync::Arc;

    const H: i64 = 3_600_000;
    const JST: i64 = 9 * H;
    let (_router, _admin, editor, viewer, pool, auth) =
        router_with_role_tokens_pool_and_auth().await;
    let f = fixture_on(pool.clone()).await;
    let group = f.tags.get(f.numeric).await.unwrap().collection_group_id;
    let dir = crate::test_support::TempDir::new();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let collect = crate::collect::CollectorService::new(
        pool.clone(),
        data.clone(),
        crate::test_support::drivers(),
    )
    .with_fixed_report_clock_for_test();
    let audit = crate::audit::AuditLogService::new(crate::db::Db::Sqlite(pool.clone()));
    let router = super::reports_router(
        ReportService::new(pool.clone()),
        collect,
        audit.clone(),
        auth,
    );
    let (router, key) = with_read_key(router, pool.clone(), audit).await;
    let body = json!({
        "name": "日報1",
        "kind": "daily",
        "pages": [{ "items": [{ "tagId": f.numeric, "aggregation": "average" }] }],
    });
    let (status, created) = send(&router, "POST", "/api/reports", &editor, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let path = format!("/api/reports/{}/daily?date=2026-12-01", created["id"]);

    // 日付の誤りの 422 には `code` が無い。
    let bad = format!("/api/reports/{}/daily?date=2026-13-01", created["id"]);
    for token in [&viewer, &key] {
        let (status, err) = send(&router, "GET", &bad, token, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        assert!(err.get("code").is_none(), "{err}");
    }

    // 記録の無い日: 200、欄は全部 noRecord。
    let (status, table) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    let cells = table["pages"][0]["items"][0]["cells"].as_array().unwrap();
    assert!(!cells.is_empty());
    assert!(cells.iter().all(|c| c["state"] == "noRecord"), "{cells:?}");

    // 同じ日に値を書いて締め、SQLite を消して 2 段目の成果物を欠けさせる。
    let day_utc = 20_788 * 86_400_000_i64; // 2026-12-01T00:00:00Z
    let config = GroupConfig {
        key: format!("grp:{group}"),
        name: "g".into(),
        period_ms: 1_000,
        tags: vec![TagColumn {
            key: format!("tag:{}", f.numeric),
            name: "t".into(),
            data_type: "f32".into(),
            unit: None,
            decimals: 0,
        }],
    };
    let clock = Arc::new(ManualClock::new(day_utc + 6 * H, JST));
    let writer = TsWriter::open(
        &data,
        StoreConfig {
            groups: vec![config],
        },
        clock,
    )
    .await
    .unwrap();
    for t in [day_utc + 6 * H, day_utc + 12 * H] {
        writer
            .append(&format!("grp:{group}"), t, &[Some(1.0)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let place = DataPlace::Path(data.clone());
    let report = banto_historian::archive::close_pass(
        &place,
        &ManualClock::new(day_utc + 60 * H, JST),
        &[],
        &stop,
    )
    .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    for entry in std::fs::read_dir(&data).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::remove_file(p).unwrap();
        }
    }
    let mut removed = 0;
    let mut stack = vec![data.join(banto_historian::archive::ARCHIVE_DIR)];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "parquet") {
                std::fs::remove_file(&p).unwrap();
                removed += 1;
            }
        }
    }
    assert!(removed > 0, "欠けさせる成果物がある");

    for token in [&viewer, &key] {
        let (status, err) = send(&router, "GET", &path, token, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{err}");
        // 本文はこれで全部（表は返さない）。
        assert_eq!(
            err,
            json!({
                "kind": "validation",
                "field_errors": [{ "field": "date", "message": REPORT_UNREADABLE_MESSAGE }],
                "code": "source_unreadable",
            })
        );
    }
    pool.close().await;
}

/// `GET /api/reports/{id}/monthly`・`/yearly`（#1232 段 3b）: viewer で読める・表の形が返る・
/// 未認証は断る・定義が無いと 404・種類違い / query の省略・不正は 422（field が `month` / `year`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn monthly_and_yearly_routes_return_the_table_and_map_request_errors() {
    let (router, _admin, editor, viewer, pool) = router_with_role_tokens_and_pool().await;
    let f = fixture_on(pool.clone()).await;
    let mk = |kind: &str| {
        json!({
            "name": format!("{kind}1"),
            "kind": kind,
            "pages": [{ "items": [{ "tagId": f.numeric, "aggregation": "average" }] }],
        })
    };
    let (status, monthly) = send(
        &router,
        "POST",
        "/api/reports",
        &editor,
        Some(mk("monthly")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{monthly}");
    let mid = monthly["id"].as_i64().unwrap();
    let (status, yearly) = send(&router, "POST", "/api/reports", &editor, Some(mk("yearly"))).await;
    assert_eq!(status, StatusCode::OK, "{yearly}");
    let yid = yearly["id"].as_i64().unwrap();
    let (status, daily) = send(&router, "POST", "/api/reports", &editor, Some(mk("daily"))).await;
    assert_eq!(status, StatusCode::OK, "{daily}");
    let did = daily["id"].as_i64().unwrap();

    // 月報: viewer で読める。2026-12 は 31 日、データの無い欄は noRecord。
    let path = format!("/api/reports/{mid}/monthly?month=2026-12");
    let (status, table) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    assert_eq!(table["reportId"], mid);
    assert_eq!(table["month"], "2026-12");
    let rows = table["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 31);
    assert_eq!(rows[0]["date"], "2026-12-01");
    assert!(rows[0]["startMs"].is_i64() && rows[0]["endMs"].is_i64());
    assert_eq!(rows[0]["weekday"], 2); // 2026-12-01 は火曜（0=日）
    let item = &table["pages"][0]["items"][0];
    // 固定の今は 2026-12-08 12:00 JST: 1〜8 日（今日を含む）は noRecord、9 日以降は pending。
    let states: Vec<&str> = item["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["state"].as_str().unwrap())
        .collect();
    assert_eq!(states.len(), 31);
    assert!(states[..8].iter().all(|s| *s == "noRecord"), "{states:?}");
    assert!(states[8..].iter().all(|s| *s == "pending"), "{states:?}");

    // 年報: 既定の始まりの月（4 月）から 12 行。
    let path = format!("/api/reports/{yid}/yearly?year=2026");
    let (status, table) = send(&router, "GET", &path, &viewer, None).await;
    assert_eq!(status, StatusCode::OK, "{table}");
    assert_eq!(table["reportId"], yid);
    assert_eq!(table["fiscalYear"], 2026);
    assert_eq!(table["startMonth"], 4);
    let rows = table["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 12);
    assert_eq!(
        (rows[0]["year"].as_i64(), rows[0]["month"].as_i64()),
        (Some(2026), Some(4))
    );
    assert_eq!(
        (rows[11]["year"].as_i64(), rows[11]["month"].as_i64()),
        (Some(2027), Some(3))
    );
    let item = &table["pages"][0]["items"][0];
    // 4 月〜12 月（今月を含む）は noRecord、翌年 1〜3 月は pending。
    let states: Vec<&str> = item["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["state"].as_str().unwrap())
        .collect();
    assert_eq!(states.len(), 12);
    assert!(states[..9].iter().all(|s| *s == "noRecord"), "{states:?}");
    assert!(states[9..].iter().all(|s| *s == "pending"), "{states:?}");

    // 未認証は断る。
    for path in [
        format!("/api/reports/{mid}/monthly?month=2026-12"),
        format!("/api/reports/{yid}/yearly?year=2026"),
    ] {
        let (status, _) = send(&router, "GET", &path, "bad-token", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }

    // query の不正・省略は 422（field 付き）。
    for bad in [
        "2026-13", "2026-1", "202612", "abc", "", "1969-12", "9001-01",
    ] {
        let path = format!("/api/reports/{mid}/monthly?month={bad}");
        let (status, err) = send(&router, "GET", &path, &viewer, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {err}");
        assert_eq!(err["field_errors"][0]["field"], "month", "{bad}");
    }
    for bad in ["26", "abcd", "", "1969", "9001", "2026-04"] {
        let path = format!("/api/reports/{yid}/yearly?year={bad}");
        let (status, err) = send(&router, "GET", &path, &viewer, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {err}");
        assert_eq!(err["field_errors"][0]["field"], "year", "{bad}");
    }
    let (status, err) = send(
        &router,
        "GET",
        &format!("/api/reports/{mid}/monthly"),
        &viewer,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "month が無い: {err}"
    );
    assert_eq!(err["field_errors"][0]["field"], "month");
    let (status, err) = send(
        &router,
        "GET",
        &format!("/api/reports/{yid}/yearly"),
        &viewer,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "year が無い: {err}"
    );
    assert_eq!(err["field_errors"][0]["field"], "year");

    // 定義が無い。
    for path in [
        "/api/reports/9999/monthly?month=2026-12",
        "/api/reports/9999/yearly?year=2026",
    ] {
        let (status, _) = send(&router, "GET", path, &viewer, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }

    // 種類違い（月報の口に年報・日報、年報の口に月報）は 422（reportId）。
    for path in [
        format!("/api/reports/{yid}/monthly?month=2026-12"),
        format!("/api/reports/{did}/monthly?month=2026-12"),
        format!("/api/reports/{mid}/yearly?year=2026"),
    ] {
        let (status, err) = send(&router, "GET", &path, &viewer, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {err}");
        assert_eq!(err["field_errors"][0]["field"], "reportId", "{path}");
    }
}

/// 月報・年報でも「正常に読めて記録が無い（200、`noRecord`）」と「読めない元がある（422、
/// `month` / `year`、`REPORT_UNREADABLE_PERIOD_MESSAGE`）」の違いが REST に伝わる（#1473 の持ち越し）。
/// 構成は日報の同名の試験と同じ（UTC の 06:00・12:00 に値を置き、締めて、SQLite と Parquet を消す）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn monthly_and_yearly_routes_tell_no_record_from_an_unreadable_source() {
    use crate::reports::compute::REPORT_UNREADABLE_PERIOD_MESSAGE;
    use crate::reports::ReportService;
    use crate::rest::tests::router_with_role_tokens_pool_and_auth;
    use banto_tstore::{DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
    use std::sync::Arc;

    const H: i64 = 3_600_000;
    const JST: i64 = 9 * H;
    let (_router, _admin, editor, viewer, pool, auth) =
        router_with_role_tokens_pool_and_auth().await;
    let f = fixture_on(pool.clone()).await;
    let group = f.tags.get(f.numeric).await.unwrap().collection_group_id;
    let dir = crate::test_support::TempDir::new();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let collect = crate::collect::CollectorService::new(
        pool.clone(),
        data.clone(),
        crate::test_support::drivers(),
    )
    .with_fixed_report_clock_for_test();
    let audit = crate::audit::AuditLogService::new(crate::db::Db::Sqlite(pool.clone()));
    let router = super::reports_router(
        ReportService::new(pool.clone()),
        collect,
        audit.clone(),
        auth,
    );
    let (router, key) = with_read_key(router, pool.clone(), audit).await;
    let mut ids = Vec::new();
    for kind in ["monthly", "yearly"] {
        let body = json!({
            "name": format!("{kind}1"),
            "kind": kind,
            "pages": [{ "items": [{ "tagId": f.numeric, "aggregation": "average" }] }],
        });
        let (status, created) = send(&router, "POST", "/api/reports", &editor, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        ids.push(created["id"].as_i64().unwrap());
    }
    // 2026-12-01 を含む月（2026-12）と年度（2026 年度 = 2026-04〜2027-03）。
    let cases = [
        (
            format!("/api/reports/{}/monthly?month=2026-12", ids[0]),
            "month",
        ),
        (format!("/api/reports/{}/yearly?year=2026", ids[1]), "year"),
    ];

    // 月・年の誤り、日報の口に月報（日報でない）の 422 には `code` が無い。
    for bad in [
        format!("/api/reports/{}/monthly?month=2026-13", ids[0]),
        format!("/api/reports/{}/yearly?year=abc", ids[1]),
        format!("/api/reports/{}/daily?date=2026-12-01", ids[0]),
    ] {
        for token in [&viewer, &key] {
            let (status, err) = send(&router, "GET", &bad, token, None).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {err}");
            assert_eq!(err["kind"], "validation", "{bad}: {err}");
            assert!(err.get("code").is_none(), "{bad}: {err}");
        }
    }

    // 記録の無い期間: 200。固定の今（2026-12-08 12:00 JST）から決まる通りに、月報は 1〜8 日が
    // noRecord・9 日以降が pending、年報は 4〜12 月が noRecord・1〜3 月が pending。
    for ((path, _), n_no_record) in cases.iter().zip([8_usize, 9]) {
        let (status, table) = send(&router, "GET", path, &viewer, None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {table}");
        let cells = table["pages"][0]["items"][0]["cells"].as_array().unwrap();
        let states: Vec<&str> = cells.iter().map(|c| c["state"].as_str().unwrap()).collect();
        assert_eq!(
            states.len(),
            if n_no_record == 8 { 31 } else { 12 },
            "{path}"
        );
        assert!(
            states[..n_no_record].iter().all(|s| *s == "noRecord"),
            "{path}: {states:?}"
        );
        assert!(
            states[n_no_record..].iter().all(|s| *s == "pending"),
            "{path}: {states:?}"
        );
    }

    // 2026-12-01 に値を書いて締め、SQLite を消して 2 段目の成果物を欠けさせる。
    let day_utc = 20_788 * 86_400_000_i64; // 2026-12-01T00:00:00Z
    let config = GroupConfig {
        key: format!("grp:{group}"),
        name: "g".into(),
        period_ms: 1_000,
        tags: vec![TagColumn {
            key: format!("tag:{}", f.numeric),
            name: "t".into(),
            data_type: "f32".into(),
            unit: None,
            decimals: 0,
        }],
    };
    let clock = Arc::new(ManualClock::new(day_utc + 6 * H, JST));
    let writer = TsWriter::open(
        &data,
        StoreConfig {
            groups: vec![config],
        },
        clock,
    )
    .await
    .unwrap();
    for t in [day_utc + 6 * H, day_utc + 12 * H] {
        writer
            .append(&format!("grp:{group}"), t, &[Some(1.0)])
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let place = DataPlace::Path(data.clone());
    let report = banto_historian::archive::close_pass(
        &place,
        &ManualClock::new(day_utc + 60 * H, JST),
        &[],
        &stop,
    )
    .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    for entry in std::fs::read_dir(&data).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::remove_file(p).unwrap();
        }
    }
    let mut removed = 0;
    let mut stack = vec![data.join(banto_historian::archive::ARCHIVE_DIR)];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "parquet") {
                std::fs::remove_file(&p).unwrap();
                removed += 1;
            }
        }
    }
    assert!(removed > 0, "欠けさせる成果物がある");

    for (path, field) in &cases {
        for token in [&viewer, &key] {
            let (status, err) = send(&router, "GET", path, token, None).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}: {err}");
            assert_eq!(
                err,
                json!({
                    "kind": "validation",
                    "field_errors": [
                        { "field": field, "message": REPORT_UNREADABLE_PERIOD_MESSAGE }
                    ],
                    "code": "source_unreadable",
                }),
                "{path}"
            );
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn report_finals_allow_reads_but_reject_viewer_grant_and_config_key() {
    use banto_server::{GrantSpec, Identity};
    use std::sync::Arc;
    let (router, _, _, viewer, pool, auth) =
        crate::rest::tests::router_with_role_tokens_pool_and_auth().await;
    let kind = crate::local_grant::local_desktop_grant_kind();
    let spec = GrantSpec::new(
        kind.clone(),
        Identity {
            id: "localDesktop".into(),
            name: "localDesktop".into(),
            role: "admin".into(),
            account_id: None,
        },
        Arc::new(|| Box::pin(async { Ok(true) })),
    );
    let local = auth
        .issue_grant_token(&spec, auth.grant_generation(&kind))
        .unwrap();
    let key = crate::api_keys::ApiKeysService::new(pool.clone())
        .issue("writer", vec!["config".into()], None)
        .await
        .unwrap()
        .key;
    // 同じ LocalDesktop の管理者でもサーバーが共通認証参加版なら印刷できない。
    let joined = crate::rest::report_print::router(
        pool.clone(),
        crate::audit::AuditLogService::new(crate::db::Db::Sqlite(pool.clone())),
        auth.clone(),
    )
    .layer(axum::Extension(crate::rest::actor::Joined(true)));
    assert_eq!(
        send(&router, "GET", "/api/report-print", &local, None)
            .await
            .0,
        StatusCode::OK
    );
    for (method, path, body) in [
        ("GET", "/api/report-print", None),
        ("PUT", "/api/report-print/1", Some(json!({"printer":"A"}))),
        (
            "POST",
            "/api/report-print/claim",
            Some(json!({"printer":"A"})),
        ),
        (
            "POST",
            "/api/report-print/1/finish",
            Some(json!({"token":"x","submitted":true})),
        ),
    ] {
        assert_eq!(
            send(&joined, method, path, &local, body).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let body = json!({"reportId":1,"kind":"daily","period":"2026-12-01","expectedRevision":0,"expectedDefinitionRevision":1,"acceptMissing":true,"confirmationId":"stale","reason":"確認"});
    for token in [&viewer, &local, &key] {
        assert_eq!(
            send(
                &router,
                "GET",
                "/api/report-finals?limit=10&offset=0",
                token,
                None
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            send(
                &router,
                "POST",
                "/api/report-finals",
                token,
                Some(body.clone())
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE resource='report_finals' AND origin='rest' AND result='denied'",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(count, 2); // API キーは手前の reject_api_key が別途記録する。
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_finals_sealed_missing_manual_rebuild_and_audit() {
    use crate::{audit::AuditLogService, db::Db, rest::report_finals, users::UsersService};
    use banto_tstore::{DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
    use std::sync::Arc;
    let (api, _, _, api_viewer, pool) = router_with_role_tokens_and_pool().await;
    let f = fixture_on(pool.clone()).await;
    let db = Db::Sqlite(pool.clone());
    let audit = AuditLogService::new(db.clone());
    let auth = crate::rest::user_auth_state(UsersService::new(db), audit.clone());
    let editor = auth.login("editor", "password123").await.unwrap();
    let viewer = auth.login("viewer", "password123").await.unwrap();
    let dir = crate::test_support::TempDir::new();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let collect = crate::collect::CollectorService::new(
        pool.clone(),
        data.clone(),
        crate::test_support::drivers(),
    )
    .with_fixed_report_clock_for_test();
    let router = super::reports_router(
        crate::reports::ReportService::new(pool.clone()),
        collect.clone(),
        audit.clone(),
        auth.clone(),
    )
    .merge(report_finals::reads(
        pool.clone(),
        collect.clone(),
        auth.clone(),
    ))
    .merge(report_finals::writes(collect.clone(), audit.clone(), auth));
    let body = json!({"name":"締め確認","kind":"daily","pages":[{"items":[{"tagId":f.numeric,"aggregation":"average"}]}]});
    let (status, created) = send(&router, "POST", "/api/reports", &editor, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_i64().unwrap();
    let base = format!("/api/report-finals/{id}/daily/2026-12-01");
    let mut request = json!({"reportId":id,"kind":"daily","period":"2026-12-01","expectedRevision":0,"expectedDefinitionRevision":1,"reason":"点検で停止","acceptMissing":true,"confirmationId":"stale"});
    let post = |payload| {
        send(
            &router,
            "POST",
            "/api/report-finals",
            &editor,
            Some(payload),
        )
    };
    assert_eq!(
        post(request.clone()).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    const H: i64 = 3_600_000;
    let t = 20_788 * 86_400_000_i64;
    let key = format!(
        "grp:{}",
        f.tags.get(f.numeric).await.unwrap().collection_group_id
    );
    let group = GroupConfig {
        key: key.clone(),
        name: "設備".into(),
        period_ms: 1000,
        tags: vec![TagColumn {
            key: format!("tag:{}", f.numeric),
            name: "温度".into(),
            data_type: "f32".into(),
            unit: None,
            decimals: 0,
        }],
    };
    let writer = TsWriter::open(
        &data,
        StoreConfig {
            groups: vec![group],
        },
        Arc::new(ManualClock::new(t, 9 * H)),
    )
    .await
    .unwrap();
    writer.append(&key, t, &[Some(1.0)]).await.unwrap();
    writer.close().await.unwrap();
    let (_tx, stop) = tokio::sync::watch::channel(false);
    assert_eq!(
        banto_historian::archive::close_pass(
            &DataPlace::Path(data),
            &ManualClock::new(t + 60 * H, 9 * H),
            &[],
            &stop
        )
        .await
        .exported
        .len(),
        1
    );
    let (code, check) = send(&router, "GET", &format!("{base}/status"), &viewer, None).await;
    assert_eq!(code, StatusCode::OK, "{check}");
    assert_eq!(check["missing"], true);
    assert_eq!(check["canComplete"], true);
    assert_eq!(post(request.clone()).await.0, StatusCode::CONFLICT);
    assert!(!check["missingFields"].as_array().unwrap().is_empty());
    request["confirmationId"] = check["confirmationId"].clone();
    request["acceptMissing"] = json!(false);
    assert_eq!(
        post(request.clone()).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    request["acceptMissing"] = json!(true);
    let (code, row) = post(request.clone()).await;
    assert_eq!(code, StatusCode::OK, "{row}");
    assert_eq!(row["revision"], 1);
    assert_eq!(post(request.clone()).await.0, StatusCode::CONFLICT);
    request["expectedRevision"] = json!(1);
    assert_eq!(post(request.clone()).await.1["revision"], 2);
    let (_, list) = send(
        &router,
        "GET",
        &format!("/api/report-finals?reportId={id}"),
        &viewer,
        None,
    )
    .await;
    assert_eq!(list[0]["revision"], 2);
    let (_, detail) = send(&router, "GET", &format!("{base}/1"), &viewer, None).await;
    assert_eq!(detail["row"]["revision"], 1);
    assert_eq!(detail["reason"], "点検で停止");
    assert!(detail.get("actor").is_none());
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT action,actor_uid,detail FROM audit_log WHERE resource='report_finals' AND origin='rest' AND result='ok' ORDER BY id",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(rows.len(), 2);
    for ((action, uid, detail), expected) in rows.into_iter().zip(["complete", "rebuild"]) {
        assert_eq!(action, expected);
        assert!(!uid.is_empty());
        let detail: Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(detail["missing"], true);
        assert_eq!(detail["reason"], "点検で停止");
    }
    // Tauri の参加用セッションも同じ操作と監査を通る。ローカルの数値 ID は持たない。
    let actor = banto_server::routes::AuditActor {
        username: "joined".into(),
        id: None,
        uid: Some("sub-1".into()),
        role: "editor".into(),
        kind: "account".into(),
    };
    let session =
        crate::free_trends::FreeTrendActor::from_subject("joined", "editor", Some("sub-1"));
    request["expectedRevision"] = json!(2);
    let row = report_finals::complete_as(
        &collect,
        &audit,
        &actor,
        &session,
        "tauri",
        serde_json::from_value(request).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(row.revision, 3);
    let uid: String=sqlx::query_scalar(
        "SELECT actor_uid FROM audit_log WHERE resource='report_finals' AND origin='tauri' AND action='rebuild' AND result='ok'",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(uid, "sub-1");

    // 定義の削除後も完成版は残る。出力先が存在しなくても旧版そのものを配布できる。
    let path = format!("/api/reports/{id}");
    assert_eq!(
        send(&router, "DELETE", &path, &editor, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_excel_download(&api, &api_viewer, pool, &base).await;
}

async fn assert_excel_download(api: &Router, viewer: &str, pool: sqlx::SqlitePool, base: &str) {
    use calamine::{Reader, Xlsx};
    use std::io::Cursor;

    let key = crate::api_keys::ApiKeysService::new(pool)
        .issue("scada", vec!["read".into()], None)
        .await
        .unwrap();
    let path = format!("{base}/1/xlsx");
    for token in [viewer, key.key.as_str()] {
        let mut req = Request::builder()
            .uri(&path)
            .header("Authorization", format!("Bearer {token}"));
        if token == viewer {
            req = req.header("X-Banto-Client", "banto");
        }
        let response = api
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            headers["content-type"],
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
        assert_eq!(
            headers["content-disposition"],
            "attachment; filename=\"report.xlsx\""
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let mut workbook = Xlsx::new(Cursor::new(bytes)).unwrap();
        let sheet = workbook.worksheet_range_at(0).unwrap().unwrap();
        assert!(sheet
            .cells()
            .any(|(_, _, cell)| cell.to_string().contains("完成版 1　")));
    }
    for (version, expected) in [
        (0, StatusCode::UNPROCESSABLE_ENTITY),
        (4, StatusCode::NOT_FOUND),
    ] {
        let uri = format!("{base}/{version}/xlsx");
        assert_eq!(send(api, "GET", &uri, viewer, None).await.0, expected);
    }
    let anonymous = Request::builder()
        .uri(path)
        .header("X-Banto-Client", "banto")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        api.clone().oneshot(anonymous).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn report_print_admin_configure_claim_and_finish() {
    use crate::reports::{test_support::valid_payload, ReportService};
    let (router, admin, editor, viewer, pool) = router_with_role_tokens_and_pool().await;
    let f = fixture_on(pool.clone()).await;
    let id = ReportService::new(pool.clone())
        .create(&valid_payload(&f, "自動印刷"))
        .await
        .unwrap()
        .id;
    let path = format!("/api/report-print/{id}");
    let printer = json!({"printer":"事務所"});
    for token in [&viewer, &editor] {
        for (method, url, body) in [
            ("GET", "/api/report-print", None),
            ("PUT", &path, Some(printer.clone())),
            ("POST", "/api/report-print/claim", Some(printer.clone())),
            (
                "POST",
                "/api/report-print/1/finish",
                Some(json!({"token":"x","submitted":true})),
            ),
        ] {
            assert_eq!(
                send(&router, method, url, token, body).await.0,
                StatusCode::FORBIDDEN
            );
        }
    }
    assert_eq!(
        send(&router, "PUT", &path, &admin, Some(printer.clone()))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        send(&router, "PUT", &path, &admin, Some(json!({}))).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (_, overview) = send(&router, "GET", "/api/report-print", &admin, None).await;
    assert_eq!(
        overview["settings"],
        json!([{"reportId":id,"printer":"事務所"}])
    );
    let count:i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE resource='report_print' AND origin='rest' AND action='configure'").fetch_one(&pool).await.unwrap();
    assert_eq!(count, 1);

    sqlx::query("INSERT INTO report_finals(report_id,kind,period,revision,definition_revision,from_ms,to_ms,utc_offset_ms,created_at_ms,actor,automatic,missing,definition_json,table_json,sources_json)
        VALUES (?,'daily','2026-12-01',1,1,0,1,0,1,'system',1,0,'{}','{}','{}')")
        .bind(id).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO report_print_jobs(report_id,kind,period,revision,printer,state,updated_at_ms) VALUES (?,'daily','2026-12-01',1,'事務所','queued',1)")
        .bind(id).execute(&pool).await.unwrap();
    let claim = "/api/report-print/claim";
    let (status, body) = send(&router, "POST", claim, &admin, Some(printer.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["job"]["reportId"], id);
    assert_eq!(
        send(&router, "POST", claim, &admin, Some(printer)).await,
        (StatusCode::OK, Value::Null)
    );
    let finish = format!("/api/report-print/{}/finish", body["job"]["id"]);
    let result = json!({"token":body["token"],"submitted":true});
    assert_eq!(
        send(&router, "POST", &finish, &admin, Some(result)).await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(&router, "PUT", &path, &admin, Some(json!({"printer":null})))
            .await
            .0,
        StatusCode::OK
    );
    let (_, overview) = send(&router, "GET", "/api/report-print", &admin, None).await;
    assert_eq!(overview["settings"], json!([]));
    assert_eq!(overview["jobs"][0]["state"], "submitted");
}
