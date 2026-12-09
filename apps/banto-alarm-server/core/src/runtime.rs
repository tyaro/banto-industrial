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
//! P3b の [`AlarmRuntime::apply`] は値・通信の状態の失敗を捨てずに持つ（下の「保存に失敗した入力」）ので、
//! この印を立てない。持っている入力を入れ直して保存し終えたら（書くものが無くても）消す。
//! [`AlarmRuntime::process`] を直接呼んで失敗した入力（入れ直さない）は P3a のまま印を立てる。
//!
//! ## 入力の口
//!
//! Hub の値（タグ・値・品質・観測の時刻・catalog で解決できたか）と通信の状態を
//! [`AlarmInput`] で受ける。`banto-tagclient` の購読は [`crate::hub`] がこの口につなぐ
//! （P3b。`hub_id` の照合・再接続の照合もそこ）。試験は口へ直接値を入れる。口は tokio の channel で、
//! [`InputSender::send`] は待たずに渡すだけ、[`InputSender::request`] は処理し終えて
//! 保存の結果（ACK なら結果）が出るまで待つ。
//!
//! ## 保存に失敗した入力（P3b）
//!
//! 値と通信の状態の入力は、保存に失敗しても捨てない（[`AlarmRuntime::apply`]）。タグごとに
//! 最新の値を 1 つと、まだ当たっていない通信の状態の並びを持ち、次の入力の前と、task が
//! [`RETRY_AFTER`] ごとに入れ直す。tagclient は値が変わったときだけ配るので、捨てると
//! 値が変わらないかぎり判定が止まったままになる。通信の状態の入力が来たら、それより前の
//! 値は持たない（前の接続の値で、つながったら今の値をまとめて入れ直すため。[`crate::hub`]）。
//!
//! 通信の状態は「最後の 1 つ」で置き換えない。保存できなかった切断（評価不能）の境目は
//! 捨てずに保ち、後から来た `Live` はその後ろに並べて、切断を当ててから当てる（PR #1484 の
//! レビュー）。Engine がまだ Live のまま `Live` だけを当てると、前の接続の待ちが消えず、
//! 初期値待ちにも戻らないため。並びは `[評価不能]`・`[評価不能, Live]`・`[Live]` のどれかに
//! まとめる（評価不能が続いたら種類は最後のもの、時刻は最初のもの）。評価不能は、それが
//! 届いたときの時刻で当てる（後の時刻で当てると、切断の後に満了する待ちを先に確定して
//! しまうため）。境目が残っている間は、値も待ちの満了も ACK も当てない（task は試し直しが
//! 済むまで満了を入れず、ACK は失敗を返す）。
//! ACK は持たない（呼んだ人に失敗を返す）。status の `store_error` は、持っている入力が
//! 残っているかぎり消さない。入れ直して保存し終え、持っている入力が無くなったときに消す
//! （入力の値が変わらなくても、復旧の後に判定し直してから異常を消す）。
//!
//! ## 評価不能の間に変わった印（P3b、設計 §3.2「再接続の後の照合」）
//!
//! Engine 単位の評価不能が明けた後、condition が最初に判定できた値（とその値で始まった
//! 待ちの満了）で発生・再発報・復帰したら、そのイベントの `detail` に
//! `"changedWhileUnavailable": true` を付ける（評価不能の間に変わったもので、正確な時刻は
//! 分からない）。印は condition 単位の評価不能（初期値待ち・
//! Bad・stale・欠け・未解決など）の間ずっと保ち、最初に判定できた値で外す。その値で
//! 発生待ち・復帰待ち（on/off delay）が始まったら、待ちが成立する（そのイベントに印が
//! 付く）か取り消されるまで引き継ぐ（PR #1484 のレビュー）。
//!
//! ## 照合し直し（P3b、PR #1484 のレビュー）
//!
//! 起動の直後と、Engine 単位の評価不能が明けたとき（Live を保存したとき。再接続・
//! 次の世代のたび）に、定義が参照するタグを全部「照合し直しの対象」にする。タグは、
//! その値の入力を判定して保存し終えたときに対象から外れる。保存に失敗して持っている値は、
//! 入れ直して保存し終えるまで外れない。対象が残っている間、status の `engine.state` は
//! `reconciling`（`pending_reconcile` が残りの数）で、無くなったら `running`。
//! condition 単位の評価不能（初期値待ち・Bad・未解決など）は `unavailable_conditions` に
//! 種類ごとの数で出し、Engine の状態とは分ける（Bad の値も判定して保存したら照合し終えた）。
//!
//! ## 時刻
//!
//! delay は単調時計（このプロセスの [`Clock`] の起点からのミリ秒）、イベントの時刻は
//! 壁時計（§3.2）。待ちの満了は task が `Engine::next_due_ms` の時刻に `TimerExpired` を
//! 入れる。再起動の後は待ちを持ち越さない（復元は初期値待ちから。`banto-alarm` の
//! `Restore`）ので、単調時計の起点がプロセスごとに違ってよい。
//!
//! ## snapshot と変化の配信（P4b、設計 §6「P4b で決めたこと」）
//!
//! 保存が確定する（`Engine::commit` する）たびに、画面へ知らせる変更があれば
//! （`Transition::changed`。Engine の変更の連番がちょうど 1 進む）、確定した後の状態から
//! snapshot（[`crate::alarms::Snapshot`]、watch）を作り直し、変化（[`crate::alarms::Change`]）を
//! broadcast へ送る。どちらもこの task の中で、snapshot を先に入れてから送るので、連番は保存の
//! 確定と同じ順になる。保存に失敗した入力は確定しないので、snapshot にも配信にも出ない
//! （status の `store_error` だけが変わり、[`crate::alarms::Update::Status`] を送る）。
//! broadcast の送りは待たない（受け手が遅れたら受け手の側で `Lagged` になる）ので、
//! 判定の task は受け手に止められない。
//!
//! ## 復元
//!
//! [`AlarmRuntime::start`] が定義を Engine に与え、`condition_states` の行のうち定義に
//! ある警報の id を `Input::Restore` で戻す。定義に無い行は触らない（定義の削除で
//! condition を終える規則は P5）。

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use banto_alarm::{
    AckOutcome, ConditionSpec, DefineError, Engine, EngineUnavailable, Input, LastState, Now,
    Quality, Sample, Session, StepError, TagValue,
};
use sqlx::SqlitePool;
use std::sync::Arc;

