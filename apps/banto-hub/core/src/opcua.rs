//! Hub の現在値を読み取り専用 OPC UA サーバーへ公開する。
//! `HubRuntime` が所有し、管理 API の設定変更と終了処理で同じインスタンスを使う。
//!
//! ## listener の起動は裏で行う（#634、2026-10-17 オーナー決定 案 2）
//!
//! `OpcUaServer::start` は初回の RSA 鍵の生成などで数秒〜10 秒超かかる。
//! [`OpcUaPublisher::apply`] は設定を記録して起動を背景タスクへ渡したらすぐ
//! 返り、起動の結果は [`OpcUaStatus`]（`GET /api/opcua-status`）に出す。
//! 状態は「停止 → 起動中 → 起動済み / 失敗（理由つき）」。
//!
//! 並行の約束:
//! - **後の要求が勝つ**: `apply` のたびに世代（`generation`）を 1 つ進める。
//!   起動タスクは自分の世代を持ち、結果を書くときに世代が変わっていたら
//!   結果を捨てる（起動できた listener は止めて閉じる）。古い起動の結果が
//!   新しい状態（停止・別の設定の起動中）を上書きしない。
//! - **停止と起動が重ならない**: 新しい起動タスクは、前の起動タスク（と、
//!   その世代が古くなったときの後始末）が終わるのを待ってから bind する。
//!   動いている listener は `apply` が `inner` のロックの下で止めてから
//!   次の起動タスクを起こす。同じポートへ設定し直しても、古い listener と
//!   取り合わない。
//!   ただし `apply` が `stopped`（や次の `starting`）を返した時点では、古い
//!   起動が開いた listener がまだ閉じ終わっていないことがある（古い起動
//!   タスクが起動を終えてから閉じる）。次の bind はその後始末を待つ。
//! - **終了**: [`OpcUaPublisher::shutdown`] は世代を進めて起動中のタスクの
//!   終わりを待つ。起動しかけの listener を Hub の終了後に残さない。
//! - ロックの順序: 起動タスクは `OpcUaServer::start` を待つ間 `inner` の
//!   ロックを持たない（状態の読み取り・次の `apply` を塞がない）。
//! - **async の worker を塞がない**（PR #650 のオーナーレビュー）:
//!   `OpcUaServer::start` は中で同期の `builder.build`・RSA 鍵の生成
//!   （`create_sample_keypair`）を行う。そのまま worker の上で走らせると、
//!   worker が 1 本の runtime では鍵の生成の間、PUT の応答も状態の GET も
//!   進まない。本番の starter は `spawn_blocking` の中で
//!   `Handle::block_on` して blocking 用のスレッドで実行する。listener の
//!   タスクは `Handle` の runtime（Hub の runtime）に spawn される。
//! - **panic しても `starting` に残さない**: 起動タスクが panic したら、
//!   世代が最新のときは `failed`（理由つき）にする。`initialize` の起動の
//!   待ちには、ハングを検出するための有限の上限（[`SETTLE_LIMIT`]）がある。
//!
//! ## 鍵と証明書の置き場（#634 の残り、2026-10-29 オーナー決定「採用する」）
//!
//! banto-opcua の `ServerConfig::with_pki_dir`（banto-opcua#23）に、profile の保護された
//! データの下の置き場（[`crate::opcua_pki::pki_dir`]）を渡す。鍵と証明書は初回だけ作り、
//! 次の起動からは再利用する（以前は起動のたびに一時 PKI で作っていた）。banto-opcua v0.4.0 では、
//! ApplicationUri・公開ホスト・bind（未指定でないとき）が今の設定と合わないと、
//! 起動時に作り直す（拇印が変わるので、相手は信頼し直す）。有効期間の外では作り直さず、
//! 警告を出してそのまま使う（時計が狂って起動しても拇印を変えない）。
//! - 本番の starter は、blocking 用のスレッドで**鍵を作る・読む前に**
//!   [`crate::opcua_pki::prepare`] で置き場を用意して ACL を許可リストで確かめ、断られたら
//!   起動しない（`failed` と理由）。
//! - banto-opcua の `Error::Pki`（置き場・組を用意できない）も `failed` と理由（置き場と
//!   再試行のしかたつき）にしてログに出す。原因を直したあと、同じ設定の保存が再試行になる
//!   （`apply` は `failed` のときの同じ設定を再試行として扱う）。
//! - 同じ置き場への起動は重ならない: 置き場は profile ごと（profile は 1 プロセスだけが
//!   握る）で、このプロセスの中では上の「停止と起動が重ならない」の鎖で起動が 1 つずつ走る。
//! - **サービスでは置き場の木を握る**（#623 PR6）: profile を運用モードで握っているとき
//!   （`crate::profile_lock::ProfileDirs::checked_access` が `Some`）だけ、起動の前に
//!   [`crate::opcua_pki::pin`] で `data\opcua\pki\{own,private,trusted,rejected}` を握り、
//!   banto-opcua には握ったハンドルの本当のパスを渡す。握った木は listener が動いている間
//!   持ち、止めたら（無効化・再設定・終了・古い起動の後始末）listener を止めてから離す。
//!   無効の間は握らない。デスクトップ・コンソールは今まで通りパスのまま。

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use banto_collect::Quality;
use banto_opcua_server::model::{
    publish_data_type, DataType, EngineeringUnits, EuRange, MessageSecurityMode, MetadataError,
    Quality as UaQuality, SampleTimestamps, SecurityPolicy, TagMetadata, TagType, ValueScaling,
};
use banto_opcua_server::{Error as UaError, OpcUaServer, RunningServer, ServerConfig, TagReading};
use futures_util::future::{BoxFuture, FutureExt};
use serde::Serialize;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;

use crate::hub::{read_current_view, CollectorManager, CurrentView, Route, TagEntry};
use crate::hub_log::log_err_line;
use crate::settings::OpcUaSettings;

const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// `initialize` が listener の起動の結果を待つ上限（ハング検出用）。超えたら
/// 警告の行を出して Hub の起動を続ける（状態は `starting` のまま見える）。
const SETTLE_LIMIT: Duration = Duration::from_secs(120);

/// listener の状態（#634）。`snake_case` で状態の API に出す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpcUaState {
    /// 無効、または Hub の終了後。
    Stopped,
    /// 有効化・再設定を受け付け、listener を起動している。
    Starting,
    /// listener が待ち受けている。
    Running,
    /// 起動に失敗した（bind の失敗・設定の不正など）。理由は `error`。
    Failed,
}

/// `GET /api/opcua-status` の本文（#634）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpcUaStatus {
    pub state: OpcUaState,
    /// 起動済みのときだけ、クライアントへ案内する endpoint の URL。
    pub endpoint: Option<String>,
    /// 失敗のときだけ、その理由。
    pub error: Option<String>,
    /// この状態を作った設定の世代。`apply` のたびに 1 つ進む。
    pub generation: u64,
}

impl OpcUaStatus {
    fn stopped(generation: u64) -> Self {
        Self {
            state: OpcUaState::Stopped,
            endpoint: None,
            error: None,
            generation,
        }
    }

    fn starting(generation: u64) -> Self {
        Self {
            state: OpcUaState::Starting,
            ..Self::stopped(generation)
        }
    }

    fn running(generation: u64, endpoint: String) -> Self {
        Self {
            state: OpcUaState::Running,
            endpoint: Some(endpoint),
            ..Self::stopped(generation)
        }
    }

    fn failed(generation: u64, error: String) -> Self {
        Self {
            state: OpcUaState::Failed,
            error: Some(error),
            ..Self::stopped(generation)
        }
    }
}

/// listener を起動する関数。本番は `OpcUaServer::start`、テストは起動の
/// 遅い・失敗する偽物に差し替える。
type Starter =
    Arc<dyn Fn(ServerConfig) -> BoxFuture<'static, Result<Started, String>> + Send + Sync>;

/// 起動できた listener と、サービスで握った鍵と証明書の置き場の木（#623 PR6。
/// [`crate::opcua_pki::pin`]）。置き場の木は listener と一緒に持ち、止めたら離す。
struct Started {
    server: RunningServer,
    pki_pin: Option<crate::opcua_pki::PkiPin>,
}

/// 本番の starter。`OpcUaServer::start` の同期の処理（`builder.build`・
/// 鍵の生成）を blocking 用のスレッドで行い、async の worker を塞がない
/// （モジュール doc「async の worker を塞がない」）。
///
/// 鍵と証明書の置き場（`config.pki_dir`）があれば、鍵を作る・読む前に
/// [`crate::opcua_pki::prepare`] で用意して確かめ、断られたら起動しない
/// （モジュール doc「鍵と証明書の置き場」）。
///
/// `profile` は握った profile（フォルダの本当のパスと id）。その DACL で許可されている
/// 利用者のうち、確かめ済みの記録にある（記録が無ければ利用者のアカウントに解決できる）
/// ものも、置き場の許可リストに入る（[`crate::opcua_pki::prepare`]）。
fn real_starter(profile: Option<crate::opcua_pki::PkiProfile>) -> Starter {
    Arc::new(move |config| {
        let profile = profile.clone();
        Box::pin(async move {
            let handle = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || start_blocking(&handle, config, profile.as_ref()))
                .await
                .map_err(|err| format!("OPC UA の起動処理が異常終了しました: {err}"))?
        })
    })
}

/// blocking 用のスレッドで行う起動の本体（置き場を握る（サービスだけ）→ 置き場の確かめ →
/// `OpcUaServer::start`）。
///
/// サービス（`profile.pin` が `Some`）では、鍵を作る・読む前に置き場の木を握り
/// （[`crate::opcua_pki::pin`]。#623 PR6）、banto-opcua には握ったハンドルの本当のパスを渡す。
/// 握った木は返す [`Started`] に入れて、listener が動いている間持つ。
fn start_blocking(
    handle: &tokio::runtime::Handle,
    mut config: ServerConfig,
    profile: Option<&crate::opcua_pki::PkiProfile>,
) -> Result<Started, String> {
    #[cfg(test)]
    start_gate::wait(config.port);
    let pki_pin = match (&config.pki_dir, profile.and_then(|p| p.pin.as_ref())) {
        (Some(_), Some(base)) => Some(crate::opcua_pki::pin(base)?),
        _ => None,
    };
    if let Some(pin) = &pki_pin {
        config.pki_dir = Some(pin.dir().to_path_buf());
    }
    let pki_dir = config.pki_dir.clone();
    if let Some(dir) = &pki_dir {
        crate::opcua_pki::prepare(dir, profile)?;
    }
    let server = handle
        .block_on(OpcUaServer::start(config))
        .map_err(|err| describe_start_error(&err, pki_dir.as_deref()))?;
    Ok(Started { server, pki_pin })
}

