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
//!   進まない。本番の starter は `spawn_blocking` の中で `block_on` して
//!   blocking 用のスレッドで実行する。listener のタスクは OPC UA 専用の
//!   runtime（下の「接続を必ず切る」）に spawn される。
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
//!
//! ## 信頼をやめたときの切断と、証明書の作り直し（#1017、opcua-security-design §3.2・§3.4）
//!
//! 証明書の API（[`crate::opcua_certificates`]）が使う口。
//! - [`OpcUaPublisher::restart`] は、同じ設定でもサーバーを止めて起動し直す。信頼の一覧は
//!   接続のときにしか見られないので、信頼を外したことを保存した**後に**呼び、今の接続を全部切る。
//!   世代を進めるので、起動の途中だった古い回が開いた接続も捨てられる。起動し直しに失敗したら
//!   止まったまま（`failed`）で、古い listener には戻さない。
//! - [`OpcUaPublisher::regenerate`] は、listener を止めて前の起動の後始末が終わってから鍵と
//!   証明書を作り直し、続けて起動する。起動タスクの鎖の中で行うので、作り直しの途中の組を
//!   別の起動が読まない。組の状態が分からない失敗のときは起動しない。
//! - 起動のたびに、サーバーを開く前に、管理者が断った証明書（DB）を信頼の一覧から外す
//!   （[`crate::opcua_certificates::CertificateGate::enforce`]）。外せなければ起動しない。
//! - **接続を必ず切る**: サーバーは専用の tokio runtime（[`ServerRuntime`]）で動かし、止める
//!   ときは [`STOP_LIMIT`] まで普通に閉じるのを待ってから runtime ごと終わらせる。
//!   async-opcua の停止は、接続ごとに残りの応答を送り終えるのを待つので、受け取らない相手が
//!   1 つあると終わらず、その接続も残るため。
//!
//! ## API キーが使えなくなったときの切断（#1017、opcua-security-design §3.3）
//!
//! 照合と、使われたキーの覚えは [`crate::opcua_keys`]。キーが使えなくなったら、DB に保存した後に
//! [`OpcUaPublisher::cut_key`]（失効・削除の口は [`CollectorManager::cut_opcua_key`] から）を呼ぶ。
//! 使われたキーなら [`OpcUaPublisher::restart`] で全部の接続を切る。これらを通らない変更（期限切れ・
//! DB の直接の書き換え）は、[`OpcUaPublisher::spawn_key_watch`] が [`KEY_CHECK_INTERVAL`] ごとに
//! 見つける。
//! - 覚えは、起動タスクが前の起動の後始末を待ち終えてから、次のサーバーを開く直前に消す
//!   （[`OpcUaPublisher::run_start`]）。ほかでは消さない。
//! - ロックの順序は「設定の書込みの鍵 → 証明書の gate」「`inner`」「覚え」で、覚えがいちばん内側。
//!   覚えと `inner` は同時に持たない（覚えのロックを離してから起動し直す）。

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use banto_collect::Quality;
use banto_opcua_server::model::{
    publish_data_type, DataType, EngineeringUnits, EuRange, MessageSecurityMode, MetadataError,
    Quality as UaQuality, SampleTimestamps, SecurityPolicy, TagMetadata, TagType, ValueScaling,
};
use banto_opcua_server::{
    Error as UaError, OpcUaServer, RunningServer, SecurityEvent, ServerConfig, ServerHandlers,
    TagReading,
};
use futures_util::future::{BoxFuture, FutureExt};
use serde::Serialize;
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;

use crate::background_task::{sleep_or_stop, SignalledTask};
use crate::hub::{read_current_view, CollectorManager, CurrentView, Route, TagEntry};
use crate::hub_log::log_err_line;
use crate::opcua_certificates::{CertificateGate, OpcUaRestart, RESTART_WAIT};
use crate::opcua_keys::OpcUaKeys;
use crate::opcua_pki::PkiPlace;
use crate::settings::OpcUaSettings;

const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// `initialize` が listener の起動の結果を待つ上限（ハング検出用）。超えたら
/// 警告の行を出して Hub の起動を続ける（状態は `starting` のまま見える）。
const SETTLE_LIMIT: Duration = Duration::from_secs(120);

/// 使われたキーがまだ使えるかを点検する間隔。
const KEY_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// 利用者を断った記録を監査へ書く間隔。
const DENIAL_FLUSH_INTERVAL: Duration = Duration::from_secs(2);

/// listener と接続が普通に閉じるのを待つ上限。超えたら接続を強制的に切る。
const STOP_LIMIT: Duration = Duration::from_secs(3);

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

/// 接続の記録（`GET /api/opcua-connections`）だけの状態。停止を待つ間は前の接続がまだ
/// 切れていないことがあるので、[`OpcUaState::Stopped`] と分ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectionLogState {
    Stopped,
    Starting,
    Running,
    /// サーバーを外して、停止が終わるのを待っている。
    Stopping,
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

/// 起動できた listener と、それが動く runtime、サービスで握った鍵と証明書の置き場の木
/// （#623 PR6。[`crate::opcua_pki::pin`]）。置き場の木は listener と一緒に持ち、止めたら離す。
struct Started {
    server: RunningServer,
    runtime: ServerRuntime,
    pki_pin: Option<crate::opcua_pki::PkiPin>,
}

/// OPC UA サーバー（listener と接続のタスク）だけの runtime。止めるときに接続を必ず切るために
/// Hub の runtime と分ける（モジュール doc「接続を必ず切る」）。
struct ServerRuntime(Option<tokio::runtime::Runtime>);

impl ServerRuntime {
    fn new() -> Result<Self, String> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("hub-opcua")
            .enable_all()
            .build()
            .map(|runtime| Self(Some(runtime)))
            .map_err(|err| format!("OPC UA のスレッドを作れません: {err}"))
    }

    fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.0
            .as_ref()
            .expect("runtime は stop で消費するまである")
            .block_on(future)
    }

    /// 残っているタスク（接続）を捨てて、スレッドが終わるまで待つ。
    async fn stop(mut self) {
        if let Some(runtime) = self.0.take() {
            let _ = tokio::task::spawn_blocking(move || runtime.shutdown_timeout(STOP_LIMIT)).await;
        }
    }
}

