use super::common::{
    admin_post, issue_api_key, legacy_api_key, seed_scope_fixture, test_env, v1_get, TestEnv,
};
use axum::http::StatusCode;
use serde_json::json;
use tokio::{
    net::TcpListener,
    time::{timeout, Duration},
};

const READ: &str = "/api/v1/values/line.plan.rows/read-now";

async fn block(env: &TestEnv, listener: &TcpListener) -> i64 {
    block_with_timing(env, listener, serde_json::Value::Null).await
}

async fn block_with_timing(
    env: &TestEnv,
    listener: &TcpListener,
    timing: serde_json::Value,
) -> i64 {
    let (status,conn)=admin_post(&env.router,"/api/plc-connections",&env.admin_token,json!({
        "name":"line","protocol":"slmp","enabled":true,"simulation":false,
        "settings":{"host":"127.0.0.1","port":listener.local_addr().unwrap().port(),"cpu_type":"R"}
    })).await;
    assert_eq!(status, StatusCode::OK, "{conn}");
    let (status,created)=admin_post(&env.router,"/api/word-blocks",&env.admin_token,json!({
        "name":"line.plan.rows","connection":"line","address":"ZR100000","wordCount":320016,"writable":true,
        "timing":timing
    })).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    conn["id"].as_i64().unwrap()
}