use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::alarms::{AppliedDefinitions, Change, Snapshot, StatusUpdate, Update};
use crate::api::{EngineState, EngineStatus, UnavailableConditions};
use crate::definitions::DisplayInfo;
use crate::store::{self, SessionInfo, StoreError, StoredEvent};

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
    /// つないだ Hub の `hub_id` が設定と違う・返さない（設計 §3.3「別の Hub」）。
    HubMismatch,
}

/// 入力の口が受けるもの。
#[derive(Debug, Clone, PartialEq)]
pub enum AlarmInput {
    Value(HubValue),
    Connection(HubConnection),
    /// 見ている回の ACK。`user` は押した人の利用者名、`account_id` はそのアカウントの
    /// `users.id`、`account_uid` は `users.account_uid`（どれも [`crate::ack`] がログインの
    /// セッションから入れる。イベントの `actor`・`actor_account_id`・`actor_account_uid`）。
    Ack {
        condition: String,
        occurrence: String,
        recurrence: u32,
        user: String,
        account_id: Option<i64>,
        account_uid: Option<String>,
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
                    HubConnection::HubMismatch => Some(EngineUnavailable::HubMismatch),
                },
            },
            AlarmInput::Ack {
                condition,
                occurrence,
                recurrence,
                user,
                account_id,
                account_uid,
            } => Input::Ack {
                condition: condition.clone(),
                occurrence: occurrence.clone(),
                recurrence: *recurrence,
                user: user.clone(),
                account_id: *account_id,
                account_uid: account_uid.clone(),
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
    /// 別の Hub を検出している間の ACK（設計 §6「P4c-1 で決めたこと」）。何も当てない。
    #[error("別の Hub を検出している間は ACK を受けません")]
    HubMismatch,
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
    /// 保存に失敗して入れ直しを待つ通信の状態と、それが届いた時刻（当てる順。モジュール doc
    /// 「保存に失敗した入力」）。
    pending_connections: Vec<(Now, HubConnection)>,
    /// 保存に失敗して入れ直しを待つ値（タグごとに最新の 1 つ）。
    pending_values: BTreeMap<String, HubValue>,
    /// 評価不能が明けて、まだ最初に判定できる値（とその値で始まった待ち）を待つ condition
    /// （モジュール doc「印」）。
    while_unavailable: BTreeSet<String>,
    /// 保存に失敗して捨てた（試し直さない）入力がある。P3b の照合の保存が終わるまで
    /// `store_error` を消さない（モジュール doc「保存の異常を消す条件」）。
    dropped_since_failure: bool,
    /// 照合し直しの対象: 定義が参照するタグのうち、起動の後・Engine 単位の評価不能が
    /// 明けた後の最初の値をまだ判定して保存し終えていないもの（モジュール doc「照合し直し」）。
    reconcile: BTreeSet<String>,
    /// 表示の情報（文言・優先度）。判定には使わない。
    display: BTreeMap<String, DisplayInfo>,
    /// 適用中の定義の識別（P5 の前は仮の定義のファイル）。
    applied: Option<AppliedDefinitions>,
    /// 確定した状態だけから作った snapshot（モジュール doc「snapshot と変化の配信」）。
    view: watch::Sender<Arc<Snapshot>>,
    /// 確定した変化・status の変化の配信。
    updates: broadcast::Sender<Update>,
}

