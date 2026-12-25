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
//! condition 単位の評価不能（PLC の通信断で Hub が Stale・Bad を知らせるなど）でも同じ印を
//! 付ける（2026-12-09 オーナー決定、P6a）。判定できていた condition が初期値待ち以外の
//! 理由で評価不能になった確定のときに付け（[`entered_unavailable`]）、外すのは Engine 単位と
//! 同じ `retain_marks`。起動・定義の変更の後に一度も判定できていない condition は初期値待ちと
//! 同じ扱いで付けない。印は保存しない（Engine 単位と同じ）。再起動の後は、起動の直後の
//! 未接続（Engine 単位）が明けたときに全 condition に付く（設計 §7.1「P3b で決めたこと」）。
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
//! snapshot の `conditions` は、前の snapshot の列を写して、前の snapshot の後に確定した
//! 遷移が触れた condition（[`banto_alarm::Transition::conditions`]。`Engine::commit` が状態を
//! 変えるのはこの中だけ）だけを差し替える（表示は前の snapshot と共有する。#1620 の 4。
//! 全件を作り直すと、確定 1 回の時間の大半を占めるため）。定義の適用（表示の情報も変わる）と
//! 起動は全件を作り直す。debug ビルドでは、差分で作った列が全件の作り直しと一致することを
//! 毎回確かめる。
//!
//! snapshot の `history_id`・`history_seq`（[`crate::alarms`] の「履歴との突き合わせ」）は、
//! 起動のときに DB から読み、保存できた遷移・適用のイベントの通番で進める（確定のたびに DB を
//! 読み直さない。保存に失敗した入力では進まない）。起動の復元で書いたイベントも含む。
//!
//! ## 復元
//!
//! [`AlarmRuntime::start_applied`] が適用済みの写し（`applied_definitions`）の定義を Engine に
//! 与え、`condition_states` の行のうち定義にある警報の id を `Input::Restore` で戻す。定義に
//! 無い行は起動では触らない（次の適用で消す）。1 件ずつの保存・確定・後始末はふつうの入力と
//! 同じで、status と snapshot は全部戻してから 1 回だけ出す（1 件ごとに全件を作り直さない。
//! 受け手はまだいない）。起動の直後の snapshot の `version` は 1。
//!
//! ## 定義の適用（P5a、設計 §6「P5a で決めたこと」）
//!
//! [`AlarmRuntime::apply_definitions`]（入力の口の [`InputSender::apply_definitions`]）が
//! 判定の task の中で、ほかの入力と同じ順に当てる。
//!
//! 1. 版の確かめ: 別の Project が適用済みなら断る（`other_project`）。版の前提
//!    （[`Precondition`]）が今の版と合わなければ断る（`precondition_failed`）。同じ
//!    revision・同じ hash なら何もしない（`unchanged`）。同じ revision で hash が違えば断る。
//! 2. 保存に失敗して持っている通信の状態の境目があれば先に当てる（当てられなければ断る）。
//! 3. Engine の写しの上で、評価に関わる内容（`ConditionSpec::evaluation_key`: タグ・発報極性・
//!    遅延・ACK の種類）が変わった・無効にした（`enabled: false`）condition を
//!    `EndReason::DefinitionChanged`、定義の列から消えた condition を
//!    `EndReason::DefinitionDeleted` で終え（`Input::EndCondition`）、続けて
//!    `Engine::replace_definitions` で新しい定義に置き換える。終える condition に回
//!    （occurrence。発報中か未確認）があれば `ended` のイベントを書き、回の無い（正常の）
//!    condition の `ended` は書かない。文言・名前・優先度だけの変更は回を終えない（U9=a。
//!    表示だけ変わる）。1 つの適用は Engine の変更の連番をちょうど 1 進める（配信の `change`
//!    1 つ）。
//! 4. 適用済みの写し・最後の状態（終えた condition は消し、足した・始め直した condition は
//!    初期の状態）・`ended` のイベント・適用のイベント（`definitionsApplied`）を 1 つの
//!    トランザクションで書く（[`store::write_apply`]）。**書けたときだけ** Engine を写しに
//!    差し替え、表示の情報・適用中の版・判定する定義の watch（[`SpecsWatch`]）を変える。
//!    書けなければ何も変えない（P3a の規則と同じ）。
//! 5. 足した・始め直した condition のタグは照合し直しの対象に入れる（Engine 単位の評価不能
//!    でなければ）。Hub の購読は watch を見て、購読の世代が変われば作り直し、同じなら今の
//!    値を全部入れ直す（[`crate::hub`] のモジュール doc「定義の適用」）。
//! 6. 適用ごとに適用の世代（[`AppliedVersion::generation`]）を 1 進める（`unchanged` では
//!    進めない）。`ETag` はこの世代から作る（[`crate::apply`] の「版の前提」）。
//!
//! ## 別の Project への引き継ぎ（P5b、設計 §6「P5b で決めたこと」）
//!
//! 同じ [`AlarmRuntime::apply_definitions`] を [`ApplyMode::Takeover`] で通す。違うのは次だけ:
//!
//! - 版の確かめ: 未適用なら断る（`not_applied`）、引き継ぐ元が今の Project でなければ断る
//!   （`from_project_mismatch`）、新しい Project が今と同じなら断る（`same_project`）。その後に
//!   版の前提。`unchanged`・`revision_reused` は無い（Project が変わるので revision は比べない）。
//! - 別の Project の警報は同じ id でも別物とみなし、今の condition を全部
//!   `EndReason::ProjectReplaced` で終える（`ended` は上と同じ `judge_ended` の規則）。終えた
//!   condition は写しから外れるので、新しい定義の condition は同じ id でも全部初期値待ちから。
//! - 参照するタグの集まりが同じでも購読の世代を進める（未接続を当て、前の世代の値・持っていた
//!   入力を捨てる）。前の現場の値を新しい定義に渡さないため。
//! - 写し・最後の状態・`ended`・引き継ぎのイベント（`projectTakenOver`）を 1 つのトランザクション
//!   で書く。履歴の id は変えない（同じ警報サーバーの履歴の続き）。確定の後の後始末は上の 4〜6 と
//!   下の共通の関数をそのまま通す。
//! - イベントの所属（`events.project_id`・`project_revision`、[`store::EventProject`]）: 回を
//!   終える `step` のイベント（`ended` と同時に確定した他の condition のイベント）は前の版
//!   （旧い Project）、購読を切り替える未接続と引き継ぎのイベントは新しい版。ふつうの入力・ACK・
//!   Hub の接続のイベントは書く時点の適用中の版（未適用なら所属なし）。ふつうの適用も同じ規則
//!   （`ended` は前の revision）。
//!
//! ## 確定の後の後始末（P5a、PR #1490 のレビュー）
//!
//! `Engine::step` はどの入力でも、先に Engine 全体の満了した待ちを確定する。適用の
//! `EndCondition`・未接続の `step` も、終える condition に限らず他の condition の待ちを
//! 確定する（発生・復帰・自動の ACK）。そのイベントは適用と同じトランザクションで保存し、
//! 変わった condition は配信の `conditions` に入る（適用は前後の全 condition を入れる）。
//! 確定の後の後始末（書けた最後の状態を覚える・保存の異常を消す・評価不能が明けたら印と
//! 照合し直しの対象を作り直す・印を絞る）は、ふつうの入力と適用で同じ関数
//! （`record_rows`・`clear_store_error_after_commit`・`after_commit`）を通す。適用に固有なのは、
//! 定義の差し替え・終えた condition の印を外す・購読の世代・`ended` の判定だけ。適用の中の
//! 各 condition の待ちは最初の `step` で確定し、後の `step` では値が入らないので新しい待ちは
//! 始まらない。そのため、適用の前の印で全部のイベントの印を決めてよい。
//!
//! ## 購読の世代（P5a、2026-12-09 オーナーのレビュー）
//!
//! 判定の task は購読の世代（単調な数、起動のときは 0）を持ち、Hub の購読から来る値・通信の
//! 状態（[`AlarmInput::Value`]・[`AlarmInput::Connection`]）は送った購読の世代を付ける。
//!
//! - **参照するタグの集まりを変える適用を確定するときに、同じ step で切り替える**: 適用の
//!   Engine の写しの上で未接続（[`HubConnection::Disconnected`]）を当て（前の購読の値で
//!   始まった待ちは消える。境目のイベントは適用と同じトランザクションで書く）、書けたら
//!   世代を 1 進め、保存できずに持っていた値・通信の状態の境目を捨てる。watch には
//!   （世代, 定義）を出す（[`WatchedSpecs`]）。
//! - **今の世代と違う入力は捨てる**（[`AlarmRuntime::is_stale`]。ログは書かない）。前の
//!   購読の橋は別の task なので、閉じ終えるまでに `Live` や値を送りうるが、新しい定義には
//!   届かない。判定は新しい購読の照合済みの初期値（新しい世代の `Live` と今の値）から
//!   始まる。
//! - **タグの集まりが同じ適用では世代を変えない**。今の橋が今の値を同じ世代で入れ直す
//!   （定義の変更で初期値待ちから始め直した condition の判定を始めるため）。保存できずに
//!   持っている値もそのまま入れ直す。

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use banto_alarm::{
    AckOutcome, ConditionSpec, ConditionState, DefineError, EndReason, Engine, EngineUnavailable,
    Event, EventKind, Input, LastState, Now, Quality, Sample, Session, StepError, TagValue,
    Unavailable,
};
use sqlx::SqlitePool;
use std::sync::Arc;

