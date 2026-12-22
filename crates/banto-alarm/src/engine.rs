//! 状態機械の本体（設計§4.2〜§4.5）。

use std::collections::BTreeMap;

use serde::Serialize;

use crate::spec::{AckMode, ConditionSpec, Source, SpecError};
use crate::state::{
    ConditionState, EngineUnavailable, LastState, Observation, OrderKey, Quality, Sample, TagValue,
    Timer, Unavailable,
};

/// host が渡す時刻。delay は単調時計で測り、壁時計は表示とイベントにだけ使う（設計§4.4）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub mono_ms: u64,
    pub wall_ms: i64,
}

/// session の識別（設計§5.4）。世代番号は host 全体で単調に増える。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub generation: u64,
}

/// 新しい occurrence の id を振る（host は UUID v7 を渡す）。crate は乱数を持たない。
pub trait OccurrenceIds {
    fn next_occurrence(&mut self) -> String;
}

impl<F: FnMut() -> String> OccurrenceIds for F {
    fn next_occurrence(&mut self) -> String {
        self()
    }
}

/// condition を終える理由（設計§5.2）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    /// 評価に関わる内容の変更・無効化。
    DefinitionChanged,
    /// 定義の削除。
    DefinitionDeleted,
    /// Hub の接続先の変更。
    ConnectionChanged,
    /// 別の Project への引き継ぎ（警報サーバーの #1439 P5b）。別の Project の警報は同じ id でも
    /// 別物とみなし、引き継ぎの前の condition を全部この理由で終える。
    ProjectReplaced,
}

/// 入力（設計§4.2 の 6 種類）。
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// あるタグの値。そのタグを使う全 condition に当てる。
    Value { tag: String, sample: Sample },
    /// タイマーの満了。満了の時刻が `now.mono_ms` 以下の待ちをすべて判定する。
    TimerExpired,
    /// 見ている回の ACK。`user` は表示用の名前、`account_id` は押した人のアカウントの id
    /// （host の利用者の id。分からなければ `None`）、`account_uid` は使い回さないアカウントの
    /// 識別子（host の DB を戻して id の採番が戻っても別人と重ならない物。分からなければ
    /// `None`）。SCADA 経由では account_id・account_uid を空にし、申告を actor_* に分ける。
    /// `request_id` は送った側が要求に付けた ID（記録するだけで、判定には使わない）。
    Ack {
        condition: String,
        occurrence: String,
        recurrence: u32,
        user: String,
        account_id: Option<i64>,
        account_uid: Option<String>,
        actor_source: Option<String>,
        actor_scada_id: Option<String>,
        actor_terminal: Option<String>,
        actor_api_key_id: Option<i64>,
        actor_api_key_label: Option<String>,
        request_id: Option<String>,
    },
    /// Engine 単位の評価不能の始まり（`Some`）・終わり（`None`）。
    EngineAvailability {
        unavailable: Option<EngineUnavailable>,
    },
    /// 定義の終了。
    EndCondition {
        condition: String,
        reason: EndReason,
    },
    /// 「最後の状態」の行から始める。
    Restore { condition: String, row: LastState },
}

/// ブザーの鳴らし方。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Sound {
    /// 未確認のあいだ鳴らす（ブザー停止を解く）。
    Continuous,
    /// 一度だけ鳴らす（`noneWithSound`）。
    Once,
    /// 鳴らさない（`none`）。
    Silent,
}

/// 判定に使った限界・deadband・値（設計§4.4）。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Judgement {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadband: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<TagValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_timestamp_ms: Option<i64>,
}

