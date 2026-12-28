//! 実 PostgreSQL で登録先を作るのは試験の管理者だけ。Hub は専用の非所有ロール。
use super::common::{admin_get, admin_post, admin_put, TestEnv};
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
    let peer = SocketAddr::from(([192, 168, 1, 10], 3000));
    let app = with_local_admin_boundary(env.router.clone(), env.local.clone())
        .layer(Extension(ConnectInfo(peer)))
        .layer(Extension(
            crate::runtime::connections::Connections::test_peer(peer),
        ))
        .layer(Extension(DatasetTls));
    let (status, contract) = call(&app, key, SCHEMA, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(contract["values"][0]["precision"], 8);
    assert_eq!(contract["resend"], "manual");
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
    through_tagclient(pg, env, schema, &secret, version).await;
    reflection_pending_after_admission(pg, env, &app, schema, &secret, version).await;
    reflection_pending_after_start(pg, env, &app, schema, &secret, version).await;
    disconnected(pg, env, schema, &secret, version).await;
    disconnect_during_insert_and_commit(pg, env, schema, &secret, version).await;
    audit_recovery(pg, env, &app, schema, &secret, version).await;
    lost_commit_reply(pg, env, &app, schema, role, &secret, version).await;
    scada_report_before_and_after_retention(pg, env, schema).await;
    let automatic = resend_automatic(pg, env, &app, connection_id, schema, role, local).await;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "GRANT SELECT(gross_weight) ON {schema}.auto_batches TO {role}"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    let automatic = (automatic.0.as_str(), automatic.1.as_str());
    audit_failure_recovers_unattended(pg, env, &app, schema, automatic).await;
    unattended_acceptance(pg, env, &app, schema, (&secret, version), automatic).await;
}

