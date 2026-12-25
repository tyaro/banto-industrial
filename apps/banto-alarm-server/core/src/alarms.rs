//! 警報の snapshot と変化の配信（P4b、設計 §6「P4b で決めたこと」）。
//!
//! | 口 | 認証 | 中身 |
//! | --- | --- | --- |
//! | `GET /api/v1/alarms/snapshot` | `alarm.read`（セッションか API キー） | [`Snapshot`] |
//! | `GET /api/v1/alarms/stream`（WebSocket） | `alarm.read`。ブラウザは `Sec-WebSocket-Protocol: bearer, <トークン>` でもよい | 最初に [`Snapshot`]、続けて [`Change`]・[`StatusUpdate`] |
//!
//! ## 分類キーの絞り込み（#1620・#1659）
//!
//! snapshot はクエリ `label.<キー>=<値>`・`label_missing=<キー>`（規則は [`crate::history`] の
//! 「分類キー」と同じ）で `conditions` を絞れる。`seq`・`version`・`engine`・`applied`・
//! `history_id`・`history_seq` は全体のまま。ほかの欄は 400。
//! 配信（WebSocket）は絞らない（連番の飛びを見つけるため）。
//!
//! ## 履歴との突き合わせ（#1659）
//!
//! snapshot の `history_id` は履歴の id、`history_seq` はこの snapshot の状態を確定した保存
//! までに振った最後の履歴の通番（`events.seq`。1 件も無ければ 0。`seq` とは別）。最初の
//! `snapshot` の `history_seq` を S とすると、履歴の口には通番 S までの全イベントがあり、
//! 続く `change` の `events` の通番を順に並べると S+1 から欠けずに続く。`change`・`status`
//! にはこの 2 欄を付けない。
//!
//! ## 確定した状態だけを出す
//!
//! snapshot と配信は、判定の task が保存を確定した（`Engine::commit` した）後の状態だけから
//! 作る（[`crate::runtime`] の「snapshot と変化の配信」）。保存に失敗した入力は snapshot にも
//! 配信にも出ない（`engine.store_error` だけが変わる）。
//!
//! ## 連番と受け手の規則
//!
//! `generation`（session の世代）・`session_id`・`seq`（Engine の変更の連番）を全部の
//! 通知に付ける。`change` はちょうど 1 つの保存の確定で、`seq` は直前の `seq` + 1。受け手は、
//! 世代が今より小さければ捨て、大きければ snapshot を取り直す。同じ世代で `seq` が今以下なら
//! 捨て、次（+1）なら当て、**飛びがあれば取り直す**。`status`（保存の失敗・照合し直しの
//! 進みなど連番の進まない Engine の状態の変化）は `seq` を進めず、`engine` を置き換えるだけ。
//!
//! 同じ `seq` の中で status が何度も変わるので、snapshot・`change`・`status` には送信順の
//! `version`（判定の task が snapshot を作り直すたびに 1 進む単調な数。起動ごとに 0 から、
//! 世代と組で意味を持つ）も付く。受け手は、同じ世代で `status` の `version` が今持っている
//! 版（snapshot か当てた通知の最大）以下なら捨てる（受け手の待ち行列にあった古い status で、
//! 新しい snapshot の `engine` を巻き戻さない）。
//!
//! WebSocket は、つないだ直後に `snapshot` を送り、その `seq` より後の `change` だけを
//! 続けて送る（配信の受け手を作ってから snapshot を読むので、間の変化を取りこぼさない。
//! snapshot に入った変化は送らない）。ふつうはこの 1 本で足り、REST の snapshot は配信を
//! 使わない読み手と、取り直しのため。
//!
//! ## 遅い受け手
//!
//! 判定の task は配信を待たない（broadcast、溜めは [`crate::runtime::UPDATES_CAPACITY`]）。
//! 受け手がそれより遅れたら、溜めずに `{"type":"resync","reason":"lagged"}` を送って
//! 1013（Try Again Later）で閉じる（連番を飛ばして送り続ける形は取らない: 飛びの後の
//! `change` だけでは飛んだ間の condition が分からず、どのみち取り直すため）。送る直前に
//! 連番の飛びを見つけたときも同じく `"reason":"gap"` で閉じる。1 つの送りが [`SEND_TIMEOUT`] を超えても閉じる。受け手は
//! つなぎ直す（最初に snapshot が来る）。
//!
//! ## 1 通の大きさ
//!
//! 1 通は [`MAX_STREAM_MESSAGE_BYTES`] まで。`change` がこれを超えたら送らず、
//! `"reason":"too_large"` の `resync` を送って同じく 1013 で閉じる（受け手は snapshot を
//! 読み直し、イベントは追いつきの口で埋める）。snapshot は超えないように、定義の適用のときに
//! 最悪の状態の大きさ（[`worst_snapshot_bytes`]）で断る。
//!
//! ## 接続の間
//!
//! [`PING_EVERY`] ごとに ping を送る。[`RECHECK_EVERY`] ごとに、開いたときのトークンが今も
//! 有効で `alarm.read` を持つかを確かめ直し、無ければ 1008 で閉じる（ログアウト・権限の
//! 取り外し・キーの失効が開いたままの配信に効くように）。警報サーバーが止まるときは 1001。
//!
//! 閉じるときは close フレームを送った後、相手の close を [`CLOSE_WAIT`]（2 秒）まで待って受信を
//! 読み捨ててからソケットを落とす（RST で close フレームが失われないように。チェックリスト §5）。
//!
//! ## ブラウザのトークン
//!
//! ブラウザの WebSocket は `Authorization` も `X-Banto-Client` も付けられないので、Hub の
//! `/api/v1/stream` と同じく `new WebSocket(url, ["bearer", token])`（`Sec-WebSocket-Protocol:
//! bearer, <トークン>`）を受ける。`Authorization` の無い要求に限り、この口のパスだけで、
//! それを `Authorization: Bearer` に移して認証の層（[`crate::auth::protect`]）へ渡す。
//! banto のトークンはヘッダーでしか受けない（cookie のような勝手に付く資格が無い）ので、
//! 明示したトークンには CSRF の印を求めない（印を足して通す）。URL の `?token=` は
//! ログ・履歴に残るので受けない。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use banto_alarm::{Condition, DisplayState, Engine, OrderKey, Timer, Unavailable};
use serde::Serialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};

