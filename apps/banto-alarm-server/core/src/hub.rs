//! Hub の購読を判定の入力の口へつなぐ（設計 §3.2・§3.3、#1439 P3b）。
//!
//! ## 形
//!
//! `banto-tagclient` の購読（[`HubLink::tagclient`]）→ 橋が見る形 [`HubFeedState`] →
//! 橋（[`spawn_bridge`]）→ [`AlarmInput`] → [`crate::runtime`] の入力の口。
//! 試験は [`HubLink::new`] で [`HubFeedState`] の watch と [`HubIdProbe`] を差し替える
//! （tagclient の状態の型は crate の外で作れないため、橋は自前の形だけを見る）。
//!
//! ## 購読するタグ
//!
//! 定義が参照するタグ（`external_name`）だけ。`binding_key` も同じ名前にする。
//!
//! ## 定義の適用（P5a、設計 §6「P5a で決めたこと」）
//!
//! 判定の task は適用を確定するたびに、判定する定義を watch（[`crate::runtime::SpecsWatch`]）
//! に出す。
//!
//! - **購読の世代が変わったら購読を作り直す**（[`spawn_supervisor`]）。判定の task は参照する
//!   タグの集まりを変える適用を確定する step で購読の世代を進め、Engine を未接続にし、前の
//!   世代の値・通信の状態を捨てる（[`crate::runtime`] のモジュール doc「購読の世代」）。
//!   watch には（世代, 定義）が出る。`banto-tagclient` には購読するタグを差し替える口が
//!   無いので、見張りは前の橋と購読を閉じてから新しいタグで購読を始め、新しい世代の橋を
//!   動かす。橋は値・通信の状態に自分の世代を付けて送るので、前の橋が閉じ終えるまでに送る
//!   `Live` や値は判定の task が捨てる（確定から閉じ終えるまでの間にも前の購読の値で判定
//!   しない。PR #1490 のオーナーのレビュー）。新しい橋は最初から始める（`hub_id` を照合
//!   し直し、照合できたら Live と今の値を全部入れる）ので、`hub_id` の照合・照合し直し
//!   （`reconciling`）の規則は新しいタグにもそのまま効く。作り直しの間は未接続（Engine
//!   単位の評価不能の始まりと終わりのイベントが 1 組増える）。見張りが動き出す前に世代が
//!   進んでいれば（起動の直後の適用）、最初に作り直す。
//!   参照するタグが無くなったら購読しない。
//! - **タグが同じなら（世代は変わらない）作り直さず、橋が今の値を同じ世代で全部入れ直す**。定義の変更で初期値待ちから
//!   始め直した condition（発報極性・遅延・ACK の種類を変えた・足した）は、値が変わらない
//!   かぎり tagclient が値を配らないので、入れ直さないと判定が始まらないため。値の変え方
//!   （0/1 の整数を bool にするか）も新しい定義で決め直す。
//!
//! ## 値の変え方（§3.2）
//!
//! - catalog で解決できない名前 → `resolved: false`（condition 単位の未解決）。
//! - 品質は good・stale・bad。知らない品質は bad（良い値として扱わない）。
//! - 型が `bit` の値は 0 → `false`・1 → `true`。0/1 の整数（`i16`〜`u64`）は、そのタグを
//!   使う定義が全部警報ビットのときだけ bool にする（設計 §3.2「bool または 0/1 の整数」。
//!   上下限の定義もあるタグは数のまま）。ほかは数（警報ビットの定義には型不一致になる）。
//! - ワードのビットの定義（`source.bit`、#1620）があるタグは数のまま渡し、ビットは
//!   `banto-alarm` が取り出す。型の幅は catalog の型から付ける（`i16`・`u16` は 16、
//!   `i32`・`u32` は 32。ほかは無し）。
//! - Hub の `t` は観測の時刻（参考の列）。
//!
//! ## `hub_id` の照合（§3.3）
//!
//! 購読が `Live`・`Unbound` になるたびに（tagclient の世代ごと）、別の REST の口で
//! `GET /api/v1/status` を読み、`hub_id` が設定と同じときだけ値を入れる。違う、または
//! 返さない（`None`。#1295 より前の Hub）ときは値を入れず、Engine 単位の評価不能
//! 「別の Hub」（[`HubConnection::HubMismatch`]）にする。`None` も断るのは、警報は
//! 「同じ Hub と確かめられたときだけ判定する」側に倒すため。status を読めなければ
//! 未接続のまま [`PROBE_RETRY`] ごとに読み直す。status と WebSocket は別の接続なので、
//! その間に Hub が入れ替わることは防げない（次の再接続で確かめ直す）。
//! 応答を待つ間に購読が切れた・次の世代になったときは、照合した世代の値を入れない。
//! 応答の後に watch を読み直し、同じ世代がまだ `Up` のときだけその世代の最新の値を
//! 入れる（捨てられた購読の値で発報・復帰を保存しない）。
//!
//! ## 通信断と再接続（§3.2）
//!
//! - `Live`・`Unbound` 以外（再接続待ち・認証の拒否・停止など）→ 未接続
//!   （[`HubConnection::Disconnected`]）。Engine は直前の状態を持つ（P3a）。
//!   tagclient は ping の途絶も普通の切断（`Transport`）として返すので、
//!   [`HubConnection::ReceiveLost`] は使わない。
//! - 結び直し（`Rebinding`、Hub の設定の変更）は直前のまま（値が止まるだけ）。
//! - 照合が済んだら [`HubConnection::Live`] を入れ（Engine は全 condition を初期値待ちに
//!   戻す）、今の値（その世代のスナップショット）を全部入れ直す。以後は値が変わったタグ
//!   だけを入れる。
//! - tagclient の状態は watch なので、短い切断を見落として次の世代の `Live` だけが
//!   見えることがある。結び直し（次の世代）と同じに扱い、照合を待つ前に未接続を入れて
//!   前の世代の待ちを消し（初期値待ちに戻す）、照合が済んだら Live と今の値を全部入れ直す
//!   （PR #1484 の Codex の指摘。照合の間に古い待ちが満了して、新しいスナップショットと
//!   食い違う発生・復帰を保存しないため）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use banto_alarm::{ConditionSpec, Quality, Source, TagValue};
use banto_tagclient::{
    BindingRequest, Endpoint, PinnedHubTls, RestClient, SecretApiKey, TagClientConnectionState,
    TagClientHandle, TagClientState, ValueQuality,
};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::api::HubLinkStatus;
use crate::config::HubConfig;
use crate::runtime::{AlarmInput, HubConnection, HubValue, InputSender, SpecsWatch};

