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
    let with_clock = clock_conn;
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
        .save_settings(1, &ClockSyncSettings::default(), Some(hold.version))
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
}

/// 時計の設定（回路の方式）を持つ接続 1 を、模擬 PLC の `port` へ向けて作る。
fn clock_conn(port: u16, name: &str) -> PlcConnection {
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
}

/// 収集が読むのと同じ native SLMP のセッションを `conn` に張り、つながるまで待つ。
async fn open_clock_session(sessions: &HubSessions, conn: &PlcConnection) {
    let registry = BrokerSimRegistry::new();
    let drivers = sessions.drivers().registry.clone();
    let (settings, _) = registry.resolve(conn, &drivers).await;
    sessions
        .ensure_connection_with_settings(conn, settings.settings().clone())
        .expect("session");
    wait_connected(sessions, conn.id).await;
}

/// 向け先の変更を、接続の書き込みと同じ形（1 つのトランザクション）で DB に書く。
async fn commit_target_change(
    pool: &sqlx::SqlitePool,
    before: PlcConnection,
    after: PlcConnection,
) {
    let mut tx = pool.begin().await.unwrap();
    banto_hub_core::clock_sync::hold_on_target_change(&mut tx, &[before], &[after])
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// #1507 再レビュー（2026-12-10 オーナー）: 保留の確かめ（A で保留なし）の後・セッションを
/// 取る前に A→B が確定し、セッションも B に差し替わっても、その回は B へ何も送らない
/// （取った後に版を確かめ直す）。継ぎ目は `ClockSync::set_after_hold_check`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_after_the_hold_check_and_before_the_session_sends_nothing_to_the_new_plc() {
    use banto_hub_core::audit::AuditLogService;
    use banto_hub_core::clock_sync::{ClockResult, ClockSync, ClockTrigger};
    use banto_hub_core::db::Db;
    use std::sync::Arc;

    let sim_a = Simulator::start().await;
    let sim_b = Simulator::start().await;
    let on_a = clock_conn(sim_a.addr.port(), "line");
    let on_b = clock_conn(sim_b.addr.port(), "line");
    let dir = tempfile::tempdir().unwrap();
    let pool = banto_hub_core::db::init_db(dir.path().join("registry.sqlite3"))
        .await
        .unwrap();
    let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
    let clock = ClockSync::new(pool.clone());
    let sessions = Arc::new(HubSessions::new(
        banto_broker::BackoffConfig::default(),
        common::hub_drivers(),
    ));
    open_clock_session(&sessions, &on_a).await;
    assert_eq!(clock.hold(1).await.unwrap(), None, "A は確かめ済み");

    // 確かめの後・セッションを取る前に、A→B を確定し、セッションを B に差し替える
    // （適用が古いセッションを止めてから新しいのを張るのと同じ順）。
    let switched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (pool, sessions, on_a, on_b, switched) = (
            pool.clone(),
            sessions.clone(),
            on_a.clone(),
            on_b.clone(),
            switched.clone(),
        );
        clock.set_after_hold_check(Some(Arc::new(move |id| {
            let (pool, sessions, on_a, on_b, switched) = (
                pool.clone(),
                sessions.clone(),
                on_a.clone(),
                on_b.clone(),
                switched.clone(),
            );
            let switch: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
                Box::pin(async move {
                    assert_eq!(id, 1);
                    commit_target_change(&pool, on_a, on_b.clone()).await;
                    assert!(sessions.stop_and_join(1).await);
                    open_clock_session(&sessions, &on_b).await;
                    switched.store(true, std::sync::atomic::Ordering::SeqCst);
                });
            switch
        })));
    }
    let b_writes = sim_b.write_command_count();
    let record = clock
        .run(&sessions, &audit, 1, ClockTrigger::Manual, None)
        .await;
    assert!(switched.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(record.result, ClockResult::Rejected, "{record:?}");
    assert_eq!(
        (record.before, record.after, record.time),
        (None, None, None)
    );
    assert_eq!(
        sim_b.write_command_count(),
        b_writes,
        "新しい PLC（B）への書込みは 0 件"
    );
    assert_eq!(sim_a.write_command_count(), 0);
    clock.set_after_hold_check(None);

    sessions.shutdown().await;
    sim_a.stop();
    sim_b.stop();
}

