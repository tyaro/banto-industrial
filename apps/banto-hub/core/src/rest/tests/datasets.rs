use super::common::{admin_get, admin_post, issue_api_key, test_env_unlocked, TestEnv};
use crate::rest::{with_local_admin_boundary, DatasetTls};
use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    Extension, Router,
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use tower::ServiceExt;

pub(super) const LIST: &str = "/api/v1/datasets";
pub(super) const SCHEMA: &str = "/api/v1/datasets/recipes/schema";
pub(super) const ROWS: &str = "/api/v1/datasets/recipes/rows";

pub(super) async fn call(
    router: &Router,
    token: Option<&str>,
    path: &str,
    body: impl Into<Body>,
    expected: StatusCode,
) -> Value {
    let method = if path.ends_with("/rows") {
        "POST"
    } else {
        "GET"
    };
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("Host", "localhost")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "127.0.0.1");
    if let Some(secret) = token {
        request = request.header("Authorization", format!("Bearer {secret}"));
    }
    let response = router
        .clone()
        .oneshot(request.body(body.into()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected, "{method} {path}");
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    if !expected.is_success() {
        assert!(value["code"].is_string());
        assert_eq!(value.as_object().unwrap().len(), 1);
    }
    value
}

// 外部通信を伴わず、権限と経路だけを確認する。実際の検証・SELECT は db_resources_live。
async fn fixture(env: &TestEnv) -> (i64, String) {
    activated(
        env,
        "recipes",
        json!({"mode":"zeroOrOne","columns":[
            {"name":"number","column":"private_no","role":"argument","dataType":"int32","nullable":false},
            {"name":"rpm","column":"private_speed","role":"output","dataType":"int32","nullable":false}
        ]}),
    )
    .await
}

