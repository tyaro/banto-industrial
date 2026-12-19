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

#[tokio::test]
async fn postgres_saved_connection_through_db_key_revocation() {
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
    let role = format!("hub_reader_{suffix}");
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
        CREATE TABLE {schema}.recipes(product_no integer NOT NULL, speed integer NOT NULL, memo text);
        INSERT INTO {schema}.recipes VALUES (42,800,NULL),(43,200,'first'),(43,300,'second');
        GRANT USAGE ON SCHEMA {schema} TO {role};
        GRANT SELECT(product_no,speed,memo) ON {schema}.recipes TO {role};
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
        let (status,draft)=admin_post(&env.router,"/api/db-resources",&env.admin_token,json!({
            "name":"recipes","kind":"dataset",
            "definition":{"connectionId":conn["id"],"schema":schema,"table":"recipes",
                "allowInsecureLoopback":local,"mode":"zeroOrOne",
                "columns":[
                    {"name":"number","column":"product_no","role":"argument","dataType":"int32","nullable":false},
                    {"name":"rpm","column":"speed","role":"output","dataType":"int32","nullable":false},
                    {"name":"note","column":"memo","role":"output","dataType":"string","nullable":true,"maxBytes":128}
                ]}
        })).await;
        assert_eq!(status,StatusCode::CREATED,"{draft}");
        let validated=transition(&env,&draft,"validate").await;
        assert_eq!(validated["validated"],true);
        assert!(validated["contractVersion"].is_null());
        let active=transition(&env,&validated,"activate").await;
        let version=active["contractVersion"].as_str().unwrap();
        let (status,issued)=admin_post(&env.router,"/api/db-keys",&env.admin_token,json!({
            "name":"recipes-reader","expiresAt":"2099-01-01T00:00:00Z",
            "grants":[{"resourceId":draft["id"],"contractVersion":version,"operations":["schema","rows"]}]
        })).await;
        assert_eq!(status,StatusCode::CREATED);
        let secret=issued["secret"].as_str().unwrap();
        let access=authorize(&env.pool,secret,"recipes","rows",Some(version)).await.unwrap();
        assert_eq!(access.resource_id,draft["id"].as_i64().unwrap());
        assert_eq!(access.key_id,issued["key"]["id"].as_i64().unwrap());
        let app=env.router.clone().layer(Extension(ConnectInfo(std::net::SocketAddr::from(([127,0,0,1],3000)))));
        exercise_recipe(&mut pg,&app,secret,version,&schema,&role).await;
        let path=format!("/api/db-keys/{}",access.key_id);
        assert_eq!(admin_delete(&env.router,&path,&env.admin_token).await.0,StatusCode::NO_CONTENT);
        assert_eq!(authorize(&env.pool,secret,"recipes","rows",Some(version)).await.unwrap_err(),AuthorizationError::Unauthorized);
        call(&app,Some(secret),ROWS,"{}",StatusCode::UNAUTHORIZED).await;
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

async fn transition(env: &TestEnv, row: &Value, action: &str) -> Value {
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