/// 配信の溜めの数。受け手がこれだけ遅れたら、その受け手は `Lagged` になり取り直す。
pub const UPDATES_CAPACITY: usize = 256;

/// 保存を確定した 1 つの入力の中身。
struct Committed {
    ack: Option<AckOutcome>,
    wrote: bool,
    changed: bool,
    conditions: Vec<String>,
    events: Vec<StoredEvent>,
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
        let (view, _) = watch::channel(Arc::new(Snapshot::not_applied(
            session,
            Some(hub_id.clone()),
        )));
        let (updates, _) = broadcast::channel(UPDATES_CAPACITY);
        let mut runtime = Self {
            engine,
            pool,
            hub_id,
            rows: stored.clone(),
            status,
            store_error: None,
            pending_connections: Vec::new(),
            pending_values: BTreeMap::new(),
            while_unavailable: BTreeSet::new(),
            dropped_since_failure: false,
            reconcile: BTreeSet::new(),
            display: BTreeMap::new(),
            applied: Some(AppliedDefinitions::provisional(specs.len())),
            view,
            updates,
        };
        runtime.reconcile = runtime.referenced_tags();
        for (id, row) in stored {
            if specs.contains_key(&id) {
                runtime
                    .process(now, &Input::Restore { condition: id, row })
                    .await?;
            }
        }
        runtime.publish_status();
        runtime.publish_view();
        Ok(runtime)
    }

    /// 表示の情報（文言・優先度）を与えて snapshot を作り直す（判定は変わらない）。
    pub fn set_display(&mut self, display: BTreeMap<String, DisplayInfo>) {
        self.display = display;
        self.publish_view();
    }

    /// 確定した状態の snapshot を受ける口（`GET /api/v1/alarms/snapshot`）。
    pub fn subscribe_view(&self) -> watch::Receiver<Arc<Snapshot>> {
        self.view.subscribe()
    }

    /// 今の snapshot。
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.view.borrow().clone()
    }

    /// 配信の送り手（受け手は `subscribe` で作る。WebSocket の口が使う）。
    pub fn updates(&self) -> broadcast::Sender<Update> {
        self.updates.clone()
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

    /// 入力の口の 1 つの入力を当てる。値と通信の状態は、保存に失敗したら持っておき、
    /// 次の入力の前か [`AlarmRuntime::retry_pending`] で入れ直す（モジュール doc「保存に
    /// 失敗した入力」）。失敗は呼んだ人にも返す。
    pub async fn apply(
        &mut self,
        now: Now,
        input: &AlarmInput,
    ) -> Result<Option<AckOutcome>, ProcessError> {
        match input {
            AlarmInput::Value(value) => {
                // 同じタグの古い値は新しい値で置き換える（新しい値が照合し直す）。
                let replaces = self.pending_values.remove(&value.tag).is_some();
                if let Err(err) = self.retry_pending(now).await {
                    self.pending_values.insert(value.tag.clone(), value.clone());
                    return Err(err);
                }
                let disposition = if replaces {
                    Disposition::Reconciles
                } else {
                    Disposition::Keep
                };
                let result = self
                    .process_with(now, &input.to_engine_input(), disposition)
                    .await;
                if matches!(result, Err(ProcessError::Store(_))) {
                    self.pending_values.insert(value.tag.clone(), value.clone());
                }
                result
            }
            AlarmInput::Connection(connection) => {
                // 前の接続の値は持たない（つながったら今の値がまとめて届く）。
                let replaces = !self.pending_values.is_empty();
                self.pending_values.clear();
                if !self.pending_connections.is_empty() {
                    // まだ当たっていない境目の後ろに並べ、順に当てる（モジュール doc「保存に
                    // 失敗した入力」）。
                    self.hold_connection(now, *connection);
                    return self.retry_pending(now).await.map(|()| None);
                }
                let disposition = if replaces {
                    Disposition::Reconciles
                } else {
                    Disposition::Keep
                };
                let result = self
                    .process_with(now, &input.to_engine_input(), disposition)
                    .await;
                if matches!(result, Err(ProcessError::Store(_))) {
                    self.pending_connections.push((now, *connection));
                }
                result
            }
            AlarmInput::Ack { .. } => {
                // 持っている入力を先に当てる（失敗しても ACK は試す。結果は ACK のもの）。
                // ACK の失敗は呼んだ人に返し、condition は未確認のまま見えるので、捨てた
                // 入力に数えない。ただし通信の状態の境目が残っている間は当てない（切断の前に
                // 後の時刻で待ちを確定させないため。モジュール doc「保存に失敗した入力」）。
                if let Err(err) = self.retry_pending(now).await {
                    if !self.pending_connections.is_empty() {
                        return Err(err);
                    }
                }
                // 境目が残っていないので Engine の状態は届いた通信の状態のとおり。別の Hub を
                // 検出している間は、画面と現場の対応が保証できないので断る（同じ Hub の
                // 切断・受信の途絶の間は受ける。既に発報した同じ回の確認のため）。
                if self.engine.unavailable() == Some(EngineUnavailable::HubMismatch) {
                    return Err(ProcessError::HubMismatch);
                }
                self.process_with(now, &input.to_engine_input(), Disposition::Keep)
                    .await
            }
        }
    }

    /// 保存に失敗して持っている入力があるか。
    pub fn has_pending(&self) -> bool {
        !self.pending_connections.is_empty() || !self.pending_values.is_empty()
    }

    /// まだ当たっていない通信の状態の後ろに、新しい通信の状態を並べる。並びは
    /// `[評価不能]`・`[評価不能, Live]`・`[Live]` のどれかにまとめる（モジュール doc
    /// 「保存に失敗した入力」）。
    fn hold_connection(&mut self, now: Now, connection: HubConnection) {
        let pending = &mut self.pending_connections;
        if connection == HubConnection::Live {
            if pending.last().map(|(_, last)| *last) != Some(HubConnection::Live) {
                pending.push((now, connection));
            }
            return;
        }
        // 評価不能が続いたら 1 つにする。時刻は当たっていない最初の評価不能のもの（その後に
        // 満了する待ちを確定しない）、種類は最後のもの。先頭が Live だけなら Engine は既に
        // 評価不能で待ちを持たないので、今の時刻でよい。
        let at = match pending.first() {
            Some((at, first)) if *first != HubConnection::Live => *at,
            _ => now,
        };
        pending.clear();
        pending.push((at, connection));
    }

    /// 持っている入力を、通信の状態（届いた順・届いた時刻で）→ 値の順に入れ直す。保存に
    /// 失敗したらそこで止め、残りは持ったまま。
    pub async fn retry_pending(&mut self, now: Now) -> Result<(), ProcessError> {
        while !self.pending_connections.is_empty() {
            let (at, connection) = self.pending_connections.remove(0);
            let input = AlarmInput::Connection(connection).to_engine_input();
            match self.process_with(at, &input, Disposition::Reconciles).await {
                Ok(_) | Err(ProcessError::Step(_)) => {}
                Err(err) => {
                    self.pending_connections.insert(0, (at, connection));
                    return Err(err);
                }
            }
        }
        while let Some((tag, value)) = self.pending_values.pop_first() {
            let input = AlarmInput::Value(value.clone()).to_engine_input();
            match self
                .process_with(now, &input, Disposition::Reconciles)
                .await
            {
                Ok(_) | Err(ProcessError::Step(_)) => {}
                Err(err) => {
                    self.pending_values.insert(tag, value);
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    /// 1 つの入力を当てる。保存できたときだけ確定する（モジュール doc「流れ」）。
    /// ACK の入力なら結果を返す。失敗した入力は持たない（持つのは [`AlarmRuntime::apply`]）。
    pub async fn process(
        &mut self,
        now: Now,
        input: &Input,
    ) -> Result<Option<AckOutcome>, ProcessError> {
        self.process_with(now, input, Disposition::Drop).await
    }

    async fn process_with(
        &mut self,
        now: Now,
        input: &Input,
        disposition: Disposition,
    ) -> Result<Option<AckOutcome>, ProcessError> {
        let was_unavailable = self.engine.unavailable().is_some();
        let status_before = self.status.borrow().clone();
        let result = self.try_process(now, input).await;
        let mut committed_change = None;
        let result = match result {
            Ok(Committed {
                ack,
                wrote,
                changed,
                conditions,
                events,
            }) => {
                if changed {
                    committed_change = Some((conditions, events));
                }
                // 消すのは、捨てた入力が無く、持っている入力も残っておらず、実際に書けたか
                // 持っていた入力を照合し直し終えたときだけ（モジュール doc「保存の異常を
                // 消す条件」）。
                if !self.dropped_since_failure
                    && !self.has_pending()
                    && (wrote || disposition == Disposition::Reconciles)
                {
                    self.store_error = None;
                }
                if was_unavailable && self.engine.unavailable().is_none() {
                    self.while_unavailable = self.engine.conditions().keys().cloned().collect();
                    self.reconcile = self.referenced_tags();
                }
                // その値を判定して保存し終えたタグは照合し終えた（モジュール doc「照合し直し」）。
                if let Input::Value { tag, .. } = input {
                    self.reconcile.remove(tag);
                }
                // 印は、condition が評価不能（初期値待ちに限らず Bad・stale・欠け・未解決も）
                // の間と、最初に判定できた値で始まった待ちが成立するか取り消されるまで保つ
                // （モジュール doc「印」）。評価不能になると待ちは消え、評価不能が解けた値で
                // 待ちを数え直すので、`timer` があるのはその値から続く待ちだけ。
                let engine = &self.engine;
                self.while_unavailable.retain(|id| {
                    engine
                        .condition(id)
                        .is_some_and(|c| c.state.unavailable.is_some() || c.state.timer.is_some())
                });
                Ok(ack)
            }
            Err(ProcessError::Store(err)) => {
                self.store_error = Some(err.to_string());
                // 待ちの満了は task が試し直し、apply の入力は持つか呼んだ人に返すので、
                // 捨てた入力に数えない。
                if disposition == Disposition::Drop && !matches!(input, Input::TimerExpired) {
                    self.dropped_since_failure = true;
                }
                Err(ProcessError::Store(err))
            }
            Err(err @ (ProcessError::Step(_) | ProcessError::HubMismatch)) => Err(err),
        };
        self.publish_status();
        match committed_change {
            Some((conditions, events)) => self.publish_change(conditions, events),
            None if *self.status.borrow() != status_before => self.publish_status_update(),
            None => {}
        }
        result
    }

    async fn try_process(&mut self, now: Now, input: &Input) -> Result<Committed, ProcessError> {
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
        let stored = store::write_transition(
            &self.pool,
            &self.hub_id,
            &states,
            &transition.events,
            &self.while_unavailable,
            now.wall_ms,
        )
        .await?;

        let ack = transition.ack;
        let changed = transition.changed;
        let conditions = transition.conditions.keys().cloned().collect();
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
        let wrote = stored.is_some();
        Ok(Committed {
            ack,
            wrote,
            changed,
            conditions,
            events: stored.unwrap_or_default(),
        })
    }

    /// 定義が参照するタグ。
    fn referenced_tags(&self) -> BTreeSet<String> {
        self.engine
            .conditions()
            .values()
            .map(|condition| condition.spec.source.tag().to_owned())
            .collect()
    }

    /// 確定した今の状態から snapshot を作り直す。
    /// 送信順の版を 1 進めた値を返す（snapshot・change・status で共通。モジュール doc の
    /// `version`）。
    fn publish_view(&self) -> u64 {
        let version = self.view.borrow().version + 1;
        let snapshot = Snapshot::build(
            &self.engine,
            version,
            &self.hub_id,
            self.status.borrow().clone(),
            self.applied.clone(),
            &self.display,
        );
        self.view.send_replace(Arc::new(snapshot));
        version
    }

    /// 確定した変化: snapshot を作り直してから配信する（モジュール doc「snapshot と変化の
    /// 配信」）。受け手がいなくても、遅れていても待たない。
    fn publish_change(&self, conditions: Vec<String>, events: Vec<StoredEvent>) {
        let version = self.publish_view();
        let change = Change::build(
            &self.engine,
            version,
            self.status.borrow().clone(),
            &self.display,
            conditions,
            events,
        );
        let _ = self.updates.send(Update::Change(Arc::new(change)));
    }

    /// 連番の進まない status の変化（保存の失敗・照合し直しの進み）。
    fn publish_status_update(&self) {
        let version = self.publish_view();
        let session = self.engine.session();
        let _ = self.updates.send(Update::Status(Arc::new(StatusUpdate {
            generation: session.generation,
            session_id: session.id.clone(),
            seq: self.engine.seq(),
            version,
            engine: self.status.borrow().clone(),
        })));
    }

    fn publish_status(&self) {
        let status = if self.engine.conditions().is_empty() {
            EngineStatus::not_applied()
        } else {
            let mut unavailable = UnavailableConditions::default();
            for condition in self.engine.conditions().values() {
                if let Some(reason) = condition.state.unavailable {
                    unavailable.count(reason);
                }
            }
            let available = self.engine.unavailable().is_none();
            EngineStatus {
                state: match self.engine.unavailable() {
                    None if self.reconcile.is_empty() => EngineState::Running,
                    None => EngineState::Reconciling,
                    Some(_) => EngineState::Unavailable,
                },
                reason: self.engine.unavailable().map(Into::into),
                pending_reconcile: available.then_some(self.reconcile.len()),
                unavailable_conditions: Some(unavailable),
                store_error: self.store_error.clone(),
            }
        };
        self.status.send_replace(status);
    }
}

/// 失敗した入力の扱い（モジュール doc「保存の異常を消す条件」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Disposition {
    /// 失敗したら捨てる（`dropped_since_failure` を立てる）。[`AlarmRuntime::process`]。
    Drop,
    /// 失敗したら持つか呼んだ人に返す（印を立てない）。
    Keep,
    /// 持っていた入力の入れ直し（またはそれを置き換える新しい入力）。成功したら、書く
    /// ものが無くても照合し直し終えたとみなす。
    Reconciles,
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
/// 保存できなかった入力・待ちの満了を、次に試すまでの間。
pub const RETRY_AFTER: Duration = Duration::from_secs(1);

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
            let engine_due = runtime
                .engine
                .next_due_ms()
                .map(|due| clock.instant_of(due));
            let pending_due = runtime
                .has_pending()
                .then(|| retry_at.unwrap_or_else(Instant::now));
            let due = match (engine_due, pending_due) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
            .map(|at| retry_at.map_or(at, |retry| at.max(retry)));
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
                    let result = runtime.apply(clock.now(), &envelope.input).await;
                    match &result {
                        Ok(_) => retry_at = None,
                        // 断った ACK（呼んだ人に結果で返す。判定の失敗ではない）。
                        Err(ProcessError::HubMismatch) => {}
                        Err(err) => {
                            eprintln!("banto-alarm-server: 入力を判定できません: {err}");
                            if matches!(err, ProcessError::Store(_)) {
                                retry_at = Some(Instant::now() + RETRY_AFTER);
                            }
                        }
                    }
                    if let Some(reply) = envelope.reply {
                        let _ = reply.send(result);
                    }
                }
                () = timer => {
                    let mut failed = false;
                    if runtime.has_pending() {
                        if let Err(err) = runtime.retry_pending(clock.now()).await {
                            eprintln!("banto-alarm-server: 保存できなかった入力をまだ判定できません: {err}");
                            failed = true;
                        }
                    }
                    if !failed && engine_due.is_some() {
                        if let Err(err) = runtime.process(clock.now(), &Input::TimerExpired).await {
                            eprintln!("banto-alarm-server: 待ちの満了を判定できません: {err}");
                            failed = true;
                        }
                    }
                    retry_at = failed.then(|| Instant::now() + RETRY_AFTER);
                }
            }
        }
        runtime
    });
    (InputSender { tx }, task)
}
