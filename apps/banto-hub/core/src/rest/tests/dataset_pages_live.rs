//! #577 保存済み接続から、非所有ロールで全ページを取り出す。
use super::common::{admin_post, TestEnv};
use super::datasets::{call, LIST};
use super::db_resources_live::{transition, with_postgres};
use axum::{extract::ConnectInfo, http::StatusCode, Extension};
use serde_json::{json, Value};
use sqlx::{AssertSqlSafe, PgConnection};
use std::net::SocketAddr;

const ROWS: &str = "/api/v1/datasets/batches/rows";
const SCHEMA: &str = "/api/v1/datasets/batches/schema";

async fn issue(env: &TestEnv, resource: &Value, name: &str) -> String {
    let (status,issued)=admin_post(&env.router,"/api/db-keys",&env.admin_token,json!({
        "name":name,"expiresAt":"2099-01-01T00:00:00Z",
        "grants":[{"resourceId":resource["id"],"contractVersion":resource["contractVersion"],"operations":["schema","rows"]}]
    })).await;
    assert_eq!(status, StatusCode::CREATED);
    issued["secret"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn postgres_dataset_page_roundtrip() {
    with_postgres(async |pg,env,connection_id,schema,role,local|{
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE TABLE {schema}.private_batches (
             row_id integer PRIMARY KEY, line_no integer NOT NULL, raw_score integer NOT NULL, private_note integer);
             INSERT INTO {schema}.private_batches SELECT i,i/13,i%3,NULLIF(i,4) FROM generate_series(1,24) i;
             GRANT SELECT(row_id,line_no,raw_score,private_note) ON {schema}.private_batches TO {role};"
        ))).execute(&mut *pg).await.unwrap();
        let page=json!({
            "key":["id"],
            "filters":[{"column":"score","ops":["gte"]},{"column":"note","ops":["isNotNull"]}],
            "sorts":[[{"column":"score","direction":"desc"}],[{"column":"id","direction":"asc"}]],
            "maxPageSize":100
        });
        let (status,draft)=admin_post(&env.router,"/api/db-resources",&env.admin_token,json!({
            "name":"batches","kind":"dataset",
            "definition":{"connectionId":connection_id,"schema":schema,"table":"private_batches",
                "allowInsecureLoopback":local,"mode":"page","page":page,
                "columns":[
                    {"name":"line","column":"line_no","role":"argument","dataType":"int32","nullable":false},
                    {"name":"id","column":"row_id","role":"output","dataType":"int32","nullable":false},
                    {"name":"score","column":"raw_score","role":"output","dataType":"int32","nullable":false},
                    {"name":"note","column":"private_note","role":"output","dataType":"int32","nullable":true}
                ]}
        })).await;
        assert_eq!(status,StatusCode::CREATED,"{draft}");
        let validated=transition(env,&draft,"validate").await;
        let active=transition(env,&validated,"activate").await;
        let version=&active["contractVersion"];
        let app=env.router.clone().layer(Extension(ConnectInfo(SocketAddr::from(([127,0,0,1],3000)))));
        let secret=issue(env,&active,"grid").await;
        let second=issue(env,&active,"grid-other").await;
        let key=Some(secret.as_str());
        assert_eq!(call(&app,key,LIST,"",StatusCode::OK).await,json!([{"name":"batches","contractVersion":version}]));
        let contract=call(&app,key,SCHEMA,"",StatusCode::OK).await;
        assert_eq!(contract["mode"],"page");
        assert_eq!(contract["page"],page);
        assert_eq!(contract["maxRows"],100);
        assert_eq!(contract["maxFilters"],256);
        for private in [schema,"private_batches","line_no","row_id","raw_score","private_note"]{
            assert!(!contract.to_string().contains(private));
        }
        let body=json!({"contractVersion":version,"correlationId":"list-one","args":{"line":0},
            "filters":[{"column":"score","op":"gte","value":1},{"column":"note","op":"isNotNull"}],
            "pageSize":2});
        let expected:Vec<(i32,i32,i32)>=sqlx::query_as(AssertSqlSafe(format!(
            "SELECT row_id,raw_score,private_note FROM {schema}.private_batches
             WHERE line_no=0 AND raw_score>=1 AND private_note IS NOT NULL ORDER BY raw_score DESC,row_id"
        ))).fetch_all(&mut *pg).await.unwrap();
        let expected:Vec<_>=expected.into_iter().map(|(id,score,note)|json!({"id":id,"score":score,"note":note})).collect();
        assert_eq!(expected.len(),7);
        let mut request=body.clone();
        for (index,chunk) in expected.chunks(2).enumerate(){
            let response=call(&app,key,ROWS,request.to_string(),StatusCode::OK).await;
            assert_eq!(&response["contractVersion"],version);
            assert_eq!(response["rows"],json!(chunk));
            if index==3{
                assert_eq!(response["nextCursor"],Value::Null);
            }else{
                assert!(response["nextCursor"].is_string());
                request["cursor"]=response["nextCursor"].clone();
            }
        }
        let first=call(&app,key,ROWS,body.to_string(),StatusCode::OK).await;
        let mut next=body.clone();
        next["cursor"]=first["nextCursor"].clone();
        let invalid=StatusCode::UNPROCESSABLE_ENTITY;
        for (field,value) in [
            ("args",json!({"line":1})),
            ("pageSize",json!(3)),
            ("filters",json!([{"column":"score","op":"gte","value":2}])),
            ("sort",page["sorts"][1].clone()),
        ] {
            let mut changed=next.clone();
            changed[field]=value;
            assert_eq!(call(&app,key,ROWS,changed.to_string(),invalid).await["code"],"invalid_request");
        }
        call(&app,Some(&second),ROWS,next.to_string(),invalid).await;
        // 同じ Hub のカーソル保持領域を空にし、期限切れ・追い出し後と同じ扱いを確認。
        env.manager.page_cursors.clear();
        assert_eq!(call(&app,key,ROWS,next.to_string(),StatusCode::GONE).await["code"],"cursor_expired");
        let first=call(&app,key,ROWS,body.to_string(),StatusCode::OK).await;
        next["cursor"]=first["nextCursor"].clone();
        let disabled=transition(env,&active,"disable").await;
        let renewed=transition(env,&disabled,"activate").await;
        let new_key=issue(env,&renewed,"grid-renewed").await;
        call(&app,key,ROWS,next.to_string(),StatusCode::FORBIDDEN).await;
        assert_eq!(call(&app,Some(&new_key),ROWS,next.to_string(),StatusCode::CONFLICT).await["code"],"contract_changed");
        next["contractVersion"]=renewed["contractVersion"].clone();
        call(&app,Some(&new_key),ROWS,next.to_string(),invalid).await;
    }).await;
}

