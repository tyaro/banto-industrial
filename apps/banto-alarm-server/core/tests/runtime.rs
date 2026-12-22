//! P3a の受入（設計 §10 の P3 のうち Hub を使わずに確かめられるもの）: 判定を回す部分に
//! 時刻を渡して直接入力を入れ、SQLite の中身と Engine の状態を見る。
//!
//! - 発報・復帰・遅延（on delay）・初期値待ち・stale/bad の評価不能・通信断で直前の状態を保持
//! - DB に書けないときは確定しない（SQLite の trigger で書き込みを失敗させる）
//! - 再起動の後に最後の状態から戻す（発報 → 復帰 → 再発報 → ACK の回を混同しない）

use std::collections::BTreeMap;

use banto_alarm::{
    AckMode, AckOutcome, ConditionSpec, DisplayState, EngineUnavailable, Input, Now, Quality,
    Source, TagValue, Unavailable,
};
use banto_alarm_server_core::api::{EngineState, UnavailableReason};
use banto_alarm_server_core::runtime::{
    AckActor, AlarmInput, AlarmRuntime, HubConnection, HubValue, ProcessError,
};
use banto_alarm_server_core::store::{self, StoreError};
use banto_alarm_server_core::SessionInfo;
use sqlx::SqlitePool;

const HUB: &str = "hub-a";
const ALARM: &str = "alarm-1";
const TAG: &str = "Line1.Fault";

fn bit(on_delay_ms: u64, ack_mode: AckMode) -> BTreeMap<String, ConditionSpec> {
    BTreeMap::from([(
        ALARM.to_owned(),
        ConditionSpec {
            source: Source::Bit {
                tag: TAG.to_owned(),
                active_when: true,
                bit: None,
            },
            on_delay_ms,
            off_delay_ms: 0,
            ack_mode,
        },
    )])
}

fn at(mono_ms: u64) -> Now {
    Now {
        mono_ms,
        wall_ms: 1_700_000_000_000 + i64::try_from(mono_ms).unwrap(),
    }
}

fn value_q(quality: Quality, value: Option<bool>) -> Input {
    AlarmInput::value(
        0,
        HubValue {
            tag: TAG.to_owned(),
            value: value.map(TagValue::Bool),
            quality,
            int_bits: None,
            source_timestamp_ms: Some(1_600_000_000_000),
            resolved: true,
        },
    )
    .to_engine_input()
}

fn value(active: bool) -> Input {
    value_q(Quality::Good, Some(active))
}

fn connection(connection: HubConnection) -> Input {
    connection.to_engine_input()
}

fn ack(occurrence: &str, recurrence: u32) -> Input {
    AlarmInput::Ack {
        condition: ALARM.to_owned(),
        occurrence: occurrence.to_owned(),
        recurrence,
        actor: AckActor::Session {
            user: "operator".into(),
            account_id: Some(1),
            account_uid: "0123456789abcdef0123456789abcdef".into(),
            terminal: None,
        }
        .into(),
        request_id: None,
    }
    .to_engine_input()
}

async fn open(dir: &std::path::Path) -> (SqlitePool, SessionInfo) {
    let pool = store::open(dir).await.unwrap();
    let session = store::begin_session(&pool).await.unwrap();
    (pool, session)
}

async fn runtime(
    pool: &SqlitePool,
    session: &SessionInfo,
    specs: &BTreeMap<String, ConditionSpec>,
) -> AlarmRuntime {
    AlarmRuntime::start(pool.clone(), HUB, session, specs, at(0))
        .await
        .unwrap()
}

/// events の (kind, occurrence, recurrence) を通番の順に。
async fn events(pool: &SqlitePool) -> Vec<(String, Option<String>, Option<i64>)> {
    sqlx::query_as("SELECT kind, occurrence, recurrence FROM events ORDER BY seq")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn kinds(pool: &SqlitePool) -> Vec<String> {
    events(pool).await.into_iter().map(|row| row.0).collect()
}

/// condition_states の行（JSON）。
async fn last_state(pool: &SqlitePool) -> Option<serde_json::Value> {
    let state: Option<String> =
        sqlx::query_scalar("SELECT state FROM condition_states WHERE hub_id = ? AND alarm_id = ?")
            .bind(HUB)
            .bind(ALARM)
            .fetch_optional(pool)
            .await
            .unwrap();
    state.map(|state| serde_json::from_str(&state).unwrap())
}

/// event_id・source・hub_id・value・quality・wall_time_ms・observed_time_ms・detail。
type EventColumns = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    i64,
    Option<i64>,
    String,
);

fn display(runtime: &AlarmRuntime) -> DisplayState {
    runtime.engine().condition(ALARM).unwrap().state.display()
}