use crate::api::EngineStatus;
use crate::auth::{self, AlarmPermission, Auth};
use crate::definitions::{AppliedVersion, Definition, DisplayInfo, Severity};
use crate::history;
use crate::store::{SessionInfo, StoredEvent};

/// snapshot の口のパス。
pub const SNAPSHOT_PATH: &str = "/api/v1/alarms/snapshot";
/// 配信（WebSocket）の口のパス。
pub const STREAM_PATH: &str = "/api/v1/alarms/stream";
/// 1 つの送りの上限。超えたら受け手が遅いとみなして閉じる。
pub const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// close フレームを送った後に相手の Close を待つ上限。
pub const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// ping の間。
pub const PING_EVERY: Duration = Duration::from_secs(30);
/// 開いたままの配信の資格の確かめ直しの間。
pub const RECHECK_EVERY: Duration = Duration::from_secs(15);

/// 遅れた受け手を閉じる close code（Try Again Later）。
pub const CLOSE_RESYNC: u16 = 1013;
/// 資格が切れた受け手を閉じる close code（Policy Violation）。
pub const CLOSE_UNAUTHORIZED: u16 = 1008;
/// 警報サーバーが止まる・判定の task が止まった（Going Away）。
pub const CLOSE_GOING_AWAY: u16 = 1001;

/// WebSocket の 1 通の上限（バイト）。受け手（tokio-tungstenite）の既定の 1 フレームの
/// 上限 16 MiB に余裕を持たせた値。
pub const MAX_STREAM_MESSAGE_BYTES: usize = 15 * 1024 * 1024;

/// snapshot の `conditions` の外の欄（世代・session・`history_id`・`history_seq`・`engine`・
/// `applied` の project_id・hash・適用した人など。どれも長さが限られる）に見込む大きさ。
const SNAPSHOT_ENVELOPE_BYTES: usize = 16 * 1024;