/// DB に届かないまま有効にした Dataset。`parts` は mode と列など。
async fn activated(env: &TestEnv, name: &str, parts: serde_json::Value) -> (i64, String) {
    let (status, connection) = admin_post(
        &env.router,
        "/api/plc-connections",
        &env.admin_token,
        json!({
            "name":"private-db","protocol":"postgres","enabled":true,"simulation":false,
            "settings":{"host":"127.0.0.1","port":5432,"database":"erp","username":"reader"}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut definition = parts;
    definition["connectionId"] = connection["id"].clone();
    definition["schema"] = json!("private_schema");
    definition["table"] = json!("private_table");
    let (status, draft) = admin_post(
        &env.router,
        "/api/db-resources",
        &env.admin_token,
        json!({"name":name,"kind":"dataset","definition":definition}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let id = draft["id"].as_i64().unwrap();
    sqlx::query("UPDATE hub_db_resource_versions SET validated=1 WHERE resource_id=?")
        .bind(id)
        .execute(&env.pool)
        .await
        .unwrap();
    let active = crate::db_resources::activate(
        &env.pool,
        "admin",
        id,
        draft["generation"].as_i64().unwrap(),
    )
    .await
    .unwrap();
    (id, active.contract_version.unwrap())
}

#[tokio::test]
async fn lan_requires_tls_and_only_explicit_db_permissions_are_accepted() {
    let env = test_env_unlocked().await;
    let (id, version) = fixture(&env).await;
    let (status, tag) = issue_api_key(&env.router, &env.admin_token, "tag-admin", &["admin"]).await;
    assert_eq!(status, StatusCode::CREATED);
    let app = with_local_admin_boundary(env.router.clone(), env.local.clone());
    let local = app.clone().layer(Extension(ConnectInfo(SocketAddr::from((
        [127, 0, 0, 1],
        3000,
    )))));
    let plain = app.clone().layer(Extension(ConnectInfo(SocketAddr::from((
        [192, 168, 0, 2],
        3000,
    )))));
    let tls = plain.clone().layer(Extension(DatasetTls));
    let mut keys = Vec::new();
    for op in ["schema", "rows"] {
        let (status, issued) = admin_post(
            &env.router,
            "/api/db-keys",
            &env.admin_token,
            json!({
                "name":op,"expiresAt":"2099-01-01T00:00:00Z",
                "grants":[{"resourceId":id,"contractVersion":version,"operations":[op]}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        keys.push(issued["secret"].as_str().unwrap().to_owned());
    }
    let schema_key = Some(keys[0].as_str());
    let rows_key = Some(keys[1].as_str());
    for path in [LIST, SCHEMA, ROWS] {
        for router in [&app, &plain] {
            let result = call(
                router,
                if path == ROWS { rows_key } else { schema_key },
                path,
                "",
                StatusCode::FORBIDDEN,
            )
            .await;
            assert_eq!(result["code"], "https_required");
        }
        for router in [&tls, &local] {
            for denied in [
                None,
                Some(env.admin_token.as_str()),
                Some(tag["key"].as_str().unwrap()),
            ] {
                call(router, denied, path, "", StatusCode::UNAUTHORIZED).await;
            }
        }
    }
    assert_eq!(
        admin_get(&tls, "/api/db-keys", &env.admin_token).await.0,
        StatusCode::FORBIDDEN
    );
    for router in [&tls, &local] {
        assert_eq!(
            call(router, schema_key, LIST, "", StatusCode::OK).await,
            json!([{"name":"recipes","contractVersion":version}])
        );
        assert_eq!(
            call(router, rows_key, LIST, "", StatusCode::OK).await,
            json!([])
        );
        let schema = call(router, schema_key, SCHEMA, "", StatusCode::OK).await;
        assert_eq!(schema["operations"], json!(["schema"]));
        assert_eq!(schema["columns"][0]["name"], "rpm");
        assert!(!schema.to_string().contains("private"));
        call(router, rows_key, SCHEMA, "", StatusCode::FORBIDDEN).await;
        call(router, schema_key, ROWS, "{}", StatusCode::FORBIDDEN).await;
        call(
            router,
            rows_key,
            "/api/v1/datasets/absent/rows",
            "{}",
            StatusCode::FORBIDDEN,
        )
        .await;
        let stale =
            json!({"args":{"number":1},"contractVersion":"obsolete","correlationId":"test-1"})
                .to_string();
        assert_eq!(
            call(router, rows_key, ROWS, stale, StatusCode::CONFLICT).await["code"],
            "contract_changed"
        );
    }
    let duplicate = format!(
        r#"{{"args":{{"number":1,"number":2}},"contractVersion":"{version}","correlationId":"test-2"}}"#
    );
    call(
        &tls,
        rows_key,
        ROWS,
        duplicate,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    call(
        &tls,
        rows_key,
        ROWS,
        vec![b' '; 1024 * 1024 + 1],
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
}

/// #1692: 利用側の SDK（`banto_tagclient::DbClient`）を、本物の待受とルーターにつなぐ。
/// PostgreSQL には届かない場面（一覧・schema・権限なし・版違い・再反映待ち）を確かめる。
#[tokio::test]
async fn tagclient_reads_the_dataset_answers_of_the_real_routes() {
    use banto_server::{ServerConfig, WriteLedger};
    use banto_tagclient::{DbApiKey, DbClient, DbRowsError, DbValue, Endpoint, ErrorKind};

    let env = test_env_unlocked().await;
    let (id, version) = fixture(&env).await;
    let writes = WriteLedger::new();
    let server = crate::runtime::serve_plain(
        ServerConfig {
            bind: "127.0.0.1".into(),
            port: 0,
        },
        with_local_admin_boundary(env.router.clone(), env.local.clone()),
        &writes,
    )
    .await
    .unwrap();
    let client = |secret: String| {
        let endpoint = Endpoint::new(format!("http://{}", server.local_addr())).unwrap();
        DbClient::new(endpoint, DbApiKey::new(secret).unwrap()).unwrap()
    };
    let mut clients = Vec::new();
    for (name, operations) in [
        ("reader", &["schema", "rows"][..]),
        ("viewer", &["schema"][..]),
    ] {
        let (status, issued) = admin_post(
            &env.router,
            "/api/db-keys",
            &env.admin_token,
            json!({
                "name":name,"expiresAt":"2099-01-01T00:00:00Z",
                "grants":[{"resourceId":id,"contractVersion":version,"operations":operations}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        clients.push(client(issued["secret"].as_str().unwrap().to_owned()));
    }
    let (reader, viewer) = (&clients[0], &clients[1]);
    let stranger = client(format!("bdb_{}", "0".repeat(64)));

    let list = reader.list_datasets().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(
        (list[0].name.as_str(), list[0].contract_version.as_str()),
        ("recipes", version.as_str())
    );
    let schema = reader.dataset_schema("recipes").await.unwrap();
    assert_eq!(
        (schema.mode.as_str(), schema.max_rows),
        ("zeroOrOne", 1),
        "{schema:?}"
    );
    assert_eq!(schema.contract_version, version);
    assert_eq!(schema.operations, ["schema", "rows"]);
    assert_eq!(schema.args[0].data_type, "int32");
    assert_eq!(schema.columns[0].name, "rpm");
    let error = reader.dataset_schema("missing").await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DatasetForbidden);
    let error = stranger.list_datasets().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unauthorized);

    let args = [("number".to_owned(), DbValue::Int32(1))];
    let rejected = |code: &str| Err(DbRowsError::Rejected { code: code.into() });
    let mut stale = schema.clone();
    stale.contract_version = "obsolete".into();
    for (client, schema, expected) in [
        (&stranger, &schema, "unauthorized"),
        (viewer, &schema, "forbidden"),
        (reader, &stale, "contract_changed"),
    ] {
        let read = client.dataset_one(schema, "run-1", &args).await;
        assert_eq!(read, rejected(expected));
    }

    // 設定の一括適用の再反映待ち。`code` の無い 409 を、SDK が読み替える。
    env.manager.set_bundle_pending(true);
    let read = reader.dataset_one(&schema, "run-1", &args).await;
    assert_eq!(read, rejected("reflection_pending"));
    let error = reader.list_datasets().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DatasetUnavailable);
    env.manager.set_bundle_pending(false);
    server.stop().await;
}

/// #1692: SDK の `dataset_page` を本物のルーターにつなぐ。カーソルの期限切れは DB に接続する前に返る。
#[tokio::test]
async fn tagclient_reads_the_page_answers_of_the_real_routes() {
    use banto_server::{ServerConfig, WriteLedger};
    use banto_tagclient::{
        DbApiKey, DbClient, DbFilter, DbFilterOp, DbPageRequest, DbRowsError, DbValue, Endpoint,
    };

    let env = test_env_unlocked().await;
    let (id, version) = activated(
        &env,
        "batches",
        json!({"mode":"page",
            "page":{"key":["id"],"filters":[{"column":"id","ops":["gte"]}],
                "sorts":[[{"column":"id","direction":"desc"}]],"maxPageSize":50},
            "columns":[
                {"name":"line","column":"private_line","role":"argument","dataType":"int32","nullable":false},
                {"name":"id","column":"private_id","role":"output","dataType":"int64","nullable":false}
            ]}),
    )
    .await;
    let writes = WriteLedger::new();
    let server = crate::runtime::serve_plain(
        ServerConfig {
            bind: "127.0.0.1".into(),
            port: 0,
        },
        with_local_admin_boundary(env.router.clone(), env.local.clone()),
        &writes,
    )
    .await
    .unwrap();
    let (status, issued) = admin_post(
        &env.router,
        "/api/db-keys",
        &env.admin_token,
        json!({
            "name":"reader","expiresAt":"2099-01-01T00:00:00Z",
            "grants":[{"resourceId":id,"contractVersion":version,"operations":["schema","rows"]}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let endpoint = Endpoint::new(format!("http://{}", server.local_addr())).unwrap();
    let key = DbApiKey::new(issued["secret"].as_str().unwrap().to_owned()).unwrap();
    let client = DbClient::new(endpoint, key).unwrap();

    let schema = client.dataset_schema("batches").await.unwrap();
    let page = schema.page.clone().unwrap();
    assert_eq!(
        (schema.mode.as_str(), schema.max_rows, schema.max_filters),
        ("page", 50, Some(256))
    );
    assert_eq!(page.key, ["id"]);
    assert_eq!(page.filters[0].ops, ["gte"]);

    let mut request = DbPageRequest {
        correlation_id: "list-1".into(),
        args: vec![("line".into(), DbValue::Int32(1))],
        filters: vec![DbFilter {
            column: "id".into(),
            op: DbFilterOp::Gte(DbValue::Int64(1)),
        }],
        sort: Some(page.sorts[0].clone()),
        page_size: Some(10),
        cursor: Some("unknown".into()),
    };
    let rejected = |code: &str| Err(DbRowsError::Rejected { code: code.into() });
    let read = client.dataset_page(&schema, &request).await;
    assert_eq!(read, rejected("cursor_expired"));
    let mut stale = schema.clone();
    stale.contract_version = "obsolete".into();
    request.cursor = None;
    let read = client.dataset_page(&stale, &request).await;
    assert_eq!(read, rejected("contract_changed"));
    server.stop().await;
}