/// REST の 1 回の上限（catalog・スナップショット・status）。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// status（`hub_id`）を読めなかったとき、読み直すまでの間。
pub const PROBE_RETRY: Duration = Duration::from_secs(2);

/// 1 つのタグの今の値（橋が見る形）。
#[derive(Debug, Clone, PartialEq)]
pub struct TagReading {
    /// `external_name`。
    pub tag: String,
    /// catalog で解決できたか。
    pub resolved: bool,
    /// catalog の型（`bit`・`i16`・`f64` など）。解決できなければ空。
    pub data_type: String,
    pub v: Option<f64>,
    pub quality: Quality,
    /// Hub の値の時刻（ms）。
    pub t: Option<i64>,
}

impl TagReading {
    /// catalog で解決できない名前。
    pub fn unresolved(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            resolved: false,
            data_type: String::new(),
            v: None,
            quality: Quality::Good,
            t: None,
        }
    }
}

/// 購読の様子（橋が見る形。モジュール doc「通信断と再接続」）。
#[derive(Debug, Clone, PartialEq)]
pub enum HubFeed {
    /// `Live`・`Unbound`: 世代と、購読したタグ全部の今の値。
    Up {
        generation: u64,
        readings: Vec<TagReading>,
    },
    /// 結び直し中（直前のまま）。
    Rebinding,
    /// それ以外（未接続）。
    Down,
}

/// 購読の様子と、status に出す接続の名前・理由。
#[derive(Debug, Clone, PartialEq)]
pub struct HubFeedState {
    pub connection: String,
    pub last_error: Option<String>,
    pub feed: HubFeed,
}