use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::alarms::{self, AppliedDefinitions, Change, Snapshot, StatusUpdate, Update};
use crate::api::{EngineState, EngineStatus, UnavailableConditions};
use crate::definitions::{self, AppliedRecord, AppliedVersion, Definition, DisplayInfo};
use crate::store::{self, AppliedWrite, SessionInfo, StoreError, StoredEvent};

/// 判定している定義と購読の世代（モジュール doc「購読の世代」）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WatchedSpecs {
    /// 購読の世代。参照するタグの集まりを変える適用を確定するたびに 1 増える。
    pub subscription: u64,
    pub specs: BTreeMap<String, ConditionSpec>,
}

/// 判定している定義の watch（定義の適用を確定するたびに変わる。Hub の購読が見る）。
pub type SpecsWatch = watch::Receiver<Arc<WatchedSpecs>>;

/// Hub から届いた 1 つのタグの値（§3.2 の `v`・`q`・`t` と catalog の解決）。
#[derive(Debug, Clone, PartialEq)]
pub struct HubValue {
    /// タグの `external_name`。
    pub tag: String,
    /// 値（`None` は値なし）。bool・数値以外は `TagValue::Text`。
    pub value: Option<TagValue>,
    pub quality: Quality,
    /// 整数の型のタグの幅（`banto_alarm::Sample::int_bits`）。
    pub int_bits: Option<u8>,
    /// Hub の値の時刻（観測の時刻。参考の列）。
    pub source_timestamp_ms: Option<i64>,
    /// catalog で外部名を解決できたか。
    pub resolved: bool,
}

impl HubValue {
    /// Engine の入力に変える。
    pub fn to_engine_input(&self) -> Input {
        Input::Value {
            tag: self.tag.clone(),
            sample: Sample {
                resolved: self.resolved,
                quality: self.quality,
                value: self.value.clone(),
                int_bits: self.int_bits,
                source_timestamp_ms: self.source_timestamp_ms,
            },
        }
    }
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

impl HubConnection {
    /// Engine の入力に変える。
    pub fn to_engine_input(self) -> Input {
        Input::EngineAvailability {
            unavailable: match self {
                HubConnection::Live => None,
                HubConnection::Disconnected => Some(EngineUnavailable::Disconnected),
                HubConnection::ReceiveLost => Some(EngineUnavailable::ReceiveLost),
                HubConnection::HubMismatch => Some(EngineUnavailable::HubMismatch),
            },
        }
    }
}

/// ACK の確かめた主体と申告。キーの申告にはセッションの識別子を持たせない。
#[derive(Debug, Clone, PartialEq)]
pub enum AckActor {
    Session {
        user: String,
        account_id: Option<i64>,
        account_uid: String,
        terminal: Option<String>,
    },
    Scada {
        user: String,
        scada_id: Option<String>,
        terminal: String,
        key_id: i64,
        key_label: String,
    },
}

/// 入力の口が受けるもの。
///
/// 値と通信の状態には、送った購読の世代（`subscription`、[`WatchedSpecs::subscription`]）を
/// 付ける。判定の task は今の世代と違うものを捨てる（モジュール doc「購読の世代」）。
#[derive(Debug, Clone, PartialEq)]
pub enum AlarmInput {
    Value {
        subscription: u64,
        value: HubValue,
    },
    Connection {
        subscription: u64,
        connection: HubConnection,
    },
    /// 一括 ACK の主体を共有し、通常の購読入力では割り当てを増やさない。
    Ack {
        condition: String,
        occurrence: String,
        recurrence: u32,
        actor: Arc<AckActor>,
        /// 要求に付いた ID（記録するだけで、判定には使わない。#1620）。
        request_id: Option<Arc<str>>,
    },
}

impl AlarmInput {
    /// 購読の世代 `subscription` の値。
    pub fn value(subscription: u64, value: HubValue) -> Self {
        AlarmInput::Value {
            subscription,
            value,
        }
    }

    /// 購読の世代 `subscription` の通信の状態。
    pub fn connection(subscription: u64, connection: HubConnection) -> Self {
        AlarmInput::Connection {
            subscription,
            connection,
        }
    }

    /// 値・通信の状態なら送った購読の世代（ACK は `None`）。
    pub fn subscription(&self) -> Option<u64> {
        match self {
            AlarmInput::Value { subscription, .. }
            | AlarmInput::Connection { subscription, .. } => Some(*subscription),
            AlarmInput::Ack { .. } => None,
        }
    }

    /// Engine の入力に変える。
    pub fn to_engine_input(&self) -> Input {
        match self {
            AlarmInput::Value { value, .. } => value.to_engine_input(),
            AlarmInput::Connection { connection, .. } => connection.to_engine_input(),
            AlarmInput::Ack {
                condition,
                occurrence,
                recurrence,
                actor,
                request_id,
            } => match actor.as_ref() {
                AckActor::Session {
                    user,
                    account_id,
                    account_uid,
                    terminal,
                } => Input::Ack {
                    condition: condition.clone(),
                    occurrence: occurrence.clone(),
                    recurrence: *recurrence,
                    user: user.clone(),
                    account_id: *account_id,
                    account_uid: Some(account_uid.clone()),
                    actor_source: Some("session".into()),
                    actor_scada_id: None,
                    actor_terminal: terminal.clone(),
                    actor_api_key_id: None,
                    actor_api_key_label: None,
                    request_id: request_id.as_deref().map(str::to_owned),
                },
                AckActor::Scada {
                    user,
                    scada_id,
                    terminal,
                    key_id,
                    key_label,
                } => Input::Ack {
                    condition: condition.clone(),
                    occurrence: occurrence.clone(),
                    recurrence: *recurrence,
                    user: user.clone(),
                    account_id: None,
                    account_uid: None,
                    actor_source: Some("scada".into()),
                    actor_scada_id: scada_id.clone(),
                    actor_terminal: Some(terminal.clone()),
                    actor_api_key_id: Some(*key_id),
                    actor_api_key_label: Some(key_label.clone()),
                    request_id: request_id.as_deref().map(str::to_owned),
                },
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
    /// 定義が未適用（判定している condition が無い）の間の ACK。何も当てない。
    #[error("定義が未適用です")]
    NotApplied,
}

/// 版の前提（`PUT /api/v1/definitions/{hubId}` の `If-Match`・`If-None-Match: *`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Precondition {
    /// `If-None-Match: *`: まだ何も適用していないときだけ。
    NoneApplied,
    /// `If-Match: <ETag>`: 今の版の `ETag` がこれのときだけ。
    Matches(String),
}

/// 適用した人（ログインのセッションのアカウント。[`crate::auth::DefineOperator`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applier {
    pub username: String,
    pub account_id: Option<i64>,
    pub account_uid: String,
}

/// 適用の種類（P5a のふつうの適用か、P5b の別の Project への引き継ぎか）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyMode {
    /// `PUT /api/v1/definitions/{hubId}`: 同じ Project の版を進める（最初の適用も）。
    Apply,
    /// `POST /api/v1/definitions/{hubId}/takeover`: 今の適用の Project（`from_project_id`）から
    /// 別の Project へ引き継ぐ（モジュール doc「別の Project への引き継ぎ」）。
    Takeover { from_project_id: String },
}

/// 定義の適用の 1 回（検査と hash の照合は済んだもの）。
#[derive(Debug, Clone)]
pub struct ApplyCommand {
    pub project_id: String,
    pub revision: u64,
    pub hash: String,
    /// 正規化した定義の列（適用済みの写しに書く）。
    pub body: String,
    pub definitions: Vec<Definition>,
    pub precondition: Precondition,
    pub applier: Applier,
    pub mode: ApplyMode,
}

/// 適用の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    /// 適用後の版（`unchanged` なら今の版）。
    pub version: AppliedVersion,
    /// 同じ版で何もしなかった。
    pub unchanged: bool,
    /// 足した警報（判定を始めた）。
    pub added: Vec<String>,
    /// 評価に関わる内容が変わった警報（前の回を終えて始め直した）。
    pub changed: Vec<String>,
    /// 判定をやめた警報（定義の列から消えた・`enabled: false` にした）。
    pub removed: Vec<String>,
    /// 表示の情報（名前・文言・優先度）だけが変わった警報（回は続く）。
    pub display_changed: Vec<String>,
    /// 定義の変更・削除で回（発報中か未確認）を終えた警報（`ended` のイベントを書いた）。
    pub ended: Vec<String>,
}

