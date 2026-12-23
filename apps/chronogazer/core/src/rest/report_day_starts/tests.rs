//! `/api/report-day-starts*` の REST の経路（権限・状態コード・監査）。条件の総当たりは
//! `crate::reports::day_start` の試験。

use super::*;
use crate::rest::tests::router_with_role_tokens_pool_and_auth;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

const PATH: &str = "/api/report-day-starts";

async fn send(
    router: &Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("X-Banto-Client", "banto")
        .header("Content-Type", "application/json");
    if let Some(token) = token {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
    let response = router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn input(date: &str, time: &str, revision: i64) -> Option<Value> {
    Some(json!({ "applyFrom": date, "time": time, "expectedRevision": revision }))
}

fn time(time: &str, revision: i64) -> Option<Value> {
    Some(json!({ "time": time, "expectedRevision": revision }))
}

#[tokio::test]
async fn reading_is_for_viewers_and_keys_and_changing_only_for_a_logged_in_admin() {
    let (router, admin, editor, viewer, pool, _) = router_with_role_tokens_pool_and_auth().await;
    let keys = crate::api_keys::ApiKeysService::new(pool.clone());
    let mut issued = vec![];
    for scope in ["read", "config"] {
        let key = keys.issue(scope, vec![scope.into()], None).await.unwrap();
        issued.push(key.key);
    }
    let one = format!("{PATH}/2026-12-24?expectedRevision=0");
    for (token, read, change) in [
        (None, 401, 401),
        (Some(&viewer), 200, 403),
        (Some(&editor), 200, 403),
        (Some(&issued[0]), 200, 403),
        (Some(&issued[1]), 200, 403),
    ] {
        let token = token.map(String::as_str);
        assert_eq!(send(&router, "GET", PATH, token, None).await.0, read);
        let body = input("2026-12-24", "08:30", 0);
        assert_eq!(send(&router, "POST", PATH, token, body).await.0, change);
        let body = time("08:30", 0);
        assert_eq!(send(&router, "PUT", &one, token, body).await.0, change);
        assert_eq!(send(&router, "DELETE", &one, token, None).await.0, change);
    }
    let (status, body) = send(&router, "GET", PATH, Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&body["revision"], &body["starts"]),
        (&json!(0), &json!([]))
    );
    assert_eq!(body["earliestApplyFrom"], Value::Null);
    let denied: Vec<(String, String)> = sqlx::query_as(
        "SELECT actor_username, detail FROM audit_log
         WHERE resource='report_day_starts' AND origin='rest' AND result='denied' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // API キーは手前の reject_api_key が `api_keys` として記録する。
    let names: Vec<_> = denied.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["viewer", "viewer", "viewer", "editor", "editor", "editor"]
    );
    assert!(denied.iter().all(|(_, d)| d.contains("2026-12-24")));
}

#[tokio::test]
async fn only_a_logged_in_admin_sees_who_changed_the_setting() {
    let (router, admin, editor, viewer, pool, _) = router_with_role_tokens_pool_and_auth().await;
    let body = input("2026-12-24", "08:30", 0);
    let (_, added) = send(&router, "POST", PATH, Some(&admin), body).await;
    let (_, read) = send(&router, "GET", PATH, Some(&admin), None).await;
    assert_eq!(read["starts"][0]["changedBy"], "testadmin");
    assert_eq!(read, added);
    let mut hidden = read;
    let row = hidden["starts"][0].as_object_mut().unwrap();
    row.remove("changedBy").unwrap();
    assert!(row["changedAtMs"].as_i64().unwrap() > 0);
    let keys = crate::api_keys::ApiKeysService::new(pool.clone());
    let mut tokens = vec![viewer, editor];
    for scope in ["read", "config"] {
        let key = keys.issue(scope, vec![scope.into()], None).await.unwrap();
        tokens.push(key.key);
    }
    for token in &tokens {
        let (status, read) = send(&router, "GET", PATH, Some(token), None).await;
        assert_eq!(status, StatusCode::OK);
        // null でも空文字でもなく、欄が無い。ほかの欄は管理者と同じ。
        assert_eq!(read, hidden);
    }
}

#[tokio::test]
async fn an_admin_adds_changes_and_removes_with_conflicts_errors_and_audit() {
    let (router, admin, _, _, pool, _) = router_with_role_tokens_pool_and_auth().await;
    let admin = Some(admin.as_str());
    let post = |body| send(&router, "POST", PATH, admin, body);
    let (status, added) = post(input("2026-12-24", "08:30", 0)).await;
    assert_eq!(status, StatusCode::OK, "{added}");
    assert_eq!(added["revision"], 1);
    assert_eq!(added["starts"][0]["applyFrom"], "2026-12-24");
    assert_eq!(added["starts"][0]["time"], "08:30");
    assert_eq!(added["starts"][0]["changedBy"], "testadmin");
    assert!(added["starts"][0]["changedAtMs"].as_i64().unwrap() > 0);
    let (_, read) = send(&router, "GET", PATH, admin, None).await;
    assert_eq!(read, added);

    let missing = Some(json!({ "applyFrom": "2026-12-25", "time": "09:00" }));
    for (body, code, field) in [
        (input("2026-12-25", "09:00", 0), 409, "expectedRevision"),
        (missing, 409, "expectedRevision"),
        (input("2026-12-24", "09:00", 1), 422, "applyFrom"),
        (input("2026-02-30", "09:00", 1), 422, "applyFrom"),
        (input("2026-12-25", "24:00", 1), 422, "time"),
    ] {
        let (status, error) = post(body).await;
        assert_eq!(status, code, "{error}");
        assert_eq!(error["kind"], "validation");
        assert_eq!(error["field_errors"][0]["field"], field);
    }
    let put = |date: &str, body| {
        let path = format!("{PATH}/{date}");
        let router = &router;
        async move { send(router, "PUT", &path, admin, body).await }
    };
    for (date, body, code, field) in [
        ("2026-12-24", time("07:30", 0), 409, "expectedRevision"),
        (
            "2026-12-24",
            Some(json!({ "time": "07:30" })),
            409,
            "expectedRevision",
        ),
        ("2026-12-24", time("24:00", 1), 422, "time"),
        ("x", time("07:30", 1), 422, "applyFrom"),
    ] {
        let (status, error) = put(date, body).await;
        assert_eq!(status, code, "{error}");
        assert_eq!(error["field_errors"][0]["field"], field);
    }
    assert_eq!(put("2026-12-25", time("07:30", 1)).await.0, 404);
    // 未知の欄（適用開始日の付け替えを含む）は断る。
    assert_eq!(
        put("2026-12-24", input("2026-12-25", "07:30", 1)).await.0,
        422
    );
    let (_, read) = send(&router, "GET", PATH, admin, None).await;
    assert_eq!(read, added, "断った変更は何も変えない");
    let (status, changed) = put("2026-12-24", time("07:30", 1)).await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["revision"], 2);
    assert_eq!(changed["starts"].as_array().unwrap().len(), 1);
    assert_eq!(changed["starts"][0]["time"], "07:30");

    for (path, code) in [
        ("2026-12-24?expectedRevision=1", 409),
        ("2026-12-24", 409),
        ("2026-12-25?expectedRevision=2", 404),
        ("x?expectedRevision=2", 422),
    ] {
        let path = format!("{PATH}/{path}");
        let (status, error) = send(&router, "DELETE", &path, admin, None).await;
        assert_eq!(status, code, "{path}: {error}");
    }
    let path = format!("{PATH}/2026-12-24?expectedRevision=2");
    let (status, removed) = send(&router, "DELETE", &path, admin, None).await;
    assert_eq!(status, StatusCode::OK, "{removed}");
    assert_eq!(
        (&removed["revision"], &removed["starts"]),
        (&json!(3), &json!([]))
    );

    // 成功だけを残す。前後の時刻が分かる。
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT action, result, entity_id, detail FROM audit_log
         WHERE resource='report_day_starts' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let rows: Vec<_> = rows
        .iter()
        .map(|(action, result, entity, detail)| {
            let detail: Value = serde_json::from_str(detail).unwrap();
            (action.as_str(), result.as_str(), entity.as_str(), detail)
        })
        .collect();
    let detail = |before: &str, after: &str, revision: i64| json!({ "applyFrom": "2026-12-24", "before": before, "after": after, "revision": revision });
    assert_eq!(
        rows,
        [
            ("create", "ok", "2026-12-24", detail("00:00", "08:30", 1)),
            ("update", "ok", "2026-12-24", detail("08:30", "07:30", 2)),
            ("delete", "ok", "2026-12-24", detail("07:30", "00:00", 3)),
        ]
    );
}