/// 適用の検査で使う、この定義を当てたときの snapshot の JSON の大きさの上限（バイト）。
/// 判定する（`enabled` の）定義ごとに、状態の欄を全部いちばん長くした [`ConditionView`] を
/// 実際に直列化して長さを足す。
pub fn worst_snapshot_bytes(definitions: &[Definition]) -> usize {
    let mut written = ByteCount(0);
    for definition in definitions.iter().filter(|definition| definition.enabled) {
        let display = &definition.display;
        let view = ConditionView {
            id: definition.id.clone(),
            display: "returned_unacked",
            // 真偽は `false` のほうが長い。
            active: false,
            acked: false,
            // UUID の文字列の長さ（36 文字）。
            occurrence: Some("0".repeat(36)),
            recurrence: u32::MAX,
            delay: Some("off_delay"),
            awaiting_reoccurrence: false,
            unavailable: Some("initial_value"),
            order_key: Some(OrderKey {
                generation: u64::MAX,
                seq: u64::MAX,
            }),
            occurred_at_ms: Some(i64::MIN),
            name: Some(display.name.clone()),
            message: Some(display.message.clone()),
            severity: Some(display.severity),
            labels: Some(display.labels.clone()),
        };
        serde_json::to_writer(&mut written, &view).expect("condition は直列化できる");
        // 区切りのカンマ。
        written.0 += 1;
    }
    SNAPSHOT_ENVELOPE_BYTES + written.0
}

/// 書いた長さだけを数える（直列化の文字列を溜めない）。
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 適用中の定義の版（P5a。設計 §6「P5a で決めたこと」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppliedDefinitions {
    pub project_id: String,
    pub revision: u64,
    /// 定義の列の hash（`GET /api/v1/definitions/{hubId}` の本文の `hash`）。
    pub hash: String,
    pub applied_at_ms: i64,
    /// 適用した人の利用者名。
    pub applied_by: Option<String>,
    /// 判定している警報の数（`enabled` の定義の数）。
    pub alarms: usize,
}

impl AppliedDefinitions {
    pub fn of(version: &AppliedVersion, alarms: usize) -> Self {
        Self {
            project_id: version.project_id.clone(),
            revision: version.revision,
            hash: version.hash.clone(),
            applied_at_ms: version.applied_at_ms,
            applied_by: version.applied_by.clone(),
            alarms,
        }
    }
}

/// 1 つの condition の今の状態（設計 §4.1 の組と表示の状態）と表示の情報。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConditionView {
    /// 警報の id。
    pub id: String,
    /// 表示の状態: `normal`・`pending`（発生待ち）・`active_unacked`・`active_acked`・
    /// `returned_unacked`。
    pub display: &'static str,
    pub active: bool,
    pub acked: bool,
    /// 今の回（UUID v7）。一度も発生していなければ null。
    pub occurrence: Option<String>,
    /// 同じ回の再発報の数（0 から）。
    pub recurrence: u32,
    /// 動いている待ち: `on_delay`（発生待ち）・`off_delay`（復帰待ち）・null。
    pub delay: Option<&'static str>,
    /// 未確認のまま復帰した回の再発生待ち（`returned_unacked` に添える）。
    pub awaiting_reoccurrence: bool,
    /// condition 単位の評価不能の理由（`initial_value`・`stale`・`bad`・`unresolved`・
    /// `no_value`・`type_mismatch`・`non_finite`）。評価できていれば null。
    pub unavailable: Option<&'static str>,
    /// 発生（再発生）の順の鍵。
    pub order_key: Option<OrderKey>,
    /// 発生（再発生）の壁時計の時刻（ms）。
    pub occurred_at_ms: Option<i64>,
    /// 警報の名前（temp-scada の定義の `name`。表示の情報が無ければ null）。
    pub name: Option<String>,
    /// 文言（定義の `message`、無ければ `name`。表示の情報が無ければ null）。
    pub message: Option<String>,
    /// 優先度（定義の `severity`: `high`・`medium`・`low`。表示の情報が無ければ null）。
    pub severity: Option<Severity>,
    /// 今の定義の分類キー（`labels`。無ければ空。表示の情報が無ければ null）。
    pub labels: Option<BTreeMap<String, String>>,
}