/// 起動の失敗の文言。`Error::Pki`（置き場・鍵と証明書の組を用意できない）には、
/// 置き場と再試行のしかたを足す（banto-opcua#23: 片方だけ残ったファイルは次の起動で
/// 消して組で作り直す。存在の確かめ自体が権限エラーのときは消さずに止まるので、
/// 原因を直してから再試行する）。
fn describe_start_error(
    err: &banto_opcua_server::Error,
    pki_dir: Option<&std::path::Path>,
) -> String {
    match (err, pki_dir) {
        (banto_opcua_server::Error::Pki(_), Some(dir)) => format!(
            "{err}（鍵と証明書の置き場: {}。原因を直してから、同じ設定でもう一度保存すると再試行します。片方だけ残った鍵・証明書は次の起動で作り直します）",
            dir.display()
        ),
        _ => err.to_string(),
    }
}

/// テストだけの、起動を止める門（`runtime` のテスト
/// `opcua_put_and_status_respond_during_a_real_start_on_one_worker`）。ポートごとに
/// 登録し、本物の starter の blocking 用のスレッドの中で**同期で**待つ（鍵の生成の
/// 遅さに頼らずに「起動中」を作る。`spawn_blocking` をやめると唯一の worker が
/// 塞がって落ちる）。送り手を落とすと待ちが終わる。
#[cfg(test)]
pub(crate) mod start_gate {
    use std::collections::HashMap;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{LazyLock, Mutex};

    static GATES: LazyLock<Mutex<HashMap<u16, Receiver<()>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// `port` への次の起動を、返した送り手が送る（落ちる）まで止める。
    pub(crate) fn hold(port: u16) -> Sender<()> {
        let (tx, rx) = channel();
        GATES.lock().expect("gates").insert(port, rx);
        tx
    }

    pub(super) fn wait(port: u16) {
        let gate = GATES.lock().expect("gates").remove(&port);
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
    }
}

/// panic の内容を文言にする。
fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "理由不明".to_owned())
}

/// 公開値を更新するかの判定の鍵。`good_sample_ms` は Good の採取ごとに進むので、
/// 機器が同じ値・同じ SourceTimestamp を返し続けても、Good を取り直すたびに
/// 更新して ServerTimestamp を進める（Stale・Bad の間は動かない）。
#[derive(Debug, Clone, Copy, PartialEq)]
struct ReadingKey {
    value: Option<f64>,
    quality: Quality,
    source_time_ms: Option<i64>,
    quality_since_ms: Option<i64>,
    good_sample_ms: Option<i64>,
}

impl From<CurrentView> for ReadingKey {
    fn from(view: CurrentView) -> Self {
        Self {
            value: view.value,
            quality: view.quality,
            source_time_ms: view.source_time_ms,
            quality_since_ms: view.quality_since_ms,
            good_sample_ms: (view.quality == Quality::Good).then_some(view.timestamp_ms),
        }
    }
}

#[derive(Debug, Clone)]
struct PublishedTag {
    ids: (i64, i64, i64),
    data_type: DataType,
    /// いま公開している属性（説明・単位・レンジ）。変わったら `update_tag_metadata`。
    metadata: TagMetadata,
    reading: ReadingKey,
    connection: String,
    group: String,
    name: String,
}

struct Inner {
    server: Option<RunningServer>,
    /// `server` と一緒に持つ、握った置き場の木（サービスだけ。#623 PR6）。`server` を止めて
    /// から離す。
    pki_pin: Option<crate::opcua_pki::PkiPin>,
    tags: HashMap<String, PublishedTag>,
    settings: Option<OpcUaSettings>,
    worker: Option<JoinHandle<()>>,
    last_errors: HashMap<String, String>,
    /// 属性（説明・単位・レンジ）が不正なタグの直近のエラー。同じエラーは 1 回だけ出す。
    last_metadata_errors: HashMap<String, String>,
    stopping: bool,
    /// `apply`・`shutdown` のたびに進む世代。起動タスクの結果は、自分の世代が
    /// まだ最新のときだけ書く（モジュール doc「並行の約束」）。
    generation: u64,
    /// いちばん新しい起動タスク。次の起動タスクと `shutdown` がこれの終わりを
    /// 待つ（起動タスクは前の起動タスクを待つので、鎖で全部を待てる）。
    start_task: Option<JoinHandle<()>>,
}

pub struct OpcUaPublisher {
    manager: Arc<CollectorManager>,
    inner: Mutex<Inner>,
    /// 状態は `inner` のロックの下でだけ書く（世代の判定と同じ順序に乗せる）。
    status: watch::Sender<OpcUaStatus>,
    starter: Starter,
    /// 鍵と証明書の置き場（[`crate::opcua_pki`]）。`None` は起動のたびの一時 PKI
    /// （テストだけ）。
    pki_dir: Option<PathBuf>,
}

impl OpcUaPublisher {
    /// `pki_dir` は鍵と証明書の置き場（profile の保護されたデータの下。
    /// [`crate::opcua_pki::pki_dir`]）。`profile` は握った profile（フォルダの本当のパスと
    /// id。握っていなければ `None`）。その DACL で許可されている利用者のうち、確かめ済みの
    /// 記録にある（記録が無ければ利用者のアカウントに解決できる）ものも、置き場の許可リストに
    /// 入る（[`crate::opcua_pki::prepare`]）。
    pub fn new(
        manager: Arc<CollectorManager>,
        pki_dir: PathBuf,
        profile: Option<crate::opcua_pki::PkiProfile>,
    ) -> Arc<Self> {
        Self::with_starter(manager, real_starter(profile), Some(pki_dir))
    }