/// イベントの種類。Engine の開始・停止・前回の終了時の状態などは host が書く。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EventKind {
    Occurred {
        sound: Sound,
        judgement: Judgement,
    },
    Reoccurred {
        sound: Sound,
        judgement: Judgement,
    },
    Returned {
        judgement: Judgement,
    },
    Acked {
        user: String,
        /// 押した人のアカウントの id（[`Input::Ack`] の物）。同じ名前のアカウントを消して
        /// 作り直しても区別できるよう、名前と別に残す。`None` は id 不明。
        #[serde(skip_serializing_if = "Option::is_none")]
        account_id: Option<i64>,
        /// 押した人の使い回さないアカウントの識別子（[`Input::Ack`] の物）。host の DB を
        /// 戻して `account_id` の採番が戻っても、別人と取り違えない。`None` は不明。
        #[serde(skip_serializing_if = "Option::is_none")]
        account_uid: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        actor_source: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        actor_scada_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        actor_terminal: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        actor_api_key_id: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        actor_api_key_label: Option<String>,
        /// 確認した要求に送った側が付けた ID（[`Input::Ack`] の物）。`None` は指定なし。
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    AutoAcked,
    UnavailableStarted {
        reason: Unavailable,
    },
    UnavailableEnded {
        reason: Unavailable,
    },
    EngineUnavailableStarted {
        reason: EngineUnavailable,
    },
    EngineUnavailableEnded {
        reason: EngineUnavailable,
    },
    Ended {
        reason: EndReason,
        /// 未確認のまま終了したなら true。
        unacked: bool,
    },
}

/// 警報イベント。通番・session id・表示の情報は host が DB に書くときに付ける。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub at_wall_ms: i64,
    pub condition: Option<String>,
    pub occurrence: Option<String>,
    pub recurrence: Option<u32>,
    #[serde(flatten)]
    pub kind: EventKind,
}

/// ACK の結果（設計§5.5 の `alarm_ack`。「履歴に書けない」は host が返す）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AckOutcome {
    Accepted,
    OtherOccurrence,
    AlreadyAcked,
    NotFound,
}

/// 入力が状態機械に当てはまらない（host の誤り）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepError {
    UnknownCondition(String),
    /// 発生中・未確認の行に occurrence が無い。
    InvalidLastState(String),
    /// すでに評価を始めた condition への復元。
    AlreadyStarted(String),
}

impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StepError::UnknownCondition(id) => write!(f, "condition {id} がありません"),
            StepError::InvalidLastState(id) => {
                write!(f, "condition {id} の最後の状態に occurrence がありません")
            }
            StepError::AlreadyStarted(id) => {
                write!(f, "condition {id} はすでに評価を始めています")
            }
        }
    }
}

impl std::error::Error for StepError {}

/// condition の追加の失敗。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefineError {
    Duplicate(String),
    InvalidSpec(String, SpecError),
}

impl std::fmt::Display for DefineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefineError::Duplicate(id) => write!(f, "condition {id} が重複しています"),
            DefineError::InvalidSpec(id, error) => write!(f, "condition {id}: {error}"),
        }
    }
}

impl std::error::Error for DefineError {}

/// 定義と状態の組。
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    pub spec: ConditionSpec,
    pub state: ConditionState,
}

/// `step` の結果。host が DB に書けたら `commit` で確定する（設計§4）。
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    /// 確定後の Engine の変更の連番。画面へ知らせる変更が無ければ今の連番のまま。
    pub seq: u64,
    /// 画面へ知らせる変更があるか（イベント・状態・Engine 単位の評価不能）。
    pub changed: bool,
    /// 変わった condition の次の状態（`None` は終えて消す）。
    pub conditions: BTreeMap<String, Option<ConditionState>>,
    /// Engine 単位の評価不能の次の値。
    pub engine_unavailable: Option<EngineUnavailable>,
    pub events: Vec<Event>,
    /// ACK の入力なら結果。
    pub ack: Option<AckOutcome>,
}

/// 警報 Engine の状態（入出力なし）。
#[derive(Clone, Debug, PartialEq)]
pub struct Engine {
    session: Session,
    seq: u64,
    unavailable: Option<EngineUnavailable>,
    conditions: BTreeMap<String, Condition>,
}