/// #1710 §8 の 4: 登録は成功し監査だけが書けないと止まり、直ると人の操作なしに戻る。
/// 登録はやり直さない。
async fn audit_failure_recovers_unattended(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    automatic: (&str, &str),
) {
    let execute = EXECUTE.replace("save_batch", "save_auto");
    let send = |correlation: &str, id: &str| {
        call(
            app,
            Some(automatic.0),
            &execute,
            payload(automatic.1, correlation, id, 40),
        )
    };
    let find = |state: &Value| {
        state["recent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["correlationId"] == "auto-audit")
            .cloned()
            .unwrap()
    };
    let stop = json!({"enabled":false});
    let (status, _) = admin_put(&env.router, CONTROL, &env.admin_token, stop).await;
    assert_eq!(status, StatusCode::OK);
    let mut keep = enable();
    keep["autoResume"] = json!(true);
    let (status, state) = admin_put(&env.router, CONTROL, &env.admin_token, keep).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    sqlx::query(
        "CREATE TRIGGER full BEFORE UPDATE OF result ON hub_db_audit
        WHEN NEW.correlation_id='auto-audit' BEGIN SELECT RAISE(ABORT,'test: full'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    let (status, reply) = send("auto-audit", "audit-1").await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["outcome"], "success");
    let mut task = crate::db_resources::spawn_recovery(env.manager.clone());
    let (_, refused) = send("auto-audit-refused", "audit-2").await;
    assert_eq!(refused["code"], "registration_stopped");
    let (_, failed) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(failed["enabled"], false);
    assert_eq!(failed["auditFailed"], true);
    assert_eq!(find(&failed)["result"], "pending");
    sqlx::query("DROP TRIGGER full")
        .execute(&env.pool)
        .await
        .unwrap();
    let state = timeout(Duration::from_secs(120), async {
        loop {
            let (_, state) = admin_get(&env.router, CONTROL, &env.admin_token).await;
            if state["enabled"] == true {
                return state;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("受付が戻らない");
    assert_eq!(state["auditFailed"], false);
    assert_eq!(state["autoResume"], true);
    assert_eq!(find(&state)["result"], "success");
    assert_eq!(find(&state)["id"], find(&failed)["id"]);
    let (status, next) = send("auto-audit-next", "audit-2").await;
    assert_eq!(status, StatusCode::OK, "{next}");
    assert!(task.stop_and_join(Duration::from_secs(30)).await);
    // 次の試験は行の一覧を確かめるので、ここの行は消しておく。
    let mut stored: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "DELETE FROM {schema}.auto_batches WHERE batch_id LIKE 'audit-%' RETURNING batch_id::text"
    )))
    .fetch_all(&mut *pg)
    .await
    .unwrap();
    stored.sort();
    assert_eq!(stored, ["audit-1", "audit-2"]);
}

/// #1710: `resend: automatic` の定義だけが、重複のときに中身の区分を返して監査に残す。
/// 登録の実行枠は接続 ID ごとでプロセス共通なので、別の試験に分けずに順に流す。
async fn resend_automatic(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    connection_id: i64,
    schema: &str,
    role: &str,
    local: bool,
) -> (String, String) {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE TABLE {schema}.auto_batches(
            record_name varchar(32) NOT NULL, batch_id varchar(64) NOT NULL,
            triggered_at timestamptz NOT NULL, gross_weight numeric(8,2),
            CONSTRAINT auto_identity UNIQUE(record_name,batch_id));
         GRANT INSERT(record_name,batch_id,triggered_at,gross_weight),SELECT(record_name,batch_id)
            ON {schema}.auto_batches TO {role};"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    let mut definition = json!({"connectionId":connection_id,"schema":schema,
        "table":"auto_batches","allowInsecureLoopback":local,"recordName":"line1",
        "uniqueConstraint":"auto_identity","resend":"automatic","columns":[
        {"name":"record","column":"record_name","role":"recordName","dataType":"string","maxBytes":32,"nullable":false},
        {"name":"batch","column":"batch_id","role":"batchId","dataType":"string","maxBytes":64,"nullable":false},
        {"name":"trigger","column":"triggered_at","role":"triggeredAt","dataType":"timestamp","nullable":false},
        {"name":"weight","column":"gross_weight","role":"value","dataType":"decimal","precision":8,"scale":2,"nullable":true}
    ]});
    let (status, draft) = admin_post(
        &env.router,
        "/api/db-resources",
        &env.admin_token,
        json!({"name":"save_auto","kind":"command","definition":definition.take()}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    // 計測値の列を読めないうちは検証できない。
    let request = axum::http::Request::post(format!("/api/db-resources/{}/validate", draft["id"]))
        .header("Authorization", format!("Bearer {}", env.admin_token))
        .header(
            super::common::CLIENT_HEADER.0,
            super::common::CLIENT_HEADER.1,
        )
        .header("If-Match", format!("\"{}\"", draft["generation"]))
        .body(axum::body::Body::empty())
        .unwrap();
    let refused = tower::ServiceExt::oneshot(env.router.clone(), request)
        .await
        .unwrap();
    assert!(refused.status().is_client_error(), "{}", refused.status());
    let grant =
        format!("GRANT SELECT(triggered_at,gross_weight) ON {schema}.auto_batches TO {role}");
    sqlx::raw_sql(AssertSqlSafe(grant.clone()))
        .execute(&mut *pg)
        .await
        .unwrap();
    // 失敗した検証でも世代は進むので読み直す。
    let path = format!("/api/db-resources/{}", draft["id"]);
    let (status, draft) = admin_get(&env.router, &path, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{draft}");
    let validated = super::db_resources_live::transition(env, &draft, "validate").await;
    let active = super::db_resources_live::transition(env, &validated, "activate").await;
    let version = active["contractVersion"].as_str().unwrap();
    let execute = EXECUTE.replace("save_batch", "save_auto");
    let secret = issue(env, &active, "auto-writer", &["schema", "execute"]).await;
    let key = Some(secret.as_str());
    let (status, contract) = call(app, key, &SCHEMA.replace("save_batch", "save_auto"), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(contract["resend"], "automatic");
    // 前の場面の受付状態に依らないよう、一度止めてから再開する。
    let (status, state) = admin_put(
        &env.router,
        CONTROL,
        &env.admin_token,
        json!({"enabled":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    let (status, state) = admin_put(&env.router, CONTROL, &env.admin_token, enable()).await;
    assert_eq!(status, StatusCode::OK, "{state}");

    let (status, first) = call(app, key, &execute, batch(version, "auto-first").to_string()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert!(first.get("content").is_none(), "{first}");
    let expect = |correlation: &str, content: &str| {
        json!({"contractVersion":version,"correlationId":correlation,
            "outcome":"duplicate","code":"already_recorded","content":content})
    };
    let (status, same) = call(app, key, &execute, batch(version, "auto-same").to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{same}");
    assert_eq!(same, expect("auto-same", "match"));
    // 違う値の行が先にあるときは、その応答を失って送り直しても一致にならない。
    for correlation in ["lost", "again"] {
        let mut other = batch(version, correlation);
        other["values"]["weight"] = json!("99.99");
        let (status, reply) = call(app, key, &execute, other.to_string()).await;
        assert_eq!(status, StatusCode::CONFLICT, "{reply}");
        assert_eq!(reply, expect(correlation, "mismatch"));
    }

    // 監査を書けなかった重複も、書き直しで区分が残る。
    sqlx::query(
        "CREATE TRIGGER fail_content_audit BEFORE UPDATE OF result ON hub_db_audit
        WHEN NEW.correlation_id='auto-audit-failure'
        BEGIN SELECT RAISE(ABORT,'test: audit failure'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    let (status, reply) = call(
        app,
        key,
        &execute,
        batch(version, "auto-audit-failure").to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert_eq!(reply, expect("auto-audit-failure", "match"));
    sqlx::query("DROP TRIGGER fail_content_audit")
        .execute(&env.pool)
        .await
        .unwrap();
    let (status, summary) = admin_put(
        &env.router,
        CONTROL,
        &env.admin_token,
        json!({"enabled":false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    let recent = summary["recent"].as_array().unwrap();
    for (correlation, content) in [
        ("auto-first", Value::Null),
        ("auto-same", json!("match")),
        ("again", json!("mismatch")),
        ("auto-audit-failure", json!("match")),
    ] {
        let row = recent
            .iter()
            .find(|row| row["correlationId"] == correlation)
            .unwrap();
        assert_eq!(row["content"], content, "{correlation}");
    }

    // 後から読取り権限を外すと、登録の前の照合で断る。
    let (status, state) = admin_put(&env.router, CONTROL, &env.admin_token, enable()).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    sqlx::raw_sql(AssertSqlSafe(format!(
        "REVOKE SELECT(gross_weight) ON {schema}.auto_batches FROM {role}"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    let (status, denied) = call(app, key, &execute, batch(version, "revoked").to_string()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(denied["code"], "schema_changed");
    let rows: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {schema}.auto_batches"
    )))
    .fetch_one(pg)
    .await
    .unwrap();
    assert_eq!(rows, 1);
    (secret.clone(), version.to_owned())
}

/// #1710 §8 の 1・2・7: 結果不明と強制終了の後も人の操作なしに受付が続き、
/// 送り直しで同じバッチが 1 行だけになる。`manual` の結果不明は `automatic` も止める。
/// 組はどちらも（専用キー、版）。
async fn unattended_acceptance(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    manual: (&str, &str),
    automatic: (&str, &str),
) {
    use crate::db_resources::{postgres::command::lost_reply, recover_commands};
    let execute = EXECUTE.replace("save_batch", "save_auto");
    let send = |correlation: &str, id: &str| {
        call(
            app,
            Some(automatic.0),
            &execute,
            payload(automatic.1, correlation, id, 40),
        )
    };
    let marked = |state: &Value| state["unknownReplies"][0]["count"].as_i64().unwrap_or(0);
    let stop = json!({"enabled":false});
    let (status, _) = admin_put(&env.router, CONTROL, &env.admin_token, stop).await;
    assert_eq!(status, StatusCode::OK);
    let mut keep = enable();
    keep["autoResume"] = json!(true);
    let (status, state) = admin_put(&env.router, CONTROL, &env.admin_token, keep).await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["autoResume"], true);
    assert_eq!(marked(&state), 0);

    // COMMIT の応答が失われても止まらず、送り直しが一致になり、後ろのバッチも入る。
    let (status, lost) = {
        let _fault = lost_reply::arm(schema);
        send("auto-lost", "lost").await
    };
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{lost}");
    assert_eq!(lost["outcome"], "unknown");
    let (_, state) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(state["enabled"], true);
    assert_eq!(state["autoResume"], true);
    assert_eq!(state["unresolved"], 0);
    assert_eq!(marked(&state), 1);
    assert_eq!(state["recent"][0]["result"], "unknown");
    assert_eq!(state["recent"][0]["unknownReply"], true);
    let (_, again) = send("auto-lost-again", "lost").await;
    assert_eq!(again["outcome"], "duplicate", "{again}");
    assert_eq!(again["content"], "match");
    let (status, next) = send("auto-next", "next").await;
    assert_eq!(status, StatusCode::OK, "{next}");

    // 並んだ 2 件の一方が結果不明になっても、もう一方は断られない。
    let (one, two) = {
        let _fault = lost_reply::arm(schema);
        tokio::join!(send("auto-pair-a", "pair-a"), send("auto-pair-b", "pair-b"))
    };
    let mut outcomes = [one.1["outcome"].clone(), two.1["outcome"].clone()];
    outcomes.sort_by_key(|v| v.to_string());
    assert_eq!(outcomes, [json!("success"), json!("unknown")]);

    // 外部の COMMIT の後、監査を書く前に強制終了した状態を作って起動し直す。
    sqlx::query(
        "CREATE TRIGGER killed BEFORE UPDATE OF result ON hub_db_audit
        WHEN NEW.correlation_id='auto-killed' BEGIN SELECT RAISE(ABORT,'test: killed'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    send("auto-killed", "killed").await;
    sqlx::query("DROP TRIGGER killed")
        .execute(&env.pool)
        .await
        .unwrap();
    recover_commands(&env.pool).await.unwrap();
    *env.manager.command_state.lock().await = Default::default();
    let (_, stopped) = send("auto-too-early", "killed").await;
    assert_eq!(stopped["code"], "registration_stopped");
    let resumed = crate::db_resources::resume_commands_at_startup(&env.manager).await;
    assert_eq!(resumed, Ok(true));
    let (_, state) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(state["enabled"], true);
    assert_eq!(state["unresolved"], 0);
    let killed = state["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["correlationId"] == "auto-killed")
        .unwrap();
    assert_eq!(killed["result"], "unknown");
    assert_eq!(killed["unknownReply"], true);
    assert_eq!(marked(&state), 3);
    let (_, again) = send("auto-killed-again", "killed").await;
    assert_eq!(again["outcome"], "duplicate", "{again}");
    assert_eq!(again["content"], "match");
    let stored: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT batch_id::text FROM {schema}.auto_batches ORDER BY batch_id COLLATE \"C\""
    )))
    .fetch_all(&mut *pg)
    .await
    .unwrap();
    assert_eq!(
        stored,
        ["00042", "killed", "lost", "next", "pair-a", "pair-b"]
    );

    // manual の結果不明は、automatic の登録も止める。
    let (_, lost) = {
        let _fault = lost_reply::arm(schema);
        call(
            app,
            Some(manual.0),
            EXECUTE,
            payload(manual.1, "manual-lost", "manual-lost", 41),
        )
        .await
    };
    assert_eq!(lost["outcome"], "unknown", "{lost}");
    let (_, refused) = send("auto-refused", "refused").await;
    assert_eq!(refused["code"], "registration_stopped");
    let (_, state) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(state["enabled"], false);
    assert_eq!(state["autoResume"], false);
    assert_eq!(state["unresolved"], 1);
    assert_eq!(marked(&state), 3);
}

async fn scada_report_before_and_after_retention(
    pg: &mut PgConnection,
    env: &TestEnv,
    schema: &str,
) {
    let before = row_count(pg, schema).await;
    let (status, state) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    let request_id = state["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["correlationId"] == "first" && row["result"] == "success")
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let report = json!({"sourceId":"scada-A","correlationId":"first","requestId":request_id});
    let stored = json!({"transactionsEnded":true,"comparison":"match","resolution":"stored","evidence":"audit"});
    let (status, opened) = admin_post(
        &env.router,
        "/api/db-command-investigations",
        &env.admin_token,
        report.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    assert_eq!(opened["enabled"], false);
    assert_eq!(opened["unresolved"], 1);
    let first = &opened["investigations"][0];
    assert_eq!(first["requestId"], request_id);
    assert_eq!(first["result"], "success");
    let id = first["id"].as_i64().unwrap();
    let close = format!("/api/db-command-investigations/{id}/close");
    let (status, closed) = admin_post(&env.router, &close, &env.admin_token, stored.clone()).await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["unresolved"], 0);
    let confirmed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM hub_db_investigations
        WHERE id=? AND request_id=? AND audit_id=? AND resolution='stored'
        AND comparison='match' AND evidence='audit' AND closed_at IS NOT NULL)",
    )
    .bind(id)
    .bind(request_id)
    .bind(request_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(confirmed);
    assert_eq!(row_count(pg, schema).await, before);
    assert_eq!(
        admin_put(&env.router, CONTROL, &env.admin_token, enable())
            .await
            .0,
        StatusCode::OK
    );

    // この試験の成功監査 1 件だけを保持切れとする。終了した調査記録も一緒に消える。
    let removed = sqlx::query(
        "DELETE FROM hub_db_audit WHERE id=? AND category='command'
        AND action='execute' AND result='success' AND held=0 AND closed_at IS NOT NULL",
    )
    .bind(request_id)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(removed.rows_affected(), 1);
    let (status, opened) = admin_post(
        &env.router,
        "/api/db-command-investigations",
        &env.admin_token,
        report,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    assert_eq!(opened["enabled"], false);
    assert_eq!(opened["unresolved"], 1);
    let expired = &opened["investigations"][0];
    assert_eq!(expired["requestId"], request_id);
    assert_eq!(expired["result"], "unknown");
    let new_id = expired["id"].as_i64().unwrap();
    assert_ne!(new_id, id);
    let close = format!("/api/db-command-investigations/{new_id}/close");
    // 同じ申告で保存行が残っていても、成功の証跡が失われた後は保存確認にできない。
    assert_eq!(
        admin_post(&env.router, &close, &env.admin_token, stored)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        admin_put(&env.router, CONTROL, &env.admin_token, enable())
            .await
            .0,
        StatusCode::CONFLICT
    );
    let unprovable = json!({"transactionsEnded":true,"comparison":"unavailable","resolution":"unprovable","evidence":"none"});
    let (status, closed) = admin_post(&env.router, &close, &env.admin_token, unprovable).await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["enabled"], false);
    assert_eq!(closed["unresolved"], 0);
    let unresolved_result:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM hub_db_investigations i
        JOIN hub_db_audit a ON a.id=i.audit_id WHERE i.id=? AND i.request_id=? AND a.id<>i.request_id
        AND i.comparison='unavailable' AND i.resolution='unprovable' AND i.closed_at IS NOT NULL
        AND a.action='external_report' AND a.result='unknown')")
        .bind(new_id).bind(request_id).fetch_one(&env.pool).await.unwrap();
    assert!(unresolved_result);
    let (status, resumed) = admin_put(&env.router, CONTROL, &env.admin_token, enable()).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["enabled"], true);
    assert_eq!(row_count(pg, schema).await, before);
    let attempts: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT last_value FROM {schema}.attempts"
    )))
    .fetch_one(pg)
    .await
    .unwrap();
    assert_eq!(attempts, 1);
}

async fn lost_commit_reply(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    role: &str,
    secret: &str,
    version: &str,
) {
    // 既存行を採番しないよう、試験用の列を追加した後に既定値を設定する。
    // 再 INSERT が一意制約で無視されても nextval は進むので、行数だけでなく実行回数も検査できる。
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE SEQUENCE {schema}.attempts;
         GRANT USAGE ON SEQUENCE {schema}.attempts TO {role};
         ALTER TABLE {schema}.private_batches ADD COLUMN attempt bigint;
         ALTER TABLE {schema}.private_batches ALTER COLUMN attempt SET DEFAULT nextval('{schema}.attempts');"
    ))).execute(&mut *pg).await.unwrap();
    let before = row_count(pg, schema).await;
    let (status, body) = {
        let _fault = crate::db_resources::postgres::command::lost_reply::arm(schema);
        call(
            app,
            Some(secret),
            EXECUTE,
            payload(version, "lost-reply", "unknown", 6),
        )
        .await
    };
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        body,
        json!({"contractVersion":version,"correlationId":"lost-reply","outcome":"unknown","code":"database_error"})
    );
    assert_eq!(row_count(pg, schema).await, before + 1);
    let stored: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {schema}.private_batches
         WHERE record_name='line1' AND batch_id='unknown' AND gross_weight=11.25
           AND triggered_at='2026-12-19T02:00:06Z'::timestamptz AND attempt=1"
    )))
    .fetch_one(&mut *pg)
    .await
    .unwrap();
    assert_eq!(stored, 1);

    let (status, stopped) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stopped["enabled"], false);
    assert_eq!(stopped["unresolved"], 1);
    let case = &stopped["investigations"][0];
    assert_eq!(case["result"], "unknown");
    assert_eq!(case["correlationId"], "lost-reply");
    let request_id = case["requestId"].as_i64().unwrap();
    assert_eq!(
        admin_put(&env.router, CONTROL, &env.admin_token, enable())
            .await
            .0,
        StatusCode::CONFLICT
    );
    let close = format!(
        "/api/db-command-investigations/{}/close",
        case["id"].as_i64().unwrap()
    );
    // 行の一致だけでは今回の成功とは証明できない。成功監査のない「保存確認」は拒否する。
    assert_eq!(admin_post(&env.router,&close,&env.admin_token,json!({
        "transactionsEnded":true,"comparison":"match","resolution":"stored","evidence":"audit"
    })).await.0,StatusCode::UNPROCESSABLE_ENTITY);
    let (status,closed)=admin_post(&env.router,&close,&env.admin_token,json!({
        "transactionsEnded":true,"comparison":"match","resolution":"unprovable","evidence":"database"
    })).await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["enabled"], false);
    assert_eq!(closed["unresolved"], 0);
    let (status, resumed) = admin_put(&env.router, CONTROL, &env.admin_token, enable()).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["enabled"], true);
    let retained = resumed["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == request_id)
        .unwrap();
    assert_eq!(retained["result"], "unknown");
    let resolution: String = sqlx::query_scalar(
        "SELECT resolution FROM hub_db_investigations WHERE request_id=? AND closed_at IS NOT NULL",
    )
    .bind(request_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(resolution, "unprovable");
    assert_eq!(row_count(pg, schema).await, before + 1);
    let attempts: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT last_value FROM {schema}.attempts"
    )))
    .fetch_one(pg)
    .await
    .unwrap();
    assert_eq!(attempts, 1);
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

/// #1692: SDK の口から実 DB まで通し、成功・重複と、取りやめで 1 行も増えないことを確かめる。
async fn through_tagclient(
    pg: &mut PgConnection,
    env: &TestEnv,
    schema: &str,
    secret: &str,
    version: &str,
) {
    use banto_server::{ServerConfig, WriteLedger};
    use banto_tagclient::{
        DbApiKey, DbBatchId, DbClient, DbCommandRequest, DbDuplicateContent, DbExecuteOutcome,
        DbNotSentReason, DbValue, Endpoint,
    };
    let before = row_count(pg, schema).await;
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
    let endpoint = Endpoint::new(format!("http://{}", server.local_addr())).unwrap();
    let client = DbClient::new(endpoint, DbApiKey::new(secret.into()).unwrap()).unwrap();
    for (correlation, second, approve, expected, rows) in [
        (
            "sdk-cancel",
            20,
            false,
            DbExecuteOutcome::NotSent {
                reason: DbNotSentReason::Cancelled,
            },
            0,
        ),
        ("sdk-first", 21, true, DbExecuteOutcome::Success, 1),
        (
            "sdk-again",
            22,
            true,
            DbExecuteOutcome::Duplicate {
                content: DbDuplicateContent::NotReported,
            },
            1,
        ),
    ] {
        let request = DbCommandRequest {
            contract_version: version.into(),
            correlation_id: correlation.into(),
            record_name: "line1".into(),
            batch_id: DbBatchId::string("sdk").unwrap(),
            triggered_at: format!("2026-12-19T02:00:{second}.5Z"),
            values: vec![("weight".into(), DbValue::Decimal("11.25".into()))],
        };
        let outcome = client
            .execute("save_batch", &request, || std::future::ready(approve))
            .await;
        assert_eq!(outcome, expected, "{correlation}");
        assert_eq!(row_count(pg, schema).await, before + rows);
    }
    server.stop().await;
}

/// #1692: 入口を通った後、登録を始める前に再反映待ちになった要求は、版と相関 ID の付いた
/// failed で断る。`command_state` のロック（先着順）を握る順で、受付の後・開始の前に止める。
async fn reflection_pending_after_admission(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    secret: &str,
    version: &str,
) {
    use futures_util::FutureExt;
    let before = row_count(pg, schema).await;
    let body = payload(version, "reflecting", "reflecting", 30);
    let entrance = env.manager.command_state.lock().await;
    let mut request = Box::pin(call(app, Some(secret), EXECUTE, body.clone()));
    // 次の順番を列に並べてから今のロックを放すので、1 周で実行タスクが進めるのは
    // 高々ロック 1 回分。受付の pending の行が見えた周で止めれば、開始はまだ先。
    let admitted = async move {
        let mut held = entrance;
        loop {
            let mut next = Box::pin(env.manager.command_state.lock());
            assert!((&mut next).now_or_never().is_none());
            drop(held);
            held = next.await;
            let accepted: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM hub_db_audit
                 WHERE category='command' AND correlation_id='reflecting' AND result='pending'",
            )
            .fetch_one(&env.pool)
            .await
            .unwrap();
            if accepted == 1 {
                break held;
            }
            // 握ったまま待ち、実行タスクが列に並ぶ時間を与える。
            sleep(Duration::from_millis(2)).await;
        }
    };
    let held = tokio::select! {
        response=&mut request=>panic!("受付の前に応答しました: {response:?}"),
        waited=timeout(Duration::from_secs(4),admitted)=>waited.expect("登録が受け付けられません"),
    };
    env.manager.set_bundle_pending(true);
    drop(held);
    let (status, result) = request.await;
    env.manager.set_bundle_pending(false);
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{result}");
    assert_eq!(
        result,
        json!({"contractVersion":version,"correlationId":"reflecting",
            "outcome":"failed","code":"reflection_pending"})
    );
    assert_eq!(row_count(pg, schema).await, before);
    let (status, summary) = admin_get(&env.router, CONTROL, &env.admin_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["enabled"], true);
    assert_eq!(summary["pending"], 0);
    assert_eq!(summary["inFlight"], 0);
    assert_eq!(summary["unresolved"], 0);
    let record = summary["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["correlationId"] == "reflecting")
        .unwrap();
    assert_eq!(record["result"], "failed");
    assert_eq!(record["reason"], "reflection_pending");

    let (status, result) = call(app, Some(secret), EXECUTE, body).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(row_count(pg, schema).await, before + 1);
}

/// 開始した登録は、途中で再反映待ちになっても完了させる。
async fn reflection_pending_after_start(
    pg: &mut PgConnection,
    env: &TestEnv,
    app: &Router,
    schema: &str,
    secret: &str,
    version: &str,
) {
    let before = row_count(pg, schema).await;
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
        payload(version, "started", "started", 31),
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
        response=&mut request=>panic!("PG のロック待ちの前に応答しました: {response:?}"),
        waited=timeout(Duration::from_secs(4),waiting)=>waited.expect("PG ロック待ちを観測できません"),
    }
    env.manager.set_bundle_pending(true);
    lock.rollback().await.unwrap();
    let (status, result) = request.await;
    env.manager.set_bundle_pending(false);
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["outcome"], "success");
    assert_eq!(row_count(pg, schema).await, before + 1);
}