/// #1507 再レビュー（2026-12-10 オーナー）: B を確かめた画面（GET の版）を開いたまま
/// B→C に切り替わった後、古い版での保存は C の保留を解かず、C へは何も送らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_with_the_version_seen_before_a_second_switch_does_not_release_it() {
    use banto_hub_core::audit::AuditLogService;
    use banto_hub_core::clock_sync::{
        ClockResult, ClockSaveError, ClockSync, ClockSyncSettings, ClockTrigger,
    };
    use banto_hub_core::db::Db;

    let sim_a = Simulator::start().await;
    let sim_b = Simulator::start().await;
    let sim_c = Simulator::start().await;
    let on_a = clock_conn(sim_a.addr.port(), "line");
    let on_b = clock_conn(sim_b.addr.port(), "line");
    let on_c = clock_conn(sim_c.addr.port(), "line");
    let dir = tempfile::tempdir().unwrap();
    let pool = banto_hub_core::db::init_db(dir.path().join("registry.sqlite3"))
        .await
        .unwrap();
    let audit = AuditLogService::new(Db::Sqlite(pool.clone()));
    let clock = ClockSync::new(pool.clone());

    // A→B: 画面は B の保留と版を見る。
    commit_target_change(&pool, on_a, on_b.clone()).await;
    let seen = clock.view(1).await.unwrap().hold.expect("held for B");
    // 別の操作で B→C（版が進む）。収集は C を読んでいる。
    commit_target_change(&pool, on_b, on_c.clone()).await;
    let now = clock.hold(1).await.unwrap().expect("held for C");
    assert!(now.version > seen.version, "{seen:?} {now:?}");
    let sessions = HubSessions::new(
        banto_broker::BackoffConfig::default(),
        common::hub_drivers(),
    );
    open_clock_session(&sessions, &on_c).await;

    // 古い画面からの保存（B の版）は断られ、何も保存せず C の保留は残る。
    match clock
        .save_settings(1, &ClockSyncSettings::default(), Some(seen.version))
        .await
    {
        Err(ClockSaveError::HoldVersionMismatch { current, given }) => {
            assert_eq!((current, given), (now.clone(), Some(seen.version)));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(clock.hold(1).await.unwrap(), Some(now.clone()));
    let c_writes = sim_c.write_command_count();
    for trigger in [ClockTrigger::Manual, ClockTrigger::Schedule] {
        let record = clock.run(&sessions, &audit, 1, trigger, None).await;
        assert_eq!(record.result, ClockResult::Rejected, "{record:?}");
    }
    assert_eq!(
        sim_c.write_command_count(),
        c_writes,
        "新しい PLC（C）への書込みは 0 件"
    );
    assert_eq!(sim_b.write_command_count(), 0);
    assert_eq!(sim_a.write_command_count(), 0);

    // C を確かめた版でなら解ける。
    assert_eq!(
        clock
            .save_settings(1, &ClockSyncSettings::default(), Some(now.version))
            .await
            .unwrap(),
        Some(now)
    );
    assert_eq!(clock.hold(1).await.unwrap(), None);

    sessions.shutdown().await;
    sim_a.stop();
    sim_b.stop();
    sim_c.stop();
}

/// #1507 Codex: 指紋から落とすのは、省略と既定が同じ意味のキー
/// （`DriverBase::omitted_means_default_keys`）だけ。Modbus の `word_order` は schema の
/// 既定が `high_low` でも、無いときドライバは `low_high` で読むので、無し ↔ `high_low` は
/// 変化（古いセッションのまま違う語順で読み書きしない）。SLMP の時計のキーは無し ↔
/// 既定（`none`・3000）で変わらない。
#[test]
fn only_keys_whose_omission_means_the_default_leave_the_fingerprint() {
    use banto_driver_api::Settings;
    let drivers = common::hub_drivers();
    let registry = &drivers.registry;
    let fingerprint = |protocol: &str, pairs: &[(&str, &str)]| {
        let mut settings = Settings::new();
        for (key, value) in pairs {
            settings.insert(*key, *value);
        }
        banto_broker::real_dial_fingerprint(registry, protocol, None, &settings)
    };

    let modbus = [("host", "127.0.0.1"), ("port", "502")];
    let modbus_high_low = [modbus[0], modbus[1], ("word_order", "high_low")];
    assert_ne!(
        fingerprint("modbus-tcp", &modbus),
        fingerprint("modbus-tcp", &modbus_high_low),
        "Modbus の word_order 無し（low_high で読む）と high_low は別の向け先"
    );

    let slmp = [("host", "127.0.0.1"), ("port", "5007")];
    let slmp_defaults = [
        slmp[0],
        slmp[1],
        ("clock_method", "none"),
        ("clock_timeout_ms", "3000"),
    ];
    assert_eq!(
        fingerprint("slmp", &slmp),
        fingerprint("slmp", &slmp_defaults),
        "SLMP の時計のキーは無しと既定が同じ"
    );
    assert_ne!(
        fingerprint("slmp", &slmp),
        fingerprint("slmp", &[slmp[0], slmp[1], ("clock_method", "handshake")]),
    );
    // SLMP でも、一覧に無いキー（word_order）は既定と同じ値でも落とさない。
    assert_ne!(
        fingerprint("slmp", &slmp),
        fingerprint("slmp", &[slmp[0], slmp[1], ("word_order", "low_high")]),
    );
}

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