fn occurrence(runtime: &AlarmRuntime) -> (String, u32) {
    let state = &runtime.engine().condition(ALARM).unwrap().state;
    (state.occurrence.clone().unwrap(), state.recurrence)
}

#[tokio::test]
async fn it_occurs_returns_and_is_acked_and_writes_events_and_the_last_state() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    // 起動の直後は、最初の値を判定して保存し終えるまで照合し直し。
    assert_eq!(rt.status().state, EngineState::Reconciling);
    assert_eq!(rt.status().pending_reconcile, Some(1));

    rt.process(at(10), &value(false)).await.unwrap();
    assert!(
        kinds(&pool).await.is_empty(),
        "最初の不成立はイベントにしない"
    );

    rt.process(at(20), &value(true)).await.unwrap();
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    let (occ, rec) = occurrence(&rt);
    assert_eq!(rec, 0);
    let row: EventColumns = sqlx::query_as(
        "SELECT event_id, source, hub_id, value, quality, wall_time_ms, observed_time_ms, \
             detail FROM events",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(&row.0[14..15], "7", "UUID v7: {}", row.0);
    assert_eq!(row.1, "alarmServer");
    assert_eq!(row.2.as_deref(), Some(HUB));
    assert_eq!(row.3.as_deref(), Some("true"));
    assert_eq!(row.4, "good");
    assert_eq!(row.5, at(20).wall_ms);
    assert_eq!(row.6, Some(1_600_000_000_000));
    let detail: serde_json::Value = serde_json::from_str(&row.7).unwrap();
    assert_eq!(detail["kind"], "occurred");
    assert_eq!(detail["sound"], "continuous");
    let state = last_state(&pool).await.unwrap();
    assert_eq!(state["active"], true);
    assert_eq!(state["acked"], false);
    assert_eq!(state["occurrence"], occ.as_str());
    assert_eq!(state["orderKey"]["generation"], 1);

    rt.process(at(30), &value(false)).await.unwrap();
    assert_eq!(display(&rt), DisplayState::ReturnedUnacked);
    assert_eq!(
        rt.process(at(40), &ack(&occ, 0)).await.unwrap(),
        Some(AckOutcome::Accepted)
    );
    assert_eq!(display(&rt), DisplayState::Normal);
    assert_eq!(kinds(&pool).await, ["occurred", "returned", "acked"]);
    let actor: Option<String> = sqlx::query_scalar("SELECT actor FROM events WHERE kind = 'acked'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(actor.as_deref(), Some("operator"));
    let state = last_state(&pool).await.unwrap();
    assert_eq!(state["active"], false);
    assert_eq!(state["acked"], true);
}

#[tokio::test]
async fn the_on_delay_holds_the_occurrence_until_it_expires() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(1_000, AckMode::Manual)).await;

    // 成立してすぐ不成立 → 発報しない。
    rt.process(at(0), &value(true)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), Some(1_000));
    rt.process(at(500), &value(false)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), None);
    assert!(kinds(&pool).await.is_empty());

    // 成立が続けば満了で発報する。
    rt.process(at(600), &value(true)).await.unwrap();
    rt.process(at(1_599), &Input::TimerExpired).await.unwrap();
    assert!(kinds(&pool).await.is_empty());
    assert_eq!(last_state(&pool).await.unwrap()["active"], false);
    rt.process(at(1_600), &Input::TimerExpired).await.unwrap();
    assert_eq!(kinds(&pool).await, ["occurred"]);
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
}