impl Engine {
    /// session を始める。Engine の変更の連番は 1 から振る。
    pub fn new(session: Session) -> Self {
        Self {
            session,
            seq: 0,
            unavailable: None,
            conditions: BTreeMap::new(),
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn unavailable(&self) -> Option<EngineUnavailable> {
        self.unavailable
    }

    pub fn conditions(&self) -> &BTreeMap<String, Condition> {
        &self.conditions
    }

    pub fn condition(&self, id: &str) -> Option<&Condition> {
        self.conditions.get(id)
    }

    /// condition を Normal・初期値待ちで加える（適用・session の開始。イベントは書かない）。
    pub fn define(
        &mut self,
        id: impl Into<String>,
        spec: ConditionSpec,
    ) -> Result<(), DefineError> {
        let id = id.into();
        if let Err(error) = spec.validate() {
            return Err(DefineError::InvalidSpec(id, error));
        }
        if self.conditions.contains_key(&id) {
            return Err(DefineError::Duplicate(id));
        }
        self.conditions.insert(
            id,
            Condition {
                spec,
                state: ConditionState::initial(),
            },
        );
        Ok(())
    }

    /// Prepare the complete definition change in memory. The host calls this
    /// on a clone before the DB transaction and installs the clone only after
    /// the transaction commits. Unchanged specs keep their exact state;
    /// changed and new specs begin at Normal/InitialValue. One apply is one
    /// visible Engine revision, including display-only changes in the host.
    pub fn replace_definitions(
        &mut self,
        specs: &BTreeMap<String, ConditionSpec>,
    ) -> Result<BTreeMap<String, Option<ConditionState>>, DefineError> {
        let mut next = BTreeMap::new();
        for (id, spec) in specs {
            spec.validate()
                .map_err(|error| DefineError::InvalidSpec(id.clone(), error))?;
            let state = self
                .conditions
                .get(id)
                .filter(|old| old.spec.evaluation_key() == spec.evaluation_key())
                .map_or_else(ConditionState::initial, |old| old.state.clone());
            next.insert(
                id.clone(),
                Condition {
                    spec: spec.clone(),
                    state,
                },
            );
        }
        let mut changed: BTreeMap<_, _> = self
            .conditions
            .keys()
            .map(|id| (id.clone(), None))
            .collect();
        for (id, condition) in &next {
            changed.insert(id.clone(), Some(condition.state.clone()));
        }
        self.conditions = next;
        self.seq += 1;
        Ok(changed)
    }

    /// 次に満了する待ちの時刻（単調時計）。host はこの時刻にタイマーを掛ける。
    pub fn next_due_ms(&self) -> Option<u64> {
        self.conditions
            .values()
            .filter_map(|condition| condition.state.timer.map(Timer::due_ms))
            .min()
    }

    /// 入力を当てた結果を返す。`self` は変えない。
    pub fn step(
        &self,
        now: Now,
        input: &Input,
        ids: &mut dyn OccurrenceIds,
    ) -> Result<Transition, StepError> {
        let mut work = Work {
            now,
            order_key: OrderKey {
                generation: self.session.generation,
                seq: self.seq + 1,
            },
            ids,
            events: Vec::new(),
            expired_at_wall_ms: None,
        };
        let mut next: BTreeMap<String, Option<ConditionState>> = BTreeMap::new();
        let mut engine_unavailable = self.unavailable;
        let mut ack = None;

        // どの入力でも、先に Engine 全体の満了の時刻を過ぎた待ちを、満了の時刻の順に持っている
        // 値で確定する。タイマーの入力が遅れても、満了済みの発生・復帰が後の入力より後ろに
        // 並ばない（別のタグの値・ACK・終了でも同じ）。
        for (id, (_, state)) in self.settle_overdue(&mut work) {
            next.insert(id.clone(), Some(state));
        }
        // 確定した後の状態（無ければ今の状態）。
        let settled = |next: &BTreeMap<String, Option<ConditionState>>, id: &String| {
            next.get(id)
                .cloned()
                .flatten()
                .or_else(|| self.conditions.get(id).map(|c| c.state.clone()))
        };

        match input {
            Input::Value { tag, sample } => {
                if self.unavailable.is_none() {
                    for (id, condition) in &self.conditions {
                        if condition.spec.source.tag() != tag {
                            continue;
                        }
                        let Some(mut state) = settled(&next, id) else {
                            continue;
                        };
                        work.value(id, &condition.spec, &mut state, sample);
                        next.insert(id.clone(), Some(state));
                    }
                }
            }
            Input::TimerExpired => {}
            Input::Ack {
                condition,
                occurrence,
                recurrence,
                user,
                account_id,
                account_uid,
                actor_source,
                actor_scada_id,
                actor_terminal,
                actor_api_key_id,
                actor_api_key_label,
                request_id,
            } => {
                let outcome = match settled(&next, condition) {
                    None => AckOutcome::NotFound,
                    Some(mut state) => {
                        let outcome = work.ack(
                            condition,
                            &mut state,
                            occurrence,
                            *recurrence,
                            EventKind::Acked {
                                user: user.clone(),
                                account_id: *account_id,
                                account_uid: account_uid.clone(),
                                actor_source: actor_source.clone(),
                                actor_scada_id: actor_scada_id.clone(),
                                actor_terminal: actor_terminal.clone(),
                                actor_api_key_id: *actor_api_key_id,
                                actor_api_key_label: actor_api_key_label.clone(),
                                request_id: request_id.clone(),
                            },
                        );
                        next.insert(condition.clone(), Some(state));
                        outcome
                    }
                };
                ack = Some(outcome);
            }
            Input::EngineAvailability { unavailable } => {
                if *unavailable != self.unavailable {
                    for id in self.conditions.keys() {
                        let Some(mut state) = settled(&next, id) else {
                            continue;
                        };
                        state.timer = None;
                        if unavailable.is_none() {
                            // 持っていた値では判定しない。次の値が届くまで初期値待ち（§4.5）。
                            state.unavailable = Some(Unavailable::InitialValue);
                            state.observation = None;
                        }
                        next.insert(id.clone(), Some(state));
                    }
                    if let Some(old) = self.unavailable {
                        work.push(None, EventKind::EngineUnavailableEnded { reason: old });
                    }
                    if let Some(reason) = unavailable {
                        work.push(
                            None,
                            EventKind::EngineUnavailableStarted { reason: *reason },
                        );
                    }
                    engine_unavailable = *unavailable;
                }
            }
            Input::EndCondition { condition, reason } => {
                let current = self
                    .conditions
                    .get(condition)
                    .ok_or_else(|| StepError::UnknownCondition(condition.clone()))?;
                // 満了済みの待ちの発生・復帰を残してから終える。
                let settled_state =
                    settled(&next, condition).unwrap_or_else(|| current.state.clone());
                let state = &settled_state;
                work.events.push(Event {
                    at_wall_ms: now.wall_ms,
                    condition: Some(condition.clone()),
                    occurrence: state.occurrence.clone(),
                    recurrence: state.occurrence.as_ref().map(|_| state.recurrence),
                    kind: EventKind::Ended {
                        reason: *reason,
                        unacked: !state.acked,
                    },
                });
                next.insert(condition.clone(), None);
            }
            Input::Restore { condition, row } => {
                let current = self
                    .conditions
                    .get(condition)
                    .ok_or_else(|| StepError::UnknownCondition(condition.clone()))?;
                // 値を受けた・復元した condition には当てない（発生待ちの間・Normal の行の復元の後も）。
                if current.state.started {
                    return Err(StepError::AlreadyStarted(condition.clone()));
                }
                if (row.active || !row.acked) && row.occurrence.is_none() {
                    return Err(StepError::InvalidLastState(condition.clone()));
                }
                let state = ConditionState {
                    active: row.active,
                    occurrence: row.occurrence.clone(),
                    recurrence: row.recurrence,
                    acked: row.acked,
                    timer: None,
                    unavailable: Some(Unavailable::InitialValue),
                    reported_unavailable: row.unavailable.filter(|reason| reason.is_reported()),
                    order_key: row.order_key,
                    occurred_at_ms: row.occurred_at_ms,
                    observation: None,
                    started: true,
                };
                next.insert(condition.clone(), Some(state));
            }
        }

        let state_changed = next
            .iter()
            .any(|(id, state)| match (self.conditions.get(id), state) {
                (Some(current), Some(state)) => !current.state.visibly_equal(state),
                _ => true,
            });
        let changed =
            !work.events.is_empty() || state_changed || engine_unavailable != self.unavailable;
        Ok(Transition {
            seq: if changed { self.seq + 1 } else { self.seq },
            changed,
            conditions: next,
            engine_unavailable,
            events: work.events,
            ack,
        })
    }

    /// 満了の時刻を過ぎた待ちを持つ condition の状態を写し、満了の時刻の順（同じ時刻なら
    /// id の順）に確定する。複数の待ちが遅れて満了しても、イベントは時刻の順に並ぶ。
    fn settle_overdue<'s>(
        &'s self,
        work: &mut Work<'_>,
    ) -> BTreeMap<&'s String, (&'s Condition, ConditionState)> {
        let mut due: Vec<(u64, &String, &Condition)> = self
            .conditions
            .iter()
            .filter_map(|(id, condition)| {
                condition
                    .state
                    .timer
                    .map(Timer::due_ms)
                    .filter(|due| *due <= work.now.mono_ms)
                    .map(|due| (due, id, condition))
            })
            .collect();
        due.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let mut settled = BTreeMap::new();
        for (_, id, condition) in due {
            let mut state = condition.state.clone();
            work.settle_due(id, &condition.spec, &mut state);
            settled.insert(id, (condition, state));
        }
        settled
    }

