//! Hub の購読の橋（P3b）の試験。tagclient の口（[`HubFeedState`] の watch と
//! [`HubIdProbe`]）を差し替え、起動した警報サーバーへ値を流す。

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use banto_alarm::Quality;
use banto_alarm_server_core::api::{EngineState, UnavailableReason};
use banto_alarm_server_core::definitions;
use banto_alarm_server_core::hub::{HubFeed, HubFeedState, HubIdProbe, HubLink, TagReading};
use banto_alarm_server_core::{start_with_hub_link, Config, RunningServer};
use sqlx::SqlitePool;
use tokio::sync::{watch, Notify};

const HUB: &str = "hub-a";
const TAG: &str = "Line1.Fault";

struct FakeProbe {
    answer: Mutex<Result<Option<String>, String>>,
    /// 真なら、応答を [`FakeProbe::release`] まで待たせる。
    held: Mutex<bool>,
    entered: Notify,
    released: Notify,
}

impl FakeProbe {
    fn new(answer: Result<Option<&str>, &str>) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(
                answer
                    .map(|id| id.map(str::to_owned))
                    .map_err(str::to_owned),
            ),
            held: Mutex::new(false),
            entered: Notify::new(),
            released: Notify::new(),
        })
    }

    fn set(&self, answer: Result<Option<&str>, &str>) {
        *self.answer.lock().unwrap() = answer
            .map(|id| id.map(str::to_owned))
            .map_err(str::to_owned);
    }

    /// 次の照合から応答を待たせる。
    fn hold(&self) {
        *self.held.lock().unwrap() = true;
    }

    /// 待たせた照合が始まるまで待つ。
    async fn entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.entered.notified())
            .await
            .expect("照合が始まらない");
    }

    /// 待たせた照合に答える（以後は待たせない）。
    fn release(&self) {
        *self.held.lock().unwrap() = false;
        self.released.notify_one();
    }
}

impl HubIdProbe for FakeProbe {
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        Box::pin(async move {
            let held = *self.held.lock().unwrap();
            if held {
                self.entered.notify_one();
                self.released.notified().await;
            }
            self.answer.lock().unwrap().clone()
        })
    }
}

fn up(generation: u64, bit: Option<f64>) -> HubFeedState {
    HubFeedState {
        connection: "live".into(),
        last_error: None,
        feed: HubFeed::Up {
            generation,
            readings: vec![TagReading {
                tag: TAG.into(),
                resolved: true,
                data_type: "bit".into(),
                v: bit,
                quality: Quality::Good,
                t: Some(1_700_000_000_000),
            }],
        },
    }
}

fn down() -> HubFeedState {
    HubFeedState {
        connection: "reconnecting".into(),
        last_error: Some("transport".into()),
        feed: HubFeed::Down,
    }
}

struct Env {
    _dir: tempfile::TempDir,
    server: Option<RunningServer>,
    feed: watch::Sender<HubFeedState>,
    probe: Arc<FakeProbe>,
    pool: SqlitePool,
}

async fn env(probe: Arc<FakeProbe>) -> Env {
    env_with_on_delay(probe, 0).await
}

async fn env_with_on_delay(probe: Arc<FakeProbe>, on_delay_ms: u64) -> Env {
    env_with_definitions(
        probe,
        serde_json::json!([{
            "id": "alarm-1", "name": "alarm-1", "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": TAG, "activeWhen": true },
            "ackMode": "manual", "onDelayMs": on_delay_ms,
        }]),
    )
    .await
}

async fn env_with_definitions(probe: Arc<FakeProbe>, list: serde_json::Value) -> Env {
    let dir = tempfile::tempdir().unwrap();
    definitions::seed(dir.path(), HUB, "project-a", 1, &list)
        .await
        .unwrap();
    let mut config = Config::with_data_dir(dir.path());
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.hub_id = Some(HUB.into());
    let (feed, rx) = watch::channel(HubFeedState::stopped());
    let link = HubLink::new(rx, probe.clone());
    let server = start_with_hub_link(config, link).await.unwrap();
    let pool = banto_alarm_server_core::store::open(dir.path())
        .await
        .unwrap();
    Env {
        _dir: dir,
        server: Some(server),
        feed,
        probe,
        pool,
    }
}