impl HubFeedState {
    /// まだつないでいない。
    pub fn stopped() -> Self {
        Self {
            connection: TagClientConnectionState::Stopped.to_string(),
            last_error: None,
            feed: HubFeed::Down,
        }
    }
}

/// つないだ Hub の `hub_id` を読む口（`GET /api/v1/status`）。
pub trait HubIdProbe: Send + Sync + 'static {
    /// `Ok(None)` は Hub が `hub_id` を返さない。`Err` は読めない（理由の文）。
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>>;
}

impl HubIdProbe for RestClient {
    fn hub_id(&self) -> Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send + '_>> {
        Box::pin(async move {
            self.fetch_status()
                .await
                .map(|status| status.hub_id)
                .map_err(|err| err.kind().as_str().to_owned())
        })
    }
}

/// tagclient の購読（止めるときに閉じる物）。
struct TagClientParts {
    handle: TagClientHandle,
    adapter: JoinHandle<()>,
}

/// 橋がつなぐ購読。
pub struct HubLink {
    feed: watch::Receiver<HubFeedState>,
    probe: Arc<dyn HubIdProbe>,
    tagclient: Option<TagClientParts>,
}

impl std::fmt::Debug for HubLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubLink")
            .field("feed", &*self.feed.borrow())
            .finish_non_exhaustive()
    }
}

/// 購読を始められない（設定の形の誤り。`Config::validate` で先に断っている）。
#[derive(Debug, thiserror::Error)]
#[error("Hub の購読を始められません: {0}")]
pub struct HubLinkError(String);

impl HubLink {
    /// 差し替えた購読（試験）。
    pub fn new(feed: watch::Receiver<HubFeedState>, probe: Arc<dyn HubIdProbe>) -> Self {
        Self {
            feed,
            probe,
            tagclient: None,
        }
    }

    /// 差し替えた購読（[`HubLink::new`]）なら同じ watch と照合の口を持つ写しを作る
    /// （購読の作り直しの試験。`banto-tagclient` の購読は写せないので `None`）。
    pub fn try_clone(&self) -> Option<Self> {
        self.tagclient.is_none().then(|| Self {
            feed: self.feed.clone(),
            probe: self.probe.clone(),
            tagclient: None,
        })
    }

    /// `banto-tagclient` で `tags` を購読する（tokio の上で呼ぶ）。
    pub fn tagclient(config: &HubConfig, tags: &BTreeSet<String>) -> Result<Self, HubLinkError> {
        let stream = rest_client(config)?;
        let probe = rest_client(config)?;
        let requests = tags
            .iter()
            .map(|tag| BindingRequest {
                binding_key: tag.clone(),
                external_name: tag.clone(),
            })
            .collect();
        let handle = stream
            .start(requests)
            .map_err(|err| HubLinkError(err.kind().as_str().to_owned()))?;
        let mut state = handle.state_watch();
        let tags: Vec<String> = tags.iter().cloned().collect();
        let mut types = TypeCache::default();
        let first = state.borrow_and_update().clone();
        let (tx, feed) = watch::channel(types.convert(&first, &tags));
        let adapter = tokio::spawn(async move {
            while state.changed().await.is_ok() {
                let next = state.borrow_and_update().clone();
                tx.send_replace(types.convert(&next, &tags));
            }
        });
        Ok(Self {
            feed,
            probe: Arc::new(probe),
            tagclient: Some(TagClientParts { handle, adapter }),
        })
    }

    /// 購読を閉じる。
    pub async fn shutdown(self) {
        if let Some(parts) = self.tagclient {
            if let Err(err) = parts.handle.shutdown().await {
                eprintln!(
                    "banto-alarm-server: Hub の購読を閉じるときに失敗しました: {}",
                    err.kind().as_str()
                );
            }
            parts.adapter.abort();
            let _ = parts.adapter.await;
        }
    }
}