/// #1692: SDK の `dataset_page` だけで、実 DB の一覧を最後のページまで読む。
#[tokio::test]
async fn postgres_dataset_page_through_tagclient() {
    with_postgres(page_through_tagclient).await;
}

async fn page_through_tagclient(
    pg: &mut PgConnection,
    env: &TestEnv,
    connection_id: i64,
    schema: &str,
    role: &str,
    local: bool,
) {
    use banto_server::{ServerConfig, WriteLedger};
    use banto_tagclient::{
        DbApiKey, DbClient, DbFilter, DbFilterOp, DbPageRequest, DbRowsError, DbValue, Endpoint,
    };

    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE TABLE {schema}.private_batches (
             row_id integer PRIMARY KEY, line_no integer NOT NULL, raw_score integer NOT NULL, private_note integer);
         INSERT INTO {schema}.private_batches SELECT i,i/13,i%3,NULLIF(i,4) FROM generate_series(1,24) i;
         GRANT SELECT(row_id,line_no,raw_score,private_note) ON {schema}.private_batches TO {role};"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    let (status, draft) = admin_post(
        &env.router,
        "/api/db-resources",
        &env.admin_token,
        json!({
            "name":"batches","kind":"dataset",
            "definition":{"connectionId":connection_id,"schema":schema,"table":"private_batches",
                "allowInsecureLoopback":local,"mode":"page",
                "page":{"key":["id"],
                    "filters":[{"column":"score","ops":["gte"]},{"column":"note","ops":["isNotNull"]}],
                    "sorts":[[{"column":"score","direction":"desc"}],[{"column":"id","direction":"desc"}]],
                    "maxPageSize":100},
                "columns":[
                    {"name":"line","column":"line_no","role":"argument","dataType":"int32","nullable":false},
                    {"name":"id","column":"row_id","role":"output","dataType":"int32","nullable":false},
                    {"name":"score","column":"raw_score","role":"output","dataType":"int32","nullable":false},
                    {"name":"note","column":"private_note","role":"output","dataType":"int32","nullable":true}
                ]}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let validated = transition(env, &draft, "validate").await;
    let active = transition(env, &validated, "activate").await;
    let secret = issue(env, &active, "sdk").await;

    let writes = WriteLedger::new();
    let server = crate::runtime::serve_plain(
        ServerConfig {
            bind: "127.0.0.1".into(),
            port: 0,
        },
        crate::rest::with_local_admin_boundary(env.router.clone(), env.local.clone()),
        &writes,
    )
    .await
    .unwrap();
    let endpoint = Endpoint::new(format!("http://{}", server.local_addr())).unwrap();
    let client = DbClient::new(endpoint, DbApiKey::new(secret).unwrap()).unwrap();
    let contract = client.dataset_schema("batches").await.unwrap();
    let sorts = contract.page.clone().unwrap().sorts;
    let score = |value: i32| DbFilter {
        column: "score".into(),
        op: DbFilterOp::Gte(DbValue::Int32(value)),
    };
    let base = DbPageRequest {
        correlation_id: "list-0".into(),
        args: vec![("line".into(), DbValue::Int32(0))],
        filters: vec![
            score(1),
            DbFilter {
                column: "note".into(),
                op: DbFilterOp::IsNotNull,
            },
        ],
        ..Default::default()
    };
    // 省略した並べ方(score の降順)と、2 つ目(id の降順)。
    for (sort, order) in [
        (None, "raw_score DESC,row_id"),
        (Some(sorts[1].clone()), "row_id DESC"),
    ] {
        let expected: Vec<(i32, i32, i32)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT row_id,raw_score,private_note FROM {schema}.private_batches
             WHERE line_no=0 AND raw_score>=1 AND private_note IS NOT NULL ORDER BY {order}"
        )))
        .fetch_all(&mut *pg)
        .await
        .unwrap();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(id, score, note)| [id, score, note].map(DbValue::Int32))
            .collect();
        assert_eq!(expected.len(), 7);
        // 端数のページ、ちょうど割り切れる 1 ページ、省略したページの大きさ。
        for (page_size, pages) in [(Some(2), 4), (Some(7), 1), (Some(1), 7), (None, 1)] {
            let mut request = DbPageRequest {
                sort: sort.clone(),
                page_size,
                ..base.clone()
            };
            let mut read = Vec::new();
            let mut count = 0;
            loop {
                count += 1;
                assert!(count <= pages, "{page_size:?}");
                request.correlation_id = format!("list-{count}");
                let page = client.dataset_page(&contract, &request).await.unwrap();
                read.extend(page.rows.into_iter().map(|row| {
                    let values: Vec<_> = row.into_values().into_iter().map(|(_, v)| v).collect();
                    <[DbValue; 3]>::try_from(values).unwrap()
                }));
                let Some(next) = page.next_cursor else { break };
                request.cursor = Some(next);
            }
            assert_eq!((count, &read), (pages, &expected), "{page_size:?}");
        }
    }

    // 条件を変えた cursor は使えない。
    let mut request = DbPageRequest {
        page_size: Some(2),
        ..base.clone()
    };
    request.cursor = client
        .dataset_page(&contract, &request)
        .await
        .unwrap()
        .next_cursor;
    assert!(request.cursor.is_some());
    let rejected = |code: &str| Err(DbRowsError::Rejected { code: code.into() });
    let mut changed = request.clone();
    changed.filters[0] = score(2);
    let read = client.dataset_page(&contract, &changed).await;
    assert_eq!(read, rejected("invalid_request"));
    let mut changed = request.clone();
    changed.sort = Some(sorts[1].clone());
    let read = client.dataset_page(&contract, &changed).await;
    assert_eq!(read, rejected("invalid_request"));
    env.manager.page_cursors.clear();
    let read = client.dataset_page(&contract, &request).await;
    assert_eq!(read, rejected("cursor_expired"));

    let empty = DbPageRequest {
        filters: vec![score(100)],
        ..base
    };
    let page = client.dataset_page(&contract, &empty).await.unwrap();
    assert!(page.rows.is_empty() && page.next_cursor.is_none());
    server.stop().await;
}
