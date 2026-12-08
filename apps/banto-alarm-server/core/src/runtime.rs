//! 判定を回す部分（設計 §3.2・§4・§7.1、#1439 P3a）。
//!
//! ## 流れ
//!
//! 入力の口（[`InputSender`]）→ [`AlarmInput`] を `banto_alarm::Input` に変える →
//! `Engine::step` → イベントと変わった condition の最後の状態を 1 つのトランザクションで
//! 書く（[`crate::store::write_transition`]）→ **書けたときだけ** `Engine::commit`。
//! 書けなければ Engine は前の状態のまま（設計 §7.1、temp-scada 段階 3 §5.3 の約束）で、
//! status に保存の失敗を出す。
//!
//! ## 保存の異常を消す条件（P3a）
//!
//! `store_error` を消すのは「実際に DB へ書けた」かつ「捨てた入力が残っていない」ときだけ。
//! 差分が無く DB に触れずに終わった入力（別の警報の変化なし・知らない condition への ACK）
//! の成功では消さない。値・接続・ACK など試し直さない入力の保存に失敗すると
//! `dropped_since_failure` を立て、P3a では消さない（その警報は未発報のまま見えるため）。
//! 待ちの満了は task が試し直すので、その失敗だけならこの印は立てず、試し直しが書けたら消える。
//! P3b で、失敗した分に関わる最新の値を照合し直して保存し終えたときに消す口を作る。
//!
//! ## 入力の口（P3b でつなぐ所）
//!
//! Hub の値（タグ・値・品質・観測の時刻・catalog で解決できたか）と通信の状態を
//! [`AlarmInput`] で受ける。P3b で `banto-tagclient` の購読をこの口につなぐ（`hub_id` の
//! 照合・再接続の照合もそこ）。試験は口へ直接値を入れる。口は tokio の channel で、
//! [`InputSender::send`] は待たずに渡すだけ、[`InputSender::request`] は処理し終えて
//! 保存の結果（ACK なら結果）が出るまで待つ。
//!
//! ## 時刻
//!
//! delay は単調時計（このプロセスの [`Clock`] の起点からのミリ秒）、イベントの時刻は
//! 壁時計（§3.2）。待ちの満了は task が `Engine::next_due_ms` の時刻に `TimerExpired` を
//! 入れる。再起動の後は待ちを持ち越さない（復元は初期値待ちから。`banto-alarm` の
//! `Restore`）ので、単調時計の起点がプロセスごとに違ってよい。
//!
//! ## 復元
//!
//! [`AlarmRuntime::start`] が定義を Engine に与え、`condition_states` の行のうち定義に
//! ある警報の id を `Input::Restore` で戻す。定義に無い行は触らない（定義の削除で
//! condition を終える規則は P5）。

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use banto_alarm::{
    AckOutcome, ConditionSpec, DefineError, Engine, EngineUnavailable, Input, LastState, Now,
    Quality, Sample, Session, StepError, TagValue,
};
use sqlx::SqlitePool;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::api::{EngineState, EngineStatus};
use crate::store::{self, SessionInfo, StoreError};

/// Hub から届いた 1 つのタグの値（§3.2 の `v`・`q`・`t` と catalog の解決）。
#[derive(Debug, Clone, PartialEq)]
pub struct HubValue {
    /// タグの `external_name`。
    pub tag: String,
    /// 値（`None` は値なし）。bool・数値以外は `TagValue::Text`。
    pub value: Option<TagValue>,
    pub quality: Quality,
    /// Hub の値の時刻（観測の時刻。参考の列）。
    pub source_timestamp_ms: Option<i64>,
    /// catalog で外部名を解決できたか。
    pub resolved: bool,
}

/// Hub との通信の状態（Engine 単位の評価不能、§3.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubConnection {
    /// 購読が Live（評価できる）。
    Live,
    /// 未接続。
    Disconnected,
    /// 受信の途絶（ping の途絶など）。
    ReceiveLost,
}

/// 入力の口が受けるもの。
#[derive(Debug, Clone, PartialEq)]
pub enum AlarmInput {
    Value(HubValue),
    Connection(HubConnection),
    /// 見ている回の ACK（P4 の API の前。試験は口へ直接入れる）。
    Ack {
        condition: String,
        occurrence: String,
        recurrence: u32,
        user: String,
    },
}

impl AlarmInput {
    /// Engine の入力に変える。
    pub fn to_engine_input(&self) -> Input {
        match self {
            AlarmInput::Value(value) => Input::Value {
                tag: value.tag.clone(),
                sample: Sample {
                    resolved: value.resolved,
                    quality: value.quality,
                    value: value.value.clone(),
                    source_timestamp_ms: value.source_timestamp_ms,
                },
            },
            AlarmInput::Connection(connection) => Input::EngineAvailability {
                unavailable: match connection {
                    HubConnection::Live => None,
                    HubConnection::Disconnected => Some(EngineUnavailable::Disconnected),
                    HubConnection::ReceiveLost => Some(EngineUnavailable::ReceiveLost),
                },
            },
            AlarmInput::Ack {
                condition,
                occurrence,
                recurrence,
                user,
            } => Input::Ack {
                condition: condition.clone(),
                occurrence: occurrence.clone(),
                recurrence: *recurrence,
                user: user.clone(),
            },
        }
    }
}