fn rest_client(config: &HubConfig) -> Result<RestClient, HubLinkError> {
    let fail = |err: banto_tagclient::Error| HubLinkError(err.kind().as_str().to_owned());
    let endpoint = Endpoint::new(&config.url).map_err(fail)?;
    let secret = SecretApiKey::new(config.api_key.clone()).map_err(fail)?;
    if config.tls_pinned_certs.is_empty() {
        RestClient::with_request_timeout(endpoint, secret, REQUEST_TIMEOUT).map_err(fail)
    } else {
        let pins = PinnedHubTls::from_pem(&config.tls_pinned_certs).map_err(fail)?;
        RestClient::with_pinned_tls(endpoint, secret, REQUEST_TIMEOUT, pins).map_err(fail)
    }
}

/// 世代ごとの catalog の型（値が変わるたびに catalog を舐めないため）。
#[derive(Default)]
struct TypeCache {
    generation: Option<u64>,
    types: HashMap<String, String>,
}

impl TypeCache {
    fn convert(&mut self, state: &TagClientState, tags: &[String]) -> HubFeedState {
        let connection = state.connection_state();
        let feed = match (connection, state.snapshot()) {
            (
                TagClientConnectionState::Live | TagClientConnectionState::Unbound,
                Some(snapshot),
            ) => {
                if self.generation != Some(snapshot.generation) {
                    let wanted: BTreeSet<&str> = tags.iter().map(String::as_str).collect();
                    self.types = snapshot
                        .catalog
                        .tags
                        .iter()
                        .filter(|tag| wanted.contains(tag.external_name.as_str()))
                        .map(|tag| (tag.external_name.clone(), tag.data_type.clone()))
                        .collect();
                    self.generation = Some(snapshot.generation);
                }
                let resolved: BTreeSet<&str> = snapshot
                    .resolution
                    .resolved
                    .iter()
                    .map(|binding| binding.external_name.as_str())
                    .collect();
                let values: HashMap<&str, &banto_tagclient::ValueEntry> = snapshot
                    .values
                    .as_deref()
                    .map(|values| {
                        values
                            .values
                            .iter()
                            .map(|entry| (entry.tag.as_str(), entry))
                            .collect()
                    })
                    .unwrap_or_default();
                let readings = tags
                    .iter()
                    .map(|tag| {
                        if !resolved.contains(tag.as_str()) {
                            return TagReading::unresolved(tag.clone());
                        }
                        let entry = values.get(tag.as_str());
                        TagReading {
                            tag: tag.clone(),
                            resolved: true,
                            data_type: self.types.get(tag).cloned().unwrap_or_default(),
                            v: entry.and_then(|entry| entry.v),
                            quality: entry.map_or(Quality::Good, |entry| quality(&entry.q)),
                            t: entry.map(|entry| entry.t),
                        }
                    })
                    .collect();
                HubFeed::Up {
                    generation: snapshot.generation,
                    readings,
                }
            }
            (TagClientConnectionState::Rebinding, _) => HubFeed::Rebinding,
            _ => HubFeed::Down,
        };
        HubFeedState {
            connection: connection.to_string(),
            last_error: state.last_error().map(|kind| kind.as_str().to_owned()),
            feed,
        }
    }
}

fn quality(q: &ValueQuality) -> Quality {
    match q {
        ValueQuality::Good => Quality::Good,
        ValueQuality::Stale => Quality::Stale,
        // 知らない品質は良い値として扱わない。
        ValueQuality::Bad | ValueQuality::Unknown(_) => Quality::Bad,
    }
}

/// 定義が参照するタグ。
pub fn referenced_tags(specs: &BTreeMap<String, ConditionSpec>) -> BTreeSet<String> {
    specs
        .values()
        .map(|spec| spec.source.tag().to_owned())
        .collect()
}

/// 使う定義が全部、ビット番号の無い警報ビットのタグ（0/1 の整数を bool にしてよいタグ）。
/// ビット番号ありとなしの混在は適用の検査で断る（[`crate::definitions::parse_definitions`]）。
/// ここで混在を数のまま渡すのは、守りの二重化。
pub fn bit_only_tags(specs: &BTreeMap<String, ConditionSpec>) -> BTreeSet<String> {
    let mut bit = BTreeSet::new();
    let mut other = BTreeSet::new();
    for spec in specs.values() {
        match &spec.source {
            Source::Bit { tag, bit: None, .. } => bit.insert(tag.clone()),
            // ワードのビットは数から取り出すので、値 0・1 でも bool にしない。
            Source::Bit { tag, .. } | Source::Threshold { tag, .. } => other.insert(tag.clone()),
        };
    }
    bit.difference(&other).cloned().collect()
}