#[tokio::test]
async fn it_waits_for_the_first_good_value_and_marks_stale_and_bad_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;

    // 起動の直後は初期値待ち（イベントは書かない）。
    let state = &rt.engine().condition(ALARM).unwrap().state;
    assert_eq!(state.unavailable, Some(Unavailable::InitialValue));
    assert!(kinds(&pool).await.is_empty());

    rt.process(at(10), &value(true)).await.unwrap();
    let (occ, _) = occurrence(&rt);

    // stale: 評価不能。発報中のまま。
    rt.process(at(20), &value_q(Quality::Stale, Some(false)))
        .await
        .unwrap();
    let state = &rt.engine().condition(ALARM).unwrap().state;
    assert_eq!(state.unavailable, Some(Unavailable::Stale));
    assert!(state.active);
    let quality: Option<String> =
        sqlx::query_scalar("SELECT quality FROM events WHERE kind = 'unavailableStarted'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(quality.as_deref(), Some("stale"));
    assert_eq!(last_state(&pool).await.unwrap()["unavailable"], "stale");

    // bad: 理由が変わる。発報中のまま。
    rt.process(at(30), &value_q(Quality::Bad, None))
        .await
        .unwrap();
    let state = &rt.engine().condition(ALARM).unwrap().state;
    assert_eq!(state.unavailable, Some(Unavailable::Bad));
    assert!(state.active);

    // good の値で判定に戻る。同じ回のまま。
    rt.process(at(40), &value(true)).await.unwrap();
    let state = &rt.engine().condition(ALARM).unwrap().state;
    assert_eq!(state.unavailable, None);
    assert_eq!(occurrence(&rt), (occ, 0));
    let kinds = kinds(&pool).await;
    assert_eq!(kinds.first().map(String::as_str), Some("occurred"));
    assert_eq!(kinds.last().map(String::as_str), Some("unavailableEnded"));
    assert!(
        !kinds[1..].iter().any(|kind| kind == "occurred"),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn a_disconnect_keeps_the_previous_state_and_reports_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(true)).await.unwrap();
    let occ = occurrence(&rt);

    rt.process(at(20), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    assert_eq!(rt.status().state, EngineState::Unavailable);
    assert_eq!(rt.status().reason, Some(UnavailableReason::Disconnected));
    // 通信断の間に届いた値では判定しない。
    rt.process(at(30), &value(false)).await.unwrap();
    rt.process(at(40), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    assert_eq!(occurrence(&rt), occ);
    assert_eq!(
        kinds(&pool).await,
        ["occurred", "engineUnavailableStarted"],
        "Engine 単位の理由はイベントを 1 件だけ"
    );
    let row: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT hub_id, alarm_id FROM events WHERE kind = 'engineUnavailableStarted'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, (Some(HUB.to_owned()), None));

    // 戻ったら初期値待ちから。値がまだ発報なら同じ回のまま（新しいイベントは書かない）。
    rt.process(at(50), &connection(HubConnection::Live))
        .await
        .unwrap();
    // Live を保存しただけでは照合し終えていない（PR #1484 のレビュー）。
    assert_eq!(rt.status().state, EngineState::Reconciling);
    assert_eq!(rt.status().pending_reconcile, Some(1));
    assert_eq!(
        rt.engine().condition(ALARM).unwrap().state.unavailable,
        Some(Unavailable::InitialValue)
    );
    assert_eq!(rt.status().unavailable_conditions.unwrap().initial_value, 1);
    rt.process(at(60), &value(true)).await.unwrap();
    assert_eq!(rt.status().state, EngineState::Running);
    assert_eq!(rt.status().pending_reconcile, Some(0));
    assert_eq!(rt.status().unavailable_conditions.unwrap().initial_value, 0);
    assert_eq!(occurrence(&rt), occ);
    assert_eq!(
        kinds(&pool).await,
        [
            "occurred",
            "engineUnavailableStarted",
            "engineUnavailableEnded"
        ]
    );
}

async fn count_events(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM events")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn nothing_is_committed_when_the_db_refuses_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(false)).await.unwrap();
    let before_engine = rt.engine().clone();
    let before_state = last_state(&pool).await;

    // イベントの行を断る: 先に書いた最後の状態も戻る。
    sqlx::query(
        "CREATE TRIGGER refuse_events BEFORE INSERT ON events \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let err = rt.process(at(20), &value(true)).await.unwrap_err();
    assert!(
        matches!(err, ProcessError::Store(StoreError::Sql(_))),
        "{err}"
    );
    assert_eq!(rt.engine(), &before_engine, "書けなければ前の状態のまま");
    assert_eq!(last_state(&pool).await, before_state);
    assert_eq!(count_events(&pool).await, 0);
    assert!(rt.status().store_error.is_some());

    // 書けるようになれば、次の入力で発報する。
    sqlx::query("DROP TRIGGER refuse_events")
        .execute(&pool)
        .await
        .unwrap();
    rt.process(at(30), &value(true)).await.unwrap();
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    assert_eq!(kinds(&pool).await, ["occurred"]);
    // 捨てた入力があるので、書けても P3a では異常を消さない（P3b の照合で消す）。
    assert!(rt.status().store_error.is_some());

    // 2 件のイベントの 2 件目だけを断る: 1 件目も戻る。
    rt.process(at(40), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_second BEFORE INSERT ON events \
         WHEN NEW.kind = 'engineUnavailableStarted' \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before_engine = rt.engine().clone();
    let before_events = count_events(&pool).await;
    rt.process(at(50), &connection(HubConnection::ReceiveLost))
        .await
        .unwrap_err();
    assert_eq!(rt.engine(), &before_engine);
    assert_eq!(
        rt.engine().unavailable(),
        Some(EngineUnavailable::Disconnected)
    );
    assert_eq!(count_events(&pool).await, before_events);

    // 最後の状態の行を断る: 同じトランザクションのイベントも書かれない。
    sqlx::query("DROP TRIGGER refuse_second")
        .execute(&pool)
        .await
        .unwrap();
    rt.process(at(60), &connection(HubConnection::Live))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_states BEFORE UPDATE ON condition_states \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    rt.process(at(70), &value(true)).await.unwrap(); // 初期値待ちから戻るだけ（行は同じ）
    let before_engine = rt.engine().clone();
    let before_events = count_events(&pool).await;
    let (occ, rec) = occurrence(&rt);
    rt.process(at(80), &ack(&occ, rec)).await.unwrap_err();
    assert_eq!(rt.engine(), &before_engine);
    assert_eq!(count_events(&pool).await, before_events);
    assert_eq!(last_state(&pool).await.unwrap()["acked"], false);
}

/// 書き込みを断る trigger（イベントの追加）。
async fn refuse_events(pool: &SqlitePool) {
    sqlx::query(
        "CREATE TRIGGER refuse_events BEFORE INSERT ON events          BEGIN SELECT RAISE(ABORT, 'refused by the test'); END",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn allow_events(pool: &SqlitePool) {
    sqlx::query("DROP TRIGGER refuse_events")
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_no_op_success_does_not_clear_the_store_error_of_a_dropped_input() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(false)).await.unwrap();

    // A の発報の保存に失敗して入力を捨てる。
    refuse_events(&pool).await;
    rt.process(at(20), &value(true)).await.unwrap_err();
    assert!(rt.status().store_error.is_some());
    allow_events(&pool).await;

    // 変化なしの入力（DB に触れない）では消えない。
    rt.process(at(30), &value(false)).await.unwrap();
    assert!(rt.status().store_error.is_some(), "変化なしでは消えない");
    assert_eq!(display(&rt), DisplayState::Normal, "A は未発報のまま");

    // 知らない condition への ACK でも消えない。
    let outcome = rt
        .process(
            at(40),
            &AlarmInput::Ack {
                condition: "no-such-alarm".to_owned(),
                occurrence: "x".to_owned(),
                recurrence: 0,
                actor: AckActor::Session {
                    user: "operator".into(),
                    account_id: Some(1),
                    account_uid: "0123456789abcdef0123456789abcdef".into(),
                    terminal: None,
                }
                .into(),
                request_id: None,
            }
            .to_engine_input(),
        )
        .await;
    assert!(rt.status().store_error.is_some(), "{outcome:?}");

    // 書けた入力でも、捨てた入力が残るあいだは P3a では消さない。
    rt.process(at(50), &value(true)).await.unwrap();
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    assert!(rt.status().store_error.is_some());
}

#[tokio::test]
async fn a_failed_timer_expiry_alone_is_cleared_when_the_retry_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(1000, AckMode::Manual)).await;
    rt.process(at(10), &value(false)).await.unwrap();
    rt.process(at(20), &value(true)).await.unwrap();
    assert!(rt.status().store_error.is_none());

    refuse_events(&pool).await;
    rt.process(at(1020), &Input::TimerExpired)
        .await
        .unwrap_err();
    assert!(rt.status().store_error.is_some());
    allow_events(&pool).await;

    // 試し直しが書けたら消える。
    rt.process(at(2020), &Input::TimerExpired).await.unwrap();
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    assert!(rt.status().store_error.is_none());
}

/// 発報 → 復帰 → 再発報 までを 1 つ目の起動で書く。
async fn occur_return_reoccur(rt: &mut AlarmRuntime) -> String {
    rt.process(at(10), &value(true)).await.unwrap();
    let (occ, rec) = occurrence(rt);
    assert_eq!(rec, 0);
    rt.process(at(20), &value(false)).await.unwrap();
    rt.process(at(30), &value(true)).await.unwrap();
    assert_eq!(
        occurrence(rt),
        (occ.clone(), 1),
        "未確認の回の再発報は同じ回の第 2 回"
    );
    occ
}

#[tokio::test]
async fn an_acked_recurrence_is_restored_after_a_restart_without_mixing_up_the_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let specs = bit(0, AckMode::Manual);
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &specs).await;
    let occ = occur_return_reoccur(&mut rt).await;
    // 第 1 回への ACK は断る。第 2 回への ACK を受ける。
    assert_eq!(
        rt.process(at(40), &ack(&occ, 0)).await.unwrap(),
        Some(AckOutcome::OtherOccurrence)
    );
    assert_eq!(
        rt.process(at(50), &ack(&occ, 1)).await.unwrap(),
        Some(AckOutcome::Accepted)
    );
    drop(rt);
    pool.close().await;

    // 再起動: 新しい session で、最後の状態から戻す。
    let (pool, session) = open(dir.path()).await;
    assert_eq!(session.generation, 2);
    let mut rt = runtime(&pool, &session, &specs).await;
    let state = &rt.engine().condition(ALARM).unwrap().state;
    assert!(state.active);
    assert!(state.acked);
    assert_eq!(state.occurrence.as_deref(), Some(occ.as_str()));
    assert_eq!(state.recurrence, 1);
    assert_eq!(state.unavailable, Some(Unavailable::InitialValue));
    assert_eq!(
        state.order_key.unwrap().generation,
        1,
        "発生の順の鍵は前の session のまま"
    );
    assert_eq!(display(&rt), DisplayState::ActiveAcked);

    // 履歴: 同じ occurrence の第 1 回と第 2 回が分かれて残る。
    let first = (Some(occ.clone()), Some(0));
    let second = (Some(occ.clone()), Some(1));
    let rows: Vec<_> = events(&pool)
        .await
        .into_iter()
        .map(|(kind, o, r)| (kind, (o, r)))
        .collect();
    assert_eq!(
        rows,
        [
            ("occurred".to_owned(), first.clone()),
            ("returned".to_owned(), first),
            ("reoccurred".to_owned(), second.clone()),
            ("acked".to_owned(), second),
        ]
    );

    // 戻した後も回を混同しない。
    assert_eq!(
        rt.process(at(10), &ack(&occ, 0)).await.unwrap(),
        Some(AckOutcome::OtherOccurrence)
    );
    assert_eq!(
        rt.process(at(20), &ack(&occ, 1)).await.unwrap(),
        Some(AckOutcome::AlreadyAcked)
    );
    // 値がまだ発報なら同じ回のまま。復帰して再び成立したら新しい occurrence。
    rt.process(at(30), &value(true)).await.unwrap();
    assert_eq!(occurrence(&rt), (occ.clone(), 1));
    rt.process(at(40), &value(false)).await.unwrap();
    assert_eq!(display(&rt), DisplayState::Normal);
    rt.process(at(50), &value(true)).await.unwrap();
    let (next, rec) = occurrence(&rt);
    assert_ne!(next, occ);
    assert_eq!(rec, 0);
    let order_key = rt
        .engine()
        .condition(ALARM)
        .unwrap()
        .state
        .order_key
        .unwrap();
    assert_eq!(order_key.generation, 2);
}