    fn with_starter(
        manager: Arc<CollectorManager>,
        starter: Starter,
        pki_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager,
            inner: Mutex::new(Inner {
                server: None,
                pki_pin: None,
                tags: HashMap::new(),
                settings: None,
                worker: None,
                last_errors: HashMap::new(),
                last_metadata_errors: HashMap::new(),
                stopping: false,
                generation: 0,
                start_task: None,
            }),
            status: watch::channel(OpcUaStatus::stopped(0)).0,
            starter,
            pki_dir,
        })
    }

    /// 今の listener の状態（`GET /api/opcua-status`）。
    pub fn status(&self) -> OpcUaStatus {
        self.status.borrow().clone()
    }

    /// 設定を記録し、listener の停止・起動を始めてすぐ返る（#634）。起動の
    /// 結果（起動済み・失敗とその理由）は [`Self::status`] に出る。Hub 本体は
    /// 起動・bind の失敗でも継続する。
    pub async fn apply(self: &Arc<Self>, settings: &OpcUaSettings) {
        self.apply_inner(settings, false).await;
    }

    /// REST listener 起動後に設定を復元する。先に管理 API から設定変更が
    /// 入った場合、その新しい設定を古い起動時スナップショットで巻き戻さない。
    /// Hub の起動手順はこれまでどおり listener の起動の結果まで待つ
    /// （起動直後から endpoint が使える。失敗しても Hub は継続する）。
    pub async fn initialize(self: &Arc<Self>, settings: &OpcUaSettings) {
        self.apply_inner(settings, true).await;
        self.wait_settled().await;
    }

    /// 起動中でなくなるまで待つ（上限 [`SETTLE_LIMIT`]）。
    async fn wait_settled(&self) {
        self.wait_settled_within(SETTLE_LIMIT).await;
    }

    /// 起動中でなくなるまで、`limit` を上限に待つ。上限を超えたら警告の行を
    /// 出して戻り、`false` を返す。
    async fn wait_settled_within(&self, limit: Duration) -> bool {
        let mut status = self.status.subscribe();
        let settled = tokio::time::timeout(
            limit,
            status.wait_for(|status| status.state != OpcUaState::Starting),
        )
        .await
        .is_ok();
        if !settled {
            log_err_line(&format!(
                "[WARN] banto-hub: OPC UA の起動が {} 秒以内に終わりませんでした。Hub の起動を続けます（状態は GET /api/opcua-status）",
                limit.as_secs()
            ));
        }
        settled
    }

    async fn apply_inner(self: &Arc<Self>, settings: &OpcUaSettings, only_if_uninitialized: bool) {
        let mut inner = self.inner.lock().await;
        if inner.stopping {
            return;
        }
        if only_if_uninitialized && inner.settings.is_some() {
            return;
        }
        if inner.settings.as_ref() == Some(settings) {
            // 同じ設定で、止まっている・起動中・起動済みなら何もしない。
            // 失敗していたら、同じ設定の保存を再試行として扱う。
            let state = self.status.borrow().state;
            if !settings.enabled || matches!(state, OpcUaState::Starting | OpcUaState::Running) {
                return;
            }
        }
        inner.generation += 1;
        let generation = inner.generation;
        Self::stop_listener(&mut inner).await;
        inner.settings = Some(settings.clone());
        if !settings.enabled {
            self.status.send_replace(OpcUaStatus::stopped(generation));
            return;
        }
        let config = match server_config(settings, self.pki_dir.as_deref()) {
            Ok(config) => config,
            Err(reason) => {
                log_err_line(&format!("banto-hub: OPC UA を起動しません: {reason}"));
                self.status
                    .send_replace(OpcUaStatus::failed(generation, reason));
                return;
            }
        };
        self.status.send_replace(OpcUaStatus::starting(generation));
        let previous = inner.start_task.take();
        let publisher = self.clone();
        inner.start_task = Some(tokio::spawn(async move {
            let outcome =
                AssertUnwindSafe(publisher.clone().run_start(generation, config, previous))
                    .catch_unwind()
                    .await;
            if let Err(panic) = outcome {
                publisher
                    .fail_after_panic(generation, panic_message(&*panic))
                    .await;
            }
        }));
    }

    /// 起動タスクが panic したとき、世代が最新で `starting` のままなら
    /// `failed` にする（`starting` に残すと、起動の待ちが戻らず、同じ設定の
    /// 保存が再試行にならず、画面が読み続ける）。
    async fn fail_after_panic(&self, generation: u64, message: String) {
        let inner = self.inner.lock().await;
        let reason = format!("OPC UA の起動処理が異常終了しました（panic: {message}）");
        log_err_line(&format!("banto-hub: {reason}"));
        if inner.stopping
            || inner.generation != generation
            || self.status.borrow().state != OpcUaState::Starting
        {
            return;
        }
        self.status
            .send_replace(OpcUaStatus::failed(generation, reason));
    }

    /// 起動タスクの本体。`generation` が最新のときだけ結果を書く。
    async fn run_start(
        self: Arc<Self>,
        generation: u64,
        config: ServerConfig,
        previous: Option<JoinHandle<()>>,
    ) {
        // 前の起動（と、その結果を捨てるときの listener の停止）が終わって
        // から bind する。同じポートを取り合わない。
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        {
            let inner = self.inner.lock().await;
            if inner.stopping || inner.generation != generation {
                return;
            }
        }
        let opened = describe_endpoints(&config);
        let result = (self.starter)(config).await;
        let mut inner = self.inner.lock().await;
        if inner.stopping || inner.generation != generation {
            // 起動の間に無効化・再設定・終了が来た。古い起動の結果は状態に
            // 書かず、起動できた listener は止める（ロックは外して止める。
            // 次の起動タスクはこのタスクの終わりを待つので重ならない）。
            drop(inner);
            if let Ok(started) = result {
                if let Err(err) = started.server.shutdown().await {
                    log_err_line(&format!("banto-hub: OPC UA の停止に失敗しました: {err}"));
                }
                // 握った置き場の木は、listener を止めてから離す。
                drop(started.pki_pin);
            }
            return;
        }
        let Started { server, pki_pin } = match result {
            Ok(started) => started,
            Err(err) => {
                log_err_line(&format!("banto-hub: OPC UA の起動に失敗しました: {err}"));
                self.status
                    .send_replace(OpcUaStatus::failed(generation, err));
                return;
            }
        };
        log_err_line(&format!(
            "banto-hub: OPC UA endpoint {}（{opened}）",
            server.endpoint()
        ));
        self.status.send_replace(OpcUaStatus::running(
            generation,
            server.endpoint().to_owned(),
        ));
        inner.server = Some(server);
        inner.pki_pin = pki_pin;
        self.reconcile(&mut inner);
        let publisher = self.clone();
        inner.worker = Some(tokio::spawn(async move {
            let mut timer = tokio::time::interval(POLL_INTERVAL);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            timer.tick().await;
            loop {
                timer.tick().await;
                let mut inner = publisher.inner.lock().await;
                publisher.reconcile(&mut inner);
            }
        }));
    }

    /// 動いている同期タスクと listener を止める（`inner` のロックの下で）。
    async fn stop_listener(inner: &mut Inner) {
        if let Some(worker) = inner.worker.take() {
            worker.abort();
            let _ = worker.await;
        }
        if let Some(server) = inner.server.take() {
            if let Err(err) = server.shutdown().await {
                log_err_line(&format!("banto-hub: OPC UA の停止に失敗しました: {err}"));
            }
        }
        // 握った置き場の木は、listener を止めてから離す（#623 PR6）。
        inner.pki_pin = None;
        inner.tags.clear();
        inner.last_errors.clear();
        inner.last_metadata_errors.clear();
    }

    /// 値取得は共通の `read_current_view` を使う。Good の採取ごとに更新して
    /// ServerTimestamp を進める（SourceTimestamp は機器の時刻か、無ければ採取の
    /// 時刻）。Stale・Bad の間は、品質か時刻が変わるまで更新を送らない。
    fn reconcile(&self, inner: &mut Inner) {
        let Some(server) = inner.server.as_ref() else {
            return;
        };
        // 公開を止めたタグは desired から外し、値や属性の更新に先立って削除する。
        // remove_tag は監視中の項目に BadNodeIdUnknown を送り、同じ NodeId の
        // 再登録で通知を再開する。Hub 内部の現在値と他の経路は変更しない。
        let map = self.manager.published(Route::Opcua);
        let collect = self.manager.current_values();
        let store = self.manager.server_store();
        let now_ms = self.manager.clock().now_ms();
        let mut desired = HashMap::new();
        for entry in map.iter() {
            if let Some(data_type) = data_type(entry) {
                // 不正な属性は値を隠さない。属性なしで公開し、エラーは 1 行だけ出す。
                let (metadata, metadata_error) = match tag_metadata(entry, data_type) {
                    Ok(metadata) => (metadata, None),
                    Err(err) => (TagMetadata::new(), Some(err.to_string())),
                };
                desired.insert(
                    entry.external_name.clone(),
                    (entry, data_type, metadata, metadata_error),
                );
            }
        }
        inner
            .last_errors
            .retain(|name, _| desired.contains_key(name));
        inner
            .last_metadata_errors
            .retain(|name, _| desired.contains_key(name));

        let mut blocked = HashSet::new();
        inner.tags.retain(|name, old| {
            let keep = desired.get(name).is_some_and(|(entry, ty, _, _)| {
                entry.ids == old.ids
                    && *ty == old.data_type
                    && entry.connection == old.connection
                    && entry.group == old.group
                    && entry.name == old.name
            });
            if !keep {
                if let Err(err) = server.remove_tag(&old.connection, &old.group, &old.name) {
                    log_err_line(&format!("banto-hub: OPC UA タグ削除 {name}: {err}"));
                    blocked.insert(name.clone());
                    return true;
                }
            }
            keep
        });
        for (name, (entry, data_type, metadata, metadata_error)) in desired {
            if blocked.contains(&name) {
                continue;
            }
            match metadata_error {
                Some(error) => {
                    if inner.last_metadata_errors.get(&name) != Some(&error) {
                        log_err_line(&format!("banto-hub: OPC UA タグ属性 {name}: {error}"));
                        inner.last_metadata_errors.insert(name.clone(), error);
                    }
                }
                None => {
                    inner.last_metadata_errors.remove(&name);
                }
            }
            let (connection, group, tag) = (
                entry.connection.as_str(),
                entry.group.as_str(),
                entry.name.as_str(),
            );
            let view = read_current_view(entry, collect.as_ref(), &store, now_ms);
            let reading_key = ReadingKey::from(view);
            // 属性だけが変わったときは同じノードのまま書き換える（NodeId と購読を
            // 保つ。ADR-0008）。ノードの形が変わる（単位やレンジの有無が変わる）ときは
            // 削除して登録し直す。
            if inner
                .tags
                .get(&name)
                .is_some_and(|old| old.metadata != metadata)
            {
                match server.update_tag_metadata(connection, group, tag, &metadata) {
                    Ok(()) => {
                        if let Some(old) = inner.tags.get_mut(&name) {
                            old.metadata = metadata.clone();
                        }
                    }
                    Err(UaError::MetadataShapeChanged(_)) => {
                        if let Err(err) = server.remove_tag(connection, group, tag) {
                            log_err_line(&format!("banto-hub: OPC UA タグ削除 {name}: {err}"));
                            continue;
                        }
                        inner.tags.remove(&name);
                    }
                    Err(err) => {
                        let error = err.to_string();
                        if inner.last_errors.get(&name) != Some(&error) {
                            log_err_line(&format!(
                                "banto-hub: OPC UA タグ属性更新 {name}: {error}"
                            ));
                            inner.last_errors.insert(name.clone(), error);
                        }
                        continue;
                    }
                }
            }
            if inner
                .tags
                .get(&name)
                .is_some_and(|old| old.reading == reading_key)
            {
                continue;
            }
            let reading = tag_reading(data_type, view);
            let result = if inner.tags.contains_key(&name) {
                server.update_tag_reading(connection, group, tag, reading)
            } else {
                server.add_tag_reading_with_metadata(connection, group, tag, reading, &metadata)
            };
            match result {
                Ok(()) => {
                    inner.last_errors.remove(&name);
                    inner.tags.insert(
                        name,
                        PublishedTag {
                            ids: entry.ids,
                            data_type,
                            metadata,
                            reading: reading_key,
                            connection: entry.connection.clone(),
                            group: entry.group.clone(),
                            name: entry.name.clone(),
                        },
                    );
                }
                Err(err) => {
                    let error = err.to_string();
                    if inner.last_errors.get(&name) != Some(&error) {
                        log_err_line(&format!("banto-hub: OPC UA タグ同期 {name}: {error}"));
                        inner.last_errors.insert(name, error);
                    }
                }
            }
        }
    }

    /// Hub の終了。世代を進めて起動中のタスクの終わりを待ち（起動しかけの
    /// listener はそのタスクが止める）、動いている listener を止める。
    pub async fn shutdown(&self) {
        let start_task = {
            let mut inner = self.inner.lock().await;
            inner.stopping = true;
            inner.generation += 1;
            inner.start_task.take()
        };
        if let Some(task) = start_task {
            let _ = task.await;
        }
        let mut inner = self.inner.lock().await;
        Self::stop_listener(&mut inner).await;
        self.status
            .send_replace(OpcUaStatus::stopped(inner.generation));
    }

    /// テスト用: いちばん新しい起動タスク（と、それが待つ前の起動タスク）の
    /// 終わりを待つ。
    #[cfg(test)]
    async fn join_start_task_for_test(&self) {
        let task = self.inner.lock().await.start_task.take();
        if let Some(task) = task {
            task.await.expect("start task");
        }
    }

    #[cfg(test)]
    pub(crate) async fn endpoint_and_namespace(&self) -> Option<(String, u16)> {
        self.inner
            .lock()
            .await
            .server
            .as_ref()
            .map(|server| (server.endpoint().to_owned(), server.namespace_index()))
    }
}

/// 保存済みの設定から listener の設定を作る。不正なら状態の API に出す理由を返す。
fn server_config(
    settings: &OpcUaSettings,
    pki_dir: Option<&std::path::Path>,
) -> Result<ServerConfig, String> {
    let validation = crate::rest::validate_opcua_settings(settings);
    if !validation.is_empty() {
        let fields = validation
            .iter()
            .map(|error| format!("{}: {}", error.field, error.message))
            .collect::<Vec<_>>()
            .join(" / ");
        return Err(format!("OPC UA 設定が不正です（{fields}）"));
    }
    let bind: IpAddr = settings
        .bind
        .parse()
        .map_err(|err| format!("OPC UA の bind アドレスが不正です: {err}"))?;
    let mut config = ServerConfig::default()
        .with_bind(bind)
        .with_port(settings.port)
        .with_endpoint_path(&settings.endpoint_path)
        .with_namespace_uri(&settings.namespace_uri)
        .with_sample_tags(false)
        // 開くのは設定で選んだエンドポイントだけ（#1017、opcua-security-design §3.1）。
        // 方式は土台の既定に任せずに並べる（土台が方式を足しても、確かめるまで開かない）。
        // 暗号化した接続と署名だけの接続は、相手の証明書が信頼の一覧にあるときだけ通る。
        // 知らない相手の証明書は断って `rejected/` に置く（上限は banto-opcua が保存の前に見る）。
        .with_none_endpoint(settings.plain_endpoint)
        .with_security_policies(if settings.secure_endpoint {
            vec![
                SecurityPolicy::Basic256Sha256,
                SecurityPolicy::Aes128Sha256RsaOaep,
                SecurityPolicy::Aes256Sha256RsaPss,
            ]
        } else {
            Vec::new()
        })
        .with_security_modes(if settings.sign_only_endpoint {
            vec![
                MessageSecurityMode::SignAndEncrypt,
                MessageSecurityMode::Sign,
            ]
        } else {
            vec![MessageSecurityMode::SignAndEncrypt]
        });
    if let Some(host) = &settings.advertised_host {
        config = config.with_advertised_host(host);
    }
    if let Some(dir) = pki_dir {
        config = config.with_pki_dir(dir);
    }
    Ok(config)
}