/// 起動の失敗（定義・復元）。
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("警報の定義が正しくありません: {0}")]
    Define(#[from] DefineError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("最後の状態から戻せません: {0}")]
    Restore(#[from] ProcessError),
}

/// 1 つの入力の処理の失敗。どちらでも Engine は前の状態のまま。
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error(transparent)]
    Step(#[from] StepError),
    #[error("判定の結果を保存できません（前の状態のまま）: {0}")]
    Store(#[from] StoreError),
}

/// 単調時計の起点と壁時計。
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    base: Instant,
}

impl Clock {
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
        }
    }

    pub fn now(&self) -> Now {
        Now {
            mono_ms: u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX),
            wall_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
                .unwrap_or(0),
        }
    }

    fn instant_of(&self, mono_ms: u64) -> Instant {
        self.base + Duration::from_millis(mono_ms)
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

/// Engine と保存の組（判定を回す本体。task なしでも時刻を渡して回せる）。
pub struct AlarmRuntime {
    engine: Engine,
    pool: SqlitePool,
    hub_id: String,
    /// DB に書いてある最後の状態（同じなら書き直さない）。
    rows: BTreeMap<String, LastState>,
    status: watch::Sender<EngineStatus>,
    store_error: Option<String>,
    /// 保存に失敗して捨てた（試し直さない）入力がある。P3b の照合の保存が終わるまで
    /// `store_error` を消さない（モジュール doc「保存の異常を消す条件」）。
    dropped_since_failure: bool,
}

impl std::fmt::Debug for AlarmRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlarmRuntime")
            .field("hub_id", &self.hub_id)
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

impl AlarmRuntime {
    /// 定義を Engine に与え、`condition_states` から最後の状態を戻す（モジュール doc「復元」）。
    pub async fn start(
        pool: SqlitePool,
        hub_id: impl Into<String>,
        session: &SessionInfo,
        specs: &BTreeMap<String, ConditionSpec>,
        now: Now,
    ) -> Result<Self, RuntimeError> {
        let hub_id = hub_id.into();
        let mut engine = Engine::new(Session {
            id: session.id.clone(),
            generation: u64::try_from(session.generation).unwrap_or(0),
        });
        for (id, spec) in specs {
            engine.define(id.clone(), spec.clone())?;
        }
        let stored = store::load_condition_states(&pool, &hub_id).await?;
        let ignored = stored.keys().filter(|id| !specs.contains_key(*id)).count();
        if ignored > 0 {
            eprintln!(
                "banto-alarm-server: 定義に無い警報の最後の状態が {ignored} 件あります（戻さずに残します）"
            );
        }
        let (status, _) = watch::channel(EngineStatus::not_applied());
        let mut runtime = Self {
            engine,
            pool,
            hub_id,
            rows: stored.clone(),
            status,
            store_error: None,
            dropped_since_failure: false,
        };
        for (id, row) in stored {
            if specs.contains_key(&id) {
                runtime
                    .process(now, &Input::Restore { condition: id, row })
                    .await?;
            }
        }
        runtime.publish_status();
        Ok(runtime)
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn hub_id(&self) -> &str {
        &self.hub_id
    }

    /// status の変化を受ける口。
    pub fn subscribe_status(&self) -> watch::Receiver<EngineStatus> {
        self.status.subscribe()
    }

    /// 今の status。
    pub fn status(&self) -> EngineStatus {
        self.status.borrow().clone()
    }

    /// 1 つの入力を当てる。保存できたときだけ確定する（モジュール doc「流れ」）。
    /// ACK の入力なら結果を返す。
    pub async fn process(
        &mut self,
        now: Now,
        input: &Input,
    ) -> Result<Option<AckOutcome>, ProcessError> {
        let result = self.try_process(now, input).await;
        let result = match result {
            Ok((ack, wrote)) => {
                // 書いていない成功では消さない。捨てた入力が残るあいだも消さない。
                // P3b: 失敗した分に関わる最新の値を照合し直して保存し終えたら
                // `dropped_since_failure` を下ろして消す。
                if wrote && !self.dropped_since_failure {
                    self.store_error = None;
                }
                Ok(ack)
            }
            Err(ProcessError::Store(err)) => {
                self.store_error = Some(err.to_string());
                // 待ちの満了は task が試し直すので捨てた入力に数えない。
                if !matches!(input, Input::TimerExpired) {
                    self.dropped_since_failure = true;
                }
                Err(ProcessError::Store(err))
            }
            Err(err @ ProcessError::Step(_)) => Err(err),
        };
        self.publish_status();
        result
    }

    async fn try_process(
        &mut self,
        now: Now,
        input: &Input,
    ) -> Result<(Option<AckOutcome>, bool), ProcessError> {
        // 新しい occurrence の id は UUID v7（設計 §4.1）。乱数が取れなければ確定しない。
        let mut random_error = None;
        let mut ids = || {
            crate::ids::uuid_v7(now.wall_ms).unwrap_or_else(|err| {
                random_error = Some(err);
                String::new()
            })
        };
        let transition = self.engine.step(now, input, &mut ids)?;
        if let Some(err) = random_error {
            return Err(StoreError::Random(err).into());
        }

        // 最後の状態が書いてあるものと違う condition だけを書く（待ち・判定に使った値の
        // 変化は最後の状態に入らない）。
        let mut states = Vec::new();
        for (id, state) in &transition.conditions {
            let next = state.as_ref().map(|state| state.to_last_state());
            if next.as_ref() != self.rows.get(id) {
                states.push((id.clone(), next));
            }
        }
        let wrote = store::write_transition(
            &self.pool,
            &self.hub_id,
            &states,
            &transition.events,
            now.wall_ms,
        )
        .await?;

        let ack = transition.ack;
        self.engine.commit(transition);
        for (id, state) in states {
            match state {
                Some(state) => {
                    self.rows.insert(id, state);
                }
                None => {
                    self.rows.remove(&id);
                }
            }
        }
        Ok((ack, wrote))
    }

    fn publish_status(&self) {
        let status = if self.engine.conditions().is_empty() {
            EngineStatus::not_applied()
        } else {
            EngineStatus {
                state: match self.engine.unavailable() {
                    None => EngineState::Running,
                    Some(_) => EngineState::Unavailable,
                },
                reason: self.engine.unavailable().map(Into::into),
                store_error: self.store_error.clone(),
            }
        };
        self.status.send_replace(status);
    }
}

/// 口へ入れたものと、処理の終わりを知らせる先。
struct Envelope {
    input: AlarmInput,
    reply: Option<oneshot::Sender<Result<Option<AckOutcome>, ProcessError>>>,
}

/// 判定の task が止まっている。
#[derive(Debug, thiserror::Error)]
pub enum RequestError {
    #[error("判定の task が止まっています")]
    Closed,
    #[error(transparent)]
    Process(#[from] ProcessError),
}

/// 入力の口（モジュール doc「入力の口」）。複製して複数の送り手に渡せる。
#[derive(Debug, Clone)]
pub struct InputSender {
    tx: mpsc::Sender<Envelope>,
}

impl std::fmt::Debug for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Envelope")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl InputSender {
    /// 渡すだけ（処理の終わりを待たない）。task が止まっていれば `Err`。
    pub async fn send(&self, input: AlarmInput) -> Result<(), RequestError> {
        self.tx
            .send(Envelope { input, reply: None })
            .await
            .map_err(|_| RequestError::Closed)
    }

    /// 処理し終えるまで待つ。保存できなければ `Err(Process(Store))`、ACK なら結果。
    pub async fn request(&self, input: AlarmInput) -> Result<Option<AckOutcome>, RequestError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Envelope {
                input,
                reply: Some(reply),
            })
            .await
            .map_err(|_| RequestError::Closed)?;
        answer
            .await
            .map_err(|_| RequestError::Closed)?
            .map_err(Into::into)
    }
}