impl ConditionView {
    pub fn of(id: &str, condition: &Condition, display: Option<&DisplayInfo>) -> Self {
        let state = &condition.state;
        Self {
            id: id.to_owned(),
            display: match state.display() {
                DisplayState::Normal => "normal",
                DisplayState::Pending => "pending",
                DisplayState::ActiveUnacked => "active_unacked",
                DisplayState::ActiveAcked => "active_acked",
                DisplayState::ReturnedUnacked => "returned_unacked",
            },
            active: state.active,
            acked: state.acked,
            occurrence: state.occurrence.clone(),
            recurrence: state.recurrence,
            delay: state.timer.map(|timer| match timer {
                Timer::OnDelay { .. } => "on_delay",
                Timer::OffDelay { .. } => "off_delay",
            }),
            awaiting_reoccurrence: state.awaiting_reoccurrence(),
            unavailable: state.unavailable.map(unavailable_name),
            order_key: state.order_key,
            occurred_at_ms: state.occurred_at_ms,
            name: display.map(|display| display.name.clone()),
            message: display.map(|display| display.message.clone()),
            severity: display.map(|display| display.severity),
            labels: display.map(|display| display.labels.clone()),
        }
    }
}

fn unavailable_name(reason: Unavailable) -> &'static str {
    match reason {
        Unavailable::InitialValue => "initial_value",
        Unavailable::Stale => "stale",
        Unavailable::Bad => "bad",
        Unavailable::Unresolved => "unresolved",
        Unavailable::NoValue => "no_value",
        Unavailable::TypeMismatch => "type_mismatch",
        Unavailable::NonFinite => "non_finite",
    }
}

/// `GET /api/v1/alarms/snapshot` の本文（WebSocket の最初の `snapshot` も同じ欄）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    /// session の世代（起動ごとに増える）。
    pub generation: u64,
    pub session_id: String,
    /// Engine の変更の連番（この snapshot に入っている最後の変化）。
    pub seq: u64,
    /// 送信順の版（[`Change`]・[`StatusUpdate`] と共通）。
    pub version: u64,
    pub hub_id: Option<String>,
    /// 履歴の id（履歴の口の `history_id` と同じ）。
    pub history_id: String,
    /// この snapshot の状態を確定した保存までに振った最後の履歴の通番（モジュール doc
    /// 「履歴との突き合わせ」）。
    pub history_seq: i64,
    /// `GET /api/v1/status/detail` の `engine` と同じ形。「履歴に書けない」は `store_error`。
    pub engine: EngineStatus,
    /// 適用中の定義の識別（無ければ null）。
    pub applied: Option<AppliedDefinitions>,
    /// 全 condition（警報の id の順）。要素は前の snapshot と共有する（変わった condition
    /// だけを作り直す。JSON は共有しない場合と同じ）。
    #[serde(serialize_with = "serialize_views")]
    pub conditions: Vec<Arc<ConditionView>>,
}

fn serialize_views<S: serde::Serializer>(
    views: &[Arc<ConditionView>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(views.iter().map(|view| &**view))
}

/// 全 condition の表示を Engine から作る（警報の id の順）。
pub(crate) fn all_views(
    engine: &Engine,
    display: &BTreeMap<String, DisplayInfo>,
) -> Vec<Arc<ConditionView>> {
    engine
        .conditions()
        .iter()
        .map(|(id, condition)| Arc::new(ConditionView::of(id, condition, display.get(id))))
        .collect()
}

/// 前の列（id の順）を写して、`changed` の condition だけを差し替え・削除・挿入する。
/// `changed` の外の condition と表示の情報が前の列を作ったときのままであること。
/// 件数が Engine と合わなければ `None`（全件を作り直す）。
pub(crate) fn patched_views(
    previous: &[Arc<ConditionView>],
    engine: &Engine,
    display: &BTreeMap<String, DisplayInfo>,
    changed: &BTreeSet<String>,
) -> Option<Vec<Arc<ConditionView>>> {
    let mut views = previous.to_vec();
    for id in changed {
        let at = views.binary_search_by(|view| view.id.as_str().cmp(id));
        let next = engine
            .condition(id)
            .map(|condition| Arc::new(ConditionView::of(id, condition, display.get(id))));
        match (at, next) {
            (Ok(at), Some(view)) => views[at] = view,
            (Ok(at), None) => {
                views.remove(at);
            }
            (Err(at), Some(view)) => views.insert(at, view),
            (Err(_), None) => {}
        }
    }
    (views.len() == engine.conditions().len()).then_some(views)
}

impl Snapshot {
    /// 定義が無い（判定していない）。
    pub fn not_applied(
        session: &SessionInfo,
        hub_id: Option<String>,
        history: (String, i64),
    ) -> Self {
        Self {
            generation: u64::try_from(session.generation).unwrap_or(0),
            session_id: session.id.clone(),
            seq: 0,
            version: 0,
            hub_id,
            history_id: history.0,
            history_seq: history.1,
            engine: EngineStatus::not_applied(),
            applied: None,
            conditions: Vec::new(),
        }
    }

    /// 確定した Engine から作る。`conditions` は全 condition の表示（id の順）。
    pub fn build(
        engine: &Engine,
        version: u64,
        hub_id: &str,
        history: (String, i64),
        status: EngineStatus,
        applied: Option<AppliedDefinitions>,
        conditions: Vec<Arc<ConditionView>>,
    ) -> Self {
        let session = engine.session();
        Self {
            generation: session.generation,
            session_id: session.id.clone(),
            seq: engine.seq(),
            version,
            hub_id: Some(hub_id.to_owned()),
            history_id: history.0,
            history_seq: history.1,
            engine: status,
            applied,
            conditions,
        }
    }
}

/// 1 つの保存の確定で変わったもの（WebSocket の `change`）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub generation: u64,
    pub session_id: String,
    /// 直前の `seq` + 1。
    pub seq: u64,
    /// 送信順の版（その時の snapshot と同じ値）。
    pub version: u64,
    /// 確定した後の Engine の状態。
    pub engine: EngineStatus,
    /// 変わった condition の確定した後の状態。
    pub conditions: Vec<ConditionView>,
    /// 終えて消えた condition の id。
    pub removed: Vec<String>,
    /// この確定で書いたイベント（書いた順。`seq` は履歴の通番）。
    pub events: Vec<StoredEvent>,
    /// 定義の適用（P5a）の確定なら、新しい適用中の版（snapshot の `applied` と同じ形）。
    /// 適用でなければ欄を出さない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<AppliedDefinitions>,
}