#[tokio::test]
async fn read_now_checks_word_range_and_access_before_broker_dispatch() {
    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    block(&env, &socket).await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    for suffix in [
        "",
        "?offset=0",
        "?wordCount=1",
        "?wordCount=0&offset=0",
        "?offset=-1&wordCount=1",
        "?offset=0&wordCount=8193",
        "?offset=320015&wordCount=2",
        "?offset=4294967295&wordCount=1",
        "?offset=1&offset=1&wordCount=1",
        "?offset=0&wordCount=1&wordCount=1",
        "?offset=0&wordCount=1&waitMs=2001",
        "?offset=0&wordCount=1&waitMs=-1",
        "?offset=0&wordCount=1&waitMs=1.5",
        "?offset=0&wordCount=1&waitMs=0&waitMs=1",
        "?offset=0&wordCount=2&v=1",
    ] {
        assert_eq!(
            v1_get(&env.router, &env.admin_token, &format!("{READ}{suffix}"))
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{suffix}"
        );
    }
    for query in [
        "offset=0",
        "wordCount=1",
        "%6fffset=0&wordCount=1",
        "waitMs=0",
    ] {
        assert_eq!(
            v1_get(
                &env.router,
                &env.admin_token,
                &format!("/api/v1/values/line1.fast.temp01/read-now?{query}")
            )
            .await
            .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let (_, legacy) = legacy_api_key(&env.pool, "other", &["read:line.plan.other"]).await;
    let path = format!("{READ}?offset=319984&wordCount=32");
    assert_eq!(
        v1_get(&env.router, legacy["key"].as_str().unwrap(), &path)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        v1_get(&env.router, &env.viewer_token, &path).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        v1_get(
            &env.router,
            &env.admin_token,
            "/api/v1/values/line.plan.rows"
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn word_block_only_connection_starts_one_broker_and_returns_whole_ranges() {
    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = block(&env, &socket).await;
    let (_, published) = issue_api_key(&env.router, &env.admin_token, "published", &[]).await;
    let (_, legacy) = legacy_api_key(&env.pool, "exact", &["read:line.plan.rows"]).await;
    start(&env, id).await;
    for (token, count) in [
        (published["key"].as_str().unwrap(), 32usize),
        (legacy["key"].as_str().unwrap(), 481),
        (&env.viewer_token[..], 1),
    ] {
        let offset = 320016 - count;
        let path = format!("{READ}?offset={offset}&wordCount={count}");
        let (status, body) = retry_busy(async |_| v1_get(&env.router, token, &path).await).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({"tag":"line.plan.rows","offset":offset,"wordCount":count,"values":vec![crate::test_support::FAKE_WORD as u16;count]})
        );
    }
    assert_eq!(
        admin_post(
            &env.router,
            "/api/collection/stop",
            &env.admin_token,
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(env.manager.write_broker_handle_peek(id).is_none());
}

const WRITE: &str = "/api/v1/values/line.plan.rows";

// 製品は 100 ms 以内に始められない、または収集までの余裕が足りないと
// word_block_busy を返す。負荷が高いと起きるので、その応答だけをやり直す。
async fn retry_busy(
    mut send: impl AsyncFnMut(usize) -> (StatusCode, serde_json::Value),
) -> (StatusCode, serde_json::Value) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut attempt = 0;
    loop {
        let (status, body) = send(attempt).await;
        if status != StatusCode::SERVICE_UNAVAILABLE || body["error"] != "word_block_busy" {
            return (status, body);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "word_block_busy が続く: {body}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        attempt += 1;
    }
}

// 監査は correlation_id ごとに 1 行なので、やり直しごとに別の ID を使う。
// 戻り値の 3 つ目は最後に使った ID。
async fn write_words(
    env: &TestEnv,
    router: &axum::Router,
    key: &str,
    data: serde_json::Value,
    correlation: &str,
) -> (StatusCode, serde_json::Value, String) {
    let words = data["values"].as_array().unwrap().len();
    let mut id = correlation.to_owned();
    let (status, body) = retry_busy(async |attempt| {
        if attempt > 0 {
            id = format!("{correlation}-retry{attempt}");
        }
        let mut data = data.clone();
        data["correlation_id"] = json!(id);
        let (status, body) = admin_post(router, WRITE, key, data).await;
        if body["error"] == "word_block_busy" {
            let row = detail(env, &id).await;
            for record in [&body, &row] {
                assert_eq!(record["result"], "failed", "{record}");
                assert_eq!(record["confirmedWords"], 0, "{record}");
                assert_eq!(record["unknownWords"], 0, "{record}");
                assert_eq!(record["rejectedWords"], 0, "{record}");
                assert_eq!(record["unsentWords"], words, "{record}");
            }
            assert_eq!(row["reason"], "word_block_busy", "{row}");
        }
        (status, body)
    })
    .await;
    (status, body, id)
}

async fn detail(env: &TestEnv, id: &str) -> serde_json::Value {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT detail FROM hub_write_audit WHERE correlation_id=? AND word_pending=0",
    )
    .bind(id)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{id}: {rows:?}");
    serde_json::from_str(&rows[0]).unwrap()
}

async fn start(env: &TestEnv, id: i64) {
    let (status, body) = admin_post(
        &env.router,
        "/api/collection/start",
        &env.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    wait_connected(env, id).await;
}

async fn wait_connected(env: &TestEnv, id: i64) {
    timeout(Duration::from_secs(4), async {
        while !matches!(
            env.manager.broker_status(id),
            Some(banto_broker::BrokerConnectionStatus::Connected)
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn word_write_rejects_invalid_ranges_and_audits_refusals() {
    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    block(&env, &socket).await;
    seed_scope_fixture(&env.router, &env.admin_token).await;
    let (_, published) = issue_api_key(&env.router, &env.admin_token, "write", &[]).await;
    let token = published["key"].as_str().unwrap();
    for body in [
        json!({"v":1}),
        json!({"values":[1]}),
        json!({"offset":0}),
        json!({"offset":0,"values":[1],"v":2}),
        json!({"offset":0,"values":[1],"waitMs":1}),
        json!({"offset":0,"values":[]}),
        json!({"offset":-1,"values":[1]}),
        json!({"offset":320015,"values":[1,2]}),
        json!({"offset":0,"values":vec![0;8193]}),
        json!({"offset":0,"values":[1,2,65536]}),
        json!({"offset":0,"values":[1,-1]}),
        json!({"offset":0,"values":[true]}),
        json!({"offset":0,"values":[1.5]}),
    ] {
        let (status, result) = admin_post(&env.router, WRITE, token, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{result}");
    }
    let data = json!({"offset":0,"values":[1]});
    for path in [
        "/api/v1/values/line1.fast.temp01",
        "/api/v1/values/line.plan.rows?offset=0",
        "/api/v1/values/line.plan.rows?waitMs=0",
    ] {
        assert_eq!(
            admin_post(&env.router, path, token, data.clone()).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        )
    }
    assert_eq!(
        admin_post(&env.router, WRITE, &env.admin_token, data.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, legacy) = legacy_api_key(&env.pool, "read_only", &["read:line.plan.rows"]).await;
    for (key, id, status) in [
        (
            legacy["key"].as_str().unwrap(),
            "denied",
            StatusCode::FORBIDDEN,
        ),
        (token, "disabled", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let (actual, result) = admin_post(
            &env.router,
            WRITE,
            key,
            json!({"offset":0,"values":[1],"correlation_id":id}),
        )
        .await;
        assert_eq!(actual, status, "{result}");
        let row = detail(&env, id).await;
        assert_eq!(row["result"], "failed");
        assert_eq!(row["unsentWords"], 1);
    }
}

#[tokio::test]
async fn word_write_confirms_chunks_in_one_audit_and_requires_a_live_peer() {
    use crate::runtime::connections::Connections;
    use axum::{extract::ConnectInfo, Extension};
    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = block(&env, &socket).await;
    let (_, published) = issue_api_key(&env.router, &env.admin_token, "write", &[]).await;
    let (_, legacy) = legacy_api_key(&env.pool, "exact", &["write:line.plan.rows"]).await;
    let (status, body) = admin_post(
        &env.router,
        "/api/write-control/enable",
        &env.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    start(&env, id).await;
    let peer = socket.local_addr().unwrap();
    let connections = Connections::test_peer(peer);
    let router = env
        .router
        .clone()
        .layer(Extension(connections.clone()))
        .layer(Extension(ConnectInfo(peer)));
    let token = published["key"].as_str().unwrap();
    for (key, n) in [(token, 32usize), (legacy["key"].as_str().unwrap(), 961)] {
        let correlation = format!("rows-{n}");
        let offset = 320016 - n;
        let (status, result, correlation) = write_words(
            &env,
            &router,
            key,
            json!({"offset":offset,"values":vec![65535;n]}),
            &correlation,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(
            result,
            json!({"tag":"line.plan.rows","offset":offset,"wordCount":n,"confirmedWords":n,"result":"success","correlation_id":correlation})
        );
        let row = detail(&env, &correlation).await;
        assert_eq!(row["result"], "ok");
        assert_eq!(row["confirmedWords"], n);
        assert_eq!(row["unknownWords"], 0);
        assert_eq!(row["unsentWords"], 0);
        assert!(row.get("values").is_none());
    }
    // 最初の確定と同じトランザクションでキーを停止。2 回目は送信前に拒否する。
    sqlx::query("CREATE TRIGGER trip_after_first_chunk AFTER UPDATE ON hub_write_audit
        WHEN (NEW.correlation_id='trip' OR NEW.correlation_id LIKE 'trip-retry%') AND NEW.word_pending=1 AND json_extract(NEW.detail,'$.confirmedWords')=960
        BEGIN UPDATE api_keys SET tripped_at=datetime('now') WHERE id=NEW.api_key_id; END")
        .execute(&env.pool).await.unwrap();
    let (status, body, correlation) = write_words(
        &env,
        &router,
        legacy["key"].as_str().unwrap(),
        json!({"offset":0,"values":vec![1;961]}),
        "trip",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "key_tripped");
    let row = detail(&env, &correlation).await;
    assert_eq!(row["result"], "partial");
    assert_eq!(row["confirmedWords"], 960);
    assert_eq!(row["unsentWords"], 1);
    connections.sever();
    let (status, body) = admin_post(
        &router,
        WRITE,
        token,
        json!({"offset":0,"values":[1],"correlation_id":"lost"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "client_disconnected");
    assert_eq!(detail(&env, "lost").await["unsentWords"], 1);
    admin_post(
        &env.router,
        "/api/collection/stop",
        &env.admin_token,
        json!({}),
    )
    .await;
}

#[tokio::test]
async fn word_write_reconciles_only_the_acknowledged_chunk_after_audit_timeout() {
    use crate::{rest::word_range::PauseConfirmation, runtime::connections::Connections};
    use axum::{extract::ConnectInfo, Extension};

    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = block_with_timing(
        &env,
        &socket,
        json!({"deadlineMs":600, "reserveMs":100, "stepMs":50}),
    )
    .await;
    let (_, published) = issue_api_key(&env.router, &env.admin_token, "write", &[]).await;
    let token = published["key"].as_str().unwrap();
    let (status, body) = admin_post(
        &env.router,
        "/api/write-control/enable",
        &env.admin_token,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    start(&env, id).await;
    let peer = socket.local_addr().unwrap();
    let router = env
        .router
        .clone()
        .layer(Extension(Connections::test_peer(peer)))
        .layer(Extension(ConnectInfo(peer)));

    // 模擬 PLC の正常応答は届く。監査の保存直前と保存直後だけを保留し、
    // Broker 本来の期限で hook が破棄される両方の順序を検査する。
    for (pause, correlation, words, result) in [
        (PauseConfirmation::BeforeSave, "before", 961usize, "partial"),
        (PauseConfirmation::AfterSave, "after", 32, "failed"),
    ] {
        let paused = router.clone().layer(Extension(pause));
        let (status, body, last) = write_words(
            &env,
            &paused,
            token,
            json!({"offset":16,"values":vec![7;words]}),
            correlation,
        )
        .await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
        assert_eq!(body["error"], "word_block_timeout");
        let row = detail(&env, &last).await;
        assert_eq!(row["reason"], "word_block_timeout");
        for record in [&body, &row] {
            assert_eq!(record["result"], result);
            assert_eq!(record["confirmedWords"], words.min(960));
            assert_eq!(record["unknownWords"], 0);
            assert_eq!(record["rejectedWords"], 0);
            assert_eq!(record["unsentWords"], words.saturating_sub(960));
        }
        wait_connected(&env, id).await;
        let (status, next, _) = write_words(
            &env,
            &router,
            token,
            json!({"offset":4096,"values":[2]}),
            &format!("next-{correlation}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{next}");
        assert_eq!(next["result"], "success");
    }

    // 保存自体の失敗は中断と異なる。成功扱いせず、保留行を残して同じ接続を止める。
    sqlx::query(
        "CREATE TRIGGER fail_confirmation BEFORE UPDATE ON hub_write_audit
        WHEN (NEW.correlation_id='storage' OR NEW.correlation_id LIKE 'storage-retry%') AND json_extract(NEW.detail,'$.confirmedWords')>0
        BEGIN SELECT RAISE(ABORT,'test storage error'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    for (correlation, confirmed) in [("storage", 1), ("blocked", 0)] {
        let (status, body, _) = write_words(
            &env,
            &router,
            token,
            json!({"offset":5000,"values":[8]}),
            correlation,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(body["error"], "word_audit_unavailable");
        assert_eq!(body["result"], "failed");
        assert_eq!(body["confirmedWords"], confirmed);
    }
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM hub_write_audit
        WHERE (correlation_id='storage' OR correlation_id LIKE 'storage-retry%')
        AND word_pending=1 AND json_extract(detail,'$.unknownWords')=1",
    )
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(pending, 1);
    admin_post(
        &env.router,
        "/api/collection/stop",
        &env.admin_token,
        json!({}),
    )
    .await;
}

#[tokio::test]
async fn slow_word_read_interrupts_shared_heartbeat_until_explicit_write_after_reconnect() {
    use crate::test_support::{drivers_with_word_delay, WordDelay};
    use std::sync::{atomic::Ordering, Arc};

    // #1596 ループバックの模擬セッションで範囲読取りの第 2 分割だけ応答を保留。
    // 期限、再接続、REST の判定と生存信号の集計は通常の経路を通す。
    let delay = Arc::new(WordDelay::default());
    let env =
        super::common::test_env_with_drivers(drivers_with_word_delay(Some(delay.clone()))).await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = block_with_timing(
        &env,
        &socket,
        json!({"deadlineMs":2000,"reserveMs":200,"stepMs":35}),
    )
    .await;
    let admin = &env.admin_token;
    let router = &env.router;
    let (status, group) = admin_post(
        router,
        "/api/collection-groups",
        admin,
        json!({"name":"fast","plcConnectionId":id,"periodMs":1000,"enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let (status, tag) = admin_post(
        router,
        "/api/tags",
        admin,
        json!({"name":"alive","collectionGroupId":group["id"],"address":"D14192",
            "dataType":"i16","enabled":true,"writable":true,"writeKind":"heartbeat"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tag}");
    let (status, body) = admin_post(router, "/api/write-control/enable", admin, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, key) = issue_api_key(router, admin, "heartbeat", &[]).await;
    let token = key["key"].as_str().unwrap();
    start(&env, id).await;

    let beat = |v: i32| {
        admin_post(
            router,
            "/api/v1/values/line.fast.alive",
            token,
            json!({"v":v}),
        )
    };
    let (status, body) = beat(1).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let path = format!("{READ}?offset=0&wordCount=8192&waitMs=1500");
    // 予約には新しい生存信号の成功が要るので、やり直しの前に送り直す。
    // 1 秒空けるのは、生存信号が毎秒 2 件までのため。
    let mut beats = 1u64;
    let (status, body) = retry_busy(async |attempt| {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (status, body) = beat(1).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            beats += 1;
        }
        let (status, body) = timeout(Duration::from_secs(5), v1_get(router, token, &path))
            .await
            .unwrap();
        if body["error"] == "word_block_busy" {
            // 2 つ目の分割の直前にも余裕を確かめるので、1 つ目を読んだ後の busy もある。
            // 模擬は通算 2 つ目の分割で止まるため、やり直しの前に数を 0 に戻す。
            let read = delay.chunks.swap(0, Ordering::SeqCst);
            assert!(read <= 1, "2 つ目に入ったのに busy: {read} {body}");
        }
        (status, body)
    })
    .await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    assert_eq!(body["error"], "word_block_timeout");
    assert!(body.get("values").is_none());
    assert_eq!(delay.chunks.load(Ordering::SeqCst), 2);
    timeout(Duration::from_secs(2), async {
        while !matches!(
            env.manager.broker_status(id),
            Some(banto_broker::BrokerConnectionStatus::Reconnecting { .. })
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let (status, body) = timeout(Duration::from_secs(2), beat(0)).await.unwrap();
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"], "write_failed");
    let (status, failed) = v1_get(router, token, "/api/heartbeats").await;
    assert_eq!(status, StatusCode::OK, "{failed}");
    assert_eq!(failed[0]["okCount"], beats);
    assert_eq!(failed[0]["consecutiveFailures"], 1);
    delay.reconnect.notify_one();
    wait_connected(&env, id).await;
    // 接続が戻っただけでは失敗分を再送しない。生存信号は毎秒 2 件まで。
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(delay.writes.load(Ordering::SeqCst), beats);
    let (status, body) = beat(0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(delay.writes.load(Ordering::SeqCst), beats + 1);
    let (status, recovered) = v1_get(router, token, "/api/heartbeats").await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_eq!(recovered[0]["okCount"], beats + 1);
    assert_eq!(recovered[0]["consecutiveFailures"], 0);
    assert_eq!(
        admin_post(router, "/api/collection/stop", admin, json!({}))
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn word_read_waits_for_next_poll_without_yielding_its_reservation() {
    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = block_with_timing(
        &env,
        &socket,
        json!({"deadlineMs":2000,"reserveMs":400,"stepMs":20}),
    )
    .await;
    let token = &env.admin_token;
    let (status, group) = admin_post(
        &env.router,
        "/api/collection-groups",
        token,
        json!({"name":"fast","plcConnectionId":id,"periodMs":1000,"enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let (status, tag) = admin_post(&env.router,"/api/tags",token,
        json!({"name":"temp","collectionGroupId":group["id"],"address":"D0","dataType":"i16","enabled":true})).await;
    assert_eq!(status, StatusCode::OK, "{tag}");
    start(&env, id).await;
    let router = &env.router;
    let read = |wait: u32| async move {
        v1_get(
            router,
            token,
            &format!("{READ}?offset=0&wordCount=1&waitMs={wait}"),
        )
        .await
    };
    let (status, body) = retry_busy(async |_| read(2000).await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let current = env.manager.current_values().unwrap();
    let key = format!("tag:{}", tag["id"]);
    let before = current.received_good_at(&key).unwrap();
    assert_eq!(read(0).await.0, StatusCode::SERVICE_UNAVAILABLE);
    let start = tokio::time::Instant::now();
    assert_eq!(read(40).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert!(start.elapsed() >= Duration::from_millis(40));
    let waiting = read(2000);
    tokio::pin!(waiting);
    tokio::select! {
        early=&mut waiting=>panic!("previous tick was reused: {early:?}"),
        _=tokio::time::sleep(Duration::from_millis(60))=>{}
    }
    // 後続要求は同じ待ち時間を指定しても予約済みの接続で並ばない。
    let (status, _) = timeout(Duration::from_millis(300), read(2000))
        .await
        .unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // 通常の即時読み出しは、範囲読み出しの受付待ち中にも Broker を使える。
    assert_eq!(
        v1_get(&env.router, token, "/api/v1/values/line.fast.temp/read-now")
            .await
            .0,
        StatusCode::OK
    );
    let (status, body) = waiting.await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(current.received_good_at(&key).unwrap() > before);
    admin_post(&env.router, "/api/collection/stop", token, json!({})).await;
}

#[tokio::test]
async fn word_read_refuses_shared_connection_without_timing() {
    let env = test_env().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let id = block(&env, &socket).await;
    let (status, group) = admin_post(
        &env.router,
        "/api/collection-groups",
        &env.admin_token,
        json!({"name":"fast","plcConnectionId":id,"periodMs":100,"enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let (status, tag) = admin_post(
        &env.router,
        "/api/tags",
        &env.admin_token,
        json!({"name":"temp","collectionGroupId":group["id"],"address":"D0","dataType":"i16","enabled":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tag}");
    start(&env, id).await;
    // 即時読出しは無効タグでも成功し得る。周期採取が実際に成功してから timing 不足を検査する。
    let current = env.manager.current_values().unwrap();
    let key = format!("tag:{}", tag["id"].as_i64().unwrap());
    timeout(Duration::from_secs(4), async {
        while current.received_good_at(&key).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the shared connection must collect the enabled numeric tag");
    let path = format!("{READ}?offset=0&wordCount=1&waitMs=2000");
    let (status, _) = timeout(
        Duration::from_millis(500),
        v1_get(&env.router, &env.admin_token, &path),
    )
    .await
    .expect("missing timing cannot be repaired by waiting");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        v1_get(
            &env.router,
            &env.admin_token,
            "/api/v1/values/line.fast.temp/read-now"
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        v1_get(
            &env.router,
            &env.admin_token,
            &format!("{READ}?offset=0&wordCount=1")
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    admin_post(
        &env.router,
        "/api/collection/stop",
        &env.admin_token,
        json!({}),
    )
    .await;
}