const INTEGER_TYPES: [&str; 6] = ["i16", "u16", "i32", "u32", "i64", "u64"];

/// ワードのビットを判定できる型の幅。64 ビットは値を f64 で運び正確でないため外す。
fn int_bits(data_type: &str) -> Option<u8> {
    match data_type {
        "i16" | "u16" => Some(16),
        "i32" | "u32" => Some(32),
        _ => None,
    }
}

/// 1 つの値を判定の入力に変える（モジュール doc「値の変え方」）。
pub fn to_hub_value(reading: &TagReading, bit_only: &BTreeSet<String>) -> HubValue {
    let value = reading.v.map(|v| {
        let bool_ok = reading.data_type == "bit"
            || (INTEGER_TYPES.contains(&reading.data_type.as_str())
                && bit_only.contains(&reading.tag));
        if bool_ok && v == 0.0 {
            TagValue::Bool(false)
        } else if bool_ok && v == 1.0 {
            TagValue::Bool(true)
        } else {
            TagValue::Number(v)
        }
    });
    HubValue {
        tag: reading.tag.clone(),
        value: if reading.resolved { value } else { None },
        quality: reading.quality,
        int_bits: int_bits(&reading.data_type),
        source_timestamp_ms: if reading.resolved { reading.t } else { None },
        resolved: reading.resolved,
    }
}

/// 購読を作る口: 参照するタグの集まりから [`HubLink`] を作る（モジュール doc「定義の適用」）。
pub type HubLinkFactory =
    Arc<dyn Fn(&BTreeSet<String>) -> Result<HubLink, HubLinkError> + Send + Sync>;

/// 設定の `[hub]` の Hub を `banto-tagclient` で購読する口。
pub fn tagclient_factory(config: HubConfig) -> HubLinkFactory {
    Arc::new(move |tags| HubLink::tagclient(&config, tags))
}

/// 差し替えた購読（[`HubLink::new`]）を作り直しのたびに写す口（試験）。
pub fn clone_factory(link: HubLink) -> HubLinkFactory {
    Arc::new(move |_tags| {
        link.try_clone()
            .ok_or_else(|| HubLinkError("tagclient の購読は写せません".into()))
    })
}

/// 動いている購読の見張り（[`spawn_supervisor`]）。
pub struct RunningSupervisor {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for RunningSupervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningSupervisor").finish_non_exhaustive()
    }
}

impl RunningSupervisor {
    /// 止めて、動いている橋と購読を閉じる。
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

/// 判定する定義の watch を見て、購読の世代が変わったら購読と橋を作り直す（モジュール doc
/// 「定義の適用」）。`first` は起動のときに作った購読（タグが無ければ `None`）、
/// `first_subscription` はそのときに読んだ購読の世代。見張りが動き出す前に世代が進んで
/// いれば（適用が先に処理された）、最初に作り直す（PR #1490 の Codex の指摘）。
pub fn spawn_supervisor(
    factory: HubLinkFactory,
    first: Option<HubLink>,
    first_subscription: u64,
    expected_hub_id: String,
    mut specs: SpecsWatch,
    input: InputSender,
    status: Arc<watch::Sender<Option<HubLinkStatus>>>,
) -> RunningSupervisor {
    let (stop, mut stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        // 橋に渡す受け手（橋は始めに今の定義を読む）。
        let bridge_specs = specs.clone();
        let start = |link: HubLink, subscription: u64| {
            spawn_bridge(
                link,
                subscription,
                expected_hub_id.clone(),
                bridge_specs.clone(),
                input.clone(),
                status.clone(),
            )
        };
        let mut subscription = first_subscription;
        let mut bridge = first.map(|link| start(link, subscription));
        loop {
            let latest = specs.borrow_and_update().clone();
            if latest.subscription != subscription {
                // 購読の世代が変わった（判定の task は切り替えた時点で未接続にし、前の世代の
                // 入力を捨てている）。前の橋と購読を閉じ、新しいタグで購読を始める。新しい
                // 橋は最初から始める（`hub_id` を照合し直し、照合できたら新しい世代の Live と
                // 今の値を全部入れる）。閉じ終えるまでに前の橋が送る物は判定の task が捨てる
                // ので、ここで未接続を当てる必要は無い。
                subscription = latest.subscription;
                if let Some(old) = bridge.take() {
                    old.shutdown().await;
                }
                status.send_replace(None);
                let tags = referenced_tags(&latest.specs);
                if !tags.is_empty() {
                    match factory(&tags) {
                        Ok(link) => bridge = Some(start(link, subscription)),
                        Err(err) => eprintln!("banto-alarm-server: {err}"),
                    }
                }
                // 閉じる間にまた変わったかもしれないので読み直す。
                continue;
            }
            tokio::select! {
                _ = &mut stopped => break,
                changed = specs.changed() => {
                    if changed.is_err() {
                        break; // 判定の task が止まった
                    }
                    // 世代が同じなら橋が今の値を入れ直す。
                }
            }
        }
        if let Some(bridge) = bridge {
            bridge.shutdown().await;
        }
    });
    RunningSupervisor { stop, task }
}