#[tokio::test]
async fn an_unacked_recurrence_is_restored_and_only_the_second_round_can_be_acked() {
    let dir = tempfile::tempdir().unwrap();
    let specs = bit(0, AckMode::Manual);
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &specs).await;
    let occ = occur_return_reoccur(&mut rt).await;
    drop(rt);
    pool.close().await;

    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &specs).await;
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    assert_eq!(occurrence(&rt), (occ.clone(), 1));
    assert_eq!(
        rt.process(at(10), &ack(&occ, 0)).await.unwrap(),
        Some(AckOutcome::OtherOccurrence)
    );
    assert_eq!(
        rt.process(at(20), &ack(&occ, 1)).await.unwrap(),
        Some(AckOutcome::Accepted)
    );
    let last: (String, Option<String>, Option<i64>) =
        sqlx::query_as("SELECT kind, occurrence, recurrence FROM events ORDER BY seq DESC")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(last, ("acked".to_owned(), Some(occ), Some(1)));
    assert_eq!(last_state(&pool).await.unwrap()["acked"], true);
}

#[tokio::test]
async fn rows_of_alarms_not_in_the_definitions_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(true)).await.unwrap();
    drop(rt);

    let rt = runtime(&pool, &session, &BTreeMap::new()).await;
    assert_eq!(rt.status().state, EngineState::NotApplied);
    assert!(last_state(&pool).await.is_some());
}