/// 共通認証に参加した管理者と、この PC からの管理者の接続は変えられる（警報の接続設定と同じ）。
#[tokio::test]
async fn joined_and_local_admins_can_change_but_other_subjects_cannot() {
    let (_, _, _, _, pool, _) = router_with_role_tokens_pool_and_auth().await;
    let audit = AuditLogService::new(crate::db::Db::Sqlite(pool.clone()));
    let dir = crate::test_support::TempDir::new();
    let drivers = crate::test_support::drivers();
    let collect = CollectorService::new(pool.clone(), dir.path().join("data"), drivers);
    let actor = AuditActor {
        username: "joined".into(),
        id: None,
        uid: Some("sub-1".into()),
        role: "admin".into(),
        kind: "account".into(),
    };
    let local = |role| FreeTrendActor::LocalDesktop { role };
    use crate::users::Role;
    let mut revision = 0;
    for (session, allowed) in [
        (
            FreeTrendActor::from_subject("joined", "admin", Some("sub-1")),
            true,
        ),
        (local(Role::Admin), true),
        (
            FreeTrendActor::from_subject("joined", "editor", Some("sub-1")),
            false,
        ),
        (local(Role::Editor), false),
        (FreeTrendActor::ReadOnly, false),
    ] {
        let payload = ReportDayStartPayload {
            apply_from: format!("2027-01-{:02}", revision + 1),
            time: "08:30".into(),
            expected_revision: Some(revision),
        };
        let result = add_as(&collect, &audit, &actor, &session, "tauri", &payload).await;
        if allowed {
            assert_eq!(
                result.unwrap().starts.last().unwrap().changed_by.as_deref(),
                Some("joined")
            );
            revision += 1;
        } else {
            assert!(matches!(result, Err(BantoError::Forbidden)));
        }
    }
    let denied: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE resource='report_day_starts' AND result='denied'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(denied, 3);
}
