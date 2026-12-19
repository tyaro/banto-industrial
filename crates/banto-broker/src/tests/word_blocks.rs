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

fn range_read() -> Vec<TagSpec> {
    (6000..=14191)
        .map(|i| rspec(&format!("D{i}"), DataType::U16))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn expired_read_at_submission_keeps_the_heartbeat_session() {
    let (dir, handle, plc) = setup().await;
    let epoch = handle.session_epoch().unwrap();
    let (reads, writes) = plc.batch_counts();
    let expired = WordLimits {
        deadline: Instant::now(),
        ..limits()
    };
    let result = handle
        .read_word_block(range_read(), expired, |_| async {
            panic!("unexpected dispatch")
        })
        .await;
    assert_eq!(result, Err(WordFailure::Timeout));
    assert_eq!(
        handle.write(vec![witem("D14192", 1.)]).await,
        Ok(vec![Ok(())])
    );
    assert_eq!(plc.batch_counts(), (reads, writes + 1));
    assert_eq!(plc.word("D14192"), Some(1));
    assert!(epoch.is_current(&handle.read_only()));
    dir.stop_and_join(7).await;
}

async fn expire_before_send(handle: &BrokerHandle, write: bool, offset: usize) {
    let (entered, mut started) = mpsc::unbounded_channel();
    let hold = move |step: WordStep| {
        let wait = step.offset == offset && !step.confirmed;
        if wait {
            entered.send(()).unwrap();
        }
        async move {
            if wait {
                std::future::pending::<()>().await;
            }
            true
        }
    };
    if write {
        assert_eq!(
            handle.write_word_block(items(961), limits(), hold).await,
            WordProgress {
                confirmed: offset,
                unknown: 0,
                rejected: 0,
                failure: Some(WordFailure::Timeout),
            }
        );
    } else {
        assert_eq!(
            handle.read_word_block(range_read(), limits(), hold).await,
            Err(WordFailure::Timeout)
        );
    }
    assert_eq!(started.try_recv(), Ok(()));
}

/// #1596 最初の送信前に全体期限が切れても、同じ接続で生存信号を送れる。
#[tokio::test(start_paused = true)]
async fn pre_send_deadline_keeps_the_heartbeat_session() {
    for write in [false, true] {
        let (dir, handle, plc) = setup().await;
        let epoch = handle.session_epoch().unwrap();
        let (reads, writes) = plc.batch_counts();
        plc.refuse_connections(true);
        expire_before_send(&handle, write, 0).await;
        assert_eq!(plc.batch_counts(), (reads, writes));
        assert_eq!(
            handle.write(vec![witem("D14192", 1.)]).await,
            Ok(vec![Ok(())])
        );
        assert_eq!(plc.batch_counts(), (reads, writes + 1));
        assert_eq!(plc.word("D14192"), Some(1));
        assert!(epoch.is_current(&handle.read_only()));
        dir.stop_and_join(7).await;
    }
}

/// 第 2 分割の送信前でも、第 1 分割は既に機器へ送ったので旧接続を破棄する。
#[tokio::test(start_paused = true)]
async fn deadline_between_chunks_discards_session_without_another_transfer() {
    for write in [false, true] {
        let (dir, handle, plc) = setup().await;
        let epoch = handle.session_epoch().unwrap();
        let mut status = handle.status_watch();
        let (reads, writes) = plc.batch_counts();
        plc.refuse_connections(true);
        expire_before_send(&handle, write, if write { 960 } else { 480 }).await;
        if write {
            assert_eq!(plc.word("D959"), Some(959));
            assert_eq!(plc.word("D960"), None);
        }
        tokio::time::timeout(
            Duration::from_secs(2),
            status.wait_for(|s| matches!(s, BrokerConnectionStatus::Reconnecting { .. })),
        )
        .await
        .expect("the old session must be discarded")
        .unwrap();
        assert!(!epoch.is_current(&handle.read_only()));
        assert_eq!(
            plc.batch_counts(),
            if write {
                (reads, writes + 1)
            } else {
                (reads + 1, writes)
            }
        );
        dir.stop_and_join(7).await;
    }
}

/// #1596: the second read chunk was sent but its answer did not arrive before
/// the step deadline. Never use the old session for the next heartbeat.
#[tokio::test(start_paused = true)]
async fn read_response_timeout_drops_the_session_and_never_replays_a_heartbeat() {
    let (dir, handle, plc) = setup().await;
    let epoch = handle.session_epoch().unwrap();
    let mut status = handle.status_watch();
    let (reads, writes) = plc.batch_counts();
    // Hold the broker in backoff until we explicitly allow the next dial.
    plc.refuse_connections(true);
    let device = plc.clone();
    let result = handle
        .read_word_block(
            range_read(),
            WordLimits {
                step: Duration::from_millis(100),
                ..limits()
            },
            move |step| {
                if step.offset == 480 {
                    device.set_behaviour(Behaviour::Steps {
                        steps: 1,
                        phase: Duration::from_millis(60),
                        deadline: Duration::from_secs(1),
                    });
                }
                std::future::ready(true)
            },
        )
        .await;
    assert_eq!(result, Err(WordFailure::Timeout));
    assert_eq!(plc.completed_phases(), 1, "sent but no response");
    assert_eq!(plc.batch_counts(), (reads + 2, writes));
    tokio::time::timeout(
        Duration::from_secs(2),
        status.wait_for(
            |s| matches!(s, BrokerConnectionStatus::Reconnecting { attempt } if *attempt >= 2),
        ),
    )
    .await
    .expect("the old session must be discarded")
    .unwrap();
    assert!(!epoch.is_current(&handle.read_only()));
    plc.set_behaviour(Behaviour::Prompt);
    assert_eq!(
        handle.write(vec![witem("D14192", 1.)]).await,
        Err(BrokerError::Disconnected { connection_id: 7 })
    );
    plc.refuse_connections(false);
    tokio::time::timeout(
        Duration::from_secs(5),
        status.wait_for(|s| *s == BrokerConnectionStatus::Connected),
    )
    .await
    .expect("reconnect after lifting refusal")
    .unwrap();
    assert!(!epoch.is_current(&handle.read_only()));
    // A normal read acts as a queue barrier after reconnect. Neither the
    // failed heartbeat nor the interrupted range should have been replayed.
    handle
        .read(vec![rspec("D3000", DataType::U16)])
        .await
        .unwrap();
    assert_eq!(plc.batch_counts(), (reads + 3, writes));
    assert_eq!(plc.word("D14192"), None);
    assert_eq!(
        handle.write(vec![witem("D14192", 0.)]).await,
        Ok(vec![Ok(())])
    );
    assert_eq!(plc.batch_counts(), (reads + 3, writes + 1));
    assert_eq!(plc.word("D14192"), Some(0));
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