/// P3b の `apply`: 保存に失敗した値は持って入れ直し、照合し直し終えたら（書くものが
/// 無くても）異常を消す。`process` を直接呼んだ失敗（捨てた入力）とは扱いが違う。
#[tokio::test]
async fn apply_keeps_a_failed_value_and_clears_the_error_once_it_is_reconciled() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    let input = |active: bool| {
        AlarmInput::value(
            0,
            HubValue {
                tag: TAG.to_owned(),
                value: Some(TagValue::Bool(active)),
                quality: Quality::Good,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        )
    };
    rt.apply(at(10), &input(false)).await.unwrap();

    // 発報の保存に失敗: 値を持ち、異常のまま。
    refuse_events(&pool).await;
    rt.apply(at(20), &input(true)).await.unwrap_err();
    assert!(rt.has_pending());
    assert!(rt.status().store_error.is_some());
    allow_events(&pool).await;

    // 値が変わらなくても、入れ直しで発報して異常を消す。
    rt.retry_pending(at(30)).await.unwrap();
    assert!(!rt.has_pending());
    assert_eq!(display(&rt), DisplayState::ActiveUnacked);
    assert!(rt.status().store_error.is_none());

    // 持っていた値を、同じタグの新しい値が置き換えて照合し直したら（書くものが無くても）消す。
    let (occ, rec) = occurrence(&rt);
    rt.apply(
        at(40),
        &AlarmInput::Ack {
            condition: ALARM.to_owned(),
            occurrence: occ,
            recurrence: rec,
            actor: AckActor::Session {
                user: "operator".into(),
                account_id: Some(1),
                account_uid: "0123456789abcdef0123456789abcdef".into(),
                terminal: None,
            }
            .into(),
            request_id: None,
        },
    )
    .await
    .unwrap();
    rt.apply(at(50), &input(false)).await.unwrap(); // 復帰（確認済み → 正常）
    refuse_events(&pool).await;
    rt.apply(at(60), &input(true)).await.unwrap_err();
    assert!(rt.status().store_error.is_some());
    allow_events(&pool).await;
    rt.apply(at(70), &input(false)).await.unwrap(); // 変化なし（DB に触れない）
    assert!(!rt.has_pending());
    assert_eq!(display(&rt), DisplayState::Normal);
    assert!(rt.status().store_error.is_none());
}

