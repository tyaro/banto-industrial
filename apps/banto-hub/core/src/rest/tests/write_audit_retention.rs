//! #1546: `GET/PUT /api/write-audit/config`（書込み監査の保持）の認可・検証・監査・保存。
//! 剪定そのものは `crate::write_audit::retention` の試験にある。

use super::common::*;
use crate::db::Db;
use crate::settings::HubSettingsExt;
use crate::settings::SettingsService;
use crate::write_audit::{
    AuditPrincipal, ExternalChannel, WriteAuditAction, WriteAuditResult, WriteAuditRow,
    WriteAuditService,
};
use axum::http::StatusCode;
use serde_json::{json, Value};

const PATH: &str = "/api/write-audit/config";

async fn call(
    env: &TestEnv,
    method: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    session_call(&env.router, session_request(method, PATH, token, body)).await
}

#[tokio::test]
async fn the_default_is_90_days_and_2_million_rows_and_it_round_trips() {
    let env = test_env().await;
    let (status, body) = call(&env, "GET", Some(&env.admin_token), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "retentionDays": 90, "retentionRows": 2_000_000 })
    );

    let (status, body) = call(
        &env,
        "PUT",
        Some(&env.admin_token),
        Some(json!({ "retentionDays": 30, "retentionRows": 5000 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "retentionDays": 30, "retentionRows": 5000 }));
    let (_, body) = call(&env, "GET", Some(&env.admin_token), None).await;
    assert_eq!(body, json!({ "retentionDays": 30, "retentionRows": 5000 }));

    // null・0 以下はその軸が無制限（0 は null に正規化して返る）。
    let (status, body) = call(
        &env,
        "PUT",
        Some(&env.admin_token),
        Some(json!({ "retentionDays": null, "retentionRows": 0 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({ "retentionDays": null, "retentionRows": null })
    );
}

/// ほかの保持の設定（`audit_log`・tstore）と混ざらない。
#[tokio::test]
async fn it_does_not_touch_the_audit_log_or_store_retention() {
    let env = test_env().await;
    let settings = SettingsService::new(Db::Sqlite(env.pool.clone()));
    let audit_before = settings.audit_config().await.unwrap();
    let store_before = settings.store_config().await.unwrap();

    let (status, _) = call(
        &env,
        "PUT",
        Some(&env.admin_token),
        Some(json!({ "retentionDays": 7, "retentionRows": 8 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings.audit_config().await.unwrap(), audit_before);
    assert_eq!(settings.store_config().await.unwrap(), store_before);

    let (_, audit) = session_call(
        &env.router,
        session_request("GET", "/api/audit-log/config", Some(&env.admin_token), None),
    )
    .await;
    assert_eq!(audit["retentionRows"], 100_000, "{audit}");
}

#[tokio::test]
async fn out_of_range_values_are_refused_without_saving() {
    let env = test_env().await;
    for body in [
        json!({ "retentionDays": 36_501, "retentionRows": 10 }),
        json!({ "retentionDays": 10, "retentionRows": 1_000_000_001_i64 }),
        json!({ "retentionDays": i64::MAX, "retentionRows": null }),
    ] {
        let (status, resp) = call(&env, "PUT", Some(&env.admin_token), Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{resp}");
    }
    let (_, body) = call(&env, "GET", Some(&env.admin_token), None).await;
    assert_eq!(
        body,
        json!({ "retentionDays": 90, "retentionRows": 2_000_000 })
    );
    // 上限ちょうどは通る。
    let (status, _) = call(
        &env,
        "PUT",
        Some(&env.admin_token),
        Some(json!({ "retentionDays": 36_500, "retentionRows": 1_000_000_000_i64 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// admin 限定（viewer は 403）、未認証は 401。拒否は `settings` の `denied`、成功は
/// 書込み監査の設定と前後の値を持つ `settings_change` が 1 件。
#[tokio::test]
async fn it_is_admin_only_and_the_change_is_audited() {
    let env = test_env().await;
    let put_body = json!({ "retentionDays": 30, "retentionRows": 5000 });

    for method in ["GET", "PUT"] {
        let body = (method == "PUT").then(|| put_body.clone());
        let (status, _) = call(&env, method, Some(&env.viewer_token), body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}");
        let (status, _) = call(&env, method, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method}");
    }
    // 拒否された PUT は何も保存しない。
    let (_, body) = call(&env, "GET", Some(&env.admin_token), None).await;
    assert_eq!(body["retentionDays"], 90);

    let (status, _) = call(&env, "PUT", Some(&env.admin_token), Some(put_body)).await;
    assert_eq!(status, StatusCode::OK);

    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT action, resource, result, detail FROM audit_log \
         WHERE resource IN ('settings', 'write_audit') ORDER BY id",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap();
    let denied = (
        "denied".to_string(),
        "settings".to_string(),
        "denied".to_string(),
    );
    assert_eq!(
        rows.iter()
            .map(|(a, r, s, _)| (a.clone(), r.clone(), s.clone()))
            .collect::<Vec<_>>(),
        vec![
            denied.clone(),
            denied,
            (
                "settings_change".to_string(),
                "settings".to_string(),
                "ok".to_string()
            ),
        ]
    );
    let detail: Value = serde_json::from_str(rows[2].3.as_deref().expect("detail")).unwrap();
    assert_eq!(detail["setting"], "write_audit_retention");
    assert_eq!(
        detail["before"],
        json!({ "retentionDays": 90, "retentionRows": 2_000_000 })
    );
    assert_eq!(
        detail["after"],
        json!({ "retentionDays": 30, "retentionRows": 5000 })
    );
}

/// 剪定のあとも、`GET /api/log-feed` の続きの位置から新しい書込みの行が取れる
/// （`change_seq` が最大の行が残り、番号が巻き戻らない）。
#[tokio::test]
async fn the_log_feed_continues_after_a_prune() {
    let env = test_env().await;
    let write_audit = WriteAuditService::new(env.pool.clone());
    let row = || {
        WriteAuditRow::new(
            AuditPrincipal::api_key(ExternalChannel::Rest, 7, "key", "bh_k"),
            10,
            "line1.temp",
            WriteAuditAction::Write,
            WriteAuditResult::Ok,
        )
    };
    for _ in 0..3 {
        let id = write_audit.insert_row(&row()).await.unwrap();
        sqlx::query("UPDATE hub_write_audit SET ts = '2000-01-01 00:00:00' WHERE id = ?")
            .bind(id)
            .execute(&env.pool)
            .await
            .unwrap();
    }
    let (status, first) = admin_get(&env.router, "/api/log-feed", &env.admin_token).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let cursor = first["cursor"].as_str().expect("cursor").to_string();

    // 全行が期限切れ: 最新の 1 行だけが残る。
    let guard = write_audit.max_id().await.unwrap().unwrap();
    let deleted = write_audit
        .prune_retention(Some(90), None, guard)
        .await
        .unwrap();
    assert_eq!(deleted, 2);

    let fresh = write_audit.insert_row(&row()).await.unwrap();
    let (status, next) = admin_get(
        &env.router,
        &format!("/api/log-feed?cursor={cursor}"),
        &env.admin_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{next}");
    let keys: Vec<&str> = next["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["key"].as_str())
        .collect();
    assert!(keys.contains(&format!("w:{fresh}").as_str()), "{next}");
}
