//! #1668: [`BrokerHandle::write_together`] on the fake device.
use super::write_sequence::{
    abortable, closable, device_error, expecting, open, refusal, setup, trigger,
};
use super::*;
use crate::fake::WriteTogether;

fn items() -> Vec<WriteItem> {
    vec![witem("D1", 1.0), trigger("D9.3")]
}

fn not_sent(block: SendBlock) -> TogetherOutcome {
    TogetherOutcome::NotSent(TogetherNotSent::Blocked(block))
}

fn assert_changed(outcome: &TogetherOutcome) {
    assert!(
        matches!(
            outcome,
            TogetherOutcome::NotSent(TogetherNotSent::Blocked(SendBlock::Changed(
                ItemError::TargetChanged(_)
            )))
        ),
        "{outcome:?}"
    );
}

/// The four answers that are not a failure of the connection, and that the
/// session is kept.
#[tokio::test]
async fn the_drivers_answer_is_the_answer() {
    let (dir, handle, plc) = setup().await;
    let refused = vec![ItemError::Rejected("other".into()), device_error()];
    let answer = |asks, answer| WriteTogether::Answer { asks, answer };
    for (driver, expected, calls) in [
        (
            WriteTogether::Fits { reads: true },
            TogetherOutcome::Written,
            vec!["R:D1,D9.3", "W:D1,D9.3"],
        ),
        (
            WriteTogether::Fits { reads: false },
            TogetherOutcome::Written,
            vec!["W:D1,D9.3"],
        ),
        (
            answer(true, TogetherWrite::Uncertain(device_error())),
            TogetherOutcome::Uncertain(TogetherDoubt::Device(device_error())),
            vec![],
        ),
        (
            answer(false, TogetherWrite::Rejected(refused.clone())),
            TogetherOutcome::Rejected(refused),
            vec![],
        ),
        (
            answer(false, TogetherWrite::NotOneRequest),
            TogetherOutcome::NotSent(TogetherNotSent::NotOneRequest),
            vec![],
        ),
        (
            WriteTogether::NoContract,
            TogetherOutcome::NotSent(TogetherNotSent::Unsupported),
            vec![],
        ),
    ] {
        plc.clear_calls();
        plc.set_write_together(driver.clone());
        let outcome = handle
            .write_together(items(), expecting(None), open())
            .await;
        assert_eq!(outcome, expected, "{driver:?}");
        assert_eq!(plc.calls(), calls, "{driver:?}");
        assert_eq!(
            *handle.status_watch().borrow(),
            BrokerConnectionStatus::Connected
        );
    }
    dir.stop_and_join(7).await;
}

/// A wrong count and "not sent" after `may_write` said yes: the answer goes
/// by whether the driver was allowed to send, and the session is dropped.
#[tokio::test]
async fn an_answer_that_breaks_the_contract_drops_the_session() {
    let short = TogetherWrite::Rejected(vec![device_error()]);
    let full = TogetherWrite::Rejected(vec![device_error(); 2]);
    for (asks, answer) in [
        (false, short.clone()),
        (false, TogetherWrite::Held),
        (true, short),
        (true, full),
        (true, TogetherWrite::Held),
        (true, TogetherWrite::NotOneRequest),
    ] {
        let (dir, handle, plc) = setup().await;
        plc.set_write_together(WriteTogether::Answer {
            asks,
            answer: answer.clone(),
        });
        let mut status = handle.status_watch();
        status.borrow_and_update();
        let outcome = handle
            .write_together(items(), expecting(None), open())
            .await;
        let uncertain = matches!(
            outcome,
            TogetherOutcome::Uncertain(TogetherDoubt::NoAnswer(
                BrokerError::ConnectionFailed { .. }
            ))
        );
        let unsent = matches!(
            outcome,
            TogetherOutcome::NotSent(TogetherNotSent::Blocked(SendBlock::Broker(
                BrokerError::ConnectionFailed { .. }
            )))
        );
        assert_eq!(
            (uncertain, unsent),
            (asks, !asks),
            "{answer:?}: {outcome:?}"
        );
        status.changed().await.unwrap();
        dir.stop_and_join(7).await;
    }
}

