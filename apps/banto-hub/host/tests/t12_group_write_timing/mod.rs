//! 計測: 大きなグループで、catalog の作り直しと、書込みの許可の口（GET・PUT）にかかる時間
//! （docs/simple-tag-setup-design.md §4.2）。可否は 1 タグごとに番地を解釈して決まる。
//!
//! `cargo test --release -p banto-hub-host --test t12_connection_test group_write_timing -- --ignored --nocapture --test-threads=1`
//! （WASM は `--features wasm-test-fixtures` と、試験用の部品 `BANTO_DEVICE_COMPONENT_WASM`。
//! 読み取り専用のドライバだが、可否を決めるための番地の解釈は同じだけ行う）。

use super::*;
use std::time::Instant;

const ROUNDS: u32 = 5;

/// `protocol` の接続の 1 つのグループに `count` 件のタグを置き、許可したままの状態で測る。
async fn measure(app: &TestApp, protocol: &str, device: &str, settings: Value, count: i64) {
    let conn: i64 = sqlx::query_scalar(
        "INSERT INTO plc_connections (name, protocol, settings) VALUES (?, ?, ?) RETURNING id",
    )
    .bind(format!("line{count}"))
    .bind(protocol)
    .bind(settings.to_string())
    .fetch_one(&app.pool)
    .await
    .unwrap();
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO collection_groups (name, plc_connection_id, period_ms, writable)
         VALUES ('big', ?, 1000, 1) RETURNING id",
    )
    .bind(conn)
    .fetch_one(&app.pool)
    .await
    .unwrap();
    let mut tx = app.pool.begin().await.unwrap();
    for i in 0..count {
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, writable)
             VALUES (?, ?, ?, 'u16', 1)",
        )
        .bind(format!("t{i}"))
        .bind(group)
        .bind(format!("{device}{i}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let snapshot = banto_collect::RegistrySnapshot::load(&app.pool)
        .await
        .unwrap();
    let path = format!("/api/collection-groups/{group}/write-permission");
    let (mut commit, mut get, mut put) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    for _ in 0..ROUNDS {
        let at = Instant::now();
        app.manager.commit_catalog(&snapshot).await.unwrap();
        commit += at.elapsed();
        for writable in [false, true] {
            let at = Instant::now();
            let (status, shown) = session_get(app, &path).await;
            if !writable {
                get += at.elapsed();
            }
            assert_eq!(status, StatusCode::OK, "{shown:?}");
            assert_eq!(shown["tagCount"], count);
            let request = HttpRequest::put(&path)
                .header("Authorization", format!("Bearer {}", app.admin_token))
                .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
                .header("content-type", "application/json")
                .header(
                    "x-banto-expected-write-permission",
                    shown["confirmation"].as_str().unwrap(),
                )
                .body(Body::from(json!({ "writable": writable }).to_string()))
                .unwrap();
            let at = Instant::now();
            let response = app.router.clone().oneshot(request).await.unwrap();
            if !writable {
                put += at.elapsed();
            }
            assert_eq!(response.status(), StatusCode::OK);
        }
    }
    println!(
        "{protocol} tags={count} commit_catalog={:?} GET={:?} PUT={:?} ({ROUNDS} 回の平均)",
        commit / ROUNDS,
        get / ROUNDS,
        put / ROUNDS
    );
    // 次の件数の計測に混ぜない。
    for sql in [
        "DELETE FROM tags",
        "DELETE FROM collection_groups",
        "DELETE FROM plc_connections",
    ] {
        sqlx::query(sql).execute(&app.pool).await.unwrap();
    }
}

async fn session_get(app: &TestApp, path: &str) -> (StatusCode, Value) {
    let request = HttpRequest::get(path)
        .header("Authorization", format!("Bearer {}", app.admin_token))
        .header(CLIENT_HEADER.0, CLIENT_HEADER.1)
        .body(Body::empty())
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "計測用"]
async fn group_write_timing_builtin() {
    let app = test_app("group-write-timing").await;
    let settings =
        json!({"host": "127.0.0.1", "port": 1, "word_order": "low_high", "cpu_type": "R"});
    for count in [2_000, 5_000] {
        measure(&app, "slmp", "D", settings.clone(), count).await;
    }
}

#[cfg(feature = "wasm-test-fixtures")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "計測用: set BANTO_DEVICE_COMPONENT_WASM to the built test component"]
async fn group_write_timing_wasm() {
    let component = std::fs::read(std::env::var("BANTO_DEVICE_COMPONENT_WASM").unwrap()).unwrap();
    let app = test_app_with_manifest(
        "group-write-timing-wasm",
        include_bytes!(
            "../../../../../crates/banto-driver-wasm/tests/fixtures/device-address/manifest.json"
        ),
        &component,
    )
    .await;
    let settings = json!({"host": "127.0.0.1", "port": 1});
    for count in [2_000, 5_000] {
        measure(&app, "device-address-wasm", "D:", settings.clone(), count).await;
    }
}
