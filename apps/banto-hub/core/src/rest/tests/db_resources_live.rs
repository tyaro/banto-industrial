//! 隔離 PostgreSQL 専用。検証が別接続を開くため、試験用のスキーマとロールを
//! 準備時に一度コミットし、試験本体のアサーションに失敗しても後始末する。
use super::common::{admin_delete, admin_post, test_env, TestEnv, CLIENT_HEADER};
use super::datasets::{call, LIST, ROWS, SCHEMA};
use crate::db_resources::{authorize, AuthorizationError};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::{extract::ConnectInfo, Extension, Router};
use futures_util::FutureExt;
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use std::{net::IpAddr, panic::AssertUnwindSafe};
use tower::ServiceExt;

pub(super) async fn with_postgres(
    run: impl AsyncFnOnce(&mut PgConnection, &TestEnv, i64, &str, &str, bool),
) {
    let Ok(url) = std::env::var("BANTO_TEST_PG_URL") else {
        eprintln!("skipped: BANTO_TEST_PG_URL unset");
        return;
    };
    assert!(
        std::env::var_os("PGHOSTADDR").is_none(),
        "PGHOSTADDR の指定を外してください"
    );
    let options: PgConnectOptions = url
        .parse()
        .expect("BANTO_TEST_PG_URL の形式を確認してください");
    let host = match options.get_host() {
        "localhost" => "127.0.0.1",
        h => h,
    }
    .to_owned();
    let local = host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback());
    let options = options.host(&host).ssl_mode(if local {
        PgSslMode::Disable
    } else {
        PgSslMode::VerifyFull
    });
    let mut pg = PgConnection::connect_with(&options)
        .await
        .expect("試験用 PostgreSQL への管理者接続");
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut pg)
        .await
        .unwrap();
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).unwrap();
    let suffix = hex::encode(&bytes[..12]);
    let schema = format!("hub_test_{suffix}");
    let role = format!("hub_client_{suffix}");
    getrandom::fill(&mut bytes).unwrap();
    let password = hex::encode(bytes);
    let mut tx = pg.begin().await.unwrap();
    // パスワードを SQL 文字列や失敗時の診断へ出さない。識別子は生成した英数字と下線だけ。
    sqlx::query("SELECT set_config('banto_test.password', $1, true)")
        .bind(&password)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "
        DO $setup$
        BEGIN
            EXECUTE format('CREATE ROLE {role} LOGIN NOINHERIT PASSWORD %L',
                           current_setting('banto_test.password'));
        END;
        $setup$;
        CREATE SCHEMA {schema};
        GRANT USAGE ON SCHEMA {schema} TO {role};
    "
    )))
    .execute(&mut *tx)
    .await
    .expect("試験用の非所有ロール・スキーマ作成");
    tx.commit().await.unwrap();

    let outcome=AssertUnwindSafe(async {
        let env=test_env().await;
        let (status,conn)=admin_post(&env.router,"/api/plc-connections",&env.admin_token,json!({
            "name":"pg-live","protocol":"postgres","enabled":true,"simulation":false,
            "settings":{"host":host,"port":options.get_port(),"database":database,"username":role,"password":password}
        })).await;
        assert_eq!(status,StatusCode::OK);
        assert!(!conn.to_string().contains(&password));
        assert_eq!(conn["settings"]["password"]["$secret"],"set");
        run(&mut pg,&env,conn["id"].as_i64().unwrap(),&schema,&role,local).await;
    }).catch_unwind().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {schema} CASCADE; DROP ROLE {role};"
    )))
    .execute(&mut pg)
    .await
    .expect("試験用スキーマとロールの削除");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