    /// `step` の結果を確定する。
    pub fn commit(&mut self, transition: Transition) {
        self.seq = transition.seq;
        self.unavailable = transition.engine_unavailable;
        for (id, state) in transition.conditions {
            match state {
                Some(state) => {
                    if let Some(condition) = self.conditions.get_mut(&id) {
                        condition.state = state;
                    }
                }
                None => {
                    self.conditions.remove(&id);
                }
            }
        }
    }
}

struct Work<'a> {
    now: Now,
    order_key: OrderKey,
    ids: &'a mut dyn OccurrenceIds,
    events: Vec<Event>,
    /// 遅れて満了させる待ちのイベントに付ける、満了の時刻の壁時計。
    expired_at_wall_ms: Option<i64>,
}

impl Work<'_> {
    fn push(&mut self, condition: Option<(&str, &ConditionState)>, kind: EventKind) {
        let (condition, occurrence, recurrence) = match condition {
            Some((id, state)) => (
                Some(id.to_owned()),
                state.occurrence.clone(),
                state.occurrence.as_ref().map(|_| state.recurrence),
            ),
            None => (None, None, None),
        };
        self.events.push(Event {
            at_wall_ms: self.wall_ms(),
            condition,
            occurrence,
            recurrence,
            kind,
        });
    }

    fn wall_ms(&self) -> i64 {
        self.expired_at_wall_ms.unwrap_or(self.now.wall_ms)
    }

    /// 満了の時刻を過ぎた待ちを、持っている値で満了させる。タイマーの入力より先に次の値や
    /// Engine 単位の評価不能が届いても、満了の時刻までに確定していた発生・復帰を失わない。
    fn settle_due(&mut self, id: &str, spec: &ConditionSpec, state: &mut ConditionState) {
        if state
            .timer
            .is_some_and(|timer| timer.due_ms() <= self.now.mono_ms)
        {
            self.expire(id, spec, state);
        }
    }

    fn value(
        &mut self,
        id: &str,
        spec: &ConditionSpec,
        state: &mut ConditionState,
        sample: &Sample,
    ) {
        state.started = true;
        self.settle_due(id, spec, state);
        match classify(spec, sample) {
            Err(reason) => {
                state.timer = None;
                state.observation = None;
                state.unavailable = Some(reason);
                if state.reported_unavailable != Some(reason) {
                    if let Some(old) = state.reported_unavailable.take() {
                        self.push(
                            Some((id, state)),
                            EventKind::UnavailableEnded { reason: old },
                        );
                    }
                    self.push(Some((id, state)), EventKind::UnavailableStarted { reason });
                    state.reported_unavailable = Some(reason);
                }
            }
            Ok(observation) => {
                if let Some(old) = state.reported_unavailable.take() {
                    self.push(
                        Some((id, state)),
                        EventKind::UnavailableEnded { reason: old },
                    );
                }
                if state.unavailable.take().is_some() {
                    // 評価不能が解けた: その時点から判定し直す（delay は最初から数える）。
                    state.timer = None;
                }
                state.observation = Some(observation);
                self.evaluate(id, spec, state);
            }
        }
    }

    fn evaluate(&mut self, id: &str, spec: &ConditionSpec, state: &mut ConditionState) {
        let Some(observation) = &state.observation else {
            return;
        };
        let holds = holds(spec, state.active, &observation.value);
        let now = self.now.mono_ms;
        if !state.active {
            if holds {
                if !matches!(state.timer, Some(Timer::OnDelay { .. })) {
                    state.timer = Some(Timer::OnDelay {
                        due_ms: now.saturating_add(spec.on_delay_ms),
                    });
                }
            } else {
                state.timer = None;
            }
        } else if !holds {
            if !matches!(state.timer, Some(Timer::OffDelay { .. })) {
                state.timer = Some(Timer::OffDelay {
                    due_ms: now.saturating_add(spec.off_delay_ms),
                });
            }
        } else {
            state.timer = None;
        }
        if state.timer.is_some_and(|timer| timer.due_ms() <= now) {
            self.expire(id, spec, state);
        }
    }

    fn expire(&mut self, id: &str, spec: &ConditionSpec, state: &mut ConditionState) {
        let Some(timer) = state.timer.take() else {
            return;
        };
        // イベントの時刻は満了の時刻（壁時計へ単調時計の遅れを引いて換算する）。
        let late = self.now.mono_ms.saturating_sub(timer.due_ms());
        self.expired_at_wall_ms = Some(
            self.now
                .wall_ms
                .saturating_sub(i64::try_from(late).unwrap_or(i64::MAX)),
        );
        match timer {
            Timer::OnDelay { .. } => self.occur(id, spec, state),
            Timer::OffDelay { .. } => self.return_to_normal(id, spec, state),
        }
        self.expired_at_wall_ms = None;
    }

    fn occur(&mut self, id: &str, spec: &ConditionSpec, state: &mut ConditionState) {
        let judgement = judgement(spec, state);
        state.active = true;
        state.order_key = Some(self.order_key);
        state.occurred_at_ms = Some(self.wall_ms());
        if state.acked {
            // 確認済みから発生: 新しい回。
            state.occurrence = Some(self.ids.next_occurrence());
            state.recurrence = 0;
            state.acked = !spec.ack_mode.requires_ack();
            let sound = match spec.ack_mode {
                AckMode::Manual | AckMode::AutoOnReturn => Sound::Continuous,
                AckMode::NoneWithSound => Sound::Once,
                AckMode::None => Sound::Silent,
            };
            self.push(Some((id, state)), EventKind::Occurred { sound, judgement });
        } else {
            // 未確認のまま復帰した回の再発生: 同じ回のまま。
            state.recurrence = state.recurrence.saturating_add(1);
            self.push(
                Some((id, state)),
                EventKind::Reoccurred {
                    sound: Sound::Continuous,
                    judgement,
                },
            );
        }
    }

    fn return_to_normal(&mut self, id: &str, spec: &ConditionSpec, state: &mut ConditionState) {
        let judgement = judgement(spec, state);
        state.active = false;
        self.push(Some((id, state)), EventKind::Returned { judgement });
        if spec.ack_mode == AckMode::AutoOnReturn && !state.acked {
            state.acked = true;
            self.push(Some((id, state)), EventKind::AutoAcked);
        }
    }

    fn ack(
        &mut self,
        id: &str,
        state: &mut ConditionState,
        occurrence: &str,
        recurrence: u32,
        acked: EventKind,
    ) -> AckOutcome {
        if state.occurrence.as_deref() != Some(occurrence) || state.recurrence != recurrence {
            return AckOutcome::OtherOccurrence;
        }
        if state.acked {
            return AckOutcome::AlreadyAcked;
        }
        state.acked = true;
        self.push(Some((id, state)), acked);
        AckOutcome::Accepted
    }
}

