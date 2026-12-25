//! #1669: [`BrokerHandle::write_sequence`] on the fake device.
use super::*;
use std::sync::atomic::AtomicBool;

pub(super) async fn setup() -> (SessionDirectory, BrokerHandle, FakePlc) {
    let plc = FakePlc::new();
    let directory = SessionDirectory::new(
        fake::registry_of(FakeDriver::new(ID, plc.clone())),
        BrokerOptions::default(),
        Arc::new(watch::channel(false).0),
    );
    let handle = directory.ensure_connection(&conn(7, 5000)).unwrap();
    let _ = read_once_connected(&handle, vec![rspec("D0", DataType::U16)]).await;
    plc.clear_calls();
    (directory, handle, plc)
}

pub(super) fn expecting(generation: Option<WriteGeneration>) -> WriteExpectation {
    WriteExpectation {
        target: WriteTargetFingerprint::of_connection(&conn(7, 5000), false),
        generation,
    }
}

pub(super) fn open() -> SendGate {
    Arc::new(|| Ok(()))
}

pub(super) fn refusal() -> SendRefusal {
    SendRefusal {
        code: "closed",
        detail: "fake".into(),
    }
}

/// A gate that refuses once the flag is set.
pub(super) fn closable() -> (SendGate, Arc<AtomicBool>) {
    let closed = Arc::new(AtomicBool::new(false));
    let seen = closed.clone();
    let gate = move || match seen.load(Ordering::SeqCst) {
        true => Err(refusal()),
        false => Ok(()),
    };
    (Arc::new(gate), closed)
}

pub(super) fn trigger(canonical: &str) -> WriteItem {
    WriteItem::new(rspec(canonical, DataType::Bit), Value::Bit(true))
}

fn guard(canonical: &str, expected: f64) -> Option<SequenceGuard> {
    Some(SequenceGuard {
        spec: rspec(canonical, DataType::U16),
        expected: Value::F64(expected),
    })
}

fn not_sent(reason: NotSentReason) -> SequenceItem {
    SequenceItem::NotSent(reason)
}

pub(super) fn device_error() -> ItemError {
    ItemError::Rejected("fake".into())
}