async fn postgres_saved_connection_through_db_key_revocation() {
    with_postgres(async |pg,env,connection_id,schema,role,local|{
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE TABLE {schema}.recipes(product_no integer NOT NULL, speed integer NOT NULL, memo text);
             INSERT INTO {schema}.recipes VALUES (42,800,NULL),(43,200,'first'),(43,300,'second');
             GRANT SELECT(product_no,speed,memo) ON {schema}.recipes TO {role};"
        ))).execute(&mut *pg).await.unwrap();
        let (status,draft)=admin_post(&env.router,"/api/db-resources",&env.admin_token,json!({
            "name":"recipes","kind":"dataset",
            "definition":{"connectionId":connection_id,"schema":schema,"table":"recipes",
                "allowInsecureLoopback":local,"mode":"zeroOrOne",
                "columns":[
                    {"name":"number","column":"product_no","role":"argument","dataType":"int32","nullable":false},
                    {"name":"rpm","column":"speed","role":"output","dataType":"int32","nullable":false},
                    {"name":"note","column":"memo","role":"output","dataType":"string","nullable":true,"maxBytes":128}
                ]}
        })).await;
        assert_eq!(status,StatusCode::CREATED,"{draft}");
        let validated=transition(env,&draft,"validate").await;
        assert_eq!(validated["validated"],true);
        assert!(validated["contractVersion"].is_null());
        let active=transition(env,&validated,"activate").await;
        let version=active["contractVersion"].as_str().unwrap();
        let (status,issued)=admin_post(&env.router,"/api/db-keys",&env.admin_token,json!({
            "name":"recipes-reader","expiresAt":"2099-01-01T00:00:00Z",
            "grants":[{"resourceId":draft["id"],"contractVersion":version,"operations":["schema","rows"]}]
        })).await;
        assert_eq!(status,StatusCode::CREATED);
        let secret=issued["secret"].as_str().unwrap();
        assert_idle_in_transaction_timeout(env,connection_id,local).await;
        let access=authorize(&env.pool,secret,"recipes","rows",Some(version)).await.unwrap();
        assert_eq!(access.resource_id,draft["id"].as_i64().unwrap());
        assert_eq!(access.key_id,issued["key"]["id"].as_i64().unwrap());
        let app=env.router.clone().layer(Extension(ConnectInfo(std::net::SocketAddr::from(([127,0,0,1],3000)))));
        exercise_recipe(pg,&app,secret,version,schema,role).await;
        detached_recipe(pg,&app,secret,version,schema,role,connection_id).await;
        let path=format!("/api/db-keys/{}",access.key_id);
        assert_eq!(admin_delete(&env.router,&path,&env.admin_token).await.0,StatusCode::NO_CONTENT);
        assert_eq!(authorize(&env.pool,secret,"recipes","rows",Some(version)).await.unwrap_err(),AuthorizationError::Unauthorized);
        call(&app,Some(secret),ROWS,"{}",StatusCode::UNAUTHORIZED).await;
    }).await;
}

/// Hub が DB へ開く接続には、取引の途中で止まったときの期限が付く。
async fn assert_idle_in_transaction_timeout(env: &TestEnv, connection_id: i64, local: bool) {
    let definition = serde_json::from_value(json!({
        "connectionId":connection_id,"schema":"public","table":"unused",
        "allowInsecureLoopback":local,"columns":[]
    }))
    .unwrap();
    let options = crate::db_resources::postgres::options_for(
        &banto_tags::PlcConnectionService::new(env.pool.clone()),
        &definition,
        "banto-hub-test",
    )
    .await
    .unwrap();
    let mut pg = PgConnection::connect_with(&options).await.unwrap();
    let limit: String = sqlx::query_scalar("SHOW idle_in_transaction_session_timeout")
        .fetch_one(&mut pg)
        .await
        .unwrap();
    assert_eq!(limit, "10s");
}

