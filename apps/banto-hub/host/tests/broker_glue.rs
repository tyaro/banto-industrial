//! `banto_hub_core::broker_glue` against a real SLMP session (R2b-0).
//!
//! This was a unit test in `apps/banto-hub/core/src/broker_glue.rs`'s
//! `#[cfg(test)] mod tests`. It checks the SLMP frame itself (the simulator's
//! last subcommand: R = `0x0002`, Q = `0x0000`), which needs the real
//! `banto-driver-slmp` - and `banto-hub-core` no longer depends on
//! `banto-drivers` (docs/hub/driver/banto-driver-api-design.md §2.4). Everything it
//! touches (`HubSessions`, `BrokerSimRegistry`) is public, so it moved here
//! unchanged apart from the paths. The other `broker_glue` unit tests stayed in
//! core on its fake drivers (`crate::test_support::test_drivers`).

mod common;

use banto_hub_core::broker_glue::{BrokerSimRegistry, HubSessions};
use banto_plc_write::slmp::simulator::Simulator;
use banto_tags::PlcConnection;

fn conn_of(id: i64, protocol: &str, settings: serde_json::Value) -> PlcConnection {
    let serde_json::Value::Object(settings) = settings else {
        unreachable!("a JSON object literal")
    };
    PlcConnection::from_settings(
        id,
        format!("conn-{id}"),
        protocol.to_string(),
        true,
        false,
        settings,
        1,
    )
}

fn slmp_conn(id: i64, port: u16, cpu: &str) -> PlcConnection {
    conn_of(
        id,
        "slmp",
        serde_json::json!({
            "host": "127.0.0.1", "port": port, "word_order": "low_high", "cpu_type": cpu,
        }),
    )
}

/// #605 → R2b-3a-2: 同じ host/port で CPU だけ R→Q に変えると `resolve` が changed を
/// 返し（設定の指紋が変わる）、セッションを捨てて作り直すとフレームのサブコマンドが
/// Q になる。Modbus では設定を変えずに名前だけ更新しても changed にならない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cpu_only_change_replaces_the_slmp_broker_session() {
    use banto_driver_api::{DataType, TagKind, TagSpec};

    let sim = Simulator::start().await;
    let sessions = HubSessions::new(
        banto_broker::BackoffConfig::default(),
        common::hub_drivers(),
    );
    let registry = BrokerSimRegistry::new();
    let drivers = sessions.drivers().registry.clone();
    let conn = slmp_conn(1, sim.addr.port(), "R");

    let (settings, changed) = registry.resolve(&conn, &drivers).await;
    let settings = settings.settings().clone();
    assert!(changed);
    sessions
        .ensure_connection_with_settings(&conn, settings)
        .expect("R session");
    read_until_connected(&sessions, conn.id).await;
    assert_eq!(sim.last_subcommand(), Some(0x0002), "既定 R のワード読み");

    let (_, changed) = registry.resolve(&conn, &drivers).await;
    assert!(!changed, "同じ CPU ではセッションを捨てない");

    let conn = slmp_conn(1, sim.addr.port(), "Q");
    let (settings, changed) = registry.resolve(&conn, &drivers).await;
    let settings = settings.settings().clone();
    assert!(changed, "CPU だけの変更でも changed");
    assert!(sessions.remove(conn.id));
    sessions
        .ensure_connection_with_settings(&conn, settings)
        .expect("Q session");
    read_until_connected(&sessions, conn.id).await;
    assert_eq!(
        sim.last_subcommand(),
        Some(0x0000),
        "作り直したセッションは Q"
    );

    let mut modbus = conn_of(
        2,
        "modbus-tcp",
        serde_json::json!({
            "host": "127.0.0.1", "port": 502, "unit_id": 1, "word_order": "high_low"
        }),
    );
    let (_, changed) = registry.resolve(&modbus, &drivers).await;
    assert!(changed);
    modbus.name = "renamed-modbus".to_string();
    let (_, changed) = registry.resolve(&modbus, &drivers).await;
    assert!(!changed, "Modbus の名前だけでは再接続しない");

    sessions.shutdown().await;
    sim.stop();

    async fn read_until_connected(sessions: &HubSessions, id: i64) {
        let handle = sessions.handle_for(id).expect("handle");
        let kind = TagKind::numeric(DataType::U16);
        let spec = TagSpec::new(
            common::hub_drivers()
                .registry
                .get("slmp")
                .expect("slmp driver")
                .base()
                .parse_address("D0", &kind)
                .expect("addr"),
            kind,
        );
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match handle.read(vec![spec.clone()]).await {
                Ok(_) => return,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(err) => panic!("read failed: {err}"),
            }
        }
    }
}