/// events の (kind, 「評価不能の間に変わった」の印) を通番の順に。
async fn marks(pool: &SqlitePool) -> Vec<(String, bool)> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, detail FROM events ORDER BY seq")
            .fetch_all(pool)
            .await
            .unwrap();
    rows.into_iter()
        .map(|(kind, detail)| {
            let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
            let marked = detail.get("changedWhileUnavailable") == Some(&serde_json::json!(true));
            (kind, marked)
        })
        .collect()
}

fn marked_of(rows: &[(String, bool)], kind: &str) -> Vec<bool> {
    rows.iter()
        .filter(|row| row.0 == kind)
        .map(|row| row.1)
        .collect()
}

#[tokio::test]
async fn the_mark_survives_a_bad_value_after_a_reconnect_until_the_first_good_value() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(true)).await.unwrap();

    // 切断の前は発報中 → 再接続の直後は Bad → 次の Good で OFF: 復帰に印が付く。
    rt.process(at(20), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    rt.process(at(30), &connection(HubConnection::Live))
        .await
        .unwrap();
    rt.process(at(40), &value_q(Quality::Bad, None))
        .await
        .unwrap();
    rt.process(at(50), &value(false)).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "returned"), [true], "{rows:?}");

    // その後の変化には付かない。
    rt.process(at(60), &value(true)).await.unwrap();
    let rows = marks(&pool).await;
    assert!(!rows.last().unwrap().1, "{rows:?}");
}

#[tokio::test]
async fn the_mark_follows_the_delay_started_by_the_first_good_value() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut specs = bit(1_000, AckMode::Manual);
    specs.get_mut(ALARM).unwrap().off_delay_ms = 1_000;
    let mut rt = runtime(&pool, &session, &specs).await;
    rt.process(at(0), &value(true)).await.unwrap();
    rt.process(at(1_000), &Input::TimerExpired).await.unwrap();
    assert_eq!(marked_of(&marks(&pool).await, "occurred"), [false]);

    // 再接続の後の最初の値で復帰待ちが始まる: 満了で出た復帰に印が付く。
    rt.process(at(1_100), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    rt.process(at(1_200), &connection(HubConnection::Live))
        .await
        .unwrap();
    rt.process(at(1_300), &value(false)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), Some(2_300));
    rt.process(at(2_300), &Input::TimerExpired).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "returned"), [true], "{rows:?}");

    // 再接続の後の最初の値で始まった発生待ちが取り消されたら印は消え、後の発生には付かない。
    rt.process(at(2_400), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    rt.process(at(2_500), &connection(HubConnection::Live))
        .await
        .unwrap();
    rt.process(at(2_600), &value(true)).await.unwrap();
    rt.process(at(2_700), &value(false)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), None);
    rt.process(at(2_800), &value(true)).await.unwrap();
    rt.process(at(3_800), &Input::TimerExpired).await.unwrap();
    let rows = marks(&pool).await;
    let last = rows.last().unwrap();
    assert!(last.0 == "occurred" || last.0 == "reoccurred", "{rows:?}");
    assert!(!last.1, "{rows:?}");
}

// ---- condition 単位の評価不能の印（2026-12-09 オーナー決定、P6a） ----