/// The connection dies in the read before the write, or in the write.
#[tokio::test]
async fn a_fatal_error_is_uncertain_only_after_the_driver_may_write() {
    for during_write in [false, true] {
        let (dir, handle, plc) = setup().await;
        plc.set_write_together(WriteTogether::Fits { reads: true });
        if during_write {
            let armed = plc.clone();
            plc.after_call("D1", move || armed.fail_next_call());
        } else {
            plc.fail_next_call();
        }
        let mut status = handle.status_watch();
        status.borrow_and_update();
        let outcome = handle
            .write_together(items(), expecting(None), open())
            .await;
        match &outcome {
            TogetherOutcome::Uncertain(TogetherDoubt::NoAnswer(
                BrokerError::ConnectionFailed { .. },
            )) => assert!(during_write),
            TogetherOutcome::NotSent(TogetherNotSent::Blocked(SendBlock::Broker(
                BrokerError::ConnectionFailed { .. },
            ))) => assert!(!during_write),
            other => panic!("{other:?}"),
        }
        let calls = ["R:D1,D9.3", "W:D1,D9.3"];
        assert_eq!(plc.calls(), calls[..1 + usize::from(during_write)]);
        status.changed().await.unwrap();
        // The session comes back by itself, and nothing is sent again.
        wait_connected(&handle).await;
        assert_eq!(plc.calls().len(), 1 + usize::from(during_write));
        dir.stop_and_join(7).await;
    }
}

/// A driver that never answers ends at the job limit.
#[tokio::test(start_paused = true)]
async fn a_hang_ends_at_the_job_limit() {
    for during_write in [false, true] {
        let (dir, handle, plc) = setup().await;
        plc.set_write_together(WriteTogether::Fits { reads: true });
        if during_write {
            let hang = plc.clone();
            plc.after_call("D1", move || hang.set_behaviour(Behaviour::Hang));
        } else {
            plc.set_behaviour(Behaviour::Hang);
        }
        let started = tokio::time::Instant::now();
        let outcome = handle
            .write_together(items(), expecting(None), open())
            .await;
        let limit = write_job_limit(2, SessionTimeouts::default().response);
        let took = started.elapsed();
        assert!(took >= limit && took <= limit + Duration::from_secs(1));
        assert_eq!(
            matches!(outcome, TogetherOutcome::Uncertain(_)),
            during_write,
            "{outcome:?}"
        );
        assert_eq!(
            matches!(outcome, TogetherOutcome::NotSent(_)),
            !during_write,
            "{outcome:?}"
        );
        dir.stop_and_join(7).await;
    }
}

/// The task is aborted in the read before the write, or in the write; then
/// there is no task at all.
#[tokio::test]
async fn an_ended_task_keeps_what_is_known() {
    let gone = || BrokerError::TaskGone { connection_id: 7 };
    for during_write in [false, true] {
        let (handle, plc, task) = abortable().await;
        plc.set_write_together(WriteTogether::Fits { reads: true });
        if during_write {
            let hang = plc.clone();
            plc.after_call("D1", move || hang.set_behaviour(Behaviour::Hang));
        } else {
            plc.set_behaviour(Behaviour::Hang);
        }
        let abort = async {
            // The call is logged once the driver is inside it.
            while plc.calls().len() < 1 + usize::from(during_write) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            task.abort();
        };
        let (outcome, ()) = tokio::join!(
            handle.write_together(items(), expecting(None), open()),
            abort
        );
        let expected = if during_write {
            TogetherOutcome::Uncertain(TogetherDoubt::NoAnswer(gone()))
        } else {
            not_sent(SendBlock::Broker(gone()))
        };
        assert_eq!(outcome, expected);
        let outcome = handle
            .write_together(items(), expecting(None), open())
            .await;
        assert_eq!(outcome, not_sent(SendBlock::Broker(gone())));
    }
}