fn classify(spec: &ConditionSpec, sample: &Sample) -> Result<Observation, Unavailable> {
    if !sample.resolved {
        return Err(Unavailable::Unresolved);
    }
    match sample.quality {
        Quality::Bad => return Err(Unavailable::Bad),
        Quality::Stale => return Err(Unavailable::Stale),
        Quality::Good => {}
    }
    let Some(value) = &sample.value else {
        return Err(Unavailable::NoValue);
    };
    match (&spec.source, value) {
        (Source::Threshold { .. }, TagValue::Number(number))
        | (Source::Bit { bit: Some(_), .. }, TagValue::Number(number))
            if !number.is_finite() =>
        {
            Err(Unavailable::NonFinite)
        }
        (Source::Threshold { .. }, TagValue::Number(_))
        | (Source::Bit { bit: None, .. }, TagValue::Bool(_)) => Ok(Observation {
            value: value.clone(),
            source_timestamp_ms: sample.source_timestamp_ms,
        }),
        // 判定に使う値はワードでなく取り出したビット（ほかのビットの変化を持ち込まない）。
        (Source::Bit { bit: Some(bit), .. }, TagValue::Number(number)) => {
            let set = word_bit(*number, sample.int_bits, *bit).ok_or(Unavailable::TypeMismatch)?;
            Ok(Observation {
                value: TagValue::Bool(set),
                source_timestamp_ms: sample.source_timestamp_ms,
            })
        }
        _ => Err(Unavailable::TypeMismatch),
    }
}