async fn exercise_recipe(
    pg: &mut PgConnection,
    app: &Router,
    secret: &str,
    version: &str,
    schema: &str,
    role: &str,
) {
    let key = Some(secret);
    assert_eq!(
        call(app, key, LIST, "", StatusCode::OK).await,
        json!([{"name":"recipes","contractVersion":version}])
    );
    let contract = call(app, key, SCHEMA, "", StatusCode::OK).await;
    assert_eq!(
        contract["args"],
        json!([{"name":"number","type":"int32","nullable":false}])
    );
    assert_eq!(contract["columns"][1]["maxBytes"], 128);
    assert!(!contract.to_string().contains(schema));
    assert!(!contract.to_string().contains("product_no"));
    let body = |number: i32| {
        json!({"contractVersion":version,"correlationId":"live-1","args":{"number":number}})
            .to_string()
    };
    assert_eq!(
        call(app, key, ROWS, body(41), StatusCode::OK).await,
        json!({"contractVersion":version,"rows":[],"nextCursor":null})
    );
    assert_eq!(
        call(app, key, ROWS, body(42), StatusCode::OK).await,
        json!({"contractVersion":version,"rows":[{"rpm":800,"note":null}],"nextCursor":null})
    );
    assert_eq!(
        call(app, key, ROWS, body(43), StatusCode::CONFLICT).await["code"],
        "multiple_rows"
    );

    // 試験側のロックによる待ち時間超過。解放後は新しい照会が成功する。
    let mut lock = pg.begin().await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "LOCK TABLE {schema}.recipes IN ACCESS EXCLUSIVE MODE"
    )))
    .execute(&mut *lock)
    .await
    .unwrap();
    let timeout = call(app, key, ROWS, body(42), StatusCode::GATEWAY_TIMEOUT).await;
    lock.rollback().await.unwrap();
    assert_eq!(timeout["code"], "timeout");
    call(app, key, ROWS, body(42), StatusCode::OK).await;

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "REVOKE SELECT(speed) ON {schema}.recipes FROM {role}"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    assert_eq!(
        call(app, key, ROWS, body(42), StatusCode::CONFLICT).await["code"],
        "schema_changed"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "GRANT SELECT(speed) ON {schema}.recipes TO {role};
        ALTER TABLE {schema}.recipes ALTER COLUMN speed TYPE bigint"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    assert_eq!(
        call(app, key, ROWS, body(42), StatusCode::CONFLICT).await["code"],
        "schema_changed"
    );
}