/// 起動のログに出す、開くエンドポイントの種類。
fn describe_endpoints(config: &ServerConfig) -> String {
    let mut kinds = Vec::new();
    if !config.security_policies.is_empty() {
        for mode in &config.security_modes {
            kinds.push(match mode {
                MessageSecurityMode::SignAndEncrypt => "署名と暗号化",
                MessageSecurityMode::Sign => "署名だけ・値は暗号化なし",
                MessageSecurityMode::None => "保護なし",
            });
        }
    }
    if config.none_endpoint {
        kinds.push("平文・匿名（LAN に出すと誰でも値を読める）");
    }
    kinds.join(" / ")
}

/// 公開する DataType（banto-opcua ADR-0007、#1324 段 2）。bit は Boolean。数値は、値が
/// 機器の生の整数・浮動小数と保証できるタグ（PLC の接続の PLC タグでスケーリングなし。
/// `TagEntry::raw_device_value`）だけ元の型のまま、ほかは Double。
///
/// 元の型は丸めない（`MappedValue::from_number`）ので、小数や型の範囲外の値は Bad で値なし
/// になる。スケーリング付き・push・hub・計算・内部のタグは工学値や式の結果・利用者の書いた
/// 値で小数も範囲外もありうるため、今まで通り Double で出す（出さないと読めていた値が
/// Bad になる退行）。
///
/// string は公開しない（None）。ChronoGazer は数値とビットだけを記録するので、文字列を
/// OPC UA に出すかは別の判断にする。
fn data_type(entry: &TagEntry) -> Option<DataType> {
    let tag_type = match entry.data_type.as_str() {
        "bit" => TagType::Bit,
        "i16" => TagType::I16,
        "u16" => TagType::U16,
        "i32" => TagType::I32,
        "u32" => TagType::U32,
        "i64" => TagType::I64,
        "u64" => TagType::U64,
        "f32" => TagType::F32,
        "f64" => TagType::F64,
        _ => return None,
    };
    // i64・u64 は Double のまま出す。現在値の経路（`CurrentView.value`）が f64 なので、
    // 2^53 を超える整数は公開の前に精度が落ちている。Int64・UInt64 で出すと丸めた値を
    // 正確な整数に見せてしまう。出すには、整数を PLC から変化検出まで保ち、
    // `TagReading::typed` で渡す必要がある（banto-opcua ADR-0007。将来の作業）。
    let scaling = if entry.raw_device_value && !matches!(tag_type, TagType::I64 | TagType::U64) {
        ValueScaling::Raw
    } else {
        ValueScaling::Scaled
    };
    Some(publish_data_type(tag_type, scaling))
}

/// 変数ノードに付ける属性（banto-opcua ADR-0008、#1324 段 2）。説明はタグのコメント、
/// 単位は表示名だけ（UNECE コードは付けない）、レンジはスケーリングの工学値の範囲。
/// 空の説明・単位は付けない。ビットには単位・レンジを付けない。
///
/// レンジは下限 <= 上限が条件なので、逆向きのスケーリング（eng_lo > eng_hi）は並べ
/// 替える。`validate` に通らなければ呼び出し側が属性なしで公開する。
fn tag_metadata(entry: &TagEntry, data_type: DataType) -> Result<TagMetadata, MetadataError> {
    let numeric = !matches!(data_type, DataType::Boolean | DataType::String);
    let mut metadata = TagMetadata::new();
    if !entry.comment.trim().is_empty() {
        metadata = metadata.with_description(entry.comment.clone());
    }
    if numeric {
        if let Some(unit) = entry.unit.as_deref().filter(|u| !u.trim().is_empty()) {
            metadata = metadata.with_engineering_units(EngineeringUnits::display(unit));
        }
        if let Some(scaling) = entry.scaling {
            let (low, high) = if scaling.eng_lo <= scaling.eng_hi {
                (scaling.eng_lo, scaling.eng_hi)
            } else {
                (scaling.eng_hi, scaling.eng_lo)
            };
            metadata = metadata.with_eu_range(EuRange::new(low, high));
        }
    }
    metadata.validate(data_type)?;
    Ok(metadata)
}

fn system_time(ms: i64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(u64::try_from(ms).ok()?))
}