impl Change {
    pub fn build(
        engine: &Engine,
        version: u64,
        status: EngineStatus,
        display: &BTreeMap<String, DisplayInfo>,
        changed: Vec<String>,
        events: Vec<StoredEvent>,
        applied: Option<AppliedDefinitions>,
    ) -> Self {
        let session = engine.session();
        let mut conditions = Vec::new();
        let mut removed = Vec::new();
        for id in changed {
            match engine.condition(&id) {
                Some(condition) => {
                    conditions.push(ConditionView::of(&id, condition, display.get(&id)))
                }
                None => removed.push(id),
            }
        }
        Self {
            generation: session.generation,
            session_id: session.id.clone(),
            seq: engine.seq(),
            version,
            engine: status,
            conditions,
            removed,
            events,
            applied,
        }
    }
}

/// 連番の進まない Engine の状態の変化（WebSocket の `status`）。`seq` は今の連番のまま。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatusUpdate {
    pub generation: u64,
    pub session_id: String,
    pub seq: u64,
    /// 送信順の版（その時の snapshot と同じ値）。
    pub version: u64,
    pub engine: EngineStatus,
}

/// 判定の task が配るもの。
#[derive(Debug, Clone)]
pub enum Update {
    Change(Arc<Change>),
    Status(Arc<StatusUpdate>),
}