/// 幅 `width` の整数のワード `number` のビット `bit`（負の数は 2 の補数）。
///
/// 幅が無い・32 を超える、ビットが幅の外、値が整数でない、幅で表せる範囲（符号付き・
/// 符号なしのどちらか）の外なら `None`（黙って「立っていない」にしない）。
fn word_bit(number: f64, width: Option<u8>, bit: u8) -> Option<bool> {
    let width = width.filter(|width| *width <= 32)?;
    if bit >= width || number.fract() != 0.0 {
        return None;
    }
    let min = -(1i64 << (width - 1));
    let max = (1i64 << width) - 1;
    if number < min as f64 || number > max as f64 {
        return None;
    }
    Some((number as i64 >> bit) & 1 == 1)
}

/// 条件が成立しているか（設計§4.2）。発生と継続の両方で等号を含める。
fn holds(spec: &ConditionSpec, active: bool, value: &TagValue) -> bool {
    match (&spec.source, value) {
        (
            Source::Threshold {
                limit,
                value: bound,
                deadband,
                ..
            },
            TagValue::Number(number),
        ) => {
            let band = if active { *deadband } else { 0.0 };
            if limit.is_upper() {
                *number >= bound - band
            } else {
                *number <= bound + band
            }
        }
        (Source::Bit { active_when, .. }, TagValue::Bool(bit)) => bit == active_when,
        _ => false,
    }
}

fn judgement(spec: &ConditionSpec, state: &ConditionState) -> Judgement {
    let (limit, deadband) = match &spec.source {
        Source::Threshold {
            value, deadband, ..
        } => (Some(*value), Some(*deadband)),
        Source::Bit { .. } => (None, None),
    };
    Judgement {
        limit,
        deadband,
        value: state.observation.as_ref().map(|o| o.value.clone()),
        source_timestamp_ms: state
            .observation
            .as_ref()
            .and_then(|o| o.source_timestamp_ms),
    }
}