fn tag_reading(data_type: DataType, view: CurrentView) -> TagReading {
    let quality = match view.quality {
        Quality::Good => UaQuality::Good,
        Quality::Bad => UaQuality::Bad,
        Quality::Stale => UaQuality::Stale,
    };
    let timestamps = SampleTimestamps::for_quality(
        quality,
        view.source_time_ms.and_then(system_time),
        view.quality_since_ms.and_then(system_time),
        SystemTime::now(),
    );
    TagReading::new(data_type, view.value, quality, timestamps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use banto_opcua_client::{ClientConfig, Error as ClientError, OpcUaClient, ReconnectPolicy};
    use banto_opcua_server::{model::MappedValue, TrustList, TrustState};

    use tokio::sync::{mpsc, oneshot};

    /// 起動の結果をテストが決めるまで待つ偽物の starter。`Ok` を返すと本物の
    /// `OpcUaServer::start` で listener を起動する（`RunningServer` は外から
    /// 作れないため）。
    type StartCall = oneshot::Sender<Result<(), String>>;

    async fn gated_publisher() -> (Arc<OpcUaPublisher>, mpsc::UnboundedReceiver<StartCall>) {
        let (calls_tx, calls_rx) = mpsc::unbounded_channel::<StartCall>();
        let starter: Starter = Arc::new(move |config| {
            let calls_tx = calls_tx.clone();
            Box::pin(async move {
                let (release_tx, release_rx) = oneshot::channel();
                calls_tx
                    .send(release_tx)
                    .expect("test receives start calls");
                release_rx.await.expect("test releases the start")?;
                real_starter(None)(config).await
            })
        });
        (publisher_with(starter).await, calls_rx)
    }

    async fn publisher_with(starter: Starter) -> Arc<OpcUaPublisher> {
        publisher_with_pki(starter, None).await
    }

    async fn publisher_with_pki(starter: Starter, pki_dir: Option<PathBuf>) -> Arc<OpcUaPublisher> {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let computed = Arc::new(crate::computed::ComputedEngine::new(Arc::new(
            crate::computed::ServerTagStore::new(),
        )));
        let manager = Arc::new(CollectorManager::new(
            pool,
            std::env::temp_dir().join("banto-hub-opcua-publisher-unused"),
            Arc::new(banto_tstore::SystemClock),
            banto_collect::CollectorOptions::default(),
            Arc::new(crate::broker_glue::HubSessions::new(
                banto_broker::BackoffConfig::default(),
                crate::test_support::test_drivers(),
            )),
            Arc::new(crate::broker_glue::BrokerSimRegistry::new()),
            computed,
        ));
        OpcUaPublisher::with_starter(manager, starter, pki_dir)
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .expect("reserve port")
            .local_addr()
            .expect("port")
            .port()
    }

    /// 有効・平文だけ（更新の前から有効だった Hub と同じ構成）。
    fn enabled(port: u16) -> OpcUaSettings {
        OpcUaSettings {
            enabled: true,
            port,
            secure_endpoint: false,
            plain_endpoint: true,
            ..Default::default()
        }
    }

    fn disabled(port: u16) -> OpcUaSettings {
        OpcUaSettings {
            enabled: false,
            ..enabled(port)
        }
    }

    async fn next_call(calls: &mut mpsc::UnboundedReceiver<StartCall>) -> StartCall {
        tokio::time::timeout(Duration::from_secs(10), calls.recv())
            .await
            .expect("start is requested")
            .expect("starter alive")
    }

    async fn wait_state(publisher: &OpcUaPublisher, state: OpcUaState) -> OpcUaStatus {
        let mut status = publisher.status.subscribe();
        let reached = tokio::time::timeout(
            Duration::from_secs(60),
            status.wait_for(|status| status.state == state),
        )
        .await
        .unwrap_or_else(|_| panic!("OPC UA status did not reach {state:?}"))
        .expect("status channel")
        .clone();
        reached
    }

    /// #634: 有効化はすぐ返り、起動中 → 起動済みに移る。無効化で停止に戻る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_returns_before_a_slow_start_and_reports_running() {
        let (publisher, mut calls) = gated_publisher().await;
        let port = free_port();
        tokio::time::timeout(Duration::from_secs(2), publisher.apply(&enabled(port)))
            .await
            .expect("apply must not wait for the listener start");
        let release = next_call(&mut calls).await;
        // 起動を止めたままでも状態は読め、起動中を示す。
        assert_eq!(publisher.status(), OpcUaStatus::starting(1));
        release.send(Ok(())).expect("release");
        let running = wait_state(&publisher, OpcUaState::Running).await;
        assert_eq!(running.generation, 1);
        assert!(running
            .endpoint
            .as_deref()
            .is_some_and(|endpoint| endpoint.contains(&format!(":{port}"))));
        assert!(publisher.endpoint_and_namespace().await.is_some());

        publisher.apply(&disabled(port)).await;
        assert_eq!(publisher.status(), OpcUaStatus::stopped(2));
        assert!(publisher.endpoint_and_namespace().await.is_none());
        publisher.shutdown().await;
    }

    /// #634: 起動の失敗は理由つきで状態に出る。同じ設定の保存で再試行する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_failure_is_reported_with_its_reason_and_retried() {
        let (publisher, mut calls) = gated_publisher().await;
        let settings = enabled(free_port());
        publisher.apply(&settings).await;
        next_call(&mut calls)
            .await
            .send(Err("bind に失敗しました".to_owned()))
            .expect("release");
        assert_eq!(
            wait_state(&publisher, OpcUaState::Failed).await,
            OpcUaStatus::failed(1, "bind に失敗しました".to_owned())
        );

        publisher.apply(&settings).await;
        assert_eq!(publisher.status(), OpcUaStatus::starting(2));
        next_call(&mut calls)
            .await
            .send(Err("まだ使用中".to_owned()))
            .expect("release");
        assert_eq!(
            wait_state(&publisher, OpcUaState::Failed).await,
            OpcUaStatus::failed(2, "まだ使用中".to_owned())
        );
        publisher.shutdown().await;
    }

    /// #634: 起動中に無効化が来たら、古い起動の失敗は状態を上書きしない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disable_during_start_ignores_the_stale_failure() {
        let (publisher, mut calls) = gated_publisher().await;
        let port = free_port();
        publisher.apply(&enabled(port)).await;
        let release = next_call(&mut calls).await;
        publisher.apply(&disabled(port)).await;
        assert_eq!(publisher.status(), OpcUaStatus::stopped(2));
        release
            .send(Err("古い起動の失敗".to_owned()))
            .expect("release");
        publisher.join_start_task_for_test().await;
        assert_eq!(publisher.status(), OpcUaStatus::stopped(2));
        publisher.shutdown().await;
    }

    /// #634: 起動中に無効化が来たら、古い起動で開いた listener は止め、
    /// 起動済みにしない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disable_during_start_closes_the_stale_listener() {
        let (publisher, mut calls) = gated_publisher().await;
        let port = free_port();
        publisher.apply(&enabled(port)).await;
        let release = next_call(&mut calls).await;
        publisher.apply(&disabled(port)).await;
        release.send(Ok(())).expect("release");
        publisher.join_start_task_for_test().await;
        assert_eq!(publisher.status(), OpcUaStatus::stopped(2));
        assert!(publisher.endpoint_and_namespace().await.is_none());
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err());
        publisher.shutdown().await;
    }

    /// #634: 起動中の再設定は前の起動が終わってから始まり、後の要求が勝つ。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconfigure_during_start_waits_for_the_previous_start_and_latest_wins() {
        let (publisher, mut calls) = gated_publisher().await;
        publisher.apply(&enabled(free_port())).await;
        let first = next_call(&mut calls).await;
        publisher.apply(&enabled(free_port())).await;
        assert_eq!(publisher.status(), OpcUaStatus::starting(2));
        // 前の起動が終わるまで、次の起動（bind）は始まらない。
        assert!(
            tokio::time::timeout(Duration::from_millis(300), calls.recv())
                .await
                .is_err(),
            "the second start must wait for the first one"
        );
        first
            .send(Err("古い起動の失敗".to_owned()))
            .expect("release");
        let second = next_call(&mut calls).await;
        assert_eq!(publisher.status(), OpcUaStatus::starting(2));
        second
            .send(Err("新しい起動の失敗".to_owned()))
            .expect("release");
        assert_eq!(
            wait_state(&publisher, OpcUaState::Failed).await,
            OpcUaStatus::failed(2, "新しい起動の失敗".to_owned())
        );
        publisher.shutdown().await;
    }

    /// PR #650 のオーナーレビュー: 起動タスクが panic したら `starting` に
    /// 残さず `failed`（理由つき）にする。同じ設定の保存で再試行できる。
    ///
    /// 反証: `fail_after_panic` の呼び出しを外すと、状態が `starting` のまま
    /// `wait_state(Failed)` が時間切れで落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_start_becomes_failed_and_can_be_retried() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let starter: Starter = Arc::new({
            let calls = calls.clone();
            move |_config| {
                let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async move {
                    if call == 0 {
                        panic!("鍵の生成で想定外の失敗");
                    }
                    Err("二度目は普通の失敗".to_owned())
                })
            }
        });
        let publisher = publisher_with(starter).await;
        let settings = enabled(free_port());
        publisher.apply(&settings).await;
        let failed = wait_state(&publisher, OpcUaState::Failed).await;
        assert_eq!(failed.generation, 1);
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|error| error.contains("panic") && error.contains("鍵の生成")),
            "{failed:?}"
        );
        assert!(publisher.wait_settled_within(Duration::from_secs(1)).await);

        publisher.apply(&settings).await;
        assert_eq!(
            wait_state(&publisher, OpcUaState::Failed).await,
            OpcUaStatus::failed(2, "二度目は普通の失敗".to_owned())
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        publisher.shutdown().await;
    }

    /// PR #650 のオーナーレビュー: 起動の待ちには有限の上限がある（起動が
    /// 終わらなくても `initialize` が戻る）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waiting_for_a_hung_start_is_bounded() {
        let (publisher, mut calls) = gated_publisher().await;
        publisher.apply(&enabled(free_port())).await;
        let release = next_call(&mut calls).await;
        assert!(
            !publisher
                .wait_settled_within(Duration::from_millis(200))
                .await
        );
        assert_eq!(publisher.status().state, OpcUaState::Starting);
        release.send(Err("後始末".to_owned())).expect("release");
        publisher.shutdown().await;
    }

    /// #634: 起動中の Hub の終了は起動の終わりを待ち、listener を残さない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_during_start_waits_and_leaves_no_listener() {
        let (publisher, mut calls) = gated_publisher().await;
        let port = free_port();
        publisher.apply(&enabled(port)).await;
        let release = next_call(&mut calls).await;
        let stopping = tokio::spawn({
            let publisher = publisher.clone();
            async move { publisher.shutdown().await }
        });
        release.send(Ok(())).expect("release");
        tokio::time::timeout(Duration::from_secs(60), stopping)
            .await
            .expect("shutdown finishes")
            .expect("shutdown task");
        assert_eq!(publisher.status().state, OpcUaState::Stopped);
        assert!(publisher.endpoint_and_namespace().await.is_none());
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err());
    }

    /// `PUT /api/opcua-settings` の要求の future が捨てられても（hyper が相手の FIN で
    /// handler を捨てるのと同じ）、切り離した保存・適用・監査は走り切り、Hub の終了の
    /// 待ち（`DetachedTasks::wait`）はその終わりを待つ。docs/implementation-checklist.md §5
    /// の形: publisher の lock を外から持って適用の手前で止める → 要求を捨てる → 待ちが
    /// 終わらないのを確かめる → lock を放す → 上限つきで待つ。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dropped_settings_put_still_audits_and_the_shutdown_waits_for_it() {
        use crate::settings::{HubSettingsExt, SettingsService};
        use tower::ServiceExt;

        let (publisher, _calls) = gated_publisher().await;
        let manager = publisher.manager.clone();
        let pool = manager.pool();
        let db = || crate::db::Db::Sqlite(pool.clone());
        let users = crate::users::UsersService::new(db());
        users
            .create_user(
                "testadmin",
                "password123",
                "管理者",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup admin");
        let audit = crate::audit::AuditLogService::new(db());
        let auth = crate::rest::user_auth_state(users, audit.clone());
        let token = auth.login("testadmin", "password123").await.expect("login");
        let (events, _rx) = tokio::sync::broadcast::channel(16);
        let router = crate::rest::opcua_settings_router(
            manager.clone(),
            publisher.clone(),
            audit.clone(),
            auth,
            events,
        );
        let port = free_port();
        let audited = || async {
            crate::audit::AuditLogService::new(db())
                .list(banto_core::ListParams::default())
                .await
                .expect("list audit")
                .rows
                .iter()
                .any(|row| row.resource == "opcua_settings" && row.action == "update")
        };

        let held = publisher.inner.lock().await;
        let request = axum::http::Request::put("/api/opcua-settings")
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Banto-Client", "banto")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_string(&disabled(port)).expect("body"),
            ))
            .expect("request");
        let call = tokio::spawn(router.oneshot(request));
        // 切り離したタスクが数えられ、保存を終えて publisher の lock の前で止まるまで待つ。
        let saved = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let config = SettingsService::new(db())
                    .opcua_config()
                    .await
                    .expect("read settings");
                if manager.detached().pending() == 1 && config.port == port {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(saved.is_ok(), "the detached PUT saved and waits for apply");
        call.abort();
        assert!(call.await.expect_err("dropped").is_cancelled());
        // 終了の冒頭と同じく受付を閉じる。走っているタスクは数えたまま。
        manager.detached().close();
        assert!(!manager.detached().wait(Duration::from_millis(100)).await);
        assert!(!audited().await, "not audited while held");
        drop(held);
        assert!(manager.detached().wait(Duration::from_secs(5)).await);
        assert!(audited().await, "audited after the request was dropped");
        let detail: String =
            sqlx::query_scalar("SELECT detail FROM audit_log WHERE resource = 'opcua_settings'")
                .fetch_one(&pool)
                .await
                .expect("audit detail");
        let detail: serde_json::Value = serde_json::from_str(&detail).expect("JSON detail");
        assert_eq!(detail["secureEndpoint"], false, "{detail}");
        assert_eq!(detail["signOnlyEndpoint"], false, "{detail}");
        assert_eq!(detail["plainEndpoint"], true, "{detail}");
    }

    /// #634: 鍵と証明書の置き場を渡すと、2 回目の起動は同じ鍵と証明書を再利用する
    /// （ファイルの中身が同じ。初回だけ生成するので 2 回目は速い）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_start_reuses_the_key_and_certificate() {
        let root = crate::test_support::TempDir::new("opcua-pki-reuse");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let publisher = publisher_with_pki(real_starter(None), Some(pki.clone())).await;
        let port = free_port();
        let first_started = tokio::time::Instant::now();
        publisher.apply(&enabled(port)).await;
        wait_state(&publisher, OpcUaState::Running).await;
        let first_elapsed = first_started.elapsed();
        let cert = pki.join("own").join("cert.der");
        let key = pki.join("private").join("private.pem");
        let first = (std::fs::read(&cert).unwrap(), std::fs::read(&key).unwrap());
        assert!(!first.0.is_empty() && !first.1.is_empty());

        publisher.apply(&disabled(port)).await;
        let second_started = tokio::time::Instant::now();
        publisher.apply(&enabled(port)).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        let second_elapsed = second_started.elapsed();
        assert_eq!(running.generation, 3);
        let second = (std::fs::read(&cert).unwrap(), std::fs::read(&key).unwrap());
        assert_eq!(first, second, "鍵と証明書は作り直さずに再利用する");
        eprintln!("OPC UA の起動: 初回 {first_elapsed:?}、2 回目 {second_elapsed:?}");
        publisher.shutdown().await;
    }

    /// 暗号化したエンドポイントを開く設定（新しく有効にするときの既定）。
    fn secure_only(port: u16) -> OpcUaSettings {
        OpcUaSettings {
            enabled: true,
            port,
            ..Default::default()
        }
    }

    /// 開くエンドポイントの (SecurityPolicy, MessageSecurityMode) の一覧（GetEndpoints）。
    async fn advertised(
        endpoint: &str,
    ) -> std::collections::BTreeSet<(SecurityPolicy, MessageSecurityMode)> {
        let listed = OpcUaClient::endpoints(&ClientConfig::new(endpoint))
            .await
            .expect("GetEndpoints");
        let set: std::collections::BTreeSet<_> = listed
            .iter()
            .map(|e| {
                (
                    e.security_policy.expect("known policy"),
                    e.security_mode.expect("known mode"),
                )
            })
            .collect();
        assert_eq!(set.len(), listed.len(), "重複が無い: {listed:?}");
        set
    }

    /// 3 つの方式を `modes` で開き、`plain` なら平文も足した一覧。
    fn expected_endpoints(
        modes: &[MessageSecurityMode],
        plain: bool,
    ) -> std::collections::BTreeSet<(SecurityPolicy, MessageSecurityMode)> {
        let mut set = std::collections::BTreeSet::new();
        for policy in [
            SecurityPolicy::Basic256Sha256,
            SecurityPolicy::Aes128Sha256RsaOaep,
            SecurityPolicy::Aes256Sha256RsaPss,
        ] {
            set.extend(modes.iter().map(|mode| (policy, *mode)));
        }
        if plain {
            set.insert((SecurityPolicy::None, MessageSecurityMode::None));
        }
        set
    }

    /// `pki` の鍵を使うクライアント。サーバーの証明書は [`trust_server`] で前もって信頼する。
    fn client_config(
        endpoint: &str,
        pki: &std::path::Path,
        policy: SecurityPolicy,
        mode: MessageSecurityMode,
    ) -> ClientConfig {
        ClientConfig::new(endpoint)
            .with_security(policy, mode)
            .with_pki_dir(pki)
            .with_application("banto-hub-opcua-secure-test", "urn:banto:hub:opcua:secure")
            .with_reconnect(ReconnectPolicy::Disabled)
    }

    /// 起動済みのサーバー（置き場 `server_pki`）の証明書を、クライアントの一覧で信頼する。
    fn trust_server(client_pki: &std::path::Path, server_pki: &std::path::Path) {
        let der = std::fs::read(server_pki.join("own").join("cert.der")).expect("server DER");
        TrustList::new(client_pki)
            .add_trusted(&der)
            .expect("trust the server");
    }

    /// #1017: 設定の選択と、開くエンドポイントの対応。
    #[test]
    fn server_config_opens_only_the_chosen_endpoints() {
        use MessageSecurityMode::{Sign, SignAndEncrypt};
        for (secure, sign_only, plain, policies, modes) in [
            (true, false, false, 3, vec![SignAndEncrypt]),
            (true, true, false, 3, vec![SignAndEncrypt, Sign]),
            (true, false, true, 3, vec![SignAndEncrypt]),
            (true, true, true, 3, vec![SignAndEncrypt, Sign]),
            (false, false, true, 0, vec![SignAndEncrypt]),
        ] {
            let settings = OpcUaSettings {
                enabled: true,
                secure_endpoint: secure,
                sign_only_endpoint: sign_only,
                plain_endpoint: plain,
                ..Default::default()
            };
            let config = server_config(&settings, None).expect("valid");
            assert_eq!(config.security_policies.len(), policies, "{settings:?}");
            assert_eq!(config.security_modes, modes, "{settings:?}");
            assert_eq!(config.none_endpoint, plain, "{settings:?}");
            assert!(!config.trust_all_client_certificates);
        }
        for (secure, sign_only, plain) in [(false, false, false), (false, true, true)] {
            let settings = OpcUaSettings {
                enabled: true,
                secure_endpoint: secure,
                sign_only_endpoint: sign_only,
                plain_endpoint: plain,
                ..Default::default()
            };
            assert!(server_config(&settings, None).is_err(), "{settings:?}");
        }
    }

    /// #1017: 平文だけの設定は今までどおり、平文・匿名のエンドポイントだけを開いて読める。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plain_only_opens_the_anonymous_endpoint_alone() {
        let publisher = publisher_with(real_starter(None)).await;
        publisher.apply(&enabled(free_port())).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        let endpoint = running.endpoint.expect("endpoint");
        assert_eq!(advertised(&endpoint).await, expected_endpoints(&[], true));
        let client = OpcUaClient::connect(&endpoint).await.expect("plain");
        assert_eq!(client.read_server_state().await.expect("read"), 0);
        client.disconnect().await.expect("disconnect");
        publisher.shutdown().await;
    }

    /// #1017: 既定（暗号化だけ）では平文でも署名だけでもつながらず、知らない証明書の
    /// 暗号化した接続は断って `rejected/` に置く。信頼の一覧に入れると 3 つの方式とも通る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_default_accepts_only_trusted_encrypted_clients() {
        let root = crate::test_support::TempDir::new("opcua-secure-only");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let client_pki = tempfile::tempdir().expect("client PKI");
        let publisher = publisher_with_pki(real_starter(None), Some(pki.clone())).await;
        publisher.apply(&secure_only(free_port())).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        let endpoint = running.endpoint.expect("endpoint");
        assert_eq!(
            advertised(&endpoint).await,
            expected_endpoints(&[MessageSecurityMode::SignAndEncrypt], false)
        );

        trust_server(client_pki.path(), &pki);
        let encrypted = |policy| {
            client_config(
                &endpoint,
                client_pki.path(),
                policy,
                MessageSecurityMode::SignAndEncrypt,
            )
        };
        let refused = OpcUaClient::connect_with(encrypted(SecurityPolicy::Basic256Sha256))
            .await
            .expect_err("unknown certificate");
        assert!(
            matches!(refused, ClientError::ClientCertificateRejected(_)),
            "{refused}"
        );
        let list = TrustList::new(&pki);
        let pending = list.certificates().expect("list");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].state, TrustState::Rejected);

        list.trust(&pending[0].info.thumbprint).expect("trust");
        for policy in SecurityPolicy::SECURE {
            let client = OpcUaClient::connect_with(encrypted(policy))
                .await
                .unwrap_or_else(|err| panic!("{policy}: {err}"));
            assert_eq!(client.read_server_state().await.expect("read"), 0);
            client.disconnect().await.expect("disconnect");
        }

        // 一覧に出ないエンドポイントへ直接つなぎに行っても、サーバーが断る。証明書は
        // 信頼済みなので、断る理由は方式だけ。
        assert!(!opens_a_session(&endpoint, client_pki.path(), Direct::Plain).await);
        assert!(!opens_a_session(&endpoint, client_pki.path(), Direct::Sign).await);
        // 同じ作りのクライアントが、開いている方式ではつながる（上の 2 つが、クライアントの
        // 作りのせいで失敗しているのでない）。
        assert!(opens_a_session(&endpoint, client_pki.path(), Direct::SignAndEncrypt).await);
        publisher.shutdown().await;
    }

    #[derive(Debug, Clone, Copy)]
    enum Direct {
        Plain,
        Sign,
        SignAndEncrypt,
    }

    /// GetEndpoints の一覧で選ばずに、`direct` の方式でじかにセッションを開きに行く。
    /// `pki` は [`client_config`] で作った鍵と証明書の置き場。
    async fn opens_a_session(endpoint: &str, pki: &std::path::Path, direct: Direct) -> bool {
        use opcua::{
            client::{ClientBuilder, IdentityToken},
            types::{MessageSecurityMode as Mode, UAString},
        };
        let mut client = ClientBuilder::new()
            .application_name("banto-hub-opcua-secure-test")
            .application_uri("urn:banto:hub:opcua:secure")
            .certificate_path("own/cert.der")
            .private_key_path("private/private.pem")
            .pki_dir(pki)
            .trust_server_certs(true)
            .verify_server_certs(false)
            .session_retry_limit(0)
            .client()
            .expect("client");
        let mut description = client
            .get_server_endpoints_from_url(endpoint)
            .await
            .expect("GetEndpoints")
            .into_iter()
            .find(|e| {
                e.security_policy_uri.as_ref() == SecurityPolicy::Basic256Sha256.uri()
                    && e.security_mode == Mode::SignAndEncrypt
            })
            .expect("Basic256Sha256 / SignAndEncrypt");
        match direct {
            Direct::Plain => {
                description.security_mode = Mode::None;
                description.security_policy_uri = UAString::from(SecurityPolicy::None.uri());
            }
            Direct::Sign => description.security_mode = Mode::Sign,
            Direct::SignAndEncrypt => {}
        }
        let (session, event_loop) = client
            .connect_to_endpoint_directly(description, IdentityToken::Anonymous)
            .expect("build the session");
        let mut task = event_loop.spawn();
        let opened = tokio::select! {
            connected = session.wait_for_connection() => connected,
            ended = &mut task => {
                eprintln!("{direct:?}: {ended:?}");
                return false;
            }
            () = tokio::time::sleep(Duration::from_secs(20)) => {
                panic!("{direct:?}: つながりも断られもしない")
            }
        };
        if opened {
            let _ = session.disconnect().await;
        }
        task.abort();
        opened
    }

    /// #1017: 署名だけも開くと、信頼した相手は Sign でもつながる。平文も選べば並べて開く。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sign_only_and_plain_are_opened_when_chosen() {
        use MessageSecurityMode::{Sign, SignAndEncrypt};
        let root = crate::test_support::TempDir::new("opcua-sign-only");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let client_pki = tempfile::tempdir().expect("client PKI");
        let publisher = publisher_with_pki(real_starter(None), Some(pki.clone())).await;
        let settings = OpcUaSettings {
            sign_only_endpoint: true,
            ..secure_only(free_port())
        };
        publisher.apply(&settings).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        let endpoint = running.endpoint.expect("endpoint");
        assert_eq!(
            advertised(&endpoint).await,
            expected_endpoints(&[Sign, SignAndEncrypt], false)
        );
        trust_server(client_pki.path(), &pki);
        let signed = || {
            client_config(
                &endpoint,
                client_pki.path(),
                SecurityPolicy::Basic256Sha256,
                Sign,
            )
        };
        let refused = OpcUaClient::connect_with(signed())
            .await
            .expect_err("unknown certificate");
        assert!(
            matches!(refused, ClientError::ClientCertificateRejected(_)),
            "{refused}"
        );
        let list = TrustList::new(&pki);
        let pending = list.certificates().expect("list");
        list.trust(&pending[0].info.thumbprint).expect("trust");
        let client = OpcUaClient::connect_with(signed()).await.expect("Sign");
        assert_eq!(client.read_server_state().await.expect("read"), 0);
        client.disconnect().await.expect("disconnect");

        // エンドポイントの選択だけが変わっても、起動し直して開き直す。
        publisher
            .apply(&OpcUaSettings {
                sign_only_endpoint: false,
                plain_endpoint: true,
                ..settings
            })
            .await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        assert_eq!(
            advertised(&running.endpoint.expect("endpoint")).await,
            expected_endpoints(&[SignAndEncrypt], true)
        );
        publisher.shutdown().await;
    }

    /// tyaro/banto-opcua#64: `close_tree` が `pki/trusted/`・`pki/rejected/` にも置く、利用者に
    /// 読めない印（`.banto-safe-root`。SYSTEM・Administrators だけ）があっても、起動のたびの
    /// 信頼の一覧の移行（`TrustList::migrate`）が印を開いて `PermissionDenied` で
    /// 失敗せず、起動できる。昇格した管理者は印を読めてしまい確かめにならないので走らせない。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unreadable_markers_in_the_trust_list_folders_do_not_stop_the_start() {
        if banto_service_elev::is_current_process_admin().unwrap_or(false) {
            eprintln!("skip: 昇格した管理者は印を読めるので、確かめにならない");
            return;
        }
        let root = crate::test_support::TempDir::new("opcua-pki-trust-markers");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        crate::opcua_pki::prepare(&pki, None).expect("pki dir");
        let mut markers = Vec::new();
        for folder in ["own", "private", "trusted", "rejected"] {
            std::fs::create_dir_all(pki.join(folder)).unwrap();
            markers.push(pki.join(folder).join(".banto-safe-root"));
        }
        for marker in &markers {
            std::fs::write(marker, b"").unwrap();
            let output = std::process::Command::new("icacls")
                .arg(marker)
                .args([
                    "/inheritance:r",
                    "/grant:r",
                    "*S-1-5-18:(F)",
                    "*S-1-5-32-544:(F)",
                    "*S-1-3-4:(DE,RA,S)",
                ])
                .output()
                .expect("icacls");
            assert!(output.status.success(), "icacls: {output:?}");
            let err = std::fs::read(marker).expect_err("印は利用者に読めない（確かめにならない）");
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::PermissionDenied,
                "{}",
                marker.display()
            );
        }
        let publisher = publisher_with_pki(real_starter(None), Some(pki.clone())).await;
        publisher.apply(&enabled(free_port())).await;
        wait_state(&publisher, OpcUaState::Running).await;
        publisher.shutdown().await;
        assert!(pki.join("private").join("private.pem").is_file());
        for marker in &markers {
            std::fs::remove_file(marker).unwrap();
        }
    }

    /// #634: banto-opcua の `Error::Pki`（ここでは証明書の場所がフォルダで、片方だけの
    /// ファイルとして消せない）は `failed` と理由（置き場と再試行のしかた）になる。原因を
    /// 取り除くと、同じ設定の保存で起動できる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pki_error_is_reported_and_the_same_settings_retry_after_the_fix() {
        let root = crate::test_support::TempDir::new("opcua-pki-error");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        crate::opcua_pki::prepare(&pki, None).expect("pki dir");
        let blocker = pki.join("own").join("cert.der");
        std::fs::create_dir_all(blocker.join("blocker")).unwrap();
        let publisher = publisher_with_pki(real_starter(None), Some(pki.clone())).await;
        let settings = enabled(free_port());
        publisher.apply(&settings).await;
        let failed = wait_state(&publisher, OpcUaState::Failed).await;
        let reason = failed.error.expect("reason");
        if cfg!(unix) {
            // Unix では Hub 側の確かめが先に断る（普通のファイルでない）。
            assert!(reason.contains("ディレクトリ"), "{reason}");
            assert!(reason.contains("cert.der"), "{reason}");
        } else {
            assert!(reason.contains("証明書ディレクトリ"), "{reason}");
            assert!(reason.contains(&pki.display().to_string()), "{reason}");
            assert!(reason.contains("再試行"), "{reason}");
        }

        std::fs::remove_dir_all(&blocker).unwrap();
        publisher.apply(&settings).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        assert_eq!(running.generation, 2);
        assert!(pki.join("private").join("private.pem").is_file());
        publisher.shutdown().await;
    }

    /// #634: 置き場に広い ACE（Users）があると、鍵を作らずに `failed` になり、理由が状態に
    /// 出る。ACE を外すと、同じ設定の保存で起動できる。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_broad_ace_on_the_pki_dir_fails_without_a_key_and_retries_after_the_fix() {
        let root = crate::test_support::TempDir::new("opcua-pki-broad-ace");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        crate::opcua_pki::prepare(&pki, None).expect("pki dir");
        let icacls = |args: &[&str]| {
            let output = std::process::Command::new("icacls")
                .arg(&pki)
                .args(args)
                .output()
                .expect("icacls");
            assert!(output.status.success(), "icacls {args:?}: {output:?}");
        };
        icacls(&["/grant", "*S-1-5-32-545:(OI)(CI)(R)"]);
        let publisher = publisher_with_pki(real_starter(None), Some(pki.clone())).await;
        let settings = enabled(free_port());
        publisher.apply(&settings).await;
        let failed = wait_state(&publisher, OpcUaState::Failed).await;
        let reason = failed.error.expect("reason");
        assert!(reason.contains("Users（S-1-5-32-545）"), "{reason}");
        assert!(reason.contains("鍵を作らず"), "{reason}");
        assert!(
            !pki.join("private").join("private.pem").exists(),
            "鍵を作らない"
        );

        icacls(&["/remove:g", "*S-1-5-32-545"]);
        publisher.apply(&settings).await;
        wait_state(&publisher, OpcUaState::Running).await;
        assert!(pki.join("private").join("private.pem").is_file());
        publisher.shutdown().await;
    }

    #[test]
    fn initial_missing_source_stays_unknown() {
        let reading = tag_reading(
            DataType::Double,
            CurrentView {
                value: None,
                quality: Quality::Bad,
                timestamp_ms: 100,
                source_time_ms: None,
                quality_since_ms: None,
            },
        );
        assert_eq!(reading.timestamps.source, None);
    }

    #[test]
    fn stale_uses_quality_transition_not_old_good_sample() {
        let reading = tag_reading(
            DataType::Boolean,
            CurrentView {
                value: Some(1.0),
                quality: Quality::Stale,
                timestamp_ms: 200,
                source_time_ms: Some(100),
                quality_since_ms: Some(175),
            },
        );
        assert_eq!(reading.timestamps.source, system_time(175));
        assert_eq!(reading.quality, UaQuality::Stale);
        assert_eq!(reading.value, Some(MappedValue::Boolean(true)));
    }

    #[test]
    fn good_resample_changes_the_key_but_stale_does_not() {
        let view = |quality, timestamp_ms| CurrentView {
            value: Some(1.0),
            quality,
            timestamp_ms,
            source_time_ms: Some(100),
            quality_since_ms: Some(100),
        };
        assert_ne!(
            ReadingKey::from(view(Quality::Good, 200)),
            ReadingKey::from(view(Quality::Good, 300))
        );
        for quality in [Quality::Stale, Quality::Bad] {
            assert_eq!(
                ReadingKey::from(view(quality, 200)),
                ReadingKey::from(view(quality, 300))
            );
        }
    }

    // ---- #1324 段 2: 公開する型と属性（banto-opcua ADR-0007・ADR-0008） ----

    fn entry_of(data_type: &str, scaling: Option<banto_tags::Scaling>) -> TagEntry {
        TagEntry {
            external_name: "c.g.t".to_owned(),
            tag_key: "tag:1".to_owned(),
            ids: (1, 1, 1),
            connection: "c".to_owned(),
            group: "g".to_owned(),
            name: "t".to_owned(),
            address: "40001".to_owned(),
            data_type: data_type.to_owned(),
            unit: None,
            decimals: 0,
            period_ms: 1_000,
            enabled: true,
            writable: false,
            tag_kind: banto_tags::PLC_TAG_KIND.to_owned(),
            expression: None,
            retain: false,
            simulation: false,
            push: false,
            comment: String::new(),
            scaling,
            raw_device_value: scaling.is_none(),
            heartbeat: false,
            protocol: "slmp".to_string(),
        }
    }

    fn scaling(eng_lo: f64, eng_hi: f64) -> banto_tags::Scaling {
        banto_tags::Scaling {
            raw_lo: 0.0,
            raw_hi: 4000.0,
            eng_lo,
            eng_hi,
        }
    }

    #[test]
    fn data_type_follows_the_hub_type_and_scaling() {
        let unscaled = [
            ("bit", DataType::Boolean),
            ("i16", DataType::Int16),
            ("u16", DataType::UInt16),
            ("i32", DataType::Int32),
            ("u32", DataType::UInt32),
            // 現在値の経路が f64 なので、i64・u64 は Double のまま（2^53 超の精度）。
            ("i64", DataType::Double),
            ("u64", DataType::Double),
            ("f32", DataType::Float),
            ("f64", DataType::Double),
        ];
        for (hub_type, expected) in unscaled {
            assert_eq!(
                data_type(&entry_of(hub_type, None)),
                Some(expected),
                "{hub_type}"
            );
        }
        // スケーリング付きの数値は Double、bit は Boolean のまま。
        let numeric_as_double = |entry: TagEntry, label: &str| {
            for (hub_type, _) in unscaled {
                let expected = if hub_type == "bit" {
                    DataType::Boolean
                } else {
                    DataType::Double
                };
                let entry = TagEntry {
                    data_type: hub_type.to_owned(),
                    ..entry.clone()
                };
                assert_eq!(data_type(&entry), Some(expected), "{label} {hub_type}");
            }
        };
        numeric_as_double(entry_of("i16", Some(scaling(0.0, 100.0))), "scaled");
        // 値が機器の生の値と保証できないタグ（計算・内部・push・hub）は、スケーリングが
        // 無くても Double（小数や範囲外の値が Bad にならないように）。
        let not_raw = TagEntry {
            raw_device_value: false,
            ..entry_of("i16", None)
        };
        numeric_as_double(not_raw, "not a raw device value");
        // string は公開しない（別の判断）。
        assert_eq!(data_type(&entry_of("string", None)), None);
    }

    #[test]
    fn a_value_the_type_cannot_hold_is_published_as_bad_without_a_value() {
        // banto-opcua-server `TagReading::new` → `MappedValue::from_number`（丸めない）。
        let view = |value| CurrentView {
            value: Some(value),
            quality: Quality::Good,
            timestamp_ms: 100,
            source_time_ms: Some(100),
            quality_since_ms: Some(100),
        };
        for (data_type, value) in [
            (DataType::Int16, 1.5),
            (DataType::Int16, 40_000.0),
            (DataType::UInt16, -1.0),
            (DataType::Float, 0.1),
        ] {
            let reading = tag_reading(data_type, view(value));
            assert_eq!(reading.value, None, "{data_type} {value}");
        }
        let held = tag_reading(DataType::Int16, view(-7.0));
        assert_eq!(held.value, Some(MappedValue::Int16(-7)));
        assert_eq!(held.quality, UaQuality::Good);
    }

    #[test]
    fn metadata_has_description_units_and_range_only_where_they_apply() {
        // 何も無ければ属性なし。
        let plain = entry_of("i16", None);
        assert_eq!(
            tag_metadata(&plain, DataType::Int16),
            Ok(TagMetadata::new())
        );
        // 空白だけの説明・単位は付けない。
        let blank = TagEntry {
            comment: "  ".to_owned(),
            unit: Some(String::new()),
            ..entry_of("i16", None)
        };
        assert_eq!(
            tag_metadata(&blank, DataType::Int16),
            Ok(TagMetadata::new())
        );
        // 説明・単位（UNECE コードなし）。レンジはスケーリングなしでは付けない。
        let unit_only = TagEntry {
            comment: "炉内温度".to_owned(),
            unit: Some("℃".to_owned()),
            ..entry_of("i16", None)
        };
        assert_eq!(
            tag_metadata(&unit_only, DataType::Int16),
            Ok(TagMetadata::new()
                .with_description("炉内温度")
                .with_engineering_units(EngineeringUnits::display("℃")))
        );
        // スケーリング付きは EURange。逆向き（eng_lo > eng_hi）は並べ替える。
        let scaled = TagEntry {
            unit: Some("%".to_owned()),
            ..entry_of("i16", Some(scaling(0.0, 100.0)))
        };
        let metadata = tag_metadata(&scaled, DataType::Double).expect("valid");
        assert_eq!(metadata.eu_range, Some(EuRange::new(0.0, 100.0)));
        let reversed = entry_of("i16", Some(scaling(100.0, 0.0)));
        let metadata = tag_metadata(&reversed, DataType::Double).expect("valid");
        assert_eq!(metadata.eu_range, Some(EuRange::new(0.0, 100.0)));
        // ビットには単位・レンジを付けない（説明は付く）。
        let bit = TagEntry {
            comment: "運転中".to_owned(),
            unit: Some("℃".to_owned()),
            ..entry_of("bit", None)
        };
        assert_eq!(
            tag_metadata(&bit, DataType::Boolean),
            Ok(TagMetadata::new().with_description("運転中"))
        );
    }

    #[test]
    fn invalid_metadata_is_an_error_so_the_tag_is_published_without_it() {
        let too_long = TagEntry {
            comment: "あ".repeat(banto_opcua_server::model::MAX_STRING_BYTES),
            ..entry_of("i16", None)
        };
        assert_eq!(
            tag_metadata(&too_long, DataType::Int16),
            Err(MetadataError::TextTooLong)
        );
        let infinite = entry_of("i16", Some(scaling(0.0, f64::INFINITY)));
        assert_eq!(
            tag_metadata(&infinite, DataType::Double),
            Err(MetadataError::InvalidRange)
        );
    }

    // ---- #623 PR6: サービスでは起動の前に置き場の木を握る ----

    #[cfg(windows)]
    fn junction(link: &std::path::Path, target: &std::path::Path) {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("mklink");
        assert!(status.success(), "mklink /J に失敗した");
    }

    /// `Mode::Guarded` で握った profile（今の利用者を所有者として許す）の組と、その `pki` の
    /// 置き場。`service` なら [`crate::opcua_pki::PkiProfile::pin`] を `Some` にする。
    #[cfg(windows)]
    fn held_profile(
        root: &std::path::Path,
        service: bool,
    ) -> (
        crate::profile_lock::ProfileDirs,
        crate::opcua_pki::PkiProfile,
    ) {
        let paths =
            crate::profile_paths::resolve_profile_paths(root, "pin").expect("valid profile id");
        std::fs::create_dir_all(paths.profile_dir.parent().expect("profiles")).unwrap();
        let mut spec = crate::profile_lock::plain_profile_root_spec(&paths);
        spec.mode = banto_safe_root::Mode::Guarded;
        let me = banto_safe_root::acl::current_user_sid().expect("今の利用者の SID");
        spec.owners = vec![me.clone()];
        let dirs = crate::profile_lock::open_profile_dirs(&spec, None).expect("open dirs");
        let profile = crate::opcua_pki::PkiProfile {
            dir: dirs.profile.final_path().to_path_buf(),
            id: "pin".to_owned(),
            pin: service.then(|| crate::opcua_pki::PkiPinBase {
                profile: dirs.profile.clone(),
                data: dirs.data.clone(),
                access: banto_safe_root::DirAccess::with_install_user(me),
            }),
        };
        (dirs, profile)
    }

    #[cfg(windows)]
    async fn start_with(
        pki: PathBuf,
        profile: crate::opcua_pki::PkiProfile,
    ) -> Result<Started, String> {
        start_with_settings(&enabled(free_port()), pki, profile).await
    }

    #[cfg(windows)]
    async fn start_with_settings(
        settings: &OpcUaSettings,
        pki: PathBuf,
        profile: crate::opcua_pki::PkiProfile,
    ) -> Result<Started, String> {
        let config = server_config(settings, Some(&pki)).expect("config");
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || start_blocking(&handle, config, Some(&profile)))
            .await
            .expect("start_blocking")
    }

    /// サービスの経路では、`pki` か `own` がジャンクションなら、置き場の木を握る段で
    /// （鍵を作る・読む前に）断り、ジャンクションの先に何も作らない。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_junction_in_the_pki_tree_stops_the_service_start() {
        for linked in [&["pki"][..], &["pki", "own"][..]] {
            let root = crate::test_support::TempDir::new("opcua-service-pin-junction");
            let outside = crate::test_support::TempDir::new("opcua-service-pin-outside");
            let (dirs, profile) = held_profile(root.path(), true);
            let pki = crate::opcua_pki::pki_dir(dirs.data.final_path());
            let link = linked
                .iter()
                .fold(pki.parent().expect("opcua").to_path_buf(), |dir, name| {
                    dir.join(name)
                });
            std::fs::create_dir_all(link.parent().expect("parent")).unwrap();
            junction(&link, outside.path());

            let reason = match start_with(pki, profile).await {
                Ok(_) => panic!("{linked:?}: ジャンクションの置き場で起動した"),
                Err(reason) => reason,
            };
            assert!(reason.contains("握れない"), "{linked:?}: {reason}");
            assert!(
                std::fs::read_dir(outside.path()).unwrap().next().is_none(),
                "{linked:?}: ジャンクションの先に作った"
            );
        }
    }

    /// サービスの経路で握ったまま起動でき、握った木の中に鍵と証明書ができる。起動中は
    /// `own` を改名できず、止めて握りを放すと改名できる。2 回目（既存の鍵を読む経路）も成功する。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_service_pin_starts_and_writes_keys_inside_the_held_tree() {
        let root = crate::test_support::TempDir::new("opcua-service-pin-start");
        let (dirs, profile) = held_profile(root.path(), true);
        let pki = crate::opcua_pki::pki_dir(dirs.data.final_path());
        let own = pki.join("own");
        let moved = pki.join("own-moved");

        let Started { server, pki_pin } = start_with(pki.clone(), profile.clone())
            .await
            .expect("first start under the pin");
        let pki_pin = pki_pin.expect("service start holds the pki tree");
        let cert = own.join("cert.der");
        let key = pki.join("private").join("private.pem");
        let first = (std::fs::read(&cert).unwrap(), std::fs::read(&key).unwrap());
        assert!(!first.0.is_empty() && !first.1.is_empty());
        assert!(
            std::fs::rename(&own, &moved).is_err(),
            "own は起動中に改名できない"
        );
        server.shutdown().await.expect("shutdown");
        drop(pki_pin);

        std::fs::rename(&own, &moved).expect("握りを放すと改名できる");
        std::fs::rename(&moved, &own).unwrap();
        // 本番のサービスは SYSTEM（フルコントロール）で再び開く。ここでは非昇格の利用者が
        // 作った木なので、開き直しに要る WRITE_OWNER を持つよう、利用者にフルを足す。
        let opcua = pki.parent().expect("opcua");
        let who = format!(
            r"{}\{}",
            std::env::var("USERDOMAIN").expect("USERDOMAIN"),
            std::env::var("USERNAME").expect("USERNAME")
        );
        let granted = std::process::Command::new("icacls")
            .arg(opcua)
            .args(["/grant", &format!("{who}:(OI)(CI)(F)"), "/T", "/Q"])
            .output()
            .expect("icacls");
        assert!(granted.status.success(), "icacls: {granted:?}");
        let Started { server, pki_pin } = start_with(pki.clone(), profile)
            .await
            .expect("second start reads the existing key");
        assert!(pki_pin.is_some());
        assert_eq!(std::fs::read(&cert).unwrap(), first.0);
        assert_eq!(std::fs::read(&key).unwrap(), first.1);
        server.shutdown().await.expect("shutdown");
        drop(pki_pin);
    }

    /// #1017: サービスの経路で置き場の木を握ったままでも、知らない相手の証明書を
    /// `rejected/` に置け、信頼へ移すと次の接続から通る。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_trust_list_works_inside_the_held_tree() {
        let root = crate::test_support::TempDir::new("opcua-service-pin-trust");
        let client_pki = tempfile::tempdir().expect("client PKI");
        let (dirs, profile) = held_profile(root.path(), true);
        let pki = crate::opcua_pki::pki_dir(dirs.data.final_path());
        let Started { server, pki_pin } =
            start_with_settings(&secure_only(free_port()), pki.clone(), profile)
                .await
                .expect("start under the pin");
        assert!(pki_pin.is_some());
        trust_server(client_pki.path(), &pki);
        let config = client_config(
            server.endpoint(),
            client_pki.path(),
            SecurityPolicy::Basic256Sha256,
            MessageSecurityMode::SignAndEncrypt,
        );
        let refused = OpcUaClient::connect_with(config.clone())
            .await
            .expect_err("unknown certificate");
        assert!(
            matches!(refused, ClientError::ClientCertificateRejected(_)),
            "{refused}"
        );
        let pending = server.trust_list().certificates().expect("list");
        assert_eq!(pending.len(), 1);
        server
            .trust_list()
            .trust(&pending[0].info.thumbprint)
            .expect("trust");
        let client = OpcUaClient::connect_with(config).await.expect("trusted");
        assert_eq!(client.read_server_state().await.expect("read"), 0);
        client.disconnect().await.expect("disconnect");
        server.shutdown().await.expect("shutdown");
        drop(pki_pin);
    }

    /// デスクトップの経路（`pin` が `None`）は今まで通り握らず、パスのままの確かめ
    /// （[`crate::opcua_pki::prepare`]）で断る（`own` がジャンクションのとき）。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_desktop_start_does_not_pin_and_keeps_the_path_checks() {
        let root = crate::test_support::TempDir::new("opcua-desktop-no-pin");
        let outside = crate::test_support::TempDir::new("opcua-desktop-no-pin-outside");
        let (dirs, profile) = held_profile(root.path(), false);
        assert!(profile.pin.is_none());
        let pki = crate::opcua_pki::pki_dir(dirs.data.final_path());
        std::fs::create_dir_all(&pki).unwrap();
        junction(&pki.join("own"), outside.path());

        let reason = match start_with(pki, profile).await {
            Ok(_) => panic!("ジャンクションの own で起動した"),
            Err(reason) => reason,
        };
        assert!(!reason.contains("握れない"), "{reason}");
        assert!(reason.contains("使えないため"), "{reason}");
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }
}