/// WebSocket で送る 1 つの通知（`type` で見分ける）。
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outgoing<'a> {
    Snapshot(&'a Snapshot),
    Change(&'a Change),
    Status(&'a StatusUpdate),
    Resync { reason: &'static str },
}

/// 配信の受け手が受けたものの扱い。
#[derive(Debug)]
pub enum Step {
    /// 送る。
    Send(Update),
    /// 送らない（snapshot に入っている・古い）。
    Skip,
    /// 遅れた・連番が飛んだ。取り直しを送って閉じる（理由 `lagged`・`gap`）。
    Resync(&'static str),
    /// 判定の task が止まった。
    Closed,
}

/// 配信から 1 つ受けた結果を、送った最後の連番 `last_seq` に照らして決める（モジュール doc
/// 「連番と受け手の規則」の送る側）。
pub fn next_step(
    received: Result<Update, RecvError>,
    last_seq: &mut u64,
    last_version: &mut u64,
) -> Step {
    match received {
        Ok(Update::Change(change)) => {
            if change.seq <= *last_seq {
                Step::Skip
            } else if change.seq != *last_seq + 1 {
                // 判定の task は確定ごとに 1 つずつ送るので、ふつうは起きない（受け手を
                // 作ってから snapshot を読むため）。起きたら黙って当てず、取り直させる。
                Step::Resync("gap")
            } else {
                *last_seq = change.seq;
                *last_version = (*last_version).max(change.version);
                Step::Send(Update::Change(change))
            }
        }
        Ok(Update::Status(status)) => {
            // 同じ `seq` の中でも、snapshot か送り済みの更新に反映済みの古い status は
            // 送らない（版が今以下）。
            if status.version <= *last_version {
                Step::Skip
            } else {
                *last_version = status.version;
                Step::Send(Update::Status(status))
            }
        }
        Err(RecvError::Lagged(_)) => Step::Resync("lagged"),
        Err(RecvError::Closed) => Step::Closed,
    }
}

/// snapshot と配信の口の状態。
#[derive(Clone)]
pub struct AlarmsState {
    /// 確定した状態の snapshot。
    pub view: watch::Receiver<Arc<Snapshot>>,
    /// 配信の送り手（受け手を作るため）。
    pub updates: broadcast::Sender<Update>,
    /// 開いたままの配信の資格の確かめ直し。
    pub auth: Auth,
    /// 警報サーバーが止まる（`true`）を WebSocket に知らせる。
    pub shutdown: watch::Receiver<bool>,
}

/// snapshot と配信のルーター（`alarm.read` で守る）。
pub fn router(state: AlarmsState, auth: &Auth) -> Router {
    let snapshot = auth::protect(
        Router::new()
            .route(SNAPSHOT_PATH, get(snapshot))
            .with_state(state.clone()),
        AlarmPermission::Read,
        auth,
    );
    let stream = auth::protect(
        Router::new()
            .route(STREAM_PATH, get(stream))
            .with_state(state),
        AlarmPermission::Read,
        auth,
    )
    .layer(middleware::from_fn(bearer_from_subprotocol));
    Router::new().merge(snapshot).merge(stream)
}

/// `label.<キー>=<値>`・`label_missing=<キー>` だけを受ける。減るのは `conditions` だけで、ほかの欄は全体のまま。
async fn snapshot(State(state): State<AlarmsState>, uri: Uri) -> Response {
    let labels = match history::split_label_query(&uri) {
        Ok((labels, rest)) if rest.is_empty() => labels,
        Ok(_) => {
            return history::bad_request(
                "snapshot のクエリは label.<キー>=<値> と label_missing=<キー> だけです",
            )
        }
        Err(message) => return history::bad_request(message),
    };
    let snapshot = state.view.borrow().clone();
    if labels.is_empty() {
        return Json(&*snapshot).into_response();
    }
    let mut filtered = (*snapshot).clone();
    filtered.conditions.retain(|condition| {
        labels.iter().all(|(key, wanted)| {
            wanted.matches(condition.labels.as_ref().and_then(|labels| labels.get(key)))
        })
    });
    Json(filtered).into_response()
}

/// `Sec-WebSocket-Protocol: bearer, <トークン>` を `Authorization` に移す（モジュール doc
/// 「ブラウザのトークン」）。`Authorization` がある要求・この形でない要求はそのまま。
async fn bearer_from_subprotocol(mut req: Request, next: Next) -> Response {
    if req.uri().path() == STREAM_PATH && !req.headers().contains_key(header::AUTHORIZATION) {
        if let Some(token) = protocol_token(req.headers()) {
            if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
                req.headers_mut().insert(header::AUTHORIZATION, value);
                req.headers_mut()
                    .insert("x-banto-client", HeaderValue::from_static("banto"));
            }
        }
    }
    next.run(req).await
}

fn protocol_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::SEC_WEBSOCKET_PROTOCOL)?.to_str().ok()?;
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    match parts.as_slice() {
        ["bearer", token] if !token.is_empty() => Some((*token).to_owned()),
        _ => None,
    }
}

async fn stream(
    ws: WebSocketUpgrade,
    State(state): State<AlarmsState>,
    headers: HeaderMap,
) -> Response {
    // 認証の層を通っているのでトークンはある（無ければ確かめ直しで閉じる）。
    let token = auth::request_token(&headers);
    // `bearer` を出した相手にだけ返す（axum は相手が出したときだけ選ぶ。Hub と同じ）。
    ws.protocols(["bearer"])
        .on_upgrade(move |socket| run_stream(socket, state, token))
}

async fn run_stream(mut socket: WebSocket, state: AlarmsState, token: Option<String>) {
    // 受け手を先に作ってから snapshot を読む（モジュール doc「連番と受け手の規則」）。
    let mut updates = state.updates.subscribe();
    let snapshot = state.view.borrow().clone();
    let mut last_seq = snapshot.seq;
    let mut last_version = snapshot.version;
    if send(&mut socket, &Outgoing::Snapshot(&snapshot))
        .await
        .is_err()
    {
        return;
    }
    drop(snapshot);

    let mut shutdown = state.shutdown.clone();
    let start = tokio::time::Instant::now();
    let mut ping = tokio::time::interval_at(start + PING_EVERY, PING_EVERY);
    let mut recheck = tokio::time::interval_at(start + RECHECK_EVERY, RECHECK_EVERY);
    loop {
        tokio::select! {
            received = updates.recv() => {
                let sent = match next_step(received, &mut last_seq, &mut last_version) {
                    Step::Send(Update::Change(change)) => {
                        // 長さを見るための直列化をそのまま送る。
                        match serde_json::to_string(&Outgoing::Change(&change)) {
                            Ok(text) if text.len() > MAX_STREAM_MESSAGE_BYTES => {
                                resync(&mut socket, "too_large").await;
                                return;
                            }
                            Ok(text) => {
                                send_message(&mut socket, Message::Text(text.into())).await
                            }
                            Err(_) => Err(SendFailed),
                        }
                    }
                    Step::Send(Update::Status(status)) => {
                        send(&mut socket, &Outgoing::Status(&status)).await
                    }
                    Step::Skip => Ok(()),
                    Step::Resync(reason) => {
                        resync(&mut socket, reason).await;
                        return;
                    }
                    Step::Closed => {
                        close(&mut socket, CLOSE_GOING_AWAY, "engine stopped").await;
                        return;
                    }
                };
                if sent.is_err() {
                    return;
                }
            }
            incoming = socket.recv() => match incoming {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                // 受け手からの通知は無い（ping への pong は axum が返す）。
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                if send_message(&mut socket, Message::Ping(Vec::new().into())).await.is_err() {
                    return;
                }
            }
            _ = recheck.tick() => {
                let allowed = match &token {
                    Some(token) => auth::still_allowed(&state.auth, token, AlarmPermission::Read).await,
                    None => false,
                };
                if !allowed {
                    close(&mut socket, CLOSE_UNAUTHORIZED, "unauthorized").await;
                    return;
                }
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    close(&mut socket, CLOSE_GOING_AWAY, "shutting down").await;
                    return;
                }
            }
        }
    }
}