/// PLC の通信断（Hub が Stale で知らせる）の間に立ったビットで、戻った後に発報したら印が
/// 付き、その後の遷移には付かない。
#[tokio::test]
async fn a_change_during_a_stale_value_is_marked_and_the_next_change_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(false)).await.unwrap();
    rt.process(at(20), &value_q(Quality::Stale, Some(false)))
        .await
        .unwrap();
    rt.process(at(30), &value_q(Quality::Bad, None))
        .await
        .unwrap();
    rt.process(at(40), &value(true)).await.unwrap();
    rt.process(at(50), &value(false)).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "occurred"), [true], "{rows:?}");
    assert_eq!(marked_of(&rows, "returned"), [false], "{rows:?}");
}

/// 断の前後で値が同じなら遷移は起きず、印の付いたイベントは出ない。印も外れる。
#[tokio::test]
async fn the_same_value_before_and_after_a_stale_value_writes_no_marked_event() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value(true)).await.unwrap();
    rt.process(at(20), &value_q(Quality::Stale, Some(true)))
        .await
        .unwrap();
    rt.process(at(30), &value(true)).await.unwrap();
    let rows = marks(&pool).await;
    assert!(rows.iter().all(|row| !row.1), "{rows:?}");
    assert_eq!(marked_of(&rows, "occurred"), [false], "{rows:?}");

    // 印は外れているので、後の復帰にも付かない。
    rt.process(at(40), &value(false)).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "returned"), [false], "{rows:?}");
}

/// 一度も判定できていない condition（起動の直後）が Stale から戻っても印は付けない
/// （初期値待ちと同じ扱い）。
#[tokio::test]
async fn a_stale_value_before_the_first_judged_value_is_not_marked() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &value_q(Quality::Stale, Some(true)))
        .await
        .unwrap();
    rt.process(at(20), &value(true)).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "occurred"), [false], "{rows:?}");
}

/// 戻った値で始まった発生待ち（onDelay）が再開をまたいで満了したら、その発報に印が付き、
/// 後の遷移には付かない。
#[tokio::test]
async fn the_mark_of_a_stale_value_follows_the_delay_started_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(1_000, AckMode::Manual)).await;
    rt.process(at(0), &value(false)).await.unwrap();
    rt.process(at(100), &value_q(Quality::Stale, Some(false)))
        .await
        .unwrap();
    rt.process(at(200), &value(true)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), Some(1_200));
    rt.process(at(1_200), &Input::TimerExpired).await.unwrap();
    rt.process(at(1_300), &value(false)).await.unwrap();
    rt.process(at(1_400), &value(true)).await.unwrap();
    rt.process(at(2_400), &Input::TimerExpired).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "occurred"), [true], "{rows:?}");
    assert_eq!(marked_of(&rows, "returned"), [false], "{rows:?}");
    assert_eq!(marked_of(&rows, "reoccurred"), [false], "{rows:?}");
}

#[tokio::test]
async fn a_bad_value_ends_reconciling_and_is_counted_apart_from_the_engine_state() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(0, AckMode::Manual)).await;
    rt.process(at(10), &connection(HubConnection::Disconnected))
        .await
        .unwrap();
    assert_eq!(rt.status().pending_reconcile, None, "未接続の間は出さない");
    rt.process(at(20), &connection(HubConnection::Live))
        .await
        .unwrap();
    assert_eq!(rt.status().state, EngineState::Reconciling);

    // Bad の値も判定して保存したら照合し終えた。評価不能は condition の数に出る。
    rt.process(at(30), &value_q(Quality::Bad, Some(true)))
        .await
        .unwrap();
    let status = rt.status();
    assert_eq!(status.state, EngineState::Running);
    assert_eq!(status.reason, None);
    assert_eq!(status.pending_reconcile, Some(0));
    let unavailable = status.unavailable_conditions.unwrap();
    assert_eq!(unavailable.bad, 1);
    assert_eq!(unavailable.initial_value, 0);
}