impl Drop for ServerRuntime {
    fn drop(&mut self) {
        // async の中で runtime をそのまま落とすと panic するので、待たずに終わらせる。
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

/// listener を止め、全部の接続を切る。
async fn stop_server(server: RunningServer, runtime: ServerRuntime) {
    match tokio::time::timeout(STOP_LIMIT, server.shutdown()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => log_err_line(&format!("banto-hub: OPC UA の停止に失敗しました: {err}")),
        Err(_) => log_err_line("banto-hub: OPC UA の接続の一部が閉じないので、強制的に切ります"),
    }
    runtime.stop().await;
}

/// 鍵と証明書を作り直す関数。本番は [`crate::opcua_certificates::regenerate`]。
pub(crate) type Regenerator =
    Arc<dyn Fn(ServerConfig) -> BoxFuture<'static, RegenerateOutcome> + Send + Sync>;

/// 作り直しの結果。理由には絶対パスを入れない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RegenerateOutcome {
    /// 新しい組に置き換えた。
    Regenerated,
    /// 失敗したが、元の組はそのまま。
    Unchanged(String),
    /// 失敗し、鍵と証明書の組の状態が分からない。サーバーは起動しない。
    Inconsistent(String),
}

/// [`OpcUaPublisher::regenerate`] を受け付けたか。
pub(crate) enum Regeneration {
    /// 設定をまだ読んでいない（Hub の起動の途中）か、終了中。
    NotReady,
    /// 保存した設定が不正で、証明書に載せる名前を決められない。
    InvalidSettings(String),
    Started {
        /// 作り直しの結果。タスクが異常終了したら `Err`。
        outcome: tokio::sync::oneshot::Receiver<RegenerateOutcome>,
        /// OPC UA が有効なら、続く起動の世代。
        generation: Option<u64>,
    },
}

/// 起動し直しの結果（[`OpcUaPublisher::wait_restart`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpcUaRestartResult {
    /// 動いていなかったので、起動し直していない。
    NotRunning,
    /// 起動し直した。
    Running,
    /// 起動に失敗し、止まったまま。
    Failed,
    /// まだ起動している。結果は `GET /api/opcua-status` に出る。
    Starting,
    /// 待つ間に、別の操作（設定の変更・終了など）が引き継いだ。前の接続は切れている。
    Superseded,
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
///
/// `gate` は管理者が断った証明書の記録、`keys` は利用者の照合（どちらも `None` はテストだけ）。
fn real_starter(
    profile: Option<crate::opcua_pki::PkiProfile>,
    gate: Option<CertificateGate>,
    keys: Option<Arc<OpcUaKeys>>,
) -> Starter {
    Arc::new(move |config| {
        let profile = profile.clone();
        let gate = gate.clone();
        let keys = keys.clone();
        Box::pin(async move {
            let handle = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                start_blocking(
                    &handle,
                    config,
                    profile.as_ref(),
                    gate.as_ref(),
                    keys.as_ref(),
                )
            })
            .await
            .map_err(|err| format!("OPC UA の起動処理が異常終了しました: {err}"))?
        })
    })
}