/// 取り直しを知らせて 1013 で閉じる。
async fn resync(socket: &mut WebSocket, reason: &'static str) {
    if send(socket, &Outgoing::Resync { reason }).await.is_ok() {
        close(socket, CLOSE_RESYNC, reason).await;
    }
}

/// 送れない・[`SEND_TIMEOUT`] を超えた。
struct SendFailed;

async fn send(socket: &mut WebSocket, message: &Outgoing<'_>) -> Result<(), SendFailed> {
    let text = serde_json::to_string(message).map_err(|_| SendFailed)?;
    send_message(socket, Message::Text(text.into())).await
}

async fn send_message(socket: &mut WebSocket, message: Message) -> Result<(), SendFailed> {
    match tokio::time::timeout(SEND_TIMEOUT, socket.send(message)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(SendFailed),
    }
}

/// close フレームを送った後、相手の Close が来るか [`CLOSE_WAIT`] が過ぎるまで受信を読み捨てる。
/// 未読の受信データを残したままソケットを落とすと FIN でなく RST になり、Windows のクライアントは
/// 届いた close フレームを捨てる（implementation-checklist §5）。送れなかったときはすぐ返る。
async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let sent = send_message(
        socket,
        Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })),
    )
    .await;
    if sent.is_err() {
        return;
    }
    let _ = tokio::time::timeout(CLOSE_WAIT, async {
        loop {
            match socket.recv().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(seq: u64) -> Update {
        change_v(seq, seq)
    }

    fn change_v(seq: u64, version: u64) -> Update {
        Update::Change(Arc::new(Change {
            generation: 1,
            session_id: "s".into(),
            seq,
            version,
            engine: EngineStatus::not_applied(),
            conditions: Vec::new(),
            removed: Vec::new(),
            events: Vec::new(),
            applied: None,
        }))
    }

    fn status(seq: u64, version: u64) -> Update {
        Update::Status(Arc::new(StatusUpdate {
            generation: 1,
            session_id: "s".into(),
            seq,
            version,
            engine: EngineStatus::not_applied(),
        }))
    }

    #[test]
    fn changes_in_the_snapshot_are_skipped_and_later_ones_are_sent_in_order() {
        // snapshot は seq=5・version=5。
        let (mut last, mut ver) = (5, 5);
        assert!(matches!(
            next_step(Ok(change(4)), &mut last, &mut ver),
            Step::Skip
        ));
        assert!(matches!(
            next_step(Ok(change(5)), &mut last, &mut ver),
            Step::Skip
        ));
        assert!(matches!(
            next_step(Ok(change(6)), &mut last, &mut ver),
            Step::Send(_)
        ));
        assert_eq!((last, ver), (6, 6));
        assert!(matches!(
            next_step(Ok(status(5, 5)), &mut last, &mut ver),
            Step::Skip
        ));
        // 飛んだら取り直させる（当てない）。
        let (mut gapped, mut gver) = (6, 6);
        assert!(matches!(
            next_step(Ok(change(8)), &mut gapped, &mut gver),
            Step::Resync("gap")
        ));
        assert_eq!((gapped, gver), (6, 6));
        // 同じ版の status は反映済みなので送らない。新しい版なら送る。
        assert!(matches!(
            next_step(Ok(status(6, 6)), &mut last, &mut ver),
            Step::Skip
        ));
        assert!(matches!(
            next_step(Ok(status(6, 7)), &mut last, &mut ver),
            Step::Send(_)
        ));
        assert_eq!((last, ver), (6, 7));
    }

    #[test]
    fn a_stale_status_in_the_same_seq_does_not_roll_back_a_newer_snapshot() {
        // 同じ seq=3 で、status が版 1（異常なし）→ 2（異常あり）→ 3 と変わった。
        // 受け手は版 1 の通知が待ち行列にある状態で、版 2 の snapshot を読んだ。
        let (mut last, mut ver) = (3, 2);
        assert!(matches!(
            next_step(Ok(status(3, 1)), &mut last, &mut ver),
            Step::Skip
        ));
        assert!(matches!(
            next_step(Ok(status(3, 2)), &mut last, &mut ver),
            Step::Skip
        ));
        assert!(matches!(
            next_step(Ok(status(3, 3)), &mut last, &mut ver),
            Step::Send(_)
        ));
        assert_eq!(ver, 3);
        // change は版が飛んでも seq の規則で送り、版を追いつかせる。
        assert!(matches!(
            next_step(Ok(change_v(4, 6)), &mut last, &mut ver),
            Step::Send(_)
        ));
        assert_eq!((last, ver), (4, 6));
    }

    #[test]
    fn a_lagging_receiver_is_told_to_resync_and_a_stopped_engine_closes() {
        let (mut last, mut ver) = (0, 0);
        assert!(matches!(
            next_step(Err(RecvError::Lagged(3)), &mut last, &mut ver),
            Step::Resync("lagged")
        ));
        assert!(matches!(
            next_step(Err(RecvError::Closed), &mut last, &mut ver),
            Step::Closed
        ));
    }

    #[tokio::test]
    async fn a_receiver_that_does_not_read_lags_without_blocking_the_sender() {
        let (tx, mut rx) = broadcast::channel::<Update>(crate::runtime::UPDATES_CAPACITY);
        for seq in 1..=(crate::runtime::UPDATES_CAPACITY as u64 + 10) {
            let _ = tx.send(change(seq));
        }
        let (mut last, mut ver) = (0, 0);
        assert!(matches!(
            next_step(rx.recv().await, &mut last, &mut ver),
            Step::Resync("lagged")
        ));
    }

    #[test]
    fn the_subprotocol_token_is_taken_only_from_the_bearer_pair() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("bearer, abc"),
        );
        assert_eq!(protocol_token(&headers).as_deref(), Some("abc"));
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("chat, abc"),
        );
        assert_eq!(protocol_token(&headers), None);
        headers.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("bearer"),
        );
        assert_eq!(protocol_token(&headers), None);
    }
}
