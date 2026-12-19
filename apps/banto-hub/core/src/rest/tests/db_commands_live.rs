//! 実 PostgreSQL で登録先を作るのは試験の管理者だけ。Hub は専用の非所有ロール。
use super::common::{admin_get, admin_put, TestEnv};
use super::db_commands::{batch, call, enable, issue, publish, CONTROL, EXECUTE, SCHEMA};
use super::db_resources_live::with_postgres;
use crate::rest::{with_local_admin_boundary, DatasetTls};
use axum::{extract::ConnectInfo, http::StatusCode, Extension, Router};
use serde_json::{json, Value};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use std::net::SocketAddr;
use tokio::time::{sleep, timeout, Duration};

#[tokio::test]
async fn postgres_batch_command_execution_and_duplicate() {
    with_postgres(exercise_batch).await;
}

async fn exercise_batch(
    pg: &mut PgConnection,
    env: &TestEnv,
    connection_id: i64,
    schema: &str,
    role: &str,
    local: bool,
) {
    sqlx::raw_sql(AssertSqlSafe(format!("
            CREATE TABLE {schema}.private_batches(
                record_name varchar(32) NOT NULL, batch_id varchar(64) NOT NULL,
                triggered_at timestamptz NOT NULL, gross_weight numeric(8,2),
                CONSTRAINT record_identity UNIQUE(record_name,batch_id),
                CONSTRAINT other_unique UNIQUE(triggered_at)
            );
            GRANT INSERT(record_name,batch_id,triggered_at,gross_weight),SELECT(record_name,batch_id)
                ON {schema}.private_batches TO {role};"
        ))).execute(&mut *pg).await.unwrap();
    let active = publish(env, connection_id, schema, local, true).await;
    let version = active["contractVersion"].as_str().unwrap();
    let secret = issue(env, &active, "batch-writer", &["schema", "execute"]).await;
    let key = Some(secret.as_str());
    let app = with_local_admin_boundary(env.router.clone(), env.local.clone())
        .layer(Extension(ConnectInfo(SocketAddr::from((
            [192, 168, 1, 10],
            3000,
        )))))
        .layer(Extension(DatasetTls));
    let (status, contract) = call(&app, key, SCHEMA, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(contract["values"][0]["precision"], 8);
    assert!(!contract.to_string().contains(schema));

    let (status, state) = admin_put(&env.router, CONTROL, &env.admin_token, enable()).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    let (status, first) = call(&app, key, EXECUTE, batch(version, "first").to_string()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first,
        json!({"contractVersion":version,"correlationId":"first","outcome":"success"})
    );

    // 時刻・計測値の変更は一意性に影響せず、元の値を応答にも含めない。
    let mut duplicate = batch(version, "second");
    duplicate["values"]["weight"] = json!("99.99");
    duplicate["triggeredAt"] = json!("2026-12-19T01:01:00Z");
    let (status, repeated) = call(&app, key, EXECUTE, duplicate.to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{repeated}");
    assert_eq!(
        repeated,
        json!({"contractVersion":version,"correlationId":"second",
            "outcome":"duplicate","code":"already_recorded"})
    );

    // 別の一意制約の競合は記録済みとは判定できない。
    let mut conflict = batch(version, "other-key");
    conflict["batchId"] = json!("43");
    let (status, rejected) = call(&app, key, EXECUTE, conflict.to_string()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{rejected}");
    assert_eq!(rejected["outcome"], "failed");
    assert_eq!(rejected["code"], "database_error");

    let mut nullable = batch(version, "nullable");
    nullable["batchId"] = json!("42");
    nullable["triggeredAt"] = json!("2026-12-19T01:02:00Z");
    nullable["values"]["weight"] = Value::Null;
    let (status, result) = call(&app, key, EXECUTE, nullable.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{result}");

    // 有効化後の権限変更も実行直前の照合で拒否する。
    sqlx::raw_sql(AssertSqlSafe(format!(
        "REVOKE INSERT(gross_weight) ON {schema}.private_batches FROM {role}"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    let mut denied = batch(version, "withdrawn");
    denied["batchId"] = json!("44");
    denied["triggeredAt"] = json!("2026-12-19T01:03:00Z");
    let (status, result) = call(&app, key, EXECUTE, denied.to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{result}");
    assert_eq!(result["code"], "schema_changed");
    let rows = sqlx::query_as::<_, (String, String, Option<String>, bool)>(AssertSqlSafe(format!(
        "SELECT record_name::text,batch_id::text,gross_weight::text,
                triggered_at='2026-12-19T01:00:00Z'::timestamptz
             FROM {schema}.private_batches ORDER BY triggered_at"
    )))
    .fetch_all(&mut *pg)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "line1".to_owned(),
                "00042".to_owned(),
                Some("11.25".to_owned()),
                true
            ),
            ("line1".to_owned(), "42".to_owned(), None, false),
        ]
    );
    let (status, summary) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["pending"], 0);
    assert_eq!(summary["inFlight"], 0);
    let recent = summary["recent"].as_array().unwrap();
    assert!(recent
        .iter()
        .any(|v| v["correlationId"] == "first" && v["result"] == "success"));
    assert!(recent
        .iter()
        .any(|v| v["correlationId"] == "second" && v["result"] == "duplicate"));
    let audit = summary.to_string();
    for private in [
        "00042",
        "11.25",
        "99.99",
        "gross_weight",
        "private_batches",
        secret.as_str(),
    ] {
        assert!(!audit.contains(&json!(private).to_string()));
    }
    sqlx::raw_sql(AssertSqlSafe(format!(
        "GRANT INSERT(gross_weight) ON {schema}.private_batches TO {role}"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    concurrent(pg, &app, schema, &secret, version).await;
    disconnected(pg, env, &app, schema, &secret, version).await;
    audit_recovery(pg, env, &app, schema, &secret, version).await;
}

async fn row_count(pg: &mut PgConnection, schema: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {schema}.private_batches"
    )))
    .fetch_one(pg)
    .await
    .unwrap()
}

fn payload(version: &str, correlation: &str, id: &str, second: u8) -> String {
    let mut value = batch(version, correlation);
    value["batchId"] = json!(id);
    value["triggeredAt"] = json!(format!("2026-12-19T02:00:{second:02}Z"));
    value.to_string()
}

async fn concurrent(
    pg: &mut PgConnection,
    app: &Router,
    schema: &str,
    secret: &str,
    version: &str,
) {
    let before = row_count(pg, schema).await;
    // 同じ組を異なる相関 ID・合図時刻で要求し、どちらが先でも 1 行だけになる。
    let (one, two) = tokio::join!(
        call(
            app,
            Some(secret),
            EXECUTE,
            payload(version, "parallel-a", "parallel", 1)
        ),
        call(
            app,
            Some(secret),
            EXECUTE,
            payload(version, "parallel-b", "parallel", 2)
        )
    );
    assert_eq!(one.1["correlationId"], "parallel-a");
    assert_eq!(two.1["correlationId"], "parallel-b");
    let (success, duplicate) = if one.0 == StatusCode::OK {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(success.0, StatusCode::OK, "{success:?}");
    assert_eq!(success.1["outcome"], "success");
    assert_eq!(duplicate.0, StatusCode::CONFLICT, "{duplicate:?}");
    assert_eq!(duplicate.1["outcome"], "duplicate");
    assert_eq!(duplicate.1["code"], "already_recorded");
    assert_eq!(row_count(pg, schema).await, before + 1);
}

async fn disconnected(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    secret: &str,
    version: &str,
) {
    let before = row_count(pg, schema).await;
    // ハンドラの呼び出し元を切断する。時間の推量に頼らず PG で対象表の
    // ロック待ちを観測してから要求を破棄し、COMMIT に進まないことを確認。
    let mut lock = pg.begin().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "LOCK TABLE {schema}.private_batches IN ACCESS EXCLUSIVE MODE"
    )))
    .execute(&mut *lock)
    .await
    .unwrap();
    let mut request = Box::pin(call(
        app,
        Some(secret),
        EXECUTE,
        payload(version, "disconnect", "disconnect", 3),
    ));
    let waiting = async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_locks
                WHERE locktype='relation' AND relation=to_regclass($1) AND NOT granted)",
            )
            .bind(format!("{schema}.private_batches"))
            .fetch_one(&mut *lock)
            .await
            .unwrap();
            if blocked {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        result=&mut request=>panic!("ロック待ちを観測する前に要求が完了しました {result:?}"),
        started=timeout(Duration::from_secs(4),waiting)=>started.unwrap(),
    }
    drop(request);
    lock.rollback().await.unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let (status, summary) = admin_get(&env.router, CONTROL, &env.admin_token).await;
            assert_eq!(status, StatusCode::OK);
            if summary["inFlight"] == 0 {
                assert_eq!(summary["pending"], 0);
                assert_eq!(summary["enabled"], true);
                let record = summary["recent"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["correlationId"] == "disconnect")
                    .unwrap();
                assert_eq!(record["result"], "failed");
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("切断後の後処理が完了しません");
    assert_eq!(row_count(pg, schema).await, before);
}

async fn audit_recovery(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    secret: &str,
    version: &str,
) {
    let before = row_count(pg, schema).await;
    // 開始時の pending は通す。外部 COMMIT 後にだけ SQLite の監査更新を故障させる。
    sqlx::query(
        "CREATE TRIGGER fail_command_audit BEFORE UPDATE OF result ON hub_db_audit
        WHEN OLD.category='command' AND OLD.correlation_id='audit-failure'
          AND OLD.result='pending' AND NEW.result='success'
        BEGIN SELECT RAISE(ABORT,'test: failure after external commit'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    let (status, body) = call(
        app,
        Some(secret),
        EXECUTE,
        payload(version, "audit-failure", "confirmed", 4),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"contractVersion":version,"correlationId":"audit-failure","outcome":"success"})
    );
    assert_eq!(row_count(pg, schema).await, before + 1);
    let (status, summary) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["enabled"], false);
    assert_eq!(summary["auditFailed"], true);
    assert_eq!(summary["pending"], 1);
    let pending = summary["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["correlationId"] == "audit-failure")
        .unwrap();
    assert_eq!(pending["result"], "pending");
    let (status, denied) = call(
        app,
        Some(secret),
        EXECUTE,
        payload(version, "after-failure", "blocked", 5),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(denied["code"], "registration_stopped");
    assert_eq!(
        admin_put(&env.router, CONTROL, &env.admin_token, enable())
            .await
            .0,
        StatusCode::CONFLICT
    );
    let stop = json!({"enabled":false});
    let (status, _) = admin_put(&env.router, CONTROL, &env.admin_token, stop.clone()).await;
    assert!(status.is_server_error());
    sqlx::query("DROP TRIGGER fail_command_audit")
        .execute(&env.pool)
        .await
        .unwrap();
    let (status, summary) = admin_put(&env.router, CONTROL, &env.admin_token, stop).await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["enabled"], false);
    assert_eq!(summary["pending"], 0);
    assert_eq!(summary["auditFailed"], false);
    let updated: Vec<_> = summary["recent"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["correlationId"] == "audit-failure")
        .collect();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0]["id"], pending["id"]);
    assert_eq!(updated[0]["result"], "success");
    assert_eq!(row_count(pg, schema).await, before + 1);
    let (status, state) = admin_put(&env.router, CONTROL, &env.admin_token, enable()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["enabled"], true);
    assert_eq!(row_count(pg, schema).await, before + 1);
}