impl ApplyOutcome {
    fn unchanged(version: AppliedVersion) -> Self {
        Self {
            version,
            unchanged: true,
            added: Vec::new(),
            changed: Vec::new(),
            removed: Vec::new(),
            display_changed: Vec::new(),
            ended: Vec::new(),
        }
    }
}

/// 適用の失敗。どれでも Engine・適用中の版は前のまま。
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("別の Project（{current_project_id}）が適用されています")]
    OtherProject { current_project_id: String },
    #[error("版の前提が今の版と合いません")]
    PreconditionFailed { current_etag: Option<String> },
    #[error("同じ revision で別の定義が適用されています")]
    RevisionReused,
    /// 引き継ぎ: まだ何も適用していない（最初は `PUT`）。
    #[error("定義はまだ適用されていません")]
    NotApplied,
    /// 引き継ぎ: `from_project_id` が今の適用の Project と違う。
    #[error("引き継ぐ元の Project が今の適用（{current_project_id}）と違います")]
    FromProjectMismatch { current_project_id: String },
    /// 引き継ぎ: 新しい Project が今と同じ（引き継ぎではない。`PUT` を使う）。
    #[error("引き継ぐ先の Project が今と同じです")]
    SameProject,
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("定義を Engine に与えられません: {0}")]
    Define(#[from] DefineError),
    #[error("判定の task が止まっています")]
    Closed,
}

/// 定義の適用で condition `id` を終える `step` が積んだイベントから、保存する列と、`id` の
/// `ended` を書いたかを返す。`step` は他の condition の満了した待ちも確定するので、発報中を
/// 追うのも `ended` を決めるのも `id` 自身のイベントだけ（他は保存するだけ）。回は終える時点で
/// 発報中か未確認のときだけ書く（復帰して確認も済んだ警報は最後の回の識別子が残っていても
/// 終わった回なので書かない）。`active` は終える時点（満了の確定の後）の発報中。
fn judge_ended(id: &str, mut active: bool, events: Vec<Event>) -> (Vec<Event>, bool) {
    let mut kept = Vec::with_capacity(events.len());
    let mut wrote = false;
    for event in events {
        let own = event.condition.as_deref() == Some(id);
        match &event.kind {
            EventKind::Occurred { .. } | EventKind::Reoccurred { .. } if own => active = true,
            EventKind::Returned { .. } if own => active = false,
            EventKind::Ended { unacked, .. } if own => {
                if !(active || *unacked) {
                    continue;
                }
                wrote = true;
            }
            _ => {}
        }
        kept.push(event);
    }
    (kept, wrote)
}

/// 確定した Engine で「評価不能の間に変わった」の印を絞る（モジュール doc「印」）。印は、
/// condition が評価不能（初期値待ちに限らず Bad・stale・欠け・未解決も）の間と、最初に
/// 判定できた値で始まった待ちが成立するか取り消されるまで保つ。評価不能になると待ちは
/// 消え、評価不能が解けた値で待ちを数え直すので、`timer` があるのはその値から続く待ちだけ。
/// 無くなった condition の印も外す。
fn retain_marks(marks: &mut BTreeSet<String>, engine: &Engine) {
    marks.retain(|id| {
        engine
            .condition(id)
            .is_some_and(|c| c.state.unavailable.is_some() || c.state.timer.is_some())
    });
}