async fn disconnected(
    pg: &mut PgConnection,
    env: &TestEnv,
    schema: &str,
    secret: &str,
    version: &str,
) {
    use axum::middleware::{from_fn, Next};
    use banto_server::{ServerConfig, WriteLedger};
    use std::sync::Arc;
    use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Notify};

    let before = row_count(pg, schema).await;
    // BoundServer は POST を TCP 接続から切り離す。通常の Router::oneshot
    // だけでは再現しないため、本番と同じ待受から呼び、応答側の終了を観測する。
    let disconnected = Arc::new(Notify::new());
    let observed = disconnected.clone();
    let app = with_local_admin_boundary(env.router.clone(), env.local.clone()).layer(from_fn(
        move |req: axum::extract::Request, next: Next| {
            let observed = observed.clone();
            async move {
                let response = next.run(req).await;
                if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                    observed.notify_one();
                }
                response
            }
        },
    ));
    let writes = WriteLedger::new();
    let server = crate::runtime::serve_plain(
        ServerConfig {
            bind: "127.0.0.1".into(),
            port: 0,
        },
        app,
        &writes,
    )
    .await
    .unwrap();
    let addr = server.local_addr();
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut lock = pg.begin().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "LOCK TABLE {schema}.private_batches IN ACCESS EXCLUSIVE MODE"
    )))
    .execute(&mut *lock)
    .await
    .unwrap();
    let body = payload(version, "disconnect", "disconnect", 3);
    let request=format!("POST {EXECUTE} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len());
    stream.write_all(request.as_bytes()).await.unwrap();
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
    timeout(Duration::from_secs(4), waiting)
        .await
        .expect("TCP の登録要求が PG のロック待ちに入りません");
    drop(stream);
    // lock_timeout による失敗を切断成功と誤認しない。ロックを保持したまま
    // HTTP 側の切断応答を確認してから、PG 側の後処理を進める。
    timeout(Duration::from_secs(2), disconnected.notified())
        .await
        .expect("POST の切断が登録処理に伝わりません");
    lock.rollback().await.unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            let (status, summary) = admin_get(&env.router, CONTROL, &env.admin_token).await;
            assert_eq!(status, StatusCode::OK);
            let slot = summary["slots"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["kind"] == "command")
                .unwrap();
            if summary["inFlight"] == 0 && slot["inUse"] == 0 && slot["waiting"] == 0 {
                assert_eq!(summary["pending"], 0);
                assert_eq!(summary["enabled"], true);
                let record = summary["recent"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|v| v["correlationId"] == "disconnect")
                    .unwrap();
                assert_eq!(record["result"], "failed");
                assert_eq!(record["reason"], "client_disconnected");
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("切断後の後処理が完了しません");
    server.stop().await;
    assert_eq!(row_count(pg, schema).await, before);
}

/// 前半は INSERT を同じ一意キーで待たせ、後半は遅延外部キーで COMMIT を待たせる。
/// PG に届いた文を見てから切断するので、タイマーや REST 側の実行順に依存しない。
async fn disconnect_during_insert_and_commit(
    pg: &mut PgConnection,
    env: &TestEnv,
    schema: &str,
    secret: &str,
    version: &str,
) {
    use crate::runtime::connections::Connections;
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE TABLE {schema}.lines(name varchar(32) PRIMARY KEY);
         INSERT INTO {schema}.lines VALUES ('line1');
         ALTER TABLE {schema}.private_batches ADD CONSTRAINT line_fk
         FOREIGN KEY(record_name) REFERENCES {schema}.lines(name) DEFERRABLE INITIALLY DEFERRED;"
    )))
    .execute(&mut *pg)
    .await
    .unwrap();
    for (operation, correlation, second) in
        [("INSERT", "watch-before", 7), ("COMMIT", "watch-after", 8)]
    {
        let before = row_count(pg, schema).await;
        let mut lock = pg.begin().await.unwrap();
        let committing = operation == "COMMIT";
        let blocker = if committing {
            format!("SELECT name FROM {schema}.lines WHERE name='line1' FOR UPDATE")
        } else {
            format!(
                "INSERT INTO {schema}.private_batches(record_name,batch_id,triggered_at)
                     VALUES ('line1','watch-before','2026-12-19T02:00:09Z')"
            )
        };
        sqlx::raw_sql(AssertSqlSafe(blocker))
            .execute(&mut *lock)
            .await
            .unwrap();
        let peer = SocketAddr::from(([127, 0, 0, 1], 3000));
        let connections = Connections::test_peer(peer);
        let app = with_local_admin_boundary(env.router.clone(), env.local.clone())
            .layer(Extension(ConnectInfo(peer)))
            .layer(Extension(connections.clone()));
        let mut request = Box::pin(call(
            &app,
            Some(secret),
            EXECUTE,
            payload(version, correlation, correlation, second),
        ));
        let waiting = async {
            loop {
                sqlx::query("SELECT pg_stat_clear_snapshot()")
                    .execute(&mut *lock)
                    .await
                    .unwrap();
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM pg_stat_activity a
                      WHERE pg_backend_pid()=ANY(pg_blocking_pids(a.pid))
                        AND a.application_name='banto-hub-command' AND a.query LIKE $1)",
                )
                .bind(format!("{operation}%"))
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
            _=&mut request=>panic!("{operation} の待機を観測する前に応答が完了しました"),
            started=timeout(Duration::from_secs(4),waiting)=>started.expect("PG ロック待ちを観測できません"),
        }
        connections.sever();
        // INSERT 時は REST future を生かしたまま poll せず、watch の閉鎖だけを
        // PG タスクが直接観測することを確認する。COMMIT 時は応答側を先に破棄する。
        let held = if committing {
            drop(request);
            None
        } else {
            Some(request)
        };
        lock.rollback().await.unwrap();
        let entry = timeout(Duration::from_secs(5), async {
            loop {
                let (status, summary) = admin_get(&env.router, CONTROL, &env.admin_token).await;
                assert_eq!(status, StatusCode::OK);
                if summary["inFlight"] == 0 {
                    assert_eq!(summary["pending"], 0);
                    assert_eq!(summary["enabled"], true);
                    assert_eq!(summary["unresolved"], 0);
                    break summary["recent"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|v| v["correlationId"] == correlation)
                        .unwrap()
                        .clone();
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("切断後の監査が未確定です");
        drop(held);
        if committing {
            assert_eq!(entry["result"], "success");
            assert!(entry["reason"].is_null());
            assert_eq!(row_count(pg, schema).await, before + 1);
        } else {
            assert_eq!(entry["result"], "failed");
            assert_eq!(entry["reason"], "client_disconnected");
            assert_eq!(row_count(pg, schema).await, before);
        }
    }
    sqlx::raw_sql(AssertSqlSafe(format!(
        "ALTER TABLE {schema}.private_batches DROP CONSTRAINT line_fk; DROP TABLE {schema}.lines"
    )))
    .execute(pg)
    .await
    .unwrap();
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
