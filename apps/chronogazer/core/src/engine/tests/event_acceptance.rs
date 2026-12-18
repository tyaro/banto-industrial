//! H2 の受入。親がループバックの模擬 PLC を操作する。子は収集と一覧を実際に動かし、
//! 一覧に各段階の記録が出たら親へ知らせる。収集中の子を強制終了し、親で同じ DB を開き直す。

use super::*;
use crate::tag_thresholds::{TagThresholdService, TagThresholdsPayload};
use banto_historian::archive::{close_event_pass, ARCHIVE_DIR};
use banto_plc::modbus::simulator::Simulator;
use banto_tstore::{Clock, ManualClock, SystemClock};
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use std::collections::BTreeMap;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

const CHILD_DIR: &str = "CHRONOGAZER_TEST_EVENT_CHILD_DIR";
const CHILD_PORT: &str = "CHRONOGAZER_TEST_EVENT_CHILD_PORT";
const STEPS: [(&str, Option<&str>); 6] = [
    ("threshold_entered", Some("H")),
    ("threshold_cleared", Some("H")),
    ("threshold_entered", Some("L")),
    ("threshold_cleared", Some("L")),
    ("plc_disconnected", None),
    ("plc_reconnected", None),
];

async fn collect_in_child(dir: &Path) {
    let port = std::env::var(CHILD_PORT).unwrap().parse().unwrap();
    let cfg = config(dir, EngineListen::Disabled);
    assert!(!cfg.db_path.exists());
    let opened = EngineRuntime::open(cfg).await.unwrap();
    let tag = register_modbus(opened.pool(), port).await;
    TagThresholdService::new(opened.pool().clone())
        .update(
            tag,
            &TagThresholdsPayload {
                threshold_h: Some(80.0),
                threshold_l: Some(20.0),
                expected_revision: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let engine = opened.start().await.unwrap();
    let collect = &engine.services().collect;
    for (i, (kind, level)) in STEPS.iter().enumerate() {
        loop {
            let Readout::Ready { data } = collect.events(EventPage::default()).await else {
                panic!("子で一覧を読めない");
            };
            if data
                .rows
                .iter()
                .any(|row| row.kind == *kind && row.level.as_deref() == *level)
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        std::fs::File::create_new(dir.join(format!("step-{i}"))).unwrap();
    }
    // shutdown は呼ばない。親がこの子を止めるまで収集を続ける。
    std::future::pending::<()>().await;
}

async fn wait_step(child: &mut Child, dir: &Path, i: usize) {
    let marker = dir.join(format!("step-{i}"));
    wait_until(STEPS[i].0, || {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "収集プロセスが先に停止した"
        );
        marker.exists()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_survive_a_killed_collector_in_the_list_and_parquet() {
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        timeout(Duration::from_secs(150), collect_in_child(Path::new(&dir)))
            .await
            .unwrap();
        return;
    }
    let dir = TempDir::new();
    let sim = Simulator::start().await;
    let addr = sim.addr;
    sim.set_holding_register(0, 90);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "engine::tests::event_acceptance::events_survive_a_killed_collector_in_the_list_and_parquet",
            "--nocapture",
        ])
        .env(CHILD_DIR, dir.path())
        .env(CHILD_PORT, addr.port().to_string())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for (i, value) in [50, 10, 50].into_iter().enumerate() {
        wait_step(&mut child, dir.path(), i).await;
        sim.set_holding_register(0, value);
    }
    wait_step(&mut child, dir.path(), 3).await;
    sim.stop();
    wait_step(&mut child, dir.path(), 4).await;
    let sim = timeout(Duration::from_secs(10), async {
        loop {
            match Simulator::start_on(addr).await {
                Ok(sim) => return sim,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    sleep(Duration::from_millis(50)).await
                }
                Err(e) => panic!("模擬 PLC の再開失敗: {e}"),
            }
        }
    })
    .await
    .unwrap();
    sim.set_holding_register(0, 50);
    wait_step(&mut child, dir.path(), 5).await;
    child.kill().await.unwrap();

    let engine = EngineRuntime::start(config(dir.path(), EngineListen::Disabled))
        .await
        .unwrap();
    let collect = &engine.services().collect;
    wait_until("再開後の模擬 PLC の現在値", || {
        matches!(collect.values(), Readout::Ready { data } if data.values().any(|v| v.value == Some(50.0)))
    }).await;
    collect.stop().await.unwrap();
    let CollectorEvents::Historian(writer) = collect.event_history() else {
        panic!("正本を開き直せない");
    };
    writer.drain().await.unwrap();
    let Readout::Ready { data } = collect.events(EventPage::default()).await else {
        panic!("再開後に一覧を読めない");
    };
    assert!(data.gap_in_period);
    let rows = data.rows;
    assert_eq!(rows.iter().filter(|r| r.kind == "abnormal_end").count(), 1);
    let abnormal = rows.iter().find(|r| r.kind == "abnormal_end").unwrap().id;
    assert!(rows
        .iter()
        .any(|r| r.id > abnormal && r.kind == "collection_started"));
    assert!(rows
        .iter()
        .any(|r| r.id > abnormal && r.kind == "plc_connected"));
    for (kind, level) in STEPS {
        let row = rows
            .iter()
            .find(|r| r.id < abnormal && r.kind == kind && r.level.as_deref() == level)
            .unwrap_or_else(|| panic!("再開後の一覧に {kind} {level:?} が無い: {rows:?}"));
        assert_eq!(
            row.limit_value,
            level.map(|l| if l == "H" { 80.0 } else { 20.0 })
        );
    }

    // OS の時計は変えず、締める巡回だけを 2 日先にする。日をまたいだ場合も全ファイルを照合する。
    let clock = ManualClock::new(
        SystemClock.now_ms() + 2 * 86_400_000,
        SystemClock.utc_offset_ms(),
    );
    let (_tx, stop) = tokio::sync::watch::channel(false);
    let report = close_event_pass(writer.store(), &collect.data_place(), &clock, &stop).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let mut expected: BTreeMap<_, _> = rows.into_iter().map(|r| (r.id, r)).collect();
    for (marker, _) in report.exported {
        let month = collect
            .data_dir()
            .join(ARCHIVE_DIR)
            .join(&marker[..4])
            .join(&marker[4..6]);
        let name = marker.strip_suffix(".events.json").unwrap();
        let path = month.join(format!("{name}.parquet"));
        // 0 件の日は印のみ。
        if !path.exists() {
            continue;
        }
        let reader = SerializedFileReader::new(std::fs::File::open(path).unwrap()).unwrap();
        for row in reader.get_row_iter(None).unwrap() {
            let columns = row
                .unwrap()
                .into_columns()
                .into_iter()
                .collect::<BTreeMap<_, _>>();
            let Field::Long(id) = columns["seq"] else {
                panic!("seq が整数ではない")
            };
            let event = expected.remove(&id).expect("一覧と同じ通番");
            assert_eq!(columns["time_ms"], Field::Long(event.ts_ms));
            assert_eq!(columns["kind"], Field::Str(event.kind));
            assert_eq!(
                columns["level"],
                event.level.map_or(Field::Null, Field::Str)
            );
            assert_eq!(
                columns["value"],
                event.value.map_or(Field::Null, Field::Double)
            );
            assert_eq!(
                columns["limit_value"],
                event.limit_value.map_or(Field::Null, Field::Double)
            );
        }
    }
    assert!(expected.is_empty(), "Parquet に無い行: {expected:?}");
    assert!(!engine.shutdown(Duration::from_secs(10)).await.timed_out);
    sim.stop();
}