/// #1507 レビュー（2026-12-10 オーナー）: 同じ接続の向け先を模擬 PLC A から B へ変えると、
/// 時計の設定（回路の方式の番地）が残るので Hub が保留の印を立て、時計合わせは B に
/// 何も送らずに `rejected` になる（前後の読取りも出さない）。名前だけの変更では立てない。
/// 時計合わせの設定の保存で解け、その後は B へ送る（印が止めていたことの対照）。
///
/// 印を立てる所（`clock_sync::hold_on_target_change`）は、接続の書き込みがすべて通る
/// `rest::preflight_transaction` から呼ばれる（REST・MCP の経路は `tests/mcp.rs` の
/// `a_target_change_holds_the_clock_sync_until_its_settings_are_saved`）。ここでは前後の
/// 接続を直に渡し、実際の native SLMP のセッションで B に届くフレームを数える。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_change_holds_the_clock_sync_and_nothing_reaches_the_new_plc() {
    use banto_hub_core::audit::AuditLogService;
    use banto_hub_core::clock_sync::{
        hold_on_target_change, ClockResult, ClockSync, ClockSyncSettings, ClockTrigger,
    };
    use banto_hub_core::db::Db;

    let sim_a = Simulator::start().await;
    let sim_b = Simulator::start().await;
    let with_clock = |port: u16, name: &str| {
        let mut conn = conn_of(
            1,
            "slmp",
            serde_json::json!({
                "host": "127.0.0.1", "port": port, "word_order": "low_high", "cpu_type": "R",
                "clock_method": "handshake", "clock_set_words": "D3000",
                "clock_request_bit": "M1000", "clock_done_bit": "M1001",
                "clock_read_words": "D3010", "clock_timeout_ms": 500,
            }),
        );
        conn.name = name.to_string();
        conn
    };
    let on_a = with_clock(sim_a.addr.port(), "line");
    let renamed = with_clock(sim_a.addr.port(), "line-renamed");
    let on_b = with_clock(sim_b.addr.port(), "line-renamed");

    let dir = tempfile::tempdir().unwrap();
    let pool = banto_hub_core::db::init_db(dir.path().join("registry.sqlite3"))
        .await
        .unwrap();
    let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
    let clock = ClockSync::new(pool.clone());
    let hold_between = |before: PlcConnection, after: PlcConnection| {
        let pool = pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            hold_on_target_change(&mut tx, &[before], &[after])
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    };

    // 名前だけ: 印は立たない。
    hold_between(on_a.clone(), renamed.clone()).await;
    assert_eq!(clock.hold(1).await.unwrap(), None);
    // 向け先（port）を B へ: 立つ。
    hold_between(renamed, on_b.clone()).await;
    let hold = clock.hold(1).await.unwrap().expect("held");
    assert!(hold.reason.contains("port"), "{hold:?}");

    // 実際の native SLMP のセッションを B に張る（収集が B を読んでいる状態）。
    let sessions = HubSessions::new(
        banto_broker::BackoffConfig::default(),
        common::hub_drivers(),
    );
    let registry = BrokerSimRegistry::new();
    let drivers = sessions.drivers().registry.clone();
    let (settings, _) = registry.resolve(&on_b, &drivers).await;
    sessions
        .ensure_connection_with_settings(&on_b, settings.settings().clone())
        .expect("session to B");
    wait_connected(&sessions, 1).await;

    let (writes, reads) = (sim_b.write_command_count(), sim_b.read_command_count());
    for trigger in [ClockTrigger::Manual, ClockTrigger::Schedule] {
        let record = clock.run(&sessions, &audit, 1, trigger, None).await;
        assert_eq!(record.result, ClockResult::Rejected, "{record:?}");
        assert!(
            record.message.contains("時計の番地を確かめ直すまで"),
            "{record:?}"
        );
        assert_eq!(
            (record.before, record.after, record.time),
            (None, None, None)
        );
    }
    assert_eq!(
        sim_b.write_command_count(),
        writes,
        "B に時計の書込みは届かない"
    );
    assert_eq!(sim_b.read_command_count(), reads, "前後の読取りも出さない");
    assert_eq!(sim_a.write_command_count(), 0);

    // 設定の保存で解ける（解いた印を返す）。その後は B へ送る（模擬 PLC は回路を
    // 持たないので完了が来ず `timeout` だが、時刻のワードと依頼は B に届く）。
    let released = clock
        .save_settings(1, &ClockSyncSettings::default())
        .await
        .unwrap();
    assert_eq!(released, Some(hold));
    assert_eq!(clock.hold(1).await.unwrap(), None);
    let record = clock
        .run(&sessions, &audit, 1, ClockTrigger::Manual, None)
        .await;
    assert_eq!(record.result, ClockResult::Timeout, "{record:?}");
    assert!(sim_b.write_command_count() > writes, "解いた後は B に届く");

    sessions.shutdown().await;
    sim_a.stop();
    sim_b.stop();

    async fn wait_connected(sessions: &HubSessions, id: i64) {
        use banto_driver_api::{DataType, TagKind, TagSpec};
        let handle = sessions.handle_for(id).expect("handle");
        let kind = TagKind::numeric(DataType::U16);
        let spec = TagSpec::new(
            common::hub_drivers()
                .registry
                .get("slmp")
                .expect("slmp driver")
                .base()
                .parse_address("D0", &kind)
                .expect("addr"),
            kind,
        );
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match handle.read(vec![spec.clone()]).await {
                Ok(_) => return,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(err) => panic!("read failed: {err}"),
            }
        }
    }
}