/// 保存できなかった切断は、後から来た Live に置き換えられず、Live の前に当たる。前の接続の
/// 待ちは満了せずに消え、初期値待ちから判定し直す（PR #1484 のレビュー）。
#[tokio::test]
async fn a_disconnect_that_failed_to_save_is_applied_before_the_next_live() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(1_000, AckMode::Manual)).await;
    let input = |active: bool| {
        AlarmInput::value(
            0,
            HubValue {
                tag: TAG.to_owned(),
                value: Some(TagValue::Bool(active)),
                quality: Quality::Good,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        )
    };
    rt.apply(at(10), &input(false)).await.unwrap();
    rt.apply(at(20), &input(true)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), Some(1_020));

    // 切断の保存に失敗し、書けないまま再接続と今の値が来る: まだ当てない。
    refuse_events(&pool).await;
    rt.apply(
        at(100),
        &AlarmInput::connection(0, HubConnection::Disconnected),
    )
    .await
    .unwrap_err();
    rt.apply(at(200), &AlarmInput::connection(0, HubConnection::Live))
        .await
        .unwrap_err();
    rt.apply(at(300), &input(true)).await.unwrap_err();
    // 前の接続の待ちの満了を過ぎても確定しない。
    rt.retry_pending(at(1_500)).await.unwrap_err();
    assert!(rt.has_pending());
    assert_eq!(display(&rt), DisplayState::Pending, "まだ確定しない");
    assert!(rt.status().store_error.is_some());
    allow_events(&pool).await;

    // 書けるようになったら、切断（届いた時刻で）→ Live → 値の順に当たる。前の待ちは
    // 満了せずに消え、初期値待ちから数え直す。
    rt.retry_pending(at(2_000)).await.unwrap();
    assert!(!rt.has_pending());
    let kinds = kinds(&pool).await;
    assert!(!kinds.iter().any(|k| k == "occurred"), "{kinds:?}");
    assert!(
        kinds.iter().any(|k| k == "engineUnavailableStarted"),
        "{kinds:?}"
    );
    assert_eq!(rt.engine().next_due_ms(), Some(3_000));
    assert_eq!(rt.status().state, EngineState::Running);
    assert!(rt.status().store_error.is_none());

    // 満了で出た発生には通信断の印が付く。
    rt.process(at(3_000), &Input::TimerExpired).await.unwrap();
    let rows = marks(&pool).await;
    assert_eq!(marked_of(&rows, "occurred"), [true], "{rows:?}");
}

/// 前の世代の ON で発生待ち → 期限の前に受けた切断の保存に失敗 → 期限を過ぎて DB が戻る →
/// 新しい世代の最初の値は OFF。切断は受けた時刻で当てるので、古い待ちは満了せず発生を
/// 保存しない。新しい最初の値を保存するまで照合し直しのまま（PR #1484 のオーナーの再レビュー）。
/// `live_first` なら、DB が戻る前に Live が届く（持っている切断を上書きしない）。
async fn a_delay_does_not_expire_across_a_failed_disconnect(live_first: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (pool, session) = open(dir.path()).await;
    let mut rt = runtime(&pool, &session, &bit(1_000, AckMode::Manual)).await;
    let input = |active: bool| {
        AlarmInput::value(
            0,
            HubValue {
                tag: TAG.to_owned(),
                value: Some(TagValue::Bool(active)),
                quality: Quality::Good,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        )
    };
    rt.apply(at(10), &input(false)).await.unwrap();
    rt.apply(at(20), &input(true)).await.unwrap();
    assert_eq!(rt.engine().next_due_ms(), Some(1_020));

    refuse_events(&pool).await;
    rt.apply(
        at(100),
        &AlarmInput::connection(0, HubConnection::Disconnected),
    )
    .await
    .unwrap_err();
    if live_first {
        rt.apply(at(200), &AlarmInput::connection(0, HubConnection::Live))
            .await
            .unwrap_err();
    }
    allow_events(&pool).await;

    // 期限（1020）を過ぎてから戻る。
    rt.retry_pending(at(2_000)).await.unwrap();
    if !live_first {
        assert_eq!(rt.status().state, EngineState::Unavailable);
        rt.apply(at(2_050), &AlarmInput::connection(0, HubConnection::Live))
            .await
            .unwrap();
    }
    assert!(!rt.has_pending());
    assert_eq!(rt.status().state, EngineState::Reconciling);
    assert_eq!(rt.engine().next_due_ms(), None);
    let kinds_now = kinds(&pool).await;
    assert!(!kinds_now.iter().any(|k| k == "occurred"), "{kinds_now:?}");

    rt.apply(at(2_100), &input(false)).await.unwrap();
    assert_eq!(rt.status().state, EngineState::Running);
    assert_eq!(display(&rt), DisplayState::Normal);
    let kinds_now = kinds(&pool).await;
    assert!(!kinds_now.iter().any(|k| k == "occurred"), "{kinds_now:?}");
}

#[tokio::test]
async fn a_delay_does_not_expire_across_a_failed_disconnect_received_before_its_due() {
    a_delay_does_not_expire_across_a_failed_disconnect(false).await;
}

#[tokio::test]
async fn a_delay_does_not_expire_across_a_failed_disconnect_even_if_live_comes_first() {
    a_delay_does_not_expire_across_a_failed_disconnect(true).await;
}