/// blocking 用のスレッドで行う起動の本体（置き場を握る（サービスだけ）→ 置き場の確かめ →
/// 断った証明書を信頼の一覧から外す → `OpcUaServer::start`）。`handle` は Hub の runtime
/// （DB を読む。利用者の照合もここで行う）。
///
/// サービス（`profile.pin` が `Some`）では、鍵を作る・読む前に置き場の木を握り
/// （[`crate::opcua_pki::pin`]。#623 PR6）、banto-opcua には握ったハンドルの本当のパスを渡す。
/// 握った木は返す [`Started`] に入れて、listener が動いている間持つ。
fn start_blocking(
    handle: &tokio::runtime::Handle,
    mut config: ServerConfig,
    profile: Option<&crate::opcua_pki::PkiProfile>,
    gate: Option<&CertificateGate>,
    keys: Option<&Arc<OpcUaKeys>>,
) -> Result<Started, String> {
    #[cfg(test)]
    start_gate::wait(config.port);
    let mut pki_pin = None;
    if let Some(dir) = &config.pki_dir {
        let opened = crate::opcua_pki::open(dir, profile)?;
        if let Some(gate) = gate {
            handle.block_on(gate.enforce(opened.dir()))?;
        }
        config.pki_dir = Some(opened.dir().to_path_buf());
        pki_pin = opened.into_pin();
    }
    let pki_dir = config.pki_dir.clone();
    let mut handlers = ServerHandlers::default();
    if let Some(keys) = keys {
        handlers = handlers.with_user_authenticator(keys.authenticator(handle.clone()));
    }
    let runtime = ServerRuntime::new()?;
    let server = runtime
        .block_on(OpcUaServer::start_with_handlers(config, handlers))
        .map_err(|err| describe_start_error(&err, pki_dir.as_deref()))?;
    Ok(Started {
        server,
        runtime,
        pki_pin,
    })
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
    /// [`OpcUaPublisher::server`] が動く runtime。`server` と一緒に入れ、一緒に止める。
    runtime: Option<ServerRuntime>,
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
    /// 動いているサーバー。入れ替えは `inner` のロックの下でだけ行う。`inner` は停止を待つ数秒の間も
    /// 握られるので、接続の記録（[`Self::security_events`]）が待たずに読めるように外に置く。
    /// このロックは await をまたいで握らない。
    server: RwLock<Option<RunningServer>>,
    /// 状態は `inner` のロックの下でだけ書く（世代の判定と同じ順序に乗せる）。
    status: watch::Sender<OpcUaStatus>,
    starter: Starter,
    regenerator: Regenerator,
    /// 鍵と証明書の置き場（[`crate::opcua_pki`]）。`None` は起動のたびの一時 PKI
    /// （テストだけ）。
    place: Option<PkiPlace>,
    /// 管理者が断った証明書の記録（起動のときと、証明書の API が使う）。
    gate: CertificateGate,
    /// 利用者の照合と、使われたキーの覚え。
    keys: Arc<OpcUaKeys>,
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
        let gate = CertificateGate::new(manager.pool());
        let keys = OpcUaKeys::new(manager.pool(), manager.clock());
        let place = PkiPlace {
            dir: pki_dir,
            profile: profile.clone(),
        };
        Self::with_starter(
            manager,
            real_starter(profile, Some(gate.clone()), Some(keys.clone())),
            crate::opcua_certificates::regenerator(place.clone()),
            Some(place),
            gate,
            keys,
        )
    }

    fn with_starter(
        manager: Arc<CollectorManager>,
        starter: Starter,
        regenerator: Regenerator,
        place: Option<PkiPlace>,
        gate: CertificateGate,
        keys: Arc<OpcUaKeys>,
    ) -> Arc<Self> {
        let publisher = Arc::new(Self {
            manager,
            server: RwLock::new(None),
            inner: Mutex::new(Inner {
                runtime: None,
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
            regenerator,
            place,
            gate,
            keys,
        });
        publisher.manager.set_opcua_publisher(&publisher);
        publisher
    }

    /// 鍵と証明書の置き場（証明書の API が、サーバーと同じ決まりで使う）。
    pub(crate) fn place(&self) -> Option<&PkiPlace> {
        self.place.as_ref()
    }

    /// 管理者が断った証明書の記録。
    pub(crate) fn gate(&self) -> &CertificateGate {
        &self.gate
    }

    /// 利用者の照合と、使われたキーの覚え。
    #[cfg(test)]
    pub(crate) fn keys(&self) -> &Arc<OpcUaKeys> {
        &self.keys
    }

    /// 今の listener の状態（`GET /api/opcua-status`）。
    pub fn status(&self) -> OpcUaStatus {
        self.status.borrow().clone()
    }

    /// 今の状態と、動いているサーバーが持つ接続の記録（古い順）。起動・停止を待たない。
    /// 記録はサーバーと一緒に消えるので、動いていなければ空。
    pub(crate) fn security_events(&self) -> (ConnectionLogState, Vec<SecurityEvent>) {
        let server = self.server.read().unwrap_or_else(PoisonError::into_inner);
        match (server.as_ref(), self.status.borrow().state) {
            (Some(server), _) => (ConnectionLogState::Running, server.security_events()),
            // 止めている途中。状態の書き換えは停止が終わってからなので、まだ `Running` と出る。
            (None, OpcUaState::Running) => (ConnectionLogState::Stopping, Vec::new()),
            (None, OpcUaState::Stopped) => (ConnectionLogState::Stopped, Vec::new()),
            (None, OpcUaState::Starting) => (ConnectionLogState::Starting, Vec::new()),
            (None, OpcUaState::Failed) => (ConnectionLogState::Failed, Vec::new()),
        }
    }

    fn replace_server(&self, server: Option<RunningServer>) -> Option<RunningServer> {
        let mut current = self.server.write().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *current, server)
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
        self.begin_start(&mut inner, settings).await;
    }

    /// 世代を進め、動いている listener を止めて、`settings` で起動を始める（`inner` のロックの
    /// 下で。起動の完了は待たない）。進めた世代を返す。
    async fn begin_start(self: &Arc<Self>, inner: &mut Inner, settings: &OpcUaSettings) -> u64 {
        inner.generation += 1;
        let generation = inner.generation;
        self.stop_listener(inner).await;
        inner.settings = Some(settings.clone());
        if !settings.enabled {
            self.status.send_replace(OpcUaStatus::stopped(generation));
            return generation;
        }
        let config = match self.config_for(settings) {
            Ok(config) => config,
            Err(reason) => {
                log_err_line(&format!("banto-hub: OPC UA を起動しません: {reason}"));
                self.status
                    .send_replace(OpcUaStatus::failed(generation, reason));
                return generation;
            }
        };
        self.status.send_replace(OpcUaStatus::starting(generation));
        let previous = inner.start_task.take();
        let publisher = self.clone();
        inner.start_task = Some(tokio::spawn(self.clone().guarded(generation, async move {
            publisher.run_start(generation, config, previous).await;
        })));
        generation
    }

    fn config_for(&self, settings: &OpcUaSettings) -> Result<ServerConfig, String> {
        server_config(
            settings,
            self.place.as_ref().map(|place| place.dir.as_path()),
        )
    }

    /// 起動タスクを走らせ、panic したら [`Self::fail_after_panic`] で終える。
    async fn guarded(
        self: Arc<Self>,
        generation: u64,
        task: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        if let Err(panic) = AssertUnwindSafe(task).catch_unwind().await {
            self.fail_after_panic(generation, panic_message(&*panic))
                .await;
        }
    }

    /// 起動中か起動済みなら、今の設定のまま止めて起動し直し、全部の接続を切る（モジュール doc
    /// 「信頼をやめたときの切断」）。戻ったときには前の listener と接続は無い（起動の途中だった
    /// 回は、終わりしだい捨てられる）。始めた起動の世代を返す。結果は [`Self::wait_restart`]。
    ///
    /// 止まっている・失敗している・終了中なら切る接続が無いので、何もせずに `None`。失敗して
    /// 止まっているサーバーを、ここから起動しない（鍵と証明書の組が分からずに止めたことがある）。
    pub(crate) async fn restart(self: &Arc<Self>) -> Option<u64> {
        let mut inner = self.inner.lock().await;
        let state = self.status.borrow().state;
        if inner.stopping || !matches!(state, OpcUaState::Starting | OpcUaState::Running) {
            return None;
        }
        let settings = inner.settings.clone()?;
        Some(self.begin_start(&mut inner, &settings).await)
    }

    /// キー `id` が使えなくなったことを DB に**保存した後に**呼ぶ。OPC UA で使われたキーなら、
    /// サーバーを起動し直して全部の接続を切り、結果を待つ。使われていなければ `None`。
    ///
    /// 途中で捨てられると切らないまま終わるので、切り離したタスクから呼ぶ。
    pub(crate) async fn cut_key(self: &Arc<Self>, id: i64) -> Option<OpcUaRestart> {
        self.cut_keys(&[id]).await
    }

    async fn cut_keys(self: &Arc<Self>, ids: &[i64]) -> Option<OpcUaRestart> {
        let used = self.keys.used_among(ids).await;
        if used.is_empty() {
            return None;
        }
        log_err_line(&format!(
            "banto-hub: OPC UA で使われた API キー（id {used:?}）が使えなくなったので、OPC UA の全部の接続を切ります"
        ));
        let generation = self.restart().await;
        let (result, error) = self.wait_restart(generation, RESTART_WAIT).await;
        Some(OpcUaRestart { result, error })
    }

    /// 使われたキーを点検し、使えなくなったものがあれば切る（失効の口を通らない変更と期限切れ）。
    /// 動いていなければ何もしない。起動の途中は、起動済みになった後の回で見る。
    pub(crate) async fn check_keys(self: &Arc<Self>) -> Option<OpcUaRestart> {
        if self.status.borrow().state != OpcUaState::Running {
            return None;
        }
        let dead = self.keys.unusable().await;
        // 見ている間に失効の口が切っていれば、覚えはもう無い。
        self.cut_keys(&dead).await
    }

    /// 使われたキーを周期で点検するタスク。DB を触るので、止めるのは合図（abort しない）。
    pub(crate) fn spawn_key_watch(self: &Arc<Self>) -> SignalledTask {
        self.spawn_key_watch_every(KEY_CHECK_INTERVAL)
    }

    pub(crate) fn spawn_key_watch_every(self: &Arc<Self>, period: Duration) -> SignalledTask {
        let publisher = self.clone();
        SignalledTask::spawn(move |stop| async move {
            while !sleep_or_stop(&stop, period).await {
                publisher.check_keys().await;
            }
        })
    }

    /// 利用者を断った記録を監査へ書くタスク。点検とは別にする（[`crate::opcua_keys`]）。止める合図は
    /// [`Self::shutdown`] の後に出す。
    pub(crate) fn spawn_denial_writer(&self) -> SignalledTask {
        self.keys.spawn_denial_writer(DENIAL_FLUSH_INTERVAL)
    }

    /// 終わっていない照合と、監査に書けていない断りの件数（終了のログ用）。
    pub(crate) fn denials_left(&self) -> (usize, u64) {
        self.keys.left()
    }

    /// `generation` の起動が終わるのを `limit` まで待ち、結果と（失敗なら）理由を返す。理由から
    /// 絶対パスは除く。
    pub(crate) async fn wait_restart(
        &self,
        generation: Option<u64>,
        limit: Duration,
    ) -> (OpcUaRestartResult, Option<String>) {
        let Some(generation) = generation else {
            return (OpcUaRestartResult::NotRunning, None);
        };
        let mut status = self.status.subscribe();
        let _ = tokio::time::timeout(
            limit,
            status.wait_for(|status| {
                status.generation != generation || status.state != OpcUaState::Starting
            }),
        )
        .await;
        let status = self.status();
        if status.generation != generation {
            return (OpcUaRestartResult::Superseded, None);
        }
        match status.state {
            OpcUaState::Running => (OpcUaRestartResult::Running, None),
            OpcUaState::Starting => (OpcUaRestartResult::Starting, None),
            OpcUaState::Stopped => (OpcUaRestartResult::NotRunning, None),
            OpcUaState::Failed => {
                let reason = status.error.unwrap_or_default();
                let reason = match &self.place {
                    Some(place) => place.redact(&reason),
                    None => reason,
                };
                (OpcUaRestartResult::Failed, Some(reason))
            }
        }
    }

    /// 始めた起動が全部終わるまで `limit` を上限に待つ。設定をまだ読んでいない・終了中・
    /// 待ちきれないなら `false`。起動は自分の証明書を作り直すことがあるので、証明書を見て
    /// 決める前に使う（無効にした後も前の起動は続くので、状態でなくタスクの終わりを見る）。
    pub(crate) async fn wait_starts(&self, limit: Duration) -> bool {
        tokio::time::timeout(limit, async {
            loop {
                {
                    let inner = self.inner.lock().await;
                    if inner.stopping || inner.settings.is_none() {
                        return false;
                    }
                    if inner
                        .start_task
                        .as_ref()
                        .is_none_or(JoinHandle::is_finished)
                    {
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or(false)
    }

    /// 自分の鍵と証明書を作り直し、OPC UA が有効なら続けて起動する（モジュール doc）。
    /// 失敗して止まっていたときも起動する（設定の保存と同じ再試行）。
    pub(crate) async fn regenerate(self: &Arc<Self>) -> Regeneration {
        let mut inner = self.inner.lock().await;
        if inner.stopping {
            return Regeneration::NotReady;
        }
        let Some(settings) = inner.settings.clone() else {
            return Regeneration::NotReady;
        };
        let config = match self.config_for(&settings) {
            Ok(config) => config,
            Err(reason) => return Regeneration::InvalidSettings(reason),
        };
        if settings.enabled {
            inner.generation += 1;
            self.stop_listener(&mut inner).await;
            self.status
                .send_replace(OpcUaStatus::starting(inner.generation));
        }
        let generation = inner.generation;
        let previous = inner.start_task.take();
        let (done, outcome) = tokio::sync::oneshot::channel();
        let publisher = self.clone();
        inner.start_task = Some(tokio::spawn(self.clone().guarded(generation, async move {
            publisher
                .run_regenerate(generation, settings.enabled, config, previous, done)
                .await;
        })));
        Regeneration::Started {
            outcome,
            generation: settings.enabled.then_some(generation),
        }
    }

    /// 作り直しのタスクの本体。前の起動の後始末を待ってから作り直し、起動まで続ける。
    async fn run_regenerate(
        self: Arc<Self>,
        generation: u64,
        enabled: bool,
        config: ServerConfig,
        previous: Option<JoinHandle<()>>,
        done: tokio::sync::oneshot::Sender<RegenerateOutcome>,
    ) {
        if let Some(previous) = previous {
            let _ = previous.await;
        }
        if self.inner.lock().await.stopping {
            let _ = done.send(RegenerateOutcome::Unchanged(
                "Hub を終了しているため、作り直していません".to_owned(),
            ));
            return;
        }
        let outcome = (self.regenerator)(config.clone()).await;
        if let RegenerateOutcome::Inconsistent(reason) = &outcome {
            log_err_line(&format!("banto-hub: OPC UA を起動しません: {reason}"));
            let inner = self.inner.lock().await;
            if enabled && !inner.stopping && inner.generation == generation {
                self.status
                    .send_replace(OpcUaStatus::failed(generation, reason.clone()));
            }
            let _ = done.send(outcome);
            return;
        }
        let _ = done.send(outcome);
        if enabled {
            self.run_start(generation, config, None).await;
        }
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
        // 前のサーバーは全部止まり、次はまだ開いていない。使われたキーの覚えを消せるのはここだけ
        // （モジュール doc「API キーが使えなくなったときの切断」）。
        self.keys.forget_used().await;
        let opened = describe_endpoints(&config);
        let result = (self.starter)(config).await;
        let mut inner = self.inner.lock().await;
        if inner.stopping || inner.generation != generation {
            // 起動の間に無効化・再設定・終了が来た。古い起動の結果は状態に
            // 書かず、起動できた listener は止める（ロックは外して止める。
            // 次の起動タスクはこのタスクの終わりを待つので重ならない）。
            drop(inner);
            if let Ok(started) = result {
                stop_server(started.server, started.runtime).await;
                // 握った置き場の木は、listener を止めてから離す。
                drop(started.pki_pin);
            }
            return;
        }
        let Started {
            server,
            runtime,
            pki_pin,
        } = match result {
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
        let running = OpcUaStatus::running(generation, server.endpoint().to_owned());
        // 状態を見て待つ側は `inner` を取らずにサーバーを読むので、先にサーバーを入れる。
        self.replace_server(Some(server));
        inner.runtime = Some(runtime);
        self.status.send_replace(running);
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
    async fn stop_listener(&self, inner: &mut Inner) {
        if let Some(worker) = inner.worker.take() {
            worker.abort();
            let _ = worker.await;
        }
        let server = self.replace_server(None);
        if let (Some(server), Some(runtime)) = (server, inner.runtime.take()) {
            stop_server(server, runtime).await;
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
        let server = self.server.read().unwrap_or_else(PoisonError::into_inner);
        let Some(server) = server.as_ref() else {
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
        self.stop_listener(&mut inner).await;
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
        self.server
            .read()
            .unwrap_or_else(PoisonError::into_inner)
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
        })
        // 匿名を断るのは API キーを求めるときだけ。送られてきた利用者名は、どちらでも照合する。
        .with_anonymous(!settings.require_api_key);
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
    if !config.allow_anonymous {
        kinds.push("API キーが必要");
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
pub(crate) mod tests {
    use super::*;
    use banto_opcua_client::{ClientConfig, Error as ClientError, OpcUaClient, ReconnectPolicy};
    use banto_opcua_server::{model::MappedValue, TrustList, TrustState};
    use std::sync::atomic::{AtomicUsize, Ordering};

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
                real_starter(None, None, None)(config).await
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
        let gate = CertificateGate::new(manager.pool());
        let place = pki_dir.map(|dir| PkiPlace { dir, profile: None });
        let regenerator: Regenerator = Arc::new(|_| {
            Box::pin(async {
                RegenerateOutcome::Unchanged("試験では作り直さない".to_owned())
            })
        });
        let keys = OpcUaKeys::new(manager.pool(), manager.clock());
        OpcUaPublisher::with_starter(manager, starter, regenerator, place, gate, keys)
    }

    pub(crate) fn free_port() -> u16 {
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
            // 新しい DB なので、今の版は既定値のもの。
            .header(
                "If-Match",
                format!(
                    "\"{}\"",
                    crate::settings::OpcUaSettings::default().revision()
                ),
            )
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_string(&disabled(port)).expect("body"),
            ))
            .expect("request");
        let call = tokio::spawn(router.oneshot(request));
        // 切り離したタスクが数えられ、保存を終えて publisher の lock の前で止まるまで待つ。
        let saved = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let config = crate::settings::read_opcua_config(&pool)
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
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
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
    pub(crate) fn secure_only(port: u16) -> OpcUaSettings {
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
    pub(crate) fn client_config(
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
    pub(crate) fn trust_server(client_pki: &std::path::Path, server_pki: &std::path::Path) {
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
        let publisher = publisher_with(real_starter(None, None, None)).await;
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
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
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

    /// `server` への TCP の中継。受けた接続の数と、サーバーが返した OPN（SecureChannel を
    /// 開く・更新する要求への応答）の数を数える。メッセージの種類は、暗号化していても読める。
    async fn counting_relay(
        server: std::net::SocketAddr,
    ) -> (std::net::SocketAddr, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the relay");
        let address = listener.local_addr().expect("relay address");
        let (connections, opened) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let counts = (connections.clone(), opened.clone());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                counts.0.fetch_add(1, Ordering::SeqCst);
                let upstream = tokio::net::TcpStream::connect(server)
                    .await
                    .expect("relay to the server");
                let (mut from_client, mut to_client) = client.into_split();
                let (mut from_server, mut to_server) = upstream.into_split();
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut from_client, &mut to_server).await;
                });
                let opened = counts.1.clone();
                tokio::spawn(async move {
                    // 見出しは、種類 3 バイト・塊 1 バイト・全体の長さ（リトルエンディアン）。
                    let mut header = [0u8; 8];
                    while from_server.read_exact(&mut header).await.is_ok() {
                        let size = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
                        let mut body = vec![0; size as usize - header.len()];
                        if from_server.read_exact(&mut body).await.is_err() {
                            break;
                        }
                        if &header[..3] == b"OPN" {
                            opened.fetch_add(1, Ordering::SeqCst);
                        }
                        if to_client.write_all(&header).await.is_err()
                            || to_client.write_all(&body).await.is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });
        (address, connections, opened)
    }

    /// #653: 暗号化の接続が SecureChannel の更新（Renew）をまたいでも、同じセッションで
    /// 読み続けられる（同じ接続・同じ方式と証明書の更新は、断らない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_session_keeps_reading_across_secure_channel_renewals() {
        use opcua::{
            client::{ClientBuilder, IdentityToken},
            types::{
                MessageSecurityMode as Mode, NodeId, ReadValueId, TimestampsToReturn, UAString,
            },
        };
        /// クライアントが要求するトークンの寿命。この 3/4 を過ぎた次の送信で更新する。
        const LIFETIME_MS: u32 = 2_000;

        let root = crate::test_support::TempDir::new("opcua-renew");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let client_pki = tempfile::tempdir().expect("client PKI");
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
        let port = free_port();
        publisher.apply(&secure_only(port)).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        let endpoint = running.endpoint.expect("endpoint");

        // 1 回断られて鍵と証明書を作り、サーバー側で信頼する。
        trust_server(client_pki.path(), &pki);
        OpcUaClient::connect_with(client_config(
            &endpoint,
            client_pki.path(),
            SecurityPolicy::Basic256Sha256,
            MessageSecurityMode::SignAndEncrypt,
        ))
        .await
        .expect_err("unknown certificate");
        let list = TrustList::new(&pki);
        let pending = list.certificates().expect("list");
        list.trust(&pending[0].info.thumbprint).expect("trust");

        let (relay, connections, opened) =
            counting_relay(std::net::SocketAddr::from(([127, 0, 0, 1], port))).await;
        let mut client = ClientBuilder::new()
            .application_name("banto-hub-opcua-secure-test")
            .application_uri("urn:banto:hub:opcua:secure")
            .certificate_path("own/cert.der")
            .private_key_path("private/private.pem")
            .pki_dir(client_pki.path())
            .trust_server_certs(true)
            .verify_server_certs(false)
            .session_retry_limit(0)
            .channel_lifetime(LIFETIME_MS)
            .client()
            .expect("client");
        let mut description = client
            .get_server_endpoints_from_url(endpoint.as_str())
            .await
            .expect("GetEndpoints")
            .into_iter()
            .find(|e| {
                e.security_policy_uri.as_ref() == SecurityPolicy::Basic256Sha256.uri()
                    && e.security_mode == Mode::SignAndEncrypt
            })
            .expect("Basic256Sha256 / SignAndEncrypt");
        description.endpoint_url = UAString::from(format!("opc.tcp://{relay}/"));
        let (session, event_loop) = client
            .connect_to_endpoint_directly(description, IdentityToken::Anonymous)
            .expect("build the session");
        let task = event_loop.spawn();
        let connected =
            tokio::time::timeout(Duration::from_secs(20), session.wait_for_connection()).await;
        assert!(connected.expect("connect in time"), "connected");
        assert_eq!(opened.load(Ordering::SeqCst), 1, "開いた直後は 1 回");

        // 開いた 1 回と、更新 2 回（2 回目は、更新後のトークンからの更新）。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let renewed_twice = opened.load(Ordering::SeqCst) >= 3;
            // i=2259 は Server の State（0 が Running）。更新を見た後にも 1 回読む。
            let values = session
                .read(
                    &[ReadValueId::from(NodeId::new(0, 2259u32))],
                    TimestampsToReturn::Neither,
                    0.0,
                )
                .await
                .expect("read");
            assert_eq!(values[0].value, Some(opcua::types::Variant::Int32(0)));
            if renewed_twice {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "更新が起きない");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1, "つなぎ直していない");

        session.disconnect().await.expect("disconnect");
        task.abort();
        publisher.shutdown().await;
    }

    /// #1017: 署名だけも開くと、信頼した相手は Sign でもつながる。平文も選べば並べて開く。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sign_only_and_plain_are_opened_when_chosen() {
        use MessageSecurityMode::{Sign, SignAndEncrypt};
        let root = crate::test_support::TempDir::new("opcua-sign-only");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let client_pki = tempfile::tempdir().expect("client PKI");
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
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

    /// #1017: 待ち受けを始めたが、まだ「起動済み」になっていないサーバーが通したキーも、失効で
    /// 起動し直せば切れる。その後始末が済むまで、使われたキーの覚えを消さない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_key_accepted_by_a_server_still_starting_is_cut() {
        let root = crate::test_support::TempDir::new("opcua-keys-starting");
        let pki = crate::opcua_pki::pki_dir(&root.path().join("data"));
        let peer_pki = tempfile::tempdir().expect("client PKI");
        // 本物のサーバーを開いてから、起動タスクへ渡す前に止める。
        let (calls_tx, mut calls) = mpsc::unbounded_channel::<StartCall>();
        let shared: Arc<std::sync::OnceLock<Arc<OpcUaKeys>>> = Arc::default();
        let starter: Starter = {
            let shared = shared.clone();
            Arc::new(move |config| {
                let (calls_tx, keys) = (calls_tx.clone(), shared.get().cloned());
                Box::pin(async move {
                    let started = real_starter(None, None, keys)(config).await?;
                    let (release_tx, release_rx) = oneshot::channel();
                    calls_tx.send(release_tx).expect("test receives");
                    release_rx.await.expect("test releases")?;
                    Ok(started)
                })
            })
        };
        let publisher = publisher_with_pki(starter, Some(pki.clone())).await;
        assert!(shared.set(publisher.keys().clone()).is_ok());
        let pool = publisher.manager.pool();
        let issued = crate::api_keys::ApiKeysService::new(pool.clone())
            .issue("line-a", Vec::new(), None)
            .await
            .expect("issue");
        let port = free_port();
        publisher
            .apply(&OpcUaSettings {
                require_api_key: true,
                ..secure_only(port)
            })
            .await;
        let first = next_call(&mut calls).await;
        assert_eq!(publisher.status().state, OpcUaState::Starting);
        trust_server(peer_pki.path(), &pki);
        let endpoint = format!("opc.tcp://127.0.0.1:{port}/");
        let login = || {
            client_config(
                &endpoint,
                peer_pki.path(),
                SecurityPolicy::Basic256Sha256,
                MessageSecurityMode::SignAndEncrypt,
            )
            .with_user_name("line-a", issued.key.as_str())
        };
        OpcUaClient::connect_with(login())
            .await
            .expect_err("unknown certificate");
        let list = TrustList::new(&pki);
        let pending = list.certificates().expect("list");
        list.trust(&pending[0].info.thumbprint).expect("trust");
        let client = OpcUaClient::connect_with(login()).await.expect("accepted");

        crate::api_keys::ApiKeysService::new(pool)
            .revoke(issued.id)
            .await
            .expect("revoke");
        let cut = publisher.cut_key(issued.id);
        let release = async {
            // 前の起動を終わらせると、そのサーバーは捨てられて次の起動が始まる。
            while publisher.status().generation == 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(publisher.keys().used_among(&[issued.id]).await, [issued.id]);
            first.send(Ok(())).expect("release the first start");
            let second = next_call(&mut calls).await;
            assert!(publisher.keys().used_among(&[issued.id]).await.is_empty());
            second.send(Ok(())).expect("release the second start");
        };
        let (restart, ()) = tokio::join!(cut, release);
        assert_eq!(restart.expect("used").result, OpcUaRestartResult::Running);
        let read = tokio::time::timeout(Duration::from_secs(10), client.read_server_state()).await;
        assert!(read.expect("切れたと分かる").is_err());
        assert!(matches!(
            OpcUaClient::connect_with(login()).await,
            Err(ClientError::UserRejected(_))
        ));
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
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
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
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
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
        let publisher = publisher_with_pki(real_starter(None, None, None), Some(pki.clone())).await;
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
        tokio::task::spawn_blocking(move || {
            start_blocking(&handle, config, Some(&profile), None, None)
        })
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

        let Started {
            server,
            pki_pin,
            runtime: _runtime,
        } = start_with(pki.clone(), profile.clone())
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
        let Started {
            server,
            pki_pin,
            runtime: _runtime,
        } = start_with(pki.clone(), profile)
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
        let Started {
            server,
            pki_pin,
            runtime: _runtime,
        } = start_with_settings(&secure_only(free_port()), pki.clone(), profile)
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

    /// 握った木を開き直せるように、今の利用者へフルを足す（本番のサービスは SYSTEM で開く）。
    #[cfg(windows)]
    fn grant_full(dir: &std::path::Path) {
        let who = format!(
            r"{}\{}",
            std::env::var("USERDOMAIN").expect("USERDOMAIN"),
            std::env::var("USERNAME").expect("USERNAME")
        );
        let granted = std::process::Command::new("icacls")
            .arg(dir)
            .args(["/grant", &format!("{who}:(OI)(CI)(F)"), "/T", "/Q"])
            .output()
            .expect("icacls");
        assert!(granted.status.success(), "icacls: {granted:?}");
    }

    /// #1017: サービスの経路で、サーバーが置き場の木を握ったままでも、証明書の操作
    /// （取り込み・一覧・断って起動し直し・作り直し）ができ、終わっても木は握ったまま。
    /// 止まっている間も、握って確かめてから触る。
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn certificates_are_managed_while_the_service_holds_the_tree() {
        use crate::opcua_certificates::{normalize_thumbprint, OpcUaCertificates, OpcUaPeerState};
        let root = crate::test_support::TempDir::new("opcua-service-pin-manage");
        let client_pki = tempfile::tempdir().expect("client PKI");
        let (dirs, profile) = held_profile(root.path(), true);
        let pki = crate::opcua_pki::pki_dir(dirs.data.final_path());
        let manager = publisher_with(real_starter(None, None, None))
            .await
            .manager
            .clone();
        let publisher = OpcUaPublisher::new(manager, pki.clone(), Some(profile));
        let settings = secure_only(free_port());
        publisher.apply(&settings).await;
        let running = wait_state(&publisher, OpcUaState::Running).await;
        grant_full(pki.parent().expect("opcua"));
        let certificates = OpcUaCertificates::new(publisher.clone(), Arc::new(Mutex::new(())));
        assert!(certificates.list().await.expect("list").own.is_some());

        trust_server(client_pki.path(), &pki);
        let config = client_config(
            &running.endpoint.expect("endpoint"),
            client_pki.path(),
            SecurityPolicy::Basic256Sha256,
            MessageSecurityMode::SignAndEncrypt,
        );
        OpcUaClient::connect_with(config.clone())
            .await
            .expect_err("unknown certificate");
        let peers = certificates.list().await.expect("list").peers;
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].state, OpcUaPeerState::Pending);
        let thumbprint = normalize_thumbprint(&peers[0].certificate.thumbprint).expect("40 桁");
        certificates.trust(&thumbprint, None).await.expect("trust");
        let client = OpcUaClient::connect_with(config.clone())
            .await
            .expect("trusted");

        let own = pki.join("own");
        let moved = pki.join("own-moved");
        assert!(std::fs::rename(&own, &moved).is_err(), "握っている");
        let cut = certificates
            .reject(&thumbprint, None)
            .await
            .expect("reject");
        let restart = cut.restart.expect("restarted");
        assert_eq!(restart.result, OpcUaRestartResult::Running, "{restart:?}");
        assert!(client.read_server_state().await.is_err());
        OpcUaClient::connect_with(config)
            .await
            .expect_err("rejected");
        let made = certificates.regenerate(None).await.expect("regenerate");
        assert_eq!(made.restart.result, OpcUaRestartResult::Running);
        assert!(std::fs::rename(&own, &moved).is_err(), "握ったまま");

        // 止めると握りを放す。置き場をリンクに替えたら、止まっていても触らない。
        publisher
            .apply(&OpcUaSettings {
                enabled: false,
                ..settings
            })
            .await;
        certificates.list().await.expect("list while stopped");
        std::fs::rename(&own, &moved).expect("握りを放した");
        junction(&own, &moved);
        for refused in [
            certificates.list().await.map(drop),
            certificates.trust(&thumbprint, None).await.map(drop),
            certificates.delete(&thumbprint, None).await.map(drop),
        ] {
            let reason = format!("{:?}", refused.expect_err("リンクの置き場"));
            assert!(!reason.contains("opcua-service-pin-manage"), "{reason}");
        }
        publisher.shutdown().await;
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

    /// OPC UA Binary の最小の組み立て（平文）。応答を受け取らない相手を作るために使う。
    #[derive(Default)]
    struct Raw(Vec<u8>);

    impl Raw {
        fn u32(mut self, value: u32) -> Self {
            self.0.extend(value.to_le_bytes());
            self
        }

        fn string(self, value: Option<&str>) -> Self {
            let Some(value) = value else {
                return self.u32(u32::MAX);
            };
            let mut next = self.u32(value.len() as u32);
            next.0.extend(value.as_bytes());
            next
        }

        /// 要求の型（名前空間 0 の番号）と RequestHeader。
        fn request(self, type_id: u16) -> Self {
            self.request_in_session(type_id, &[0, 0])
        }

        /// `session` は AuthenticationToken の NodeId（符号化したまま）。
        fn request_in_session(mut self, type_id: u16, session: &[u8]) -> Self {
            self.0.extend([1, 0]);
            self.0.extend(type_id.to_le_bytes());
            self.0.extend(session); // AuthenticationToken
            self.0.extend([0; 8]); // Timestamp
            let mut next = self.u32(1).u32(0).string(None).u32(0);
            next.0.extend([0, 0, 0]); // AdditionalHeader
            next
        }

        fn framed(self, kind: &[u8; 4]) -> Vec<u8> {
            let mut message = kind.to_vec();
            message.extend((self.0.len() as u32 + 8).to_le_bytes());
            message.extend(self.0);
            message
        }
    }

    /// 応答を 1 通読む（ヘッダーを除いた本文）。
    async fn read_message(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut header = [0; 8];
        stream.read_exact(&mut header).await.expect("header");
        let size = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        let mut body = vec![0; size - 8];
        stream.read_exact(&mut body).await.expect("body");
        body
    }

    /// 平文でつなぎ、応答を受け取らずに要求を送り続けて、サーバーの送信を詰まらせる。
    ///
    /// 要求を書き終えただけでは、まだ OS のバッファにあってサーバーが読んでいないことがある
    /// （起動し直しがすぐ済んでしまう）。サーバーは 1 本の接続の要求を順に処理するので、最後に
    /// セッションを有効にする要求を送り、その記録が出るまで待つ。記録が出たときには、それより
    /// 前の要求の応答は全部、送信に回っている。
    async fn stalled_peer(publisher: &OpcUaPublisher, port: u16) -> tokio::net::TcpStream {
        use tokio::io::AsyncWriteExt;
        const NONE: &str = "http://opcfoundation.org/UA/SecurityPolicy#None";
        let url = format!("opc.tcp://127.0.0.1:{port}/");
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        // 受け取れる量を小さくして、サーバーの送信を早く詰まらせる。
        socket.set_recv_buffer_size(8 * 1024).expect("SO_RCVBUF");
        let mut stream = socket
            .connect(std::net::SocketAddr::from(([127, 0, 0, 1], port)))
            .await
            .expect("connect");
        let hello = Raw::default()
            .u32(0)
            .u32(65535)
            .u32(65535)
            .u32(0)
            .u32(0)
            .string(Some(&url))
            .framed(b"HELF");
        stream.write_all(&hello).await.expect("HEL");
        read_message(&mut stream).await;
        let open = Raw::default()
            .u32(0)
            .string(Some(NONE))
            .string(None)
            .string(None)
            .u32(1)
            .u32(1)
            .request(446)
            .u32(0)
            .u32(0)
            .u32(1)
            .string(None)
            .u32(600_000)
            .framed(b"OPNF");
        stream.write_all(&open).await.expect("OPN");
        let opened = read_message(&mut stream).await;
        // チャンネル番号・方式の名前・証明書 2 つ・番号 2 つ・型・ResponseHeader（24）・版の後。
        let token = 4 + 4 + NONE.len() + 8 + 8 + 4 + 24 + 4;
        let u32_at = |at: usize| u32::from_le_bytes(opened[at..at + 4].try_into().unwrap());
        assert_eq!(u32_at(token), u32_at(0), "ChannelSecurityToken の位置");
        let (channel, token) = (u32_at(0), u32_at(token + 4));
        let message = |request: u32| {
            Raw::default()
                .u32(channel)
                .u32(token)
                .u32(request)
                .u32(request)
        };
        // CreateSession。
        let mut create = message(2).request(461).string(None).string(None);
        create.0.extend([0; 5]); // ApplicationName（空）と ApplicationType
        let mut create = create
            .string(None)
            .string(None)
            .u32(0)
            .string(None)
            .string(Some(&url))
            .string(Some("stalled"))
            .string(None)
            .string(None);
        create.0.extend(600_000_f64.to_le_bytes());
        let create = create.u32(0).framed(b"MSGF");
        stream.write_all(&create).await.expect("CreateSession");
        let created = read_message(&mut stream).await;
        // AuthenticationToken は、名前空間 0 の 32 バイトの ByteString の NodeId。
        let session = created
            .windows(7 + 32)
            .find(|bytes| bytes.starts_with(&[5, 0, 0, 32, 0, 0, 0]))
            .expect("AuthenticationToken");
        // 応答は 1 通 1.5 KB ほど。30 MB 分は OS の送受信のバッファに収まらない。ただし詰まった後も、
        // OS が少しずつ送ることはある。
        const LAST: u32 = 20_003;
        for request in 3..LAST {
            let message = message(request)
                .request(428)
                .string(Some(&url))
                .string(None)
                .string(None)
                .framed(b"MSGF");
            stream.write_all(&message).await.expect("GetEndpoints");
        }
        // ActivateSession（匿名）。
        let mut activate = message(LAST)
            .request_in_session(467, session)
            .string(None)
            .string(None)
            .u32(0)
            .u32(0);
        activate.0.extend([0, 0, 0]); // UserIdentityToken（空は匿名）
        let activate = activate.string(None).string(None).framed(b"MSGF");
        stream.write_all(&activate).await.expect("ActivateSession");
        let all_read = tokio::time::timeout(Duration::from_secs(60), async {
            while publisher.security_events().1.is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(all_read.is_ok(), "サーバーが要求を読み終えない");
        stream
    }

    /// 送信が詰まった回を引くまで、相手を作り直して試す回数の上限。
    const STALL_ATTEMPTS: usize = 5;

    /// 溜まっていた分を読み切ると、閉じられている。
    async fn assert_closed(mut stream: tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let drained = tokio::time::timeout(Duration::from_secs(10), async {
            let mut buffer = vec![0; 1 << 16];
            while matches!(stream.read(&mut buffer).await, Ok(read) if read > 0) {}
        })
        .await;
        assert!(drained.is_ok(), "接続が残っている");
    }

    /// #1017: 応答を受け取らない相手がいても、起動し直しは上限のうちに済み、その接続も切れる。
    ///
    /// 推定: 詰まった後も OS はゼロウィンドウの確認を送り、空きができた瞬間に止めると、サーバーは
    /// ERR を送れて [`STOP_LIMIT`] を待たずに閉じる（正しい動き）。その回は詰まりという前提が
    /// 崩れているので、相手を作り直してやり直す。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restart_cuts_a_peer_that_stops_reading() {
        let publisher = publisher_with(real_starter(None, None, None)).await;
        let port = free_port();
        publisher.apply(&enabled(port)).await;
        wait_state(&publisher, OpcUaState::Running).await;

        let mut took = Vec::new();
        for _ in 0..STALL_ATTEMPTS {
            let stalled = stalled_peer(&publisher, port).await;
            assert_eq!(publisher.security_events().0, ConnectionLogState::Running);
            let started = std::time::Instant::now();
            let restarted = std::cell::Cell::new(false);
            // 停止を待つ間も、接続の記録は待たずに返り、停止の途中だと分かる。
            let while_stopping = async {
                // すぐ済んだ回は、停止の途中を見ないまま次のサーバーの `Running` になりうる。
                while publisher.security_events().0 == ConnectionLogState::Running
                    && !restarted.get()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let locked = publisher.inner.try_lock().is_err();
                let first = publisher.security_events();
                // 停止が終わるまで、一度も `Stopped` と言わない。
                loop {
                    let state = publisher.security_events().0;
                    assert_ne!(state, ConnectionLogState::Stopped);
                    if state != ConnectionLogState::Stopping {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                (locked, first)
            };
            let restart = async {
                let generation = publisher.restart().await;
                restarted.set(true);
                (generation, started.elapsed())
            };
            let both = async { tokio::join!(restart, while_stopping) };
            let ((generation, elapsed), stopping) = tokio::time::timeout(STOP_LIMIT * 3, both)
                .await
                .expect("起動し直しか停止の見張りが終わらない");
            assert!(generation.is_some());
            assert_closed(stalled).await;
            let result = publisher
                .wait_restart(generation, Duration::from_secs(60))
                .await;
            assert_eq!(result, (OpcUaRestartResult::Running, None));
            took.push(elapsed);
            // 上限まで待ったのは、送信が詰まっていた印。
            if elapsed >= STOP_LIMIT {
                assert_eq!(stopping, (true, (ConnectionLogState::Stopping, Vec::new())));
                break;
            }
        }
        assert!(
            took.last().is_some_and(|elapsed| *elapsed >= STOP_LIMIT),
            "送信が詰まった回が無い: {took:?}"
        );

        // 設定で無効にするときも、停止を待ち終えてから `Stopped` になる。
        let disabled = disabled(port);
        let mut took = Vec::new();
        for _ in 0..STALL_ATTEMPTS {
            // 前の回で無効にしていれば、有効に戻す（1 回目は何もしない）。
            publisher.apply(&enabled(port)).await;
            wait_state(&publisher, OpcUaState::Running).await;
            let stalled = stalled_peer(&publisher, port).await;
            let started = std::time::Instant::now();
            let watch = async {
                loop {
                    match publisher.security_events().0 {
                        ConnectionLogState::Stopped => break started.elapsed(),
                        ConnectionLogState::Running | ConnectionLogState::Stopping => {}
                        state => panic!("{state:?}"),
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let both = async { tokio::join!(publisher.apply(&disabled), watch) };
            let ((), elapsed) = tokio::time::timeout(STOP_LIMIT * 3, both)
                .await
                .expect("無効化か停止の見張りが終わらない");
            assert_closed(stalled).await;
            took.push(elapsed);
            if elapsed >= STOP_LIMIT {
                break;
            }
        }
        assert!(
            took.last().is_some_and(|elapsed| *elapsed >= STOP_LIMIT),
            "送信が詰まった回が無い: {took:?}"
        );
        publisher.shutdown().await;
        assert_eq!(publisher.security_events().0, ConnectionLogState::Stopped);
        assert_eq!(publisher.restart().await, None, "終了の後は起動しない");
    }

    /// #1017: 作り直しで組の状態が分からなくなったら、起動せずに理由を出す。異常終了も同じ。
    /// 証明書の操作では起動せず、設定の保存で起動する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_inconsistent_pair_keeps_the_server_stopped() {
        use crate::opcua_certificates::{OpcUaCertificates, RegenerateFailure};
        for panics in [false, true] {
            let root = crate::test_support::TempDir::new("opcua-regenerate-inconsistent");
            let place = PkiPlace {
                dir: crate::opcua_pki::pki_dir(&root.path().join("data")),
                profile: None,
            };
            let regenerator: Regenerator = Arc::new(move |_| {
                Box::pin(async move {
                    assert!(!panics, "作り直しの異常終了");
                    RegenerateOutcome::Inconsistent("組が分からない".to_owned())
                })
            });
            let manager = publisher_with(real_starter(None, None, None))
                .await
                .manager
                .clone();
            let gate = CertificateGate::new(manager.pool());
            let keys = OpcUaKeys::new(manager.pool(), manager.clock());
            let publisher = OpcUaPublisher::with_starter(
                manager,
                real_starter(None, Some(gate.clone()), None),
                regenerator,
                Some(place),
                gate,
                keys,
            );
            let settings = secure_only(free_port());
            publisher.apply(&settings).await;
            wait_state(&publisher, OpcUaState::Running).await;
            let certificates = OpcUaCertificates::new(publisher.clone(), Arc::new(Mutex::new(())));
            let own = certificates.list().await.expect("list").own.expect("own");

            let failure = certificates
                .regenerate(None)
                .await
                .expect_err("inconsistent");
            let RegenerateFailure::Inconsistent {
                previous_thumbprint,
                current_thumbprint,
                ..
            } = failure
            else {
                panic!("{failure:?}");
            };
            assert_eq!(previous_thumbprint.as_ref(), Some(&own.thumbprint));
            assert_eq!(current_thumbprint.as_ref(), Some(&own.thumbprint));
            let stopped = wait_state(&publisher, OpcUaState::Failed).await;
            assert!(stopped.error.is_some());
            assert!(publisher.server.read().unwrap().is_none());
            assert_eq!(publisher.restart().await, None);
            assert_eq!(publisher.status(), stopped);

            publisher.apply(&settings).await;
            wait_state(&publisher, OpcUaState::Running).await;
            publisher.shutdown().await;
        }
    }

    /// #1017: 作り直しは、起動の途中の回の後始末を待ってから行い、前の回の結果を捨てる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_regeneration_waits_for_the_start_in_flight() {
        let (publisher, mut calls) = gated_publisher().await;
        assert!(matches!(
            publisher.regenerate().await,
            Regeneration::NotReady
        ));
        publisher.apply(&enabled(free_port())).await;
        let first = next_call(&mut calls).await;
        let Regeneration::Started {
            mut outcome,
            generation,
        } = publisher.regenerate().await
        else {
            panic!("受け付ける");
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(outcome.try_recv().is_err(), "前の起動が終わるまで始めない");
        first.send(Ok(())).expect("first start");
        assert!(matches!(outcome.await, Ok(RegenerateOutcome::Unchanged(_))));
        next_call(&mut calls).await.send(Ok(())).expect("restart");
        let restarted = publisher
            .wait_restart(generation, Duration::from_secs(60))
            .await;
        assert_eq!(restarted.0, OpcUaRestartResult::Running);
        publisher.shutdown().await;
        assert_eq!(
            publisher
                .wait_restart(generation, Duration::from_secs(1))
                .await
                .0,
            OpcUaRestartResult::Superseded
        );
    }
}