/// 切断後もサーバーで動いている実際の SELECT が終了するまで枠を返さない。
async fn detached_recipe(
    pg: &mut PgConnection,
    app: &Router,
    secret: &str,
    version: &str,
    schema: &str,
    role: &str,
    id: i64,
) {
    use crate::db_resources::postgres::available_read_slots;
    use tokio::time::{sleep, timeout, Duration};

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "ALTER TABLE {schema}.recipes RENAME TO source_rows;
         CREATE VIEW {schema}.recipes AS
           SELECT 42::integer AS product_no,800::integer AS speed,NULL::text AS memo FROM pg_sleep(1.5)
           UNION ALL SELECT 44,NULL::integer,NULL::text;
         GRANT SELECT ON {schema}.recipes TO {role};"
    ))).execute(&mut *pg).await.unwrap();
    let body = |number: i32| {
        json!({"contractVersion":version,"correlationId":"disconnect","args":{"number":number}})
            .to_string()
    };
    let mut request = Box::pin(call(app, Some(secret), ROWS, body(42), StatusCode::OK));
    let sleeping = async {
        loop {
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                WHERE usename=$1 AND application_name='banto-hub-recipe' AND wait_event='PgSleep')",
            )
            .bind(role)
            .fetch_one(&mut *pg)
            .await
            .unwrap();
            if active {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _=&mut request=>panic!("長い照会の開始前に応答が完了しました"),
        started=timeout(Duration::from_secs(4),sleeping)=>started.unwrap(),
    }
    assert_eq!(available_read_slots(id), 1);
    drop(request);
    sleep(Duration::from_millis(80)).await;
    assert_eq!(available_read_slots(id), 1);
    timeout(Duration::from_secs(4), async {
        while available_read_slots(id) != 2 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // ビューでは NULL 制約をカタログから判断できない。値の異常は版変更と区別する。
    let invalid = call(
        app,
        Some(secret),
        ROWS,
        body(44),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(invalid["code"], "invalid_value");
}

pub(super) async fn transition(env: &TestEnv, row: &Value, action: &str) -> Value {
    let path = format!("/api/db-resources/{}/{action}", row["id"]);
    let request = Request::post(path)
        .header("Authorization", format!("Bearer {}", env.admin_token))
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
        .header("If-Match", format!("\"{}\"", row["generation"]))
        .body(Body::empty())
        .unwrap();
    let response = env.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let next: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{action}: {next}");
    assert_eq!(next["id"], row["id"]);
    assert!(next["generation"].as_i64().unwrap() > row["generation"].as_i64().unwrap());
    next
}

/// #1692: SDK の `dataset_one` を実 DB まで通し、全部の公開型と NULL・0 件・複数件を読む。
#[tokio::test]
async fn postgres_dataset_one_through_tagclient() {
    with_postgres(dataset_one_through_tagclient).await;
}

async fn dataset_one_through_tagclient(
    pg: &mut PgConnection,
    env: &TestEnv,
    connection_id: i64,
    schema: &str,
    role: &str,
    local: bool,
) {
    use banto_server::{ServerConfig, WriteLedger};
    use banto_tagclient::{DbApiKey, DbClient, DbRowsError, DbValue, Endpoint};

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TABLE {schema}.typed(id bigint NOT NULL, b boolean, i2 smallint, i4 integer,
             i8 bigint, d numeric(8,2), f4 real, f8 double precision, s text, t timestamptz);
         INSERT INTO {schema}.typed VALUES
             (1, true, -32768, 2147483647, -9223372036854775808, -0.5, 0.1, 0.1, 'recipe',
              '2026-12-19T01:00:00.5Z'),
             (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
             (3, false, 0, 0, 0, 0, 0, 0, '', '0001-02-29 00:00:00+00 BC'),
             (4, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
             (4, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
         GRANT SELECT ON {schema}.typed TO {role};"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    let types = [
        ("b", "bool"),
        ("i2", "int16"),
        ("i4", "int32"),
        ("i8", "int64"),
        ("d", "decimal"),
        ("f4", "float32"),
        ("f8", "float64"),
        ("s", "string"),
        ("t", "timestamp"),
    ];
    let mut columns = vec![
        json!({"name":"id","column":"id","role":"argument","dataType":"int64","nullable":false}),
    ];
    for (name, data_type) in types {
        let mut column =
            json!({"name":name,"column":name,"role":"output","dataType":data_type,"nullable":true});
        if data_type == "decimal" {
            column["precision"] = json!(8);
            column["scale"] = json!(2);
        }
        if data_type == "string" {
            column["maxBytes"] = json!(32);
        }
        columns.push(column);
    }
    let (status, draft) = admin_post(
        &env.router,
        "/api/db-resources",
        &env.admin_token,
        json!({
            "name":"typed","kind":"dataset",
            "definition":{"connectionId":connection_id,"schema":schema,"table":"typed",
                "allowInsecureLoopback":local,"mode":"zeroOrOne","columns":columns}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    let validated = transition(env, &draft, "validate").await;
    let active = transition(env, &validated, "activate").await;
    let (status, issued) = admin_post(
        &env.router,
        "/api/db-keys",
        &env.admin_token,
        json!({
            "name":"typed-reader","expiresAt":"2099-01-01T00:00:00Z",
            "grants":[{"resourceId":active["id"],"contractVersion":active["contractVersion"],
                "operations":["schema","rows"]}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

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
    let secret = issued["secret"].as_str().unwrap().to_owned();
    let client = DbClient::new(endpoint, DbApiKey::new(secret).unwrap()).unwrap();
    let contract = client.dataset_schema("typed").await.unwrap();
    let one = |id: i64| [("id".to_owned(), DbValue::Int64(id))];
    let read = async |id: i64| client.dataset_one(&contract, "sdk-1", &one(id)).await;

    let row = read(1).await.unwrap().unwrap();
    assert_eq!(
        row.into_values()
            .into_iter()
            .map(|(_, value)| value)
            .collect::<Vec<_>>(),
        [
            DbValue::Bool(true),
            DbValue::Int16(i16::MIN),
            DbValue::Int32(i32::MAX),
            DbValue::Int64(i64::MIN),
            DbValue::Decimal("-0.50".into()),
            DbValue::Float32(0.1),
            DbValue::Float64(0.1),
            DbValue::String("recipe".into()),
            DbValue::Timestamp("2026-12-19T01:00:00.500Z".into()),
        ]
    );
    let row = read(2).await.unwrap().unwrap();
    assert!(row.iter().all(|(_, value)| *value == DbValue::Null));
    assert_eq!(row.iter().count(), types.len());
    let row = read(3).await.unwrap().unwrap();
    assert_eq!(
        row.get("t"),
        Some(&DbValue::Timestamp("0000-02-29T00:00:00Z".into()))
    );
    assert_eq!(row.get("d"), Some(&DbValue::Decimal("0.00".into())));
    assert_eq!(
        read(4).await,
        Err(DbRowsError::Rejected {
            code: "multiple_rows".into()
        })
    );
    assert_eq!(read(5).await, Ok(None));
    server.stop().await;
}
