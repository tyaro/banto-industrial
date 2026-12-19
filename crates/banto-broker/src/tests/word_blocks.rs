use super::*;

async fn setup() -> (SessionDirectory, BrokerHandle, FakePlc) {
    let plc = FakePlc::new();
    let directory = SessionDirectory::new(
        fake::registry_of(FakeDriver::new(ID, plc.clone())),
        BrokerOptions::default(),
        Arc::new(watch::channel(false).0),
    );
    let handle = directory.ensure_connection(&conn(7, 5000)).unwrap();
    let _ = read_once_connected(&handle, vec![rspec("D0", DataType::U16)]).await;
    (directory, handle, plc)
}

fn limits() -> WordLimits {
    WordLimits {
        expected: WriteExpectation {
            target: WriteTargetFingerprint::of_connection(&conn(7, 5000), false),
            generation: None,
        },
        start_by: Instant::now() + Duration::from_millis(100),
        deadline: Instant::now() + Duration::from_secs(5),
        step: Duration::from_secs(1),
        cancelled: oneshot::channel().1,
        connected: None,
    }
}

fn items(n: usize) -> Vec<WriteItem> {
    (0..n).map(|i| witem(&format!("D{i}"), i as f64)).collect()
}

#[tokio::test]
async fn maximum_block_roundtrips_in_device_order() {
    let (dir, handle, _) = setup().await;
    let (tx, mut records) = mpsc::unbounded_channel();
    let saved = handle
        .write_word_block(items(8192), limits(), move |step| {
            tx.send(step).unwrap();
            std::future::ready(true)
        })
        .await;
    assert_eq!(
        saved,
        WordProgress {
            confirmed: 8192,
            ..Default::default()
        }
    );
    for offset in (0..8192).step_by(960) {
        for confirmed in [false, true] {
            assert_eq!(
                records.try_recv().unwrap(),
                WordStep {
                    offset,
                    words: 960.min(8192 - offset),
                    confirmed
                }
            );
        }
    }
    assert!(records.try_recv().is_err());
    let specs = items(8192).into_iter().map(|item| item.spec).collect();
    let (tx, mut records) = mpsc::unbounded_channel();
    let read = handle
        .read_word_block(specs, limits(), move |step| {
            tx.send(step).unwrap();
            std::future::ready(true)
        })
        .await
        .unwrap();
    assert_eq!(read, (0..8192).collect::<Vec<u16>>());
    for offset in (0..8192).step_by(480) {
        assert_eq!(
            records.try_recv().unwrap(),
            WordStep {
                offset,
                words: 480.min(8192 - offset),
                confirmed: false
            }
        );
    }
    assert!(records.try_recv().is_err());
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn preflight_refuses_stale_or_invalid_blocks() {
    let (dir, handle, plc) = setup().await;
    let mut invalid = items(961);
    invalid[960].value = Value::F64(65536.);
    let no_dispatch = |_| async { panic!("unexpected dispatch") };
    assert_eq!(
        handle
            .write_word_block(invalid, limits(), no_dispatch)
            .await
            .failure,
        Some(WordFailure::Invalid)
    );
    let mut stale = limits();
    stale.expected.target = WriteTargetFingerprint::of_connection(&conn(7, 5001), false);
    assert_eq!(
        handle
            .write_word_block(items(32), stale, no_dispatch)
            .await
            .failure,
        Some(WordFailure::Changed)
    );
    let epoch = Arc::new(AtomicU64::new(0));
    let mut switched = limits();
    switched.expected.generation = Some(WriteGeneration::capture(epoch.clone()));
    let change = handle
        .write_word_block(items(128), switched, move |_| {
            epoch.fetch_add(1, Ordering::SeqCst);
            std::future::ready(true)
        })
        .await;
    assert_eq!(change.failure, Some(WordFailure::Changed));
    assert_eq!(plc.word("D0"), None);
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn failed_progress_record_stops_before_next_chunk() {
    let (dir, handle, plc) = setup().await;
    let progress = handle
        .write_word_block(items(2048), limits(), |step| async move { !step.confirmed })
        .await;
    assert_eq!(
        progress,
        WordProgress {
            confirmed: 960,
            failure: Some(WordFailure::Hook),
            ..Default::default()
        }
    );
    assert_eq!(plc.word("D959"), Some(959));
    assert_eq!(plc.word("D960"), None);
    dir.stop_and_join(7).await;
}

#[tokio::test(start_paused = true)]
async fn queue_timeout_never_dispatches_late() {
    let (dir, handle, plc) = setup().await;
    plc.set_behaviour(Behaviour::Steps {
        steps: 1,
        phase: Duration::from_millis(150),
        deadline: Duration::from_secs(1),
    });
    let prior = handle.clone();
    let ordinary = tokio::spawn(async move { prior.read(vec![rspec("D2", DataType::U16)]).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let result = handle
        .write_word_block(items(32), limits(), |_| async { true })
        .await;
    assert_eq!(result.failure, Some(WordFailure::Busy));
    assert!(ordinary.await.unwrap().is_ok());
    plc.set_behaviour(Behaviour::Prompt);
    handle.read(vec![rspec("D0", DataType::U16)]).await.unwrap();
    assert_eq!(plc.word("D0"), None);
    dir.stop_and_join(7).await;
}

#[tokio::test]
async fn disconnected_after_preflight_does_not_send() {
    let (dir, handle, plc) = setup().await;
    let mut l = limits();
    let state = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let connected = state.clone();
    l.connected = Some(Box::new(move || connected.load(Ordering::SeqCst)));
    let result = handle
        .write_word_block(items(32), l, move |_| {
            state.store(false, Ordering::SeqCst);
            std::future::ready(true)
        })
        .await;
    assert_eq!(result.failure, Some(WordFailure::Cancelled));
    assert_eq!(result.unknown, 0);
    assert_eq!(plc.word("D0"), None);
    dir.stop_and_join(7).await;
}

#[tokio::test(start_paused = true)]
async fn timed_out_or_cancelled_chunk_discards_the_session() {
    for cancel in [false, true] {
        let (dir, handle, plc) = setup().await;
        let mut status = handle.status_watch();
        status.borrow_and_update();
        let (tx, rx) = oneshot::channel();
        let mut l = limits();
        l.cancelled = rx;
        let other = handle.clone();
        let fake = plc.clone();
        let (ready, mut started) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            other
                .write_word_block(items(2048), l, move |step| {
                    if step.offset == 960 {
                        fake.set_behaviour(Behaviour::Hang);
                        ready.send(()).unwrap();
                    }
                    std::future::ready(true)
                })
                .await
        });
        started.recv().await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(
            handle
                .write_word_block(items(32), limits(), |_| async { true })
                .await
                .failure,
            Some(WordFailure::Busy)
        );
        if cancel {
            tx.send(()).unwrap()
        }
        let result = task.await.unwrap();
        assert_eq!(
            result,
            WordProgress {
                confirmed: 960,
                unknown: 960,
                rejected: 0,
                failure: Some(if cancel {
                    WordFailure::Cancelled
                } else {
                    WordFailure::Timeout
                })
            }
        );
        assert!(status.has_changed().unwrap());
        assert_eq!(plc.word("D960"), None);
        assert_eq!(plc.word("D1920"), None);
        dir.stop_and_join(7).await;
    }
}