/// The generation, checked at the start of the job and again after the read.
#[tokio::test]
async fn a_generation_change_keeps_the_write_off_the_wire() {
    let (dir, handle, plc) = setup().await;
    plc.set_write_together(WriteTogether::Fits { reads: true });
    let epoch = Arc::new(AtomicU64::new(0));
    let generation = WriteGeneration::capture(epoch.clone());
    plc.after_call("D1", move || {
        epoch.fetch_add(1, Ordering::SeqCst);
    });
    let write = || handle.write_together(items(), expecting(Some(generation.clone())), open());
    assert_changed(&write().await);
    assert_eq!(plc.calls(), ["R:D1,D9.3"]);
    // Stale from the start: not even the read is sent.
    plc.clear_calls();
    assert_changed(&write().await);
    assert!(plc.calls().is_empty());
    dir.stop_and_join(7).await;
}

/// A driver without a read asks the gate again too.
#[tokio::test]
async fn a_closed_gate_keeps_the_write_off_the_wire() {
    let refused = || not_sent(SendBlock::Refused(refusal()));
    let (dir, handle, plc) = setup().await;
    plc.set_write_together(WriteTogether::Fits { reads: true });
    let (gate, closed) = closable();
    plc.after_call("D1", move || closed.store(true, Ordering::SeqCst));
    let write = || handle.write_together(items(), expecting(None), gate.clone());
    assert_eq!(write().await, refused());
    assert_eq!(plc.calls(), ["R:D1,D9.3"]);
    plc.clear_calls();
    assert_eq!(write().await, refused());
    assert!(plc.calls().is_empty());

    plc.set_write_together(WriteTogether::Fits { reads: false });
    let asked = Arc::new(AtomicU64::new(0));
    let count = asked.clone();
    let second: SendGate = Arc::new(move || match count.fetch_add(1, Ordering::SeqCst) {
        0 => Ok(()),
        _ => Err(refusal()),
    });
    let outcome = handle
        .write_together(items(), expecting(None), second)
        .await;
    assert_eq!(outcome, refused());
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(plc.calls().is_empty());
    assert_eq!(
        *handle.status_watch().borrow(),
        BrokerConnectionStatus::Connected
    );
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn another_target_or_a_broken_or_missing_session_sends_nothing() {
    let (dir, handle, plc) = setup().await;
    plc.set_write_together(WriteTogether::Fits { reads: true });
    let other = WriteExpectation {
        target: WriteTargetFingerprint::of_connection(&conn(7, 5001), false),
        generation: None,
    };
    assert_changed(&handle.write_together(items(), other, open()).await);

    let down = not_sent(SendBlock::Broker(BrokerError::Disconnected {
        connection_id: 7,
    }));
    let mut status = handle.status_watch();
    status.borrow_and_update();
    plc.refuse_connections(true);
    plc.set_broken(true);
    let write = || handle.write_together(items(), expecting(None), open());
    assert_eq!(write().await, down);
    status.changed().await.unwrap();
    // Reconnecting: fails fast.
    assert_eq!(write().await, down);
    assert!(plc.calls().is_empty());
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn no_other_job_runs_between_the_read_and_the_write() {
    let (dir, handle, plc) = setup().await;
    plc.set_write_together(WriteTogether::Fits { reads: true });
    plc.set_behaviour(Behaviour::Steps {
        steps: 1,
        phase: Duration::from_millis(5),
        deadline: Duration::from_secs(5),
    });
    // The rivals are queued while the driver is reading.
    let rivals = async {
        while plc.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::join!(
            handle.read(vec![rspec("D90", DataType::U16)]),
            handle.write(vec![witem("D91", 1.0)]),
        )
    };
    let (outcome, (read, write)) = tokio::join!(
        handle.write_together(items(), expecting(None), open()),
        rivals
    );
    assert_eq!(outcome, TogetherOutcome::Written);
    assert!(read.is_ok() && write.is_ok());
    let calls = plc.calls();
    assert_eq!(calls[..2], ["R:D1,D9.3", "W:D1,D9.3"], "{calls:?}");
    assert_eq!(calls.len(), 4);
    dir.stop_and_join(7).await;
}