/// この遷移で condition 単位の評価不能に入った condition（モジュール doc「印」）。確定の前に
/// 判定できていた（`unavailable` が無かった）condition が、初期値待ち以外の理由（品質の不良・
/// stale・欠け・未解決・型の不一致・非有限）で評価不能になったものだけ。初期値待ちから
/// そのまま別の理由へ移った condition（起動・定義の変更の後に一度も判定できていない）は
/// 初期値待ちと同じ扱いで付けない。Engine 単位の評価不能が明けた後は全部に付け直すので
/// （[`AlarmRuntime::after_commit`]）、その間の物はそちらで付いている。
fn entered_unavailable(
    engine: &Engine,
    next: &BTreeMap<String, Option<ConditionState>>,
) -> Vec<String> {
    next.iter()
        .filter(|(id, state)| {
            let entered = state.as_ref().is_some_and(|state| {
                state
                    .unavailable
                    .is_some_and(|reason| reason != Unavailable::InitialValue)
            });
            entered
                && engine
                    .condition(id)
                    .is_some_and(|current| current.state.unavailable.is_none())
        })
        .map(|(id, _)| id.clone())
        .collect()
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
    /// 履歴の id（起動のときに読む。復元はサーバーを止めて行うので、動いている間は同じ）。
    history_id: String,
    /// 振った最後の履歴の通番（snapshot の `history_seq`）。
    history_seq: i64,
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
    /// 表示の情報（名前・文言・優先度）。判定には使わない。
    display: BTreeMap<String, DisplayInfo>,
    /// 適用中の版（未適用・試験の [`AlarmRuntime::start`] なら `None`）。
    applied: Option<AppliedVersion>,
    /// 購読の世代（モジュール doc「購読の世代」）。
    subscription: u64,
    /// 判定している定義と購読の世代（Hub の購読が見る。モジュール doc「定義の適用」）。
    specs: watch::Sender<Arc<WatchedSpecs>>,
    /// 確定した状態だけから作った snapshot（モジュール doc「snapshot と変化の配信」）。
    view: watch::Sender<Arc<Snapshot>>,
    /// 今の snapshot の後に確定した遷移が触れた condition（次の snapshot で差し替える）。
    view_dirty: BTreeSet<String>,
    /// 次の snapshot は全件を作り直す（起動・定義の適用）。
    view_rebuild: bool,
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
    /// 定義を Engine に与え、`condition_states` から最後の状態を戻す（試験と、版の無い定義。
    /// 表示の情報と適用中の版は無い）。
    pub async fn start(
        pool: SqlitePool,
        hub_id: impl Into<String>,
        session: &SessionInfo,
        specs: &BTreeMap<String, ConditionSpec>,
        now: Now,
    ) -> Result<Self, RuntimeError> {
        Self::start_inner(
            pool,
            hub_id.into(),
            session,
            specs,
            BTreeMap::new(),
            None,
            now,
        )
        .await
    }

    /// 適用済みの写し（無ければ未適用）から始める（モジュール doc「復元」）。
    pub async fn start_applied(
        pool: SqlitePool,
        hub_id: impl Into<String>,
        session: &SessionInfo,
        applied: Option<&AppliedRecord>,
        now: Now,
    ) -> Result<Self, RuntimeError> {
        let (specs, display) = applied.map(AppliedRecord::evaluated).unwrap_or_default();
        Self::start_inner(
            pool,
            hub_id.into(),
            session,
            &specs,
            display,
            applied.map(|record| record.version.clone()),
            now,
        )
        .await
    }

    async fn start_inner(
        pool: SqlitePool,
        hub_id: String,
        session: &SessionInfo,
        specs: &BTreeMap<String, ConditionSpec>,
        display: BTreeMap<String, DisplayInfo>,
        applied: Option<AppliedVersion>,
        now: Now,
    ) -> Result<Self, RuntimeError> {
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
        let history_id = store::history_id(&pool).await?;
        let history_seq = store::last_event_seq(&pool).await?;
        let (view, _) = watch::channel(Arc::new(Snapshot::not_applied(
            session,
            Some(hub_id.clone()),
            (history_id.clone(), history_seq),
        )));
        let (updates, _) = broadcast::channel(UPDATES_CAPACITY);
        let mut runtime = Self {
            engine,
            pool,
            hub_id,
            history_id,
            history_seq,
            rows: stored.clone(),
            status,
            store_error: None,
            pending_connections: Vec::new(),
            pending_values: BTreeMap::new(),
            while_unavailable: BTreeSet::new(),
            dropped_since_failure: false,
            reconcile: BTreeSet::new(),
            display,
            applied,
            subscription: 0,
            specs: watch::channel(Arc::new(WatchedSpecs {
                subscription: 0,
                specs: specs.clone(),
            }))
            .0,
            view,
            view_dirty: BTreeSet::new(),
            view_rebuild: true,
            updates,
        };
        // 受け手を作る口（`subscribe_*`・`updates`）は、この関数が返した後にしか呼べない。
        // そのため、復元の間は配信を出さなくてよい。
        debug_assert_eq!(runtime.status.receiver_count(), 0);
        debug_assert_eq!(runtime.view.receiver_count(), 0);
        debug_assert_eq!(runtime.updates.receiver_count(), 0);
        runtime.reconcile = runtime.referenced_tags();
        for (id, row) in stored {
            if specs.contains_key(&id) {
                let input = Input::Restore { condition: id, row };
                runtime
                    .settle_input(now, &input, Disposition::Drop)
                    .await
                    .0?;
            }
        }
        runtime.publish_status();
        runtime.publish_view();
        Ok(runtime)
    }

    /// 判定している定義の watch（Hub の購読が見る。モジュール doc「定義の適用」）。
    pub fn subscribe_specs(&self) -> SpecsWatch {
        self.specs.subscribe()
    }

    /// 今の購読の世代（モジュール doc「購読の世代」）。
    pub fn subscription(&self) -> u64 {
        self.subscription
    }

    /// 今の購読の世代と違う世代の値・通信の状態か（判定の task は捨てる）。
    pub fn is_stale(&self, input: &AlarmInput) -> bool {
        input
            .subscription()
            .is_some_and(|subscription| subscription != self.subscription)
    }

    /// 適用中の版。
    pub fn applied(&self) -> Option<&AppliedVersion> {
        self.applied.as_ref()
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
        // 前の購読の世代の値・通信の状態は捨てる（モジュール doc「購読の世代」）。
        if self.is_stale(input) {
            return Ok(None);
        }
        match input {
            AlarmInput::Value { value, .. } => {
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
            AlarmInput::Connection { connection, .. } => {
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
                // 定義が未適用なら Engine 停止中として断る（ACK の口の `engine_stopped`）。
                if self.engine.conditions().is_empty() {
                    return Err(ProcessError::NotApplied);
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
            let input = connection.to_engine_input();
            match self.process_with(at, &input, Disposition::Reconciles).await {
                Ok(_) | Err(ProcessError::Step(_)) => {}
                Err(err) => {
                    self.pending_connections.insert(0, (at, connection));
                    return Err(err);
                }
            }
        }
        while let Some((tag, value)) = self.pending_values.pop_first() {
            let input = value.to_engine_input();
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
        let status_before = self.status.borrow().clone();
        let (result, committed_change) = self.settle_input(now, input, disposition).await;
        self.publish_status();
        match committed_change {
            Some((conditions, events)) => self.publish_change(conditions, events),
            None if *self.status.borrow() != status_before => self.publish_status_update(),
            None => {}
        }
        result
    }

    /// 1 つの入力の保存・確定・後始末（status・snapshot・変化は出さない）。結果と、画面へ
    /// 知らせる変更があれば変わった condition とイベントを返す。
    async fn settle_input(
        &mut self,
        now: Now,
        input: &Input,
        disposition: Disposition,
    ) -> (
        Result<Option<AckOutcome>, ProcessError>,
        Option<(Vec<String>, Vec<StoredEvent>)>,
    ) {
        let was_unavailable = self.engine.unavailable().is_some();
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
                self.clear_store_error_after_commit(
                    wrote || disposition == Disposition::Reconciles,
                );
                self.after_commit(was_unavailable);
                // その値を判定して保存し終えたタグは照合し終えた（モジュール doc「照合し直し」）。
                if let Input::Value { tag, .. } = input {
                    self.reconcile.remove(tag);
                }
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
            Err(
                err
                @ (ProcessError::Step(_) | ProcessError::HubMismatch | ProcessError::NotApplied),
            ) => Err(err),
        };
        (result, committed_change)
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
        // ふつうの遷移・ACK・自動の ACK・Hub の接続のイベントは、書く時点で適用されている
        // Project に属する（未適用なら所属なし。設計 §6「P5b で決めたこと」）。
        let stored = store::write_transition(
            &self.pool,
            &self.hub_id,
            &states,
            &transition.events,
            self.event_project(),
            &self.display,
            &self.while_unavailable,
            now.wall_ms,
        )
        .await?;
        self.advance_history(stored.as_deref().unwrap_or_default());

        let ack = transition.ack;
        let changed = transition.changed;
        let conditions: Vec<String> = transition.conditions.keys().cloned().collect();
        let entered = entered_unavailable(&self.engine, &transition.conditions);
        self.engine.commit(transition);
        // 配る変更が無くても覚える（次の snapshot で差し替える）。
        self.view_dirty.extend(conditions.iter().cloned());
        self.record_rows(states);
        // condition 単位で評価不能になった condition に印を付ける（モジュール doc「印」）。
        // 外すのは Engine 単位と同じく `after_commit` の `retain_marks`。
        self.while_unavailable.extend(entered);
        let wrote = stored.is_some();
        Ok(Committed {
            ack,
            wrote,
            changed,
            conditions,
            events: stored.unwrap_or_default(),
        })
    }

    /// 書けたイベントの通番まで `history_seq` を進める（ふつうの入力と定義の適用で共通）。
    fn advance_history(&mut self, stored: &[StoredEvent]) {
        if let Some(last) = stored.last() {
            self.history_seq = last.seq;
        }
    }

    /// 書けた最後の状態を覚える（ふつうの入力と定義の適用で共通）。
    fn record_rows(&mut self, states: Vec<(String, Option<LastState>)>) {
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
    }

    /// 保存の異常を消す。消すのは、捨てた入力が無く、持っている入力も残っておらず、
    /// `settled`（実際に書けたか、持っていた入力を照合し直し終えた）のときだけ（モジュール
    /// doc「保存の異常を消す条件」）。ふつうの入力と定義の適用で共通（適用は必ず書く）。
    fn clear_store_error_after_commit(&mut self, settled: bool) {
        if settled && !self.dropped_since_failure && !self.has_pending() {
            self.store_error = None;
        }
    }

    /// 保存して Engine を確定した後の後始末（モジュール doc「確定の後の後始末」）。ふつうの
    /// 入力と定義の適用で同じ関数を通す（適用の `step` も、終える condition に限らず他の
    /// condition の満了した待ちを確定するため）。`was_unavailable` は確定の前に Engine 単位で
    /// 評価不能だったか。
    fn after_commit(&mut self, was_unavailable: bool) {
        if was_unavailable && self.engine.unavailable().is_none() {
            self.while_unavailable = self.engine.conditions().keys().cloned().collect();
            self.reconcile = self.referenced_tags();
        }
        retain_marks(&mut self.while_unavailable, &self.engine);
    }

    /// 定義が参照するタグ。
    fn referenced_tags(&self) -> BTreeSet<String> {
        self.engine
            .conditions()
            .values()
            .map(|condition| condition.spec.source.tag().to_owned())
            .collect()
    }

    /// 確定した今の状態の snapshot を入れ、送信順の版を 1 進めた値を返す（snapshot・
    /// change・status で共通。モジュール doc の `version`）。`conditions` は、できれば前の
    /// snapshot の列の差し替えで作る（モジュール doc「snapshot と変化の配信」）。
    fn publish_view(&mut self) -> u64 {
        let previous = self.view.borrow().clone();
        let version = previous.version + 1;
        let rebuild = std::mem::take(&mut self.view_rebuild);
        let dirty = std::mem::take(&mut self.view_dirty);
        // 前の列が空（未適用）・件数が合わないときは全件を作り直す。
        let conditions = (!rebuild && !previous.conditions.is_empty())
            .then(|| {
                alarms::patched_views(&previous.conditions, &self.engine, &self.display, &dirty)
            })
            .flatten()
            .unwrap_or_else(|| alarms::all_views(&self.engine, &self.display));
        debug_assert_eq!(conditions, alarms::all_views(&self.engine, &self.display));
        let snapshot = Snapshot::build(
            &self.engine,
            version,
            &self.hub_id,
            (self.history_id.clone(), self.history_seq),
            self.status.borrow().clone(),
            self.applied_view(),
            conditions,
        );
        self.view.send_replace(Arc::new(snapshot));
        version
    }

    /// 確定した変化: snapshot を作り直してから配信する（モジュール doc「snapshot と変化の
    /// 配信」）。受け手がいなくても、遅れていても待たない。
    fn publish_change(&mut self, conditions: Vec<String>, events: Vec<StoredEvent>) {
        self.publish_change_with(conditions, events, None);
    }

    fn publish_change_with(
        &mut self,
        conditions: Vec<String>,
        events: Vec<StoredEvent>,
        applied: Option<AppliedDefinitions>,
    ) {
        let version = self.publish_view();
        let change = Change::build(
            &self.engine,
            version,
            self.status.borrow().clone(),
            &self.display,
            conditions,
            events,
            applied,
        );
        let _ = self.updates.send(Update::Change(Arc::new(change)));
    }

    /// 今書くイベントが属する Project（適用中の版。未適用なら `None`）。
    fn event_project(&self) -> Option<store::EventProject<'_>> {
        self.applied.as_ref().map(|applied| store::EventProject {
            project_id: &applied.project_id,
            revision: applied.revision,
        })
    }

    fn applied_view(&self) -> Option<AppliedDefinitions> {
        self.applied
            .as_ref()
            .map(|version| AppliedDefinitions::of(version, self.engine.conditions().len()))
    }

    /// 定義を適用する（モジュール doc「定義の適用」）。
    pub async fn apply_definitions(
        &mut self,
        now: Now,
        command: ApplyCommand,
    ) -> Result<ApplyOutcome, ApplyError> {
        match (&command.mode, &self.applied) {
            (ApplyMode::Apply, Some(current)) if current.project_id != command.project_id => {
                return Err(ApplyError::OtherProject {
                    current_project_id: current.project_id.clone(),
                });
            }
            (ApplyMode::Apply, _) => {}
            (ApplyMode::Takeover { .. }, None) => return Err(ApplyError::NotApplied),
            (ApplyMode::Takeover { from_project_id }, Some(current)) => {
                if current.project_id != *from_project_id {
                    return Err(ApplyError::FromProjectMismatch {
                        current_project_id: current.project_id.clone(),
                    });
                }
                if current.project_id == command.project_id {
                    return Err(ApplyError::SameProject);
                }
            }
        }
        let history_id = store::history_id(&self.pool)
            .await
            .map_err(ProcessError::from)?;
        let current_etag = self
            .applied
            .as_ref()
            .map(|current| current.etag(&history_id));
        let holds = match &command.precondition {
            Precondition::NoneApplied => current_etag.is_none(),
            Precondition::Matches(tag) => current_etag.as_deref() == Some(tag.as_str()),
        };
        if !holds {
            return Err(ApplyError::PreconditionFailed { current_etag });
        }
        if let (ApplyMode::Apply, Some(current)) = (&command.mode, &self.applied) {
            if current.revision == command.revision {
                if current.hash == command.hash {
                    return Ok(ApplyOutcome::unchanged(current.clone()));
                }
                return Err(ApplyError::RevisionReused);
            }
        }
        // 持っている入力を先に当てる。通信の状態の境目が残る間は適用しない（境目を当てる前に
        // 後の時刻で待ちを確定させないため。ACK と同じ）。
        if self.has_pending() {
            if let Err(err) = self.retry_pending(now).await {
                if !self.pending_connections.is_empty() {
                    return Err(err.into());
                }
            }
        }
        let status_before = self.status.borrow().clone();
        let result = self.try_apply(now, command).await;
        match &result {
            Ok(_) => self.clear_store_error_after_commit(true),
            Err(ApplyError::Process(ProcessError::Store(err))) => {
                self.store_error = Some(err.to_string());
            }
            Err(_) => {}
        }
        self.publish_status();
        match result {
            Ok((outcome, conditions, events)) => {
                let applied = self.applied_view();
                self.publish_change_with(conditions, events, applied);
                Ok(outcome)
            }
            Err(err) => {
                if *self.status.borrow() != status_before {
                    self.publish_status_update();
                }
                Err(err)
            }
        }
    }

    async fn try_apply(
        &mut self,
        now: Now,
        command: ApplyCommand,
    ) -> Result<(ApplyOutcome, Vec<String>, Vec<StoredEvent>), ApplyError> {
        let by_id: BTreeMap<&str, &Definition> = command
            .definitions
            .iter()
            .map(|definition| (definition.id.as_str(), definition))
            .collect();
        let (specs, display) = definitions::evaluated(&command.definitions);
        let mut ending = Vec::new();
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        let mut display_changed = Vec::new();
        let takeover = matches!(command.mode, ApplyMode::Takeover { .. });
        for (id, condition) in self.engine.conditions() {
            if takeover {
                // 別の Project の警報は同じ id でも別物。今の condition を全部終える。
                removed.push(id.clone());
                ending.push((id.clone(), EndReason::ProjectReplaced));
                continue;
            }
            match by_id.get(id.as_str()) {
                None => {
                    removed.push(id.clone());
                    ending.push((id.clone(), EndReason::DefinitionDeleted));
                }
                Some(definition) if !definition.enabled => {
                    removed.push(id.clone());
                    ending.push((id.clone(), EndReason::DefinitionChanged));
                }
                Some(definition)
                    if definition.spec.evaluation_key() != condition.spec.evaluation_key() =>
                {
                    changed.push(id.clone());
                    ending.push((id.clone(), EndReason::DefinitionChanged));
                }
                Some(definition) => {
                    if self.display.get(id) != Some(&definition.display) {
                        display_changed.push(id.clone());
                    }
                }
            }
        }
        let added: Vec<String> = specs
            .keys()
            .filter(|id| takeover || self.engine.condition(id).is_none())
            .cloned()
            .collect();

        // 引き継ぎは参照するタグの集まりが同じでも購読の世代を進める（別の現場の定義なので、
        // 前の購読の値を新しい定義に渡さない）。
        let resubscribes = takeover
            || specs
                .values()
                .map(|spec| spec.source.tag().to_owned())
                .collect::<BTreeSet<_>>()
                != self.referenced_tags();

        // Engine の写しの上で終えて置き換える。1 つの適用は Engine の変更 1 つ（連番は
        // `replace_definitions` の 1 つだけ進める）。
        let mut next = self.engine.clone();
        let base_seq = next.seq();
        // 回を終える `step` のイベント（前の版に属する）と、購読の世代を切り替える未接続の
        // イベント（新しい版に属する）は分けて持つ（[`store::write_apply`] の「イベントの所属」）。
        let mut events = Vec::new();
        let mut boundary_events = Vec::new();
        let mut ended = Vec::new();
        let mut random_error = None;
        {
            let mut ids = || {
                crate::ids::uuid_v7(now.wall_ms).unwrap_or_else(|err| {
                    random_error = Some(err);
                    String::new()
                })
            };
            // 満了した待ちは適用の前の定義・値で先に確定する（前の版のイベント）。後の
            // `EndCondition`・`Disconnected` の `step` は満了を確定しないので、新しい版に
            // なるのは購読の切り替えの境目だけになる。
            if !ending.is_empty() || resubscribes {
                let mut transition = next
                    .step(now, &Input::TimerExpired, &mut ids)
                    .map_err(ProcessError::from)?;
                transition.seq = base_seq;
                events.append(&mut transition.events);
                next.commit(transition);
            }
            for (id, reason) in &ending {
                let input = Input::EndCondition {
                    condition: id.clone(),
                    reason: *reason,
                };
                // 終える時点（満了済みの待ちは先に確定済み）に発報中だったか。
                let active = next.condition(id).map(|c| c.state.active).unwrap_or(false);
                let mut transition = next
                    .step(now, &input, &mut ids)
                    .map_err(ProcessError::from)?;
                transition.seq = base_seq;
                let (kept, wrote_ended) =
                    judge_ended(id, active, std::mem::take(&mut transition.events));
                events.extend(kept);
                if wrote_ended {
                    ended.push(id.clone());
                }
                next.commit(transition);
            }
            // 参照するタグの集まりが変わるなら、同じ写しの上で Engine を未接続にする（購読の
            // 世代を切り替える。モジュール doc「購読の世代」）。境目のイベントは適用と同じ
            // トランザクションで書く。前の購読の値で始まった待ちはここで消える。
            if resubscribes {
                let input = HubConnection::Disconnected.to_engine_input();
                let mut transition = next
                    .step(now, &input, &mut ids)
                    .map_err(ProcessError::from)?;
                transition.seq = base_seq;
                boundary_events.append(&mut transition.events);
                next.commit(transition);
            }
        }
        if let Some(err) = random_error {
            return Err(ProcessError::from(StoreError::Random(err)).into());
        }
        // 終えた condition は写しから外れている（`EndCondition` の確定）ので、引き継ぎでは同じ
        // id でも初期値待ちから始まる。
        next.replace_definitions(&specs)?;

        // 最後の状態: 終えた condition・定義に無い古い行は消し、足した・始め直した condition は
        // 初期の状態を書く。
        let mut touched: BTreeSet<String> = self.engine.conditions().keys().cloned().collect();
        touched.extend(next.conditions().keys().cloned());
        let mut ids_with_rows = touched.clone();
        ids_with_rows.extend(self.rows.keys().cloned());
        let mut states = Vec::new();
        for id in ids_with_rows {
            let state = next.condition(&id).map(|c| c.state.to_last_state());
            if state.as_ref() != self.rows.get(&id) {
                states.push((id, state));
            }
        }
        let version = AppliedVersion {
            project_id: command.project_id.clone(),
            revision: command.revision,
            hash: command.hash.clone(),
            applied_at_ms: now.wall_ms,
            applied_by: Some(command.applier.username.clone()),
            generation: self
                .applied
                .as_ref()
                .map_or(1, |current| current.generation + 1),
        };
        let event_kind = if takeover {
            store::PROJECT_TAKEN_OVER
        } else {
            store::DEFINITIONS_APPLIED
        };
        let detail = serde_json::json!({
            "kind": event_kind,
            "projectId": version.project_id,
            "revision": version.revision,
            "hash": version.hash,
            "previous": self.applied.as_ref().map(|previous| serde_json::json!({
                "projectId": previous.project_id,
                "revision": previous.revision,
                "hash": previous.hash,
            })),
            "added": added,
            "changed": changed,
            "removed": removed,
            "displayChanged": display_changed,
            "resubscribed": resubscribes,
        });
        let stored = store::write_apply(
            &self.pool,
            &self.hub_id,
            &AppliedWrite {
                project_id: &version.project_id,
                revision: version.revision,
                hash: &version.hash,
                body: &command.body,
                applied_at_ms: version.applied_at_ms,
                actor: &command.applier.username,
                actor_account_id: command.applier.account_id,
                actor_account_uid: &command.applier.account_uid,
                generation: version.generation,
                event_kind,
            },
            self.event_project(),
            &self.display,
            &display,
            &states,
            &events,
            &boundary_events,
            detail,
            &self.while_unavailable,
        )
        .await
        .map_err(ProcessError::from)?;

        // 書けたので確定する。
        self.advance_history(&stored);
        let was_unavailable = self.engine.unavailable().is_some();
        self.engine = next;
        self.record_rows(states);
        self.display = display;
        self.applied = Some(version.clone());
        // 定義と表示の情報が変わったので、次の snapshot は全件を作り直す。
        self.view_rebuild = true;
        // 終えた（始め直した）condition の印は外す。残りは、終える `step` が確定した他の
        // condition の満了した待ち・未接続にした結果も含め、ふつうの入力と同じ後始末で絞る
        // （モジュール doc「確定の後の後始末」）。
        for (id, _) in &ending {
            self.while_unavailable.remove(id);
        }
        self.after_commit(was_unavailable);
        if resubscribes {
            // 購読の世代を切り替える。前の世代の値・通信の状態の境目（保存できずに持っていた
            // 物も）は新しい定義に渡さず、新しい購読の照合済みの初期値から始め直す。
            self.subscription += 1;
            self.pending_values.clear();
            self.pending_connections.clear();
        }
        let referenced = self.referenced_tags();
        self.reconcile.retain(|tag| referenced.contains(tag));
        if self.engine.unavailable().is_none() {
            for id in added.iter().chain(&changed) {
                if let Some(condition) = self.engine.condition(id) {
                    self.reconcile
                        .insert(condition.spec.source.tag().to_owned());
                }
            }
        }
        self.specs.send_replace(Arc::new(WatchedSpecs {
            subscription: self.subscription,
            specs,
        }));
        let outcome = ApplyOutcome {
            version,
            unchanged: false,
            added,
            changed,
            removed,
            display_changed,
            ended,
        };
        Ok((outcome, touched.into_iter().collect(), stored))
    }

    /// 連番の進まない status の変化（保存の失敗・照合し直しの進み）。
    fn publish_status_update(&mut self) {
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
enum Envelope {
    Input {
        input: AlarmInput,
        reply: Option<oneshot::Sender<Result<Option<AckOutcome>, ProcessError>>>,
    },
    Apply {
        command: Box<ApplyCommand>,
        reply: oneshot::Sender<Result<ApplyOutcome, ApplyError>>,
    },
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
    specs: SpecsWatch,
}

impl std::fmt::Debug for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Envelope::Input { input, .. } => f
                .debug_struct("Envelope::Input")
                .field("input", input)
                .finish_non_exhaustive(),
            Envelope::Apply { command, .. } => f
                .debug_struct("Envelope::Apply")
                .field("project_id", &command.project_id)
                .field("revision", &command.revision)
                .finish_non_exhaustive(),
        }
    }
}

impl InputSender {
    /// 判定の task が今判定している購読の世代（モジュール doc「購読の世代」。値・通信の
    /// 状態はこの世代を付けて送る）。
    pub fn subscription(&self) -> u64 {
        self.specs.borrow().subscription
    }

    /// 渡すだけ（処理の終わりを待たない）。task が止まっていれば `Err`。
    pub async fn send(&self, input: AlarmInput) -> Result<(), RequestError> {
        self.tx
            .send(Envelope::Input { input, reply: None })
            .await
            .map_err(|_| RequestError::Closed)
    }

    /// 定義を適用する（判定の task の中で、ほかの入力と同じ順に当てる）。
    pub async fn apply_definitions(
        &self,
        command: ApplyCommand,
    ) -> Result<ApplyOutcome, ApplyError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Envelope::Apply {
                command: Box::new(command),
                reply,
            })
            .await
            .map_err(|_| ApplyError::Closed)?;
        answer.await.map_err(|_| ApplyError::Closed)?
    }

    /// 処理し終えるまで待つ。保存できなければ `Err(Process(Store))`、ACK なら結果。
    pub async fn request(&self, input: AlarmInput) -> Result<Option<AckOutcome>, RequestError> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Envelope::Input {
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
    let specs = runtime.subscribe_specs();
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
                    match envelope {
                        Envelope::Input { input, reply } => {
                            // 前の購読の世代の値・通信の状態は捨てる（何も試さないので、
                            // 試し直しの間も変えない）。
                            let stale = runtime.is_stale(&input);
                            let result = runtime.apply(clock.now(), &input).await;
                            match &result {
                                Ok(_) if stale => {}
                                Ok(_) => retry_at = None,
                                // 断った ACK（呼んだ人に結果で返す。判定の失敗ではない）。
                                Err(ProcessError::HubMismatch | ProcessError::NotApplied) => {}
                                Err(err) => {
                                    eprintln!("banto-alarm-server: 入力を判定できません: {err}");
                                    if matches!(err, ProcessError::Store(_)) {
                                        retry_at = Some(Instant::now() + RETRY_AFTER);
                                    }
                                }
                            }
                            if let Some(reply) = reply {
                                let _ = reply.send(result);
                            }
                        }
                        Envelope::Apply { command, reply } => {
                            let result = runtime.apply_definitions(clock.now(), *command).await;
                            if let Err(err @ (ApplyError::Process(_) | ApplyError::Define(_))) = &result {
                                eprintln!("banto-alarm-server: 定義を適用できません: {err}");
                            }
                            let _ = reply.send(result);
                        }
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
    (InputSender { tx, specs }, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alarms::ConditionView;
    use banto_alarm::{Judgement, Sound};

    fn judgement() -> Judgement {
        Judgement {
            limit: None,
            deadband: None,
            value: None,
            source_timestamp_ms: None,
        }
    }

    fn event(condition: &str, kind: EventKind) -> Event {
        Event {
            at_wall_ms: 0,
            condition: Some(condition.into()),
            occurrence: None,
            recurrence: None,
            kind,
        }
    }

    fn ended(condition: &str, unacked: bool) -> Event {
        event(
            condition,
            EventKind::Ended {
                reason: EndReason::DefinitionChanged,
                unacked,
            },
        )
    }

    /// 他の警報の満了した復帰で、終える警報（発報中・ACK 済み）の `ended` が消えない。
    #[test]
    fn another_conditions_return_does_not_clear_the_active_state_of_the_ending_one() {
        let events = vec![
            event(
                "b",
                EventKind::Returned {
                    judgement: judgement(),
                },
            ),
            ended("a", false),
        ];
        let (kept, wrote) = judge_ended("a", true, events);
        assert!(wrote);
        assert_eq!(kept.len(), 2, "他の警報のイベントも保存する");
    }

    /// 他の警報の満了した発報で、終わった警報（復帰済み・ACK 済み）に `ended` が付かない。
    #[test]
    fn another_conditions_occurrence_does_not_make_a_finished_one_write_ended() {
        let events = vec![
            event(
                "b",
                EventKind::Occurred {
                    sound: Sound::Continuous,
                    judgement: judgement(),
                },
            ),
            ended("a", false),
        ];
        let (kept, wrote) = judge_ended("a", false, events);
        assert!(!wrote);
        assert_eq!(kept.len(), 1, "a の ended は捨て、b の発報は保存する");
        assert_eq!(kept[0].condition.as_deref(), Some("b"));
    }

    /// 自分の満了した待ちは今までどおり追う（復帰すれば `ended` は書かない・未確認なら書く）。
    #[test]
    fn the_ending_ones_own_settled_events_are_followed() {
        let returned = event(
            "a",
            EventKind::Returned {
                judgement: judgement(),
            },
        );
        assert!(!judge_ended("a", true, vec![returned.clone(), ended("a", false)]).1);
        assert!(judge_ended("a", true, vec![returned, ended("a", true)]).1);
    }

    fn now(mono_ms: u64) -> Now {
        Now {
            mono_ms,
            wall_ms: 1_700_000_000_000 + i64::try_from(mono_ms).unwrap(),
        }
    }

    fn step(engine: &mut Engine, at: u64, input: &Input) {
        let mut ids = || "occurrence".to_owned();
        let transition = engine.step(now(at), input, &mut ids).unwrap();
        engine.commit(transition);
    }

    fn bit_value(tag: &str, value: bool) -> Input {
        AlarmInput::value(
            0,
            HubValue {
                tag: tag.into(),
                value: Some(TagValue::Bool(value)),
                quality: Quality::Good,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        )
        .to_engine_input()
    }

    /// 印は評価不能か待ちが残る condition だけに残る。待ちを確定したのがどの入力でも（適用の
    /// `EndCondition` が他の condition の満了を確定しても）同じ規則で外す（PR #1490 の Codex の
    /// 指摘）。
    #[test]
    fn marks_stay_only_while_unavailable_or_waiting_whatever_settled_the_wait() {
        let mut engine = Engine::new(Session {
            id: "session".into(),
            generation: 1,
        });
        for (id, tag, on_delay_ms) in [("a", "T1", 0), ("b", "T2", 100), ("c", "T3", 0)] {
            let spec = ConditionSpec {
                source: banto_alarm::Source::Bit {
                    tag: tag.into(),
                    active_when: true,
                    bit: None,
                },
                on_delay_ms,
                off_delay_ms: 0,
                ack_mode: banto_alarm::AckMode::Manual,
            };
            engine.define(id, spec).unwrap();
        }
        let mut marks: BTreeSet<String> = ["a", "b", "c", "gone"].map(String::from).into();
        retain_marks(&mut marks, &engine);
        assert_eq!(
            marks,
            ["a", "b", "c"].map(String::from).into(),
            "初期値待ち"
        );

        step(&mut engine, 10, &bit_value("T1", false));
        step(&mut engine, 10, &bit_value("T2", true));
        retain_marks(&mut marks, &engine);
        assert_eq!(marks, ["b", "c"].map(String::from).into(), "b は遅延中");

        // 別の condition を終える入力が、満了した b の遅延も確定する。
        step(
            &mut engine,
            500,
            &Input::EndCondition {
                condition: "c".into(),
                reason: EndReason::DefinitionChanged,
            },
        );
        assert!(engine.condition("b").unwrap().state.active);
        retain_marks(&mut marks, &engine);
        assert!(marks.is_empty(), "{marks:?}");
    }

    fn sample(tag: &str, value: Option<bool>, quality: Quality, resolved: bool) -> Input {
        AlarmInput::value(
            0,
            HubValue {
                tag: tag.into(),
                value: value.map(TagValue::Bool),
                quality,
                int_bits: None,
                source_timestamp_ms: None,
                resolved,
            },
        )
        .to_engine_input()
    }

    /// condition 単位の評価不能に入ったら印を付ける（2026-12-09 オーナー決定）。判定できて
    /// いた condition が初期値待ち以外の理由で評価不能になったときだけで、初期値待ちから
    /// そのまま別の理由へ移ったもの・評価不能の理由が変わっただけのものは付けない。
    #[test]
    fn a_condition_that_becomes_unavailable_after_a_judged_value_is_marked() {
        let mut engine = Engine::new(Session {
            id: "session".into(),
            generation: 1,
        });
        for (id, tag) in [("a", "T1"), ("b", "T2")] {
            let spec = ConditionSpec {
                source: banto_alarm::Source::Bit {
                    tag: tag.into(),
                    active_when: true,
                    bit: None,
                },
                on_delay_ms: 0,
                off_delay_ms: 0,
                ack_mode: banto_alarm::AckMode::Manual,
            };
            engine.define(id, spec).unwrap();
        }
        let entered = |engine: &Engine, input: &Input| {
            let mut ids = || "occurrence".to_owned();
            let transition = engine.step(now(10), input, &mut ids).unwrap();
            entered_unavailable(engine, &transition.conditions)
        };

        // 一度も判定できていない（初期値待ちから）なら、どの理由でも付けない。
        for input in [
            sample("T1", Some(true), Quality::Stale, true),
            sample("T1", Some(true), Quality::Bad, true),
            sample("T1", None, Quality::Good, false),
        ] {
            assert!(entered(&engine, &input).is_empty(), "{input:?}");
        }

        step(&mut engine, 10, &bit_value("T1", false));
        for input in [
            sample("T1", Some(false), Quality::Stale, true),
            sample("T1", Some(false), Quality::Bad, true),
            sample("T1", None, Quality::Good, true),
            sample("T1", None, Quality::Good, false),
        ] {
            assert_eq!(entered(&engine, &input), vec!["a".to_owned()], "{input:?}");
        }

        // 評価不能の理由が変わっただけなら付け直さない（付いた印は残っている）。
        step(
            &mut engine,
            20,
            &sample("T1", Some(false), Quality::Stale, true),
        );
        assert!(entered(&engine, &sample("T1", Some(false), Quality::Bad, true)).is_empty());
        // 判定できる値に戻るのは入るのではない。
        assert!(entered(&engine, &bit_value("T1", true)).is_empty());
    }

    // ---- snapshot の差分の更新と復元（#1620 の 4） ----

    const HUB: &str = "hub-a";

    fn definition(id: &str, tag: &str, message: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id, "name": id, "message": message, "enabled": true, "severity": "high",
            "source": { "kind": "bit", "tag": tag, "activeWhen": true },
            "ackMode": "manual",
        })
    }

    async fn apply_list(rt: &mut AlarmRuntime, at: u64, list: Vec<serde_json::Value>) {
        let history = store::history_id(&rt.pool).await.unwrap();
        let revision = rt.applied.as_ref().map_or(1, |a| a.revision + 1);
        let precondition = rt.applied.as_ref().map_or(Precondition::NoneApplied, |a| {
            Precondition::Matches(a.etag(&history))
        });
        let command = ApplyCommand {
            project_id: "project-a".into(),
            revision,
            hash: definitions::definitions_hash(&list).unwrap(),
            body: serde_json::to_string(&list).unwrap(),
            definitions: definitions::parse_definitions(&list).unwrap(),
            precondition,
            applier: Applier {
                username: "eng".into(),
                account_id: None,
                account_uid: "uid-eng".into(),
            },
            mode: ApplyMode::Apply,
        };
        rt.apply_definitions(now(at), command).await.unwrap();
    }

    /// snapshot の列が、Engine から全件を作り直した列と同じ。
    fn assert_view(rt: &AlarmRuntime) {
        assert_eq!(
            rt.snapshot().conditions,
            alarms::all_views(&rt.engine, &rt.display)
        );
    }

    async fn input(rt: &mut AlarmRuntime, at: u64, input: AlarmInput) {
        rt.apply(now(at), &input).await.unwrap();
        assert_view(rt);
    }

    fn value_of(rt: &AlarmRuntime, tag: &str, value: bool) -> AlarmInput {
        AlarmInput::value(
            rt.subscription(),
            HubValue {
                tag: tag.into(),
                value: Some(TagValue::Bool(value)),
                quality: Quality::Good,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        )
    }

    fn connection(rt: &AlarmRuntime, state: HubConnection) -> AlarmInput {
        AlarmInput::connection(rt.subscription(), state)
    }

    fn ack_of(rt: &AlarmRuntime, id: &str) -> AlarmInput {
        let state = &rt.engine.condition(id).unwrap().state;
        AlarmInput::Ack {
            condition: id.into(),
            occurrence: state.occurrence.clone().unwrap(),
            recurrence: state.recurrence,
            actor: Arc::new(AckActor::Session {
                user: "op".into(),
                account_id: None,
                account_uid: "uid-op".into(),
                terminal: None,
            }),
            request_id: None,
        }
    }

    async fn started(pool: &SqlitePool) -> AlarmRuntime {
        let session = store::begin_session(pool).await.unwrap();
        let applied = definitions::load_applied(pool, HUB).await.unwrap();
        AlarmRuntime::start_applied(pool.clone(), HUB, &session, applied.as_ref(), now(0))
            .await
            .unwrap()
    }

    /// 差分で作った snapshot の列は、どの入力の後も全件の作り直しと同じ（debug の照合に
    /// 頼らずに確かめる）。変わっていない要素は前の snapshot と共有する。
    #[tokio::test]
    async fn the_patched_snapshot_matches_a_full_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let pool = store::open(dir.path()).await.unwrap();
        let mut rt = started(&pool).await;
        let list = vec![
            definition("a", "T1", "a"),
            definition("b", "T2", "b"),
            definition("c", "T3", "c"),
        ];
        apply_list(&mut rt, 1, list).await;
        assert_view(&rt);
        let live = connection(&rt, HubConnection::Live);
        input(&mut rt, 2, live).await;
        for (at, tag) in [(3, "T1"), (4, "T2"), (5, "T3")] {
            let value = value_of(&rt, tag, false);
            input(&mut rt, at, value).await;
        }
        let before = rt.snapshot();
        let value = value_of(&rt, "T2", true);
        input(&mut rt, 6, value).await;
        let after = rt.snapshot();
        assert_eq!(after.conditions[1].display, "active_unacked");
        assert!(Arc::ptr_eq(&before.conditions[0], &after.conditions[0]));
        assert!(Arc::ptr_eq(&before.conditions[2], &after.conditions[2]));
        let ack = ack_of(&rt, "b");
        input(&mut rt, 7, ack).await;
        assert_eq!(rt.snapshot().conditions[1].display, "active_acked");
        let value = value_of(&rt, "T2", false);
        input(&mut rt, 8, value).await;
        let value = value_of(&rt, "T1", true);
        input(&mut rt, 9, value).await;
        let lost = connection(&rt, HubConnection::Disconnected);
        input(&mut rt, 10, lost).await;
        let live = connection(&rt, HubConnection::Live);
        input(&mut rt, 11, live).await;
        let value = value_of(&rt, "T1", false);
        input(&mut rt, 12, value).await;
        // 文言の変更と追加、続けて削除。
        let list = vec![
            definition("0", "T1", "0"),
            definition("a", "T1", "新しい文言"),
            definition("b", "T2", "b"),
            definition("c", "T3", "c"),
        ];
        apply_list(&mut rt, 13, list).await;
        assert_view(&rt);
        apply_list(&mut rt, 14, vec![definition("b", "T2", "b")]).await;
        assert_view(&rt);
        let live = connection(&rt, HubConnection::Live);
        input(&mut rt, 15, live).await;
        let value = value_of(&rt, "T2", true);
        input(&mut rt, 16, value).await;
    }

    /// 復元は全部戻してから snapshot を 1 回だけ出す。中身は止める前の状態を持つ。
    #[tokio::test]
    async fn a_restore_publishes_one_snapshot_with_the_saved_states() {
        let dir = tempfile::tempdir().unwrap();
        let pool = store::open(dir.path()).await.unwrap();
        let mut rt = started(&pool).await;
        let list = vec![
            definition("acked", "T1", "1"),
            definition("unacked", "T2", "2"),
            definition("returned", "T3", "3"),
            definition("bad", "T4", "4"),
        ];
        apply_list(&mut rt, 1, list).await;
        let live = connection(&rt, HubConnection::Live);
        input(&mut rt, 2, live).await;
        for (at, tag) in [(3, "T1"), (4, "T2"), (5, "T3"), (6, "T4")] {
            let value = value_of(&rt, tag, at != 6);
            input(&mut rt, at, value).await;
        }
        let ack = ack_of(&rt, "acked");
        input(&mut rt, 7, ack).await;
        let value = value_of(&rt, "T3", false);
        input(&mut rt, 8, value).await;
        let bad = AlarmInput::value(
            rt.subscription(),
            HubValue {
                tag: "T4".into(),
                value: None,
                quality: Quality::Bad,
                int_bits: None,
                source_timestamp_ms: None,
                resolved: true,
            },
        );
        input(&mut rt, 9, bad).await;
        let stopped = rt.snapshot();
        let reported = |rt: &AlarmRuntime| {
            rt.engine
                .condition("bad")
                .unwrap()
                .state
                .reported_unavailable
        };
        assert_eq!(reported(&rt), Some(Unavailable::Bad));
        drop(rt);

        let mut rt = started(&pool).await;
        let restored = rt.snapshot();
        assert_view(&rt);
        assert_eq!(restored.version, 1, "snapshot は 1 回だけ");
        assert_eq!(restored.seq, rt.engine.seq());
        assert_eq!(restored.engine, rt.status());
        assert_eq!(restored.applied, stopped.applied);
        assert_eq!(reported(&rt), Some(Unavailable::Bad));
        assert_eq!(restored.conditions.len(), stopped.conditions.len());
        for (restored, stopped) in restored.conditions.iter().zip(&stopped.conditions) {
            let mut expected = ConditionView::clone(stopped);
            expected.unavailable = Some("initial_value");
            assert_eq!(**restored, expected);
        }
        // 次の変化は snapshot の続きの番号。
        let mut updates = rt.updates().subscribe();
        let live = connection(&rt, HubConnection::Live);
        input(&mut rt, 1, live).await;
        let value = value_of(&rt, "T2", false);
        input(&mut rt, 2, value).await;
        let mut last_version = restored.version;
        let mut last_seq = restored.seq;
        while let Ok(update) = updates.try_recv() {
            let (version, seq) = match &update {
                Update::Change(change) => (change.version, change.seq),
                Update::Status(status) => (status.version, status.seq),
            };
            assert!(version > last_version);
            last_version = version;
            if matches!(update, Update::Change(_)) {
                assert_eq!(seq, last_seq + 1);
                last_seq = seq;
            }
        }
        assert_eq!(rt.snapshot().version, last_version);
        assert_eq!(rt.snapshot().seq, last_seq);
        assert!(last_seq > restored.seq);
    }
}