/// 動いている橋。[`RunningBridge::shutdown`] で止めて購読を閉じる。
pub struct RunningBridge {
    stop: oneshot::Sender<()>,
    task: JoinHandle<HubLink>,
}

impl std::fmt::Debug for RunningBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningBridge").finish_non_exhaustive()
    }
}

impl RunningBridge {
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        if let Ok(link) = self.task.await {
            link.shutdown().await;
        }
    }
}

/// 橋を動かす（モジュール doc）。`status` に購読の様子を出す。
/// `subscription` はこの購読の世代（値・通信の状態に付ける）。`specs` は判定の task の定義の
/// watch（モジュール doc「定義の適用」。同じ世代のまま変わったら今の値を全部入れ直し、
/// 世代が変わったら止まる）。
pub fn spawn_bridge(
    link: HubLink,
    subscription: u64,
    expected_hub_id: String,
    mut specs: SpecsWatch,
    input: InputSender,
    status: Arc<watch::Sender<Option<HubLinkStatus>>>,
) -> RunningBridge {
    let (stop, mut stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let bit_only = bit_only_tags(&specs.borrow_and_update().specs);
        let mut bridge = Bridge {
            subscription,
            expected: expected_hub_id,
            bit_only,
            input,
            sent_connection: None,
            checked: None,
            observed: None,
            probe_error: None,
            sent_values: HashMap::new(),
        };
        let mut feed = link.feed.clone();
        loop {
            let state = feed.borrow_and_update().clone();
            let retry = match bridge.step(&state, &feed, link.probe.as_ref()).await {
                Ok(retry) => retry,
                Err(()) => break, // 判定の task が止まった
            };
            status.send_replace(Some(bridge.status(&state)));
            tokio::select! {
                _ = &mut stopped => break,
                changed = feed.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                changed = specs.changed() => {
                    if changed.is_err() {
                        break; // 判定の task が止まった
                    }
                    let latest = specs.borrow_and_update().clone();
                    if latest.subscription != bridge.subscription {
                        break; // 前の世代の購読（見張りが閉じる。送っても捨てられる）
                    }
                    // 定義が変わった: 値の変え方を決め直し、今の値を全部入れ直す。
                    bridge.bit_only = bit_only_tags(&latest.specs);
                    bridge.sent_values.clear();
                }
                () = async {
                    match retry {
                        Some(after) => tokio::time::sleep(after).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
        link
    });
    RunningBridge { stop, task }
}

/// 橋の覚え。
struct Bridge {
    /// この購読の世代（送る値・通信の状態に付ける）。
    subscription: u64,
    expected: String,
    bit_only: BTreeSet<String>,
    input: InputSender,
    /// 最後に入れた通信の状態。
    sent_connection: Option<HubConnection>,
    /// `hub_id` を確かめた世代と、合っていたか。
    checked: Option<(u64, bool)>,
    observed: Option<String>,
    probe_error: Option<String>,
    /// 今の接続で入れた値（同じなら入れ直さない）。
    sent_values: HashMap<String, HubValue>,
}

impl Bridge {
    /// 1 つの様子を当てる。`Ok(Some(間))` はその間の後に読み直す。
    ///
    /// `feed` は照合（`hub_id` の応答）を待つ間に購読が変わっていないかを読み直すため。
    /// ここでは既読にしないので、変わっていれば呼び手の `changed()` がすぐ返り、最新の
    /// 様子を当て直す。
    async fn step(
        &mut self,
        state: &HubFeedState,
        feed: &watch::Receiver<HubFeedState>,
        probe: &dyn HubIdProbe,
    ) -> Result<Option<Duration>, ()> {
        match &state.feed {
            HubFeed::Down => {
                self.checked = None;
                self.connection(HubConnection::Disconnected).await?;
            }
            HubFeed::Rebinding => {}
            HubFeed::Up {
                generation,
                readings,
            } => {
                // 照合を待つ間に読み直した最新の様子（`readings` がここを指すことがある）。
                let latest: HubFeedState;
                let mut readings = readings;
                if self.checked.map(|(checked, _)| checked) != Some(*generation) {
                    // 次の世代（短い切断を見落とした・結び直し）: 照合を待つ前に未接続を
                    // 入れ、前の世代の値で始まった待ちを消して初期値待ちに戻す。Live のまま
                    // だと、照合の間に古い待ちが満了して新しいスナップショットと食い違う
                    // 発生・復帰を保存しうる（PR #1484 の Codex の指摘）。照合が済めば Live
                    // を入れ直し、照合し直し（`reconciling`）から始まる。
                    if self.sent_connection == Some(HubConnection::Live) {
                        self.connection(HubConnection::Disconnected).await?;
                    }
                    match probe.hub_id().await {
                        Ok(observed) => {
                            let matches = observed.as_deref() == Some(self.expected.as_str());
                            if !matches {
                                eprintln!(
                                    "banto-alarm-server: つないだ Hub の hub_id（{}）が設定（{}）と違うので判定しません",
                                    observed.as_deref().unwrap_or("なし"),
                                    self.expected
                                );
                            }
                            self.observed = observed;
                            self.probe_error = None;
                            // 応答を待つ間に購読が切れた・次の世代になったかもしれない。
                            // 照合した世代がまだ有効なときだけ、その世代の最新の値を入れる。
                            // そうでなければ何も入れず、最新の様子（未接続なら未接続、
                            // 次の世代なら照合し直し）を呼び手に当て直させる。捨てられた
                            // 購読の値で発報・復帰を保存しないため（PR #1484 のレビュー）。
                            latest = feed.borrow().clone();
                            match &latest.feed {
                                HubFeed::Up {
                                    generation: now,
                                    readings: now_readings,
                                } if now == generation => readings = now_readings,
                                _ => {
                                    self.checked = None;
                                    return Ok(None);
                                }
                            }
                            self.checked = Some((*generation, matches));
                            // 照合し直す世代: 今の値を全部入れ直す。
                            self.sent_values.clear();
                        }
                        Err(err) => {
                            self.probe_error = Some(err);
                            self.checked = None;
                            self.connection(HubConnection::Disconnected).await?;
                            return Ok(Some(PROBE_RETRY));
                        }
                    }
                }
                match self.checked {
                    Some((_, false)) => self.connection(HubConnection::HubMismatch).await?,
                    Some((_, true)) => {
                        self.connection(HubConnection::Live).await?;
                        for reading in readings {
                            let value = to_hub_value(reading, &self.bit_only);
                            if self.sent_values.get(&value.tag) == Some(&value) {
                                continue;
                            }
                            self.input
                                .send(AlarmInput::value(self.subscription, value.clone()))
                                .await
                                .map_err(|_| ())?;
                            self.sent_values.insert(value.tag.clone(), value);
                        }
                    }
                    None => {}
                }
            }
        }
        Ok(None)
    }

    async fn connection(&mut self, connection: HubConnection) -> Result<(), ()> {
        if self.sent_connection == Some(connection) {
            return Ok(());
        }
        self.input
            .send(AlarmInput::connection(self.subscription, connection))
            .await
            .map_err(|_| ())?;
        self.sent_connection = Some(connection);
        // つながり直したら今の値を全部入れ直す（Engine は初期値待ちに戻る）。
        self.sent_values.clear();
        Ok(())
    }

    fn status(&self, state: &HubFeedState) -> HubLinkStatus {
        HubLinkStatus {
            connection: state.connection.clone(),
            last_error: self
                .probe_error
                .as_ref()
                .map(|err| format!("hub_id を読めません: {err}"))
                .or_else(|| state.last_error.clone()),
            observed_hub_id: self.observed.clone(),
            hub_id_matches: self.checked.map(|(_, matches)| matches),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(data_type: &str, v: Option<f64>) -> TagReading {
        TagReading {
            tag: "T".into(),
            resolved: true,
            data_type: data_type.into(),
            v,
            quality: Quality::Good,
            t: Some(5),
        }
    }

    #[test]
    fn bits_and_0_1_integers_of_bit_only_tags_become_bool() {
        let bit_only = BTreeSet::from(["T".to_owned()]);
        let none = BTreeSet::new();
        let value = |r: &TagReading, set| to_hub_value(r, set).value;
        assert_eq!(
            value(&reading("bit", Some(1.0)), &none),
            Some(TagValue::Bool(true))
        );
        assert_eq!(
            value(&reading("bit", Some(0.0)), &none),
            Some(TagValue::Bool(false))
        );
        assert_eq!(
            value(&reading("u16", Some(1.0)), &bit_only),
            Some(TagValue::Bool(true))
        );
        assert_eq!(
            value(&reading("u16", Some(1.0)), &none),
            Some(TagValue::Number(1.0)),
            "上下限の定義もあるタグは数のまま"
        );
        assert_eq!(
            value(&reading("u16", Some(2.0)), &bit_only),
            Some(TagValue::Number(2.0)),
            "0/1 でない整数は数（警報ビットには型不一致）"
        );
        assert_eq!(
            value(&reading("f32", Some(1.0)), &bit_only),
            Some(TagValue::Number(1.0))
        );
        let unresolved = to_hub_value(&TagReading::unresolved("T"), &bit_only);
        assert!(!unresolved.resolved);
        assert_eq!(unresolved.value, None);
    }

    #[test]
    fn the_word_width_follows_the_catalog_type() {
        let none = BTreeSet::new();
        for (data_type, width) in [
            ("i16", Some(16)),
            ("u16", Some(16)),
            ("i32", Some(32)),
            ("u32", Some(32)),
            ("i64", None),
            ("u64", None),
            ("f32", None),
            ("f64", None),
            ("bit", None),
            ("", None),
        ] {
            let value = to_hub_value(&reading(data_type, Some(5.0)), &none);
            assert_eq!(value.int_bits, width, "{data_type}");
        }
    }

    #[test]
    fn a_tag_with_a_word_bit_definition_keeps_0_and_1_as_numbers() {
        let spec = |bit| ConditionSpec {
            source: Source::Bit {
                tag: "T".into(),
                active_when: true,
                bit,
            },
            on_delay_ms: 0,
            off_delay_ms: 0,
            ack_mode: Default::default(),
        };
        let plain = BTreeMap::from([("a".to_owned(), spec(None))]);
        assert!(bit_only_tags(&plain).contains("T"));
        let mixed = BTreeMap::from([
            ("a".to_owned(), spec(None)),
            ("b".to_owned(), spec(Some(0))),
        ]);
        let bit_only = bit_only_tags(&mixed);
        assert!(bit_only.is_empty());
        assert_eq!(referenced_tags(&mixed), BTreeSet::from(["T".to_owned()]));
        for v in [0.0, 1.0] {
            assert_eq!(
                to_hub_value(&reading("u16", Some(v)), &bit_only).value,
                Some(TagValue::Number(v))
            );
        }
    }

    #[test]
    fn unknown_quality_is_bad() {
        assert_eq!(quality(&ValueQuality::Unknown("x".into())), Quality::Bad);
        assert_eq!(quality(&ValueQuality::Stale), Quality::Stale);
    }
}