/// Descending, adjacent, and a bit in a word before the word itself: the
/// caller's order is the wire order, one item per call.
#[tokio::test]
async fn items_reach_the_driver_one_by_one_in_the_callers_order() {
    let (dir, handle, plc) = setup().await;
    let items = vec![
        trigger("D5.0"),
        witem("D11", 1.0),
        witem("D10", 2.0),
        witem("D5", 3.0),
    ];
    let result = handle
        .write_sequence(items, None, expecting(None), open())
        .await;
    assert_eq!(result, vec![SequenceItem::Written; 4]);
    assert_eq!(plc.calls(), ["W:D5.0", "W:D11", "W:D10", "W:D5"]);
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn no_other_job_runs_between_the_guard_and_the_last_item() {
    let (dir, handle, plc) = setup().await;
    plc.set_behaviour(Behaviour::Steps {
        steps: 1,
        phase: Duration::from_millis(5),
        deadline: Duration::from_secs(5),
    });
    // The rivals are queued while the guard is being read.
    let sequence = handle.write_sequence(
        vec![witem("D3", 1.0), witem("D2", 2.0), witem("D1", 3.0)],
        guard("D0", 0.0),
        expecting(None),
        open(),
    );
    let rivals = async {
        while plc.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::join!(
            handle.read(vec![rspec("D90", DataType::U16)]),
            handle.write(vec![witem("D91", 1.0)]),
        )
    };
    let (result, (read, write)) = tokio::join!(sequence, rivals);
    assert_eq!(result, vec![SequenceItem::Written; 3]);
    assert!(read.is_ok() && write.is_ok());
    let calls = plc.calls();
    assert_eq!(calls[..4], ["R:D0", "W:D3", "W:D2", "W:D1"], "{calls:?}");
    assert_eq!(calls.len(), 6);
    dir.stop_and_join(7).await;
}

/// A refused item and an item of unknown effect both stop the sequence; the
/// connection is kept.
#[tokio::test]
async fn an_item_error_stops_the_rest_and_keeps_the_session() {
    for error in [device_error(), ItemError::Indeterminate("fake".into())] {
        let (dir, handle, plc) = setup().await;
        plc.refuse_item("D2", error.clone());
        let result = handle
            .write_sequence(
                vec![witem("D1", 1.0), witem("D2", 2.0), trigger("D3")],
                None,
                expecting(None),
                open(),
            )
            .await;
        assert_eq!(
            result,
            vec![
                SequenceItem::Written,
                SequenceItem::Failed(error),
                not_sent(NotSentReason::EarlierItem),
            ]
        );
        assert_eq!(plc.calls(), ["W:D1", "W:D2"]);
        assert_eq!(
            *handle.status_watch().borrow(),
            BrokerConnectionStatus::Connected
        );
        dir.stop_and_join(7).await;
    }
}

#[tokio::test]
async fn a_fatal_error_leaves_that_item_unknown_and_drops_the_session() {
    let (dir, handle, plc) = setup().await;
    let armed = plc.clone();
    plc.after_call("D1", move || armed.fail_next_call());
    let mut status = handle.status_watch();
    status.borrow_and_update();
    let result = handle
        .write_sequence(
            vec![witem("D1", 1.0), witem("D2", 2.0), trigger("D3")],
            None,
            expecting(None),
            open(),
        )
        .await;
    assert_eq!(result[0], SequenceItem::Written);
    assert!(
        matches!(
            result[1],
            SequenceItem::Unknown(BrokerError::ConnectionFailed { .. })
        ),
        "{result:?}"
    );
    assert_eq!(result[2], not_sent(NotSentReason::EarlierItem));
    assert_eq!(plc.calls(), ["W:D1", "W:D2"], "never resent");
    status.changed().await.unwrap();
    // The session comes back by itself.
    wait_connected(&handle).await;
    dir.stop_and_join(7).await;
}

/// A driver that never answers still ends at the one-item bound.
#[tokio::test(start_paused = true)]
async fn a_hanging_write_ends_unknown_at_the_job_limit() {
    let (dir, handle, plc) = setup().await;
    plc.set_behaviour(Behaviour::Hang);
    let started = tokio::time::Instant::now();
    let result = handle
        .write_sequence(
            vec![witem("D1", 1.0), trigger("D2")],
            None,
            expecting(None),
            open(),
        )
        .await;
    assert!(
        started.elapsed()
            <= write_job_limit(1, SessionTimeouts::default().response) + Duration::from_secs(1)
    );
    assert!(matches!(result[0], SequenceItem::Unknown(_)), "{result:?}");
    assert_eq!(result[1], not_sent(NotSentReason::EarlierItem));
    assert_eq!(plc.calls(), ["W:D1"]);
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn a_generation_change_midway_stops_the_rest() {
    let (dir, handle, plc) = setup().await;
    let epoch = Arc::new(AtomicU64::new(0));
    let generation = WriteGeneration::capture(epoch.clone());
    let bump = epoch.clone();
    plc.after_call("D1", move || {
        bump.fetch_add(1, Ordering::SeqCst);
    });
    let result = handle
        .write_sequence(
            vec![witem("D1", 1.0), witem("D2", 2.0), trigger("D3")],
            None,
            expecting(Some(generation.clone())),
            open(),
        )
        .await;
    assert_eq!(result[0], SequenceItem::Written);
    for item in &result[1..] {
        assert!(
            matches!(
                item,
                SequenceItem::NotSent(NotSentReason::Changed(ItemError::TargetChanged(_)))
            ),
            "{result:?}"
        );
    }
    assert_eq!(plc.calls(), ["W:D1"]);

    // Stale from the start, and stale after the guard was read.
    plc.clear_calls();
    let stale = handle
        .write_sequence(
            vec![witem("D1", 1.0)],
            guard("D0", 0.0),
            expecting(Some(generation)),
            open(),
        )
        .await;
    assert!(matches!(
        stale[..],
        [SequenceItem::NotSent(NotSentReason::Changed(_))]
    ));
    assert!(plc.calls().is_empty(), "not even the guard was read");
    let generation = WriteGeneration::capture(epoch.clone());
    plc.after_call("D0", move || {
        epoch.fetch_add(1, Ordering::SeqCst);
    });
    let stale = handle
        .write_sequence(
            vec![witem("D1", 1.0)],
            guard("D0", 0.0),
            expecting(Some(generation)),
            open(),
        )
        .await;
    assert!(matches!(
        stale[..],
        [SequenceItem::NotSent(NotSentReason::Changed(_))]
    ));
    assert_eq!(plc.calls(), ["R:D0"]);
    dir.stop_and_join(7).await;
}

/// Closed before the guard is read, before the first item, and after it: the
/// items already sent keep their result, the rest never reaches the driver.
#[tokio::test]
async fn a_closed_gate_keeps_the_unsent_items_off_the_wire() {
    for (close_after, sent, calls) in [
        (None, 0, vec![]),
        (Some("D0"), 0, vec!["R:D0"]),
        (Some("D1"), 1, vec!["R:D0", "W:D1"]),
    ] {
        let (dir, handle, plc) = setup().await;
        let (gate, closed) = closable();
        match close_after {
            None => closed.store(true, Ordering::SeqCst),
            Some(address) => {
                plc.after_call(address, move || closed.store(true, Ordering::SeqCst));
            }
        }
        let result = handle
            .write_sequence(
                vec![witem("D1", 1.0), witem("D2", 2.0), trigger("D3")],
                guard("D0", 0.0),
                expecting(None),
                gate,
            )
            .await;
        let mut expected = vec![SequenceItem::Written; sent];
        expected.resize(3, not_sent(NotSentReason::Refused(refusal())));
        assert_eq!(result, expected, "{close_after:?}");
        assert_eq!(plc.calls(), calls);
        assert_eq!(
            *handle.status_watch().borrow(),
            BrokerConnectionStatus::Connected
        );
        dir.stop_and_join(7).await;
    }
}

#[tokio::test]
async fn the_guard_decides_before_the_first_item() {
    let (dir, handle, plc) = setup().await;
    plc.set_word("D0", 5);
    let items = || vec![witem("D1", 1.0), trigger("D2")];

    let result = handle
        .write_sequence(items(), guard("D0", 5.0), expecting(None), open())
        .await;
    assert_eq!(result, vec![SequenceItem::Written; 2]);
    assert_eq!(plc.calls(), ["R:D0", "W:D1", "W:D2"]);

    plc.clear_calls();
    let result = handle
        .write_sequence(items(), guard("D0", 6.0), expecting(None), open())
        .await;
    let mismatch = NotSentReason::GuardMismatch {
        current: Value::F64(5.0),
    };
    assert_eq!(result, vec![not_sent(mismatch); 2]);

    plc.refuse_item("D8", device_error());
    let result = handle
        .write_sequence(items(), guard("D8", 0.0), expecting(None), open())
        .await;
    assert!(
        result
            .iter()
            .all(|i| matches!(i, SequenceItem::NotSent(NotSentReason::GuardUnreadable(_)))),
        "{result:?}"
    );
    assert_eq!(
        *handle.status_watch().borrow(),
        BrokerConnectionStatus::Connected
    );

    // A fatal guard read also drops the session.
    let mut status = handle.status_watch();
    status.borrow_and_update();
    plc.fail_next_call();
    let result = handle
        .write_sequence(items(), guard("D0", 5.0), expecting(None), open())
        .await;
    assert!(
        result
            .iter()
            .all(|i| matches!(i, SequenceItem::NotSent(NotSentReason::GuardUnreadable(_)))),
        "{result:?}"
    );
    status.changed().await.unwrap();
    assert_eq!(plc.calls(), ["R:D0", "R:D8", "R:D0"], "nothing was written");
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn another_target_or_a_broken_or_missing_session_sends_nothing() {
    let (dir, handle, plc) = setup().await;
    let other = WriteExpectation {
        target: WriteTargetFingerprint::of_connection(&conn(7, 5001), false),
        generation: None,
    };
    let result = handle
        .write_sequence(vec![witem("D1", 1.0)], guard("D0", 0.0), other, open())
        .await;
    assert!(matches!(
        result[..],
        [SequenceItem::NotSent(NotSentReason::Changed(_))]
    ));

    // Broken after the first item: the rest is known unsent, and the session
    // is dropped.
    let breaks = plc.clone();
    plc.after_call("D1", move || breaks.set_broken(true));
    let down = NotSentReason::Broker(BrokerError::Disconnected { connection_id: 7 });
    let mut status = handle.status_watch();
    status.borrow_and_update();
    plc.refuse_connections(true);
    let result = handle
        .write_sequence(
            vec![witem("D1", 1.0), witem("D2", 2.0), trigger("D3")],
            None,
            expecting(None),
            open(),
        )
        .await;
    assert_eq!(result[0], SequenceItem::Written);
    assert_eq!(result[1..], vec![not_sent(down.clone()); 2]);
    assert_eq!(plc.calls(), ["W:D1"]);
    status.changed().await.unwrap();

    // Reconnecting: fails fast, sends nothing.
    plc.clear_calls();
    let result = handle
        .write_sequence(vec![witem("D1", 1.0)], None, expecting(None), open())
        .await;
    assert_eq!(result, vec![not_sent(down)]);
    assert!(plc.calls().is_empty());
    dir.stop_and_join(7).await;
}

/// A connected broker task the test can abort.
pub(super) async fn abortable() -> (BrokerHandle, FakePlc, JoinHandle<()>) {
    let plc = FakePlc::new();
    let (shutdown_tx, shutdown) = watch::channel(false);
    let (stop_tx, stop) = watch::channel(false);
    let (status_tx, _status) = watch::channel(BrokerConnectionStatus::Stopped);
    let (tx, rx) = mpsc::channel(4);
    let (template, fake_task) = spawn_test_handle_answering_ok(7);
    fake_task.abort();
    let handle = BrokerHandle { tx, ..template };
    let connector = plc.connector();
    let task = tokio::spawn(async move {
        // Dropping these would stop the task.
        let _keep = (shutdown_tx, stop_tx);
        run_broker_task(
            7,
            connector,
            quick_backoff(),
            SessionTimeouts::default(),
            Duration::from_secs(5),
            rx,
            shutdown,
            stop,
            status_tx,
            Some(expecting(None).target),
        )
        .await;
    });
    let _ = read_once_connected(&handle, vec![rspec("D0", DataType::U16)]).await;
    plc.clear_calls();
    (handle, plc, task)
}

/// A task that ends inside a write reports the confirmed prefix, the item in
/// flight, and the rest; a handle without a task sends nothing.
#[tokio::test]
async fn an_ended_task_keeps_what_is_known() {
    let gone = || BrokerError::TaskGone { connection_id: 7 };
    let (handle, plc, task) = abortable().await;
    let hang = plc.clone();
    plc.after_call("D1", move || hang.set_behaviour(Behaviour::Hang));
    let items = || vec![witem("D1", 1.0), witem("D2", 2.0), trigger("D3")];
    let abort = async {
        while plc.calls().len() < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        task.abort();
    };
    let (result, ()) = tokio::join!(
        handle.write_sequence(items(), None, expecting(None), open()),
        abort
    );
    assert_eq!(
        result,
        vec![
            SequenceItem::Written,
            SequenceItem::Unknown(gone()),
            not_sent(NotSentReason::Broker(gone())),
        ]
    );
    let result = handle
        .write_sequence(items(), None, expecting(None), open())
        .await;
    assert_eq!(result, vec![not_sent(NotSentReason::Broker(gone())); 3]);
}