/// 入力の口の溜めの数（Hub の値が一度に届いても送り手を待たせすぎない程度）。
const INPUT_CAPACITY: usize = 1024;
/// 待ちの満了を保存できなかったとき、次に試すまでの間。
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// 判定の task を動かす。`stop` が来たら止まり、runtime を返す。
pub fn spawn(
    mut runtime: AlarmRuntime,
    clock: Clock,
    mut stop: oneshot::Receiver<()>,
) -> (InputSender, JoinHandle<AlarmRuntime>) {
    let (tx, mut rx) = mpsc::channel::<Envelope>(INPUT_CAPACITY);
    let task = tokio::spawn(async move {
        let mut retry_at: Option<Instant> = None;
        loop {
            let due = runtime.engine.next_due_ms().map(|due| {
                let at = clock.instant_of(due);
                retry_at.map_or(at, |retry| at.max(retry))
            });
            let timer = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = &mut stop => break,
                envelope = rx.recv() => {
                    let Some(envelope) = envelope else { break };
                    let result = runtime
                        .process(clock.now(), &envelope.input.to_engine_input())
                        .await;
                    if let Err(err) = &result {
                        eprintln!("banto-alarm-server: 入力を判定できません: {err}");
                    }
                    if let Some(reply) = envelope.reply {
                        let _ = reply.send(result);
                    }
                }
                () = timer => {
                    match runtime.process(clock.now(), &Input::TimerExpired).await {
                        Ok(_) => retry_at = None,
                        Err(err) => {
                            eprintln!("banto-alarm-server: 待ちの満了を判定できません: {err}");
                            retry_at = Some(Instant::now() + RETRY_AFTER);
                        }
                    }
                }
            }
        }
        runtime
    });
    (InputSender { tx }, task)
}