impl Env {
    fn server(&self) -> &RunningServer {
        self.server.as_ref().unwrap()
    }

    async fn close(mut self) {
        self.server.take().unwrap().shutdown().await.unwrap();
        self.pool.close().await;
    }

    /// (kind, detail) を通番の順に。
    async fn events(&self) -> Vec<(String, serde_json::Value)> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT kind, detail FROM events ORDER BY seq")
                .fetch_all(&self.pool)
                .await
                .unwrap();
        rows.into_iter()
            .map(|(kind, detail)| (kind, serde_json::from_str(&detail).unwrap()))
            .collect()
    }

    async fn kinds(&self) -> Vec<String> {
        self.events().await.into_iter().map(|e| e.0).collect()
    }

    /// 条件が成り立つまで待つ（最大 5 秒）。
    async fn wait_for<F>(&self, what: &str, mut check: F)
    where
        F: FnMut(&RunningServer, &[String]) -> bool,
    {
        for _ in 0..250 {
            let kinds = self.kinds().await;
            if check(self.server(), &kinds) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "{what} にならない: engine {:?}, hub {:?}, events {:?}",
            self.server().engine_status(),
            self.server().hub_status(),
            self.kinds().await
        );
    }

    /// 少し待っても events が変わらないこと。
    async fn settle(&self) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.kinds().await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_occurs_and_returns_through_the_subscription() {
    let env = env(FakeProbe::new(Ok(Some(HUB)))).await;
    assert_eq!(
        env.server().engine_status().reason,
        Some(UnavailableReason::Disconnected),
        "Hub につながる前は未接続"
    );
    env.feed.send_replace(up(1, Some(0.0)));
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    env.feed.send_replace(up(1, Some(1.0)));
    env.wait_for("発報", |_, k| k.iter().any(|k| k == "occurred"))
        .await;
    env.feed.send_replace(up(1, Some(0.0)));
    env.wait_for("復帰", |_, k| k.iter().any(|k| k == "returned"))
        .await;
    assert_eq!(
        env.kinds().await,
        [
            "engineUnavailableStarted",
            "engineUnavailableEnded",
            "occurred",
            "returned"
        ]
    );
    let hub = env.server().hub_status().unwrap();
    assert_eq!(hub.observed_hub_id.as_deref(), Some(HUB));
    assert_eq!(hub.hub_id_matches, Some(true));
    // 起動の直後の値（接続の直後の最初の値）は印が付くが、つながった後の変化には付かない。
    let events = env.events().await;
    assert!(events[2].1.get("changedWhileUnavailable").is_none());
    env.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disconnect_holds_the_state_and_the_reconnect_reconciles_with_the_snapshot() {
    let env = env(FakeProbe::new(Ok(Some(HUB)))).await;
    env.feed.send_replace(up(1, Some(1.0)));
    env.wait_for("発報", |_, k| k.iter().any(|k| k == "occurred"))
        .await;

    // 通信断: 直前の状態を持つ（新しい発報・復帰は起こさない）。
    env.feed.send_replace(down());
    env.wait_for("未接続", |s, _| {
        s.engine_status().reason == Some(UnavailableReason::Disconnected)
    })
    .await;
    let before = env.settle().await;

    // 再接続（次の世代）: 値がまだ発報なら同じ回のまま、新しいイベントは書かない。
    env.feed.send_replace(up(2, Some(1.0)));
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    let kinds = env.settle().await;
    assert_eq!(kinds.len(), before.len() + 1, "{kinds:?}");
    assert_eq!(kinds.last().unwrap(), "engineUnavailableEnded");

    // もう一度切れて、つながったら復帰していた: 復帰に「評価不能の間に変わった」の印。
    env.feed.send_replace(down());
    env.wait_for("未接続", |s, _| {
        s.engine_status().state == EngineState::Unavailable
    })
    .await;
    env.feed.send_replace(up(3, Some(0.0)));
    env.wait_for("復帰", |_, k| k.iter().any(|k| k == "returned"))
        .await;
    let events = env.events().await;
    let returned = events.iter().find(|e| e.0 == "returned").unwrap();
    assert_eq!(returned.1["changedWhileUnavailable"], true, "{returned:?}");
    env.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_different_or_unknown_hub_id_is_not_judged() {
    let env = env(FakeProbe::new(Ok(Some("hub-b")))).await;
    env.feed.send_replace(up(1, Some(1.0)));
    env.wait_for("別の Hub", |s, _| {
        s.engine_status().reason == Some(UnavailableReason::HubMismatch)
    })
    .await;
    let kinds = env.settle().await;
    assert!(!kinds.iter().any(|k| k == "occurred"), "{kinds:?}");
    let hub = env.server().hub_status().unwrap();
    assert_eq!(hub.observed_hub_id.as_deref(), Some("hub-b"));
    assert_eq!(hub.hub_id_matches, Some(false));
    let detail = &env
        .events()
        .await
        .into_iter()
        .rfind(|e| e.0 == "engineUnavailableStarted")
        .unwrap()
        .1;
    assert_eq!(detail["reason"], "hubMismatch");

    // hub_id を返さない Hub も判定しない。
    env.probe.set(Ok(None));
    env.feed.send_replace(up(2, Some(1.0)));
    env.wait_for("hub_id なし", |s, _| {
        s.hub_status().is_some_and(|h| h.observed_hub_id.is_none())
    })
    .await;
    assert_eq!(
        env.server().engine_status().reason,
        Some(UnavailableReason::HubMismatch)
    );
    // status を読めないときは未接続のまま読み直し、読めて合えば判定する。
    env.probe.set(Err("transport"));
    env.feed.send_replace(up(3, Some(1.0)));
    env.wait_for("読めない", |s, _| {
        s.engine_status().reason == Some(UnavailableReason::Disconnected)
    })
    .await;
    env.probe.set(Ok(Some(HUB)));
    env.wait_for("発報", |_, k| k.iter().any(|k| k == "occurred"))
        .await;
    env.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_that_failed_to_save_is_judged_again_without_a_new_value() {
    let env = env(FakeProbe::new(Ok(Some(HUB)))).await;
    env.feed.send_replace(up(1, Some(0.0)));
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;

    sqlx::query(
        "CREATE TRIGGER refuse_occurred BEFORE INSERT ON events WHEN NEW.kind = 'occurred' \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    env.feed.send_replace(up(1, Some(1.0)));
    env.wait_for("保存の失敗", |s, _| {
        s.engine_status().store_error.is_some()
    })
    .await;
    // 入れ直しても書けない間は異常のまま。
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(env.server().engine_status().store_error.is_some());
    assert!(!env.kinds().await.iter().any(|k| k == "occurred"));

    // 書けるようになれば、値が変わらなくても入れ直して発報し、異常を消す。
    sqlx::query("DROP TRIGGER refuse_occurred")
        .execute(&env.pool)
        .await
        .unwrap();
    env.wait_for("入れ直しの発報", |s, k| {
        k.iter().any(|k| k == "occurred") && s.engine_status().store_error.is_none()
    })
    .await;
    env.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscription_lost_while_checking_the_hub_id_is_not_judged() {
    let env = env(FakeProbe::new(Ok(Some(HUB)))).await;

    // 照合を待つ間に購読が切れた: その世代の値（発報）は入れず、未接続のまま。
    env.probe.hold();
    env.feed.send_replace(up(1, Some(1.0)));
    env.probe.entered().await;
    env.feed.send_replace(down());
    env.probe.release();
    let kinds = env.settle().await;
    assert!(!kinds.iter().any(|k| k == "occurred"), "{kinds:?}");
    assert_eq!(
        env.server().engine_status().reason,
        Some(UnavailableReason::Disconnected)
    );

    // 照合を待つ間に次の世代になった: 古い世代の値は入れず、次の世代を照合し直して判定する。
    env.probe.hold();
    env.feed.send_replace(up(2, Some(1.0)));
    env.probe.entered().await;
    env.feed.send_replace(up(3, Some(0.0)));
    env.probe.release();
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    let kinds = env.settle().await;
    assert!(
        !kinds.iter().any(|k| k == "occurred" || k == "returned"),
        "{kinds:?}"
    );

    // 照合を待つ間に同じ世代の値が変わった: 照合した世代の最新の値で判定する。
    env.feed.send_replace(down());
    env.wait_for("未接続", |s, _| {
        s.engine_status().state == EngineState::Unavailable
    })
    .await;
    env.probe.hold();
    env.feed.send_replace(up(4, Some(0.0)));
    env.probe.entered().await;
    env.feed.send_replace(up(4, Some(1.0)));
    env.probe.release();
    env.wait_for("発報", |_, k| k.iter().any(|k| k == "occurred"))
        .await;
    env.close().await;
}

fn up_with_quality(generation: u64, bit: Option<f64>, quality: Quality) -> HubFeedState {
    let mut state = up(generation, bit);
    if let HubFeed::Up { readings, .. } = &mut state.feed {
        readings[0].quality = quality;
    }
    state
}

#[tokio::test(flavor = "multi_thread")]
async fn reconciling_lasts_until_the_first_values_are_judged_and_saved() {
    let env = env(FakeProbe::new(Ok(Some(HUB)))).await;
    // 最初の値（発報）の保存を断る: Live は保存できても照合し終えない。
    sqlx::query(
        "CREATE TRIGGER refuse_occurred BEFORE INSERT ON events WHEN NEW.kind = 'occurred'          BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    env.feed.send_replace(up(1, Some(1.0)));
    env.wait_for("保存の失敗", |s, k| {
        k.iter().any(|k| k == "engineUnavailableEnded") && s.engine_status().store_error.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let engine = env.server().engine_status();
    assert_eq!(engine.state, EngineState::Reconciling, "{engine:?}");
    assert_eq!(engine.reason, None, "接続は Live");
    assert_eq!(engine.pending_reconcile, Some(1), "{engine:?}");
    assert_eq!(engine.unavailable_conditions.unwrap().initial_value, 1);

    // 書けるようになれば、入れ直して保存し終えたところで初めて動作中。
    sqlx::query("DROP TRIGGER refuse_occurred")
        .execute(&env.pool)
        .await
        .unwrap();
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    assert!(env.kinds().await.iter().any(|k| k == "occurred"));
    let engine = env.server().engine_status();
    assert_eq!(engine.pending_reconcile, Some(0));
    assert_eq!(engine.store_error, None);
    assert_eq!(engine.unavailable_conditions.unwrap().initial_value, 0);

    // Bad の点は condition の評価不能に数え、Engine は動作中のまま。
    env.feed
        .send_replace(up_with_quality(1, Some(1.0), Quality::Bad));
    env.wait_for("Bad", |s, _| {
        s.engine_status()
            .unavailable_conditions
            .is_some_and(|u| u.bad == 1)
    })
    .await;
    let engine = env.server().engine_status();
    assert_eq!(engine.state, EngineState::Running);
    assert_eq!(engine.reason, None);

    // 再接続（次の世代）のたびに照合し直す。照合を待たせる間は未接続、Live の後は
    // 値を保存し終えるまで照合し直し。
    env.probe.hold();
    env.feed.send_replace(up(2, Some(1.0)));
    env.probe.entered().await;
    env.wait_for("照合の間は未接続", |s, _| {
        s.engine_status().reason == Some(UnavailableReason::Disconnected)
    })
    .await;
    env.probe.release();
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
            && s.engine_status().pending_reconcile == Some(0)
    })
    .await;
    env.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delay_of_the_previous_generation_does_not_expire_while_checking_the_next() {
    let env = env_with_on_delay(FakeProbe::new(Ok(Some(HUB))), 400).await;
    env.feed.send_replace(up(1, Some(0.0)));
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    // 世代 1 で発生待ちを始める。
    env.feed.send_replace(up(1, Some(1.0)));
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 切断を挟まずに世代 2（watch のまとめ・結び直し）。照合の間に古い待ちの満了を過ぎる。
    env.probe.hold();
    env.feed.send_replace(up(2, Some(0.0)));
    env.probe.entered().await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let kinds = env.kinds().await;
    assert!(!kinds.iter().any(|k| k == "occurred"), "{kinds:?}");
    assert_eq!(
        env.server().engine_status().reason,
        Some(UnavailableReason::Disconnected),
        "照合の間は未接続"
    );

    // 照合が済めば新しいスナップショットの値（不成立）で判定し直す。
    env.probe.release();
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    let kinds = env.settle().await;
    assert!(!kinds.iter().any(|k| k == "occurred"), "{kinds:?}");
    env.close().await;
}

/// 次の世代の前に入れる合成の切断の保存に失敗しても、Live に置き換えられずに先に当たる。
/// 前の世代の待ちは満了しない（PR #1484 のレビュー）。
#[tokio::test(flavor = "multi_thread")]
async fn a_synthetic_disconnect_that_failed_to_save_still_ends_the_previous_delay() {
    let env = env_with_on_delay(FakeProbe::new(Ok(Some(HUB))), 400).await;
    env.feed.send_replace(up(1, Some(0.0)));
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    // 世代 1 で発生待ちを始める。
    env.feed.send_replace(up(1, Some(1.0)));
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 世代 2 の前の合成の切断の保存を断る。古い待ちの満了を過ぎても発生しない。
    sqlx::query(
        "CREATE TRIGGER refuse_unavailable BEFORE INSERT ON events \
         WHEN NEW.kind = 'engineUnavailableStarted' \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&env.pool)
    .await
    .unwrap();
    env.feed.send_replace(up(2, Some(1.0)));
    env.wait_for("保存の失敗", |s, _| {
        s.engine_status().store_error.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let kinds = env.kinds().await;
    assert!(!kinds.iter().any(|k| k == "occurred"), "{kinds:?}");
    assert!(env.server().engine_status().store_error.is_some());

    // 書けるようになれば切断 → Live → 値の順に当たり、初期値待ちから数え直した発生に印が付く。
    sqlx::query("DROP TRIGGER refuse_unavailable")
        .execute(&env.pool)
        .await
        .unwrap();
    env.wait_for("発報", |s, k| {
        k.iter().any(|k| k == "occurred") && s.engine_status().store_error.is_none()
    })
    .await;
    let events = env.events().await;
    let kinds: Vec<&str> = events.iter().map(|e| e.0.as_str()).collect();
    let started = kinds
        .iter()
        .rposition(|k| *k == "engineUnavailableStarted")
        .unwrap();
    let occurred = kinds.iter().position(|k| *k == "occurred").unwrap();
    assert!(started < occurred, "{kinds:?}");
    assert_eq!(
        events[occurred].1.get("changedWhileUnavailable"),
        Some(&serde_json::json!(true)),
        "{events:?}"
    );
    env.close().await;
}

/// ワードのビット（#1620）: 1 つの u16 のタグに 2 件を定義し、橋（`to_hub_value`）を通した
/// ワードの値で、それぞれが自分のビットだけで発報・復帰する。
#[tokio::test(flavor = "multi_thread")]
async fn two_bits_of_one_word_occur_and_return_separately() {
    let definition = |id: &str, bit: u8| {
        serde_json::json!({
            "id": id, "name": id, "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": TAG, "activeWhen": true, "bit": bit },
        })
    };
    let env = env_with_definitions(
        FakeProbe::new(Ok(Some(HUB))),
        serde_json::json!([definition("bit-0", 0), definition("bit-15", 15)]),
    )
    .await;
    let word = |v: f64| {
        let mut state = up(1, Some(v));
        if let HubFeed::Up { readings, .. } = &mut state.feed {
            readings[0].data_type = "u16".into();
        }
        state
    };
    env.feed.send_replace(word(0.0));
    env.wait_for("動作中", |s, _| {
        s.engine_status().state == EngineState::Running
    })
    .await;
    let changes = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT kind, alarm_id FROM events WHERE kind IN ('occurred', 'returned') ORDER BY seq",
        )
        .fetch_all(&env.pool)
        .await
        .unwrap()
    };
    // 値 1 は 0/1 だが、数のまま渡ってビット 0 が立つ。
    let steps = [
        (1.0, "occurred", "bit-0"),
        (32769.0, "occurred", "bit-15"),
        (32768.0, "returned", "bit-0"),
        (0.0, "returned", "bit-15"),
    ];
    let mut expected = Vec::new();
    for (value, kind, condition) in steps {
        env.feed.send_replace(word(value));
        expected.push((kind.to_owned(), condition.to_owned()));
        env.wait_for(kind, |_, k| {
            k.iter()
                .filter(|k| *k == "occurred" || *k == "returned")
                .count()
                == expected.len()
        })
        .await;
        env.settle().await;
        assert_eq!(changes().await, expected, "値 {value}");
    }
    env.close().await;
}
