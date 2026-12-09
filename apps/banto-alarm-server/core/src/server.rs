//! 起動と終了（crate doc「起動と終了の順」）。
//!
//! - [`start`]: 起動して待ち受けを開き、[`RunningServer`] を返す（試験はこれで
//!   `local_addr` を知り、[`RunningServer::shutdown`] で止める）。
//! - [`run`]: [`start`] の後、`shutdown` の future が終わるまで動かして止める
//!   （実行ファイルのコンソールは Ctrl-C を渡す。Hub・sink と同じ形）。

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use banto_instance_lock::InstanceLockGuard;
use banto_server::{BoundServer, StopOutcome};
use sqlx::SqlitePool;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use tokio::sync::watch;

use banto_alarm::{EngineUnavailable, Input};

use crate::ack::{self, AckState};
use crate::alarms::{self, AlarmsState, Snapshot};
use crate::api::{self, AppState, EngineStatus, HubLinkStatus, Status};
use crate::apply::{self, DefinitionsState};
use crate::auth::Auth;
use crate::config::{Config, ConfigError};
use crate::definitions::{self, DefinitionsError};
use crate::history::{self, HistoryState};
use crate::hub::{self, HubLink, HubLinkError, HubLinkFactory, RunningSupervisor};
use crate::lock::{self, LockError};
use crate::runtime::{self, AlarmRuntime, Clock, InputSender, RuntimeError};
use crate::store::{self, StoreError};

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("データのフォルダ {path} を作れません: {source}")]
    DataDir {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Definitions(#[from] DefinitionsError),
    #[error("認証の DB を使えません: {0}")]
    Auth(banto_core::BantoError),
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    #[error(transparent)]
    Hub(#[from] HubLinkError),
    #[error("{addr} で待ち受けられません: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
}

/// 動いている警報サーバー。[`RunningServer::shutdown`] で止める（落としただけでも
/// HTTP の task は止まるが、DB を閉じ切るのを待たない）。
pub struct RunningServer {
    local_addr: SocketAddr,
    status: Status,
    /// 待ち受け（banto の `BoundServer::serve`）。`shutdown` で止めて `None` にする。
    http: Option<banto_server::RunningServer>,
    engine: Option<EngineTask>,
    engine_status: watch::Receiver<EngineStatus>,
    hub_status: watch::Receiver<Option<HubLinkStatus>>,
    /// 開いている配信（WebSocket）に止まることを知らせる（P4b）。
    stream_shutdown: watch::Sender<bool>,
    /// Hub の購読の見張り（定義の適用で参照するタグが変わったら作り直す。P5a）。
    supervisor: Option<RunningSupervisor>,
    pool: SqlitePool,
    // 最後に放す（DB を閉じた後。`shutdown` は明示的に落とし、落としただけのときもフィールドの
    // 順で `pool` の後になる）。
    lock: Option<InstanceLockGuard>,
}

/// 判定の task（`hub_id` があるときだけ。定義が未適用でも動かし、適用を受ける）。
struct EngineTask {
    input: InputSender,
    stop: oneshot::Sender<()>,
    task: JoinHandle<AlarmRuntime>,
}

impl std::fmt::Debug for RunningServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningServer")
            .field("local_addr", &self.local_addr)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl RunningServer {
    /// 実際に待ち受けているアドレス（設定のポートが 0 なら OS が選んだもの）。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// 今走っている書き込みの数（切り離した先で走っているものを含む）。試験が「書き込みが
    /// handler に入った」のを時間に頼らず待つためのもの。
    pub fn running_writes(&self) -> usize {
        self.http
            .as_ref()
            .map_or(0, |http| http.write_budget().running())
    }

    /// 起動のときに決まった status（`GET /api/v1/status` と同じ中身）。
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// 判定の入力の口（`hub_id` が無ければ `None`）。Hub の購読もここへ入れる（試験は直接入れる）。
    pub fn input(&self) -> Option<InputSender> {
        self.engine.as_ref().map(|engine| engine.input.clone())
    }

    /// 今の判定の Engine の状態（`GET /api/v1/status` の `engine`）。
    pub fn engine_status(&self) -> EngineStatus {
        self.engine_status.borrow().clone()
    }

    /// 今の Hub の購読の様子（`GET /api/v1/status` の `hub`。購読していなければ `None`）。
    pub fn hub_status(&self) -> Option<HubLinkStatus> {
        self.hub_status.borrow().clone()
    }

    /// 止める: HTTP を閉じ（処理中の応答は返し切る。新しい書き込みは 503 で断り、受けた
    /// 書き込みは切り離した先で終わるのを待つ）→ Hub の購読を閉じる → 判定の task を止める →
    /// DB を閉じ → 排他を放す。書き込みを待つのは DB を閉じる前（変更と監査の行の両方を
    /// 書き切らせる）。待ちの上限を過ぎても終わらない書き込みは捨てられないので、
    /// [`WRITES_EXTRA_WAIT`] だけ待ち足し、それでも残れば `Err` を返す（DB は閉じに行く。
    /// sqlx の `close` は使用中の接続が返るのを待つ）。
    pub async fn shutdown(mut self) -> std::io::Result<()> {
        // 開いている配信を先に閉じる（upgrade した接続は HTTP の終わりを待たないため）。
        self.stream_shutdown.send_replace(true);
        let served = match self.http.take() {
            Some(http) => wait_writes(http.stop().await).await,
            None => Ok(()),
        };
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.shutdown().await;
        }
        if let Some(engine) = self.engine.take() {
            let _ = engine.stop.send(());
            drop(engine.input);
            let _ = engine.task.await;
        }
        self.pool.close().await;
        drop(self.lock.take());
        served
    }
}

/// 止めるときに、banto の待ち（`DETACHED_WRITES_STOP_TIMEOUT`）を過ぎても残った書き込みを
/// 待ち足す上限。
pub const WRITES_EXTRA_WAIT: Duration = Duration::from_secs(20);

/// 止めた待ち受けの書き込みの残りを待ち足す。残ったままなら `Err`。
async fn wait_writes(outcome: StopOutcome) -> std::io::Result<()> {
    let Some(remaining) = outcome.remaining() else {
        return Ok(());
    };
    eprintln!(
        "banto-alarm-server: 書き込みが {} 件終わっていないので待ちます: {:?}",
        remaining.count(),
        remaining.operations()
    );
    if remaining.wait(WRITES_EXTRA_WAIT).await {
        return Ok(());
    }
    Err(std::io::Error::other(format!(
        "書き込みが {} 件終わらないまま止めます: {:?}",
        remaining.count(),
        remaining.operations()
    )))
}

/// 起動する（crate doc「起動と終了の順」）。`[hub]` があれば `banto-tagclient` で購読する。
pub async fn start(config: Config) -> Result<RunningServer, StartError> {
    start_inner(config, None).await
}

/// [`start`] と同じだが、Hub の購読を差し替える（試験。`[hub]` の設定は使わない）。
/// 定義の適用で参照するタグが変わったら、同じ差し替えの写し（[`HubLink::try_clone`]）で
/// 作り直す。
pub async fn start_with_hub_link(
    config: Config,
    link: HubLink,
) -> Result<RunningServer, StartError> {
    start_inner(config, Some(hub::clone_factory(link))).await
}

/// [`start`] と同じだが、購読を作る口を差し替える（試験。作り直しのたびに参照するタグの
/// 集まりで呼ばれる）。
pub async fn start_with_hub_links(
    config: Config,
    factory: HubLinkFactory,
) -> Result<RunningServer, StartError> {
    start_inner(config, Some(factory)).await
}

async fn start_inner(
    config: Config,
    factory: Option<HubLinkFactory>,
) -> Result<RunningServer, StartError> {
    config.validate()?;
    std::fs::create_dir_all(&config.data_dir).map_err(|source| StartError::DataDir {
        path: config.data_dir.clone(),
        source,
    })?;
    let guard = lock::acquire(&config.data_dir, lock::HOST_KIND_CONSOLE)?;

    let pool = store::open(&config.data_dir).await?;
    let ids = async {
        let history_id = store::history_id(&pool).await?;
        let session = store::begin_session(&pool).await?;
        Ok::<_, StoreError>((history_id, session))
    }
    .await;
    let (history_id, session) = match ids {
        Ok(ids) => ids,
        Err(err) => {
            pool.close().await;
            return Err(err.into());
        }
    };
    // banto の認証（P4a）。組み込みの `admin` の行の検査を通らない DB は起動を止める。
    let auth = match Auth::open(&pool).await {
        Ok(auth) => auth,
        Err(err) => {
            pool.close().await;
            return Err(StartError::Auth(err));
        }
    };

    // 判定の Engine（`hub_id` があるとき）: 適用済みの写しの定義を与え（無ければ未適用）、
    // 最後の状態から戻す。
    let clock = Clock::new();
    let runtime = match &config.hub_id {
        Some(hub_id) => {
            let applied = match definitions::load_applied(&pool, hub_id).await {
                Ok(applied) => applied,
                Err(err) => {
                    pool.close().await;
                    return Err(err.into());
                }
            };
            let started = AlarmRuntime::start_applied(
                pool.clone(),
                hub_id.clone(),
                &session,
                applied.as_ref(),
                clock.now(),
            )
            .await;
            // 起動の直後、Hub につながる前は Engine 単位の未接続（設計 §7.1「P3b で決めた
            // こと」）。定義が未適用なら判定するものが無いので書かない（未適用の起動のたびに
            // 未接続のイベントを残さない。適用の後は購読の橋が通信の状態を入れる）。
            let started = match started {
                Ok(runtime) if runtime.engine().conditions().is_empty() => Ok(runtime),
                Ok(mut runtime) => runtime
                    .process(
                        clock.now(),
                        &Input::EngineAvailability {
                            unavailable: Some(EngineUnavailable::Disconnected),
                        },
                    )
                    .await
                    .map(|_| runtime)
                    .map_err(RuntimeError::from),
                Err(err) => Err(err),
            };
            match started {
                Ok(runtime) => Some(runtime),
                Err(err) => {
                    pool.close().await;
                    return Err(err.into());
                }
            }
        }
        None => None,
    };
    let engine_status = match &runtime {
        Some(runtime) => runtime.subscribe_status(),
        None => watch::channel(EngineStatus::not_applied()).1,
    };

    let listener = match tokio::net::TcpListener::bind(config.listen).await {
        Ok(listener) => listener,
        Err(source) => {
            pool.close().await;
            return Err(StartError::Bind {
                addr: config.listen,
                source,
            });
        }
    };
    // 書き込み（API キーの発行・失効、利用者・権限の変更など）は banto の
    // `BoundServer::serve` の一番外の層（`detach_writes`、ADR-0035）が応答の future から
    // 切り離す。相手が途中で切っても、コミットした変更と監査の行の両方が残る
    // （`docs/implementation-checklist.md`。素の `axum::serve` には渡さない）。
    let bound = match BoundServer::from_listener(listener) {
        Ok(bound) => bound,
        Err(err) => {
            pool.close().await;
            return Err(StartError::Bind {
                addr: config.listen,
                source: std::io::Error::other(err.to_string()),
            });
        }
    };
    let local_addr = bound.local_addr();

    let status = Status {
        version: crate::VERSION,
        hub_id: config.hub_id.clone(),
        history_id,
        session,
        engine: engine_status.borrow().clone(),
        hub: None,
    };
    let (hub_status_tx, hub_status) = watch::channel::<Option<HubLinkStatus>>(None);
    // snapshot と配信（P4b）。定義が無ければ空の snapshot のまま、配信は来ない。
    let (view, updates) = match &runtime {
        Some(runtime) => (runtime.subscribe_view(), runtime.updates()),
        None => (
            watch::channel(Arc::new(Snapshot::not_applied(
                &status.session,
                config.hub_id.clone(),
            )))
            .1,
            tokio::sync::broadcast::channel(1).0,
        ),
    };
    // Hub の購読（`[hub]` があるとき、または差し替えたとき）。今の定義が参照するタグで
    // 始め、定義の適用でタグが変わったら見張りが作り直す（P5a）。
    let specs = runtime.as_ref().map(AlarmRuntime::subscribe_specs);
    let factory = match (factory, &config.hub, &runtime) {
        (Some(factory), _, Some(_)) => Some(factory),
        (None, Some(hub_config), Some(_)) => Some(hub::tagclient_factory(hub_config.clone())),
        (_, None, Some(_)) => {
            eprintln!(
                "banto-alarm-server: [hub] が設定されていないので Hub を購読しません（判定は未接続のまま）"
            );
            None
        }
        _ => None,
    };
    // 最初の購読は、ここで読んだ購読の世代の定義で作る。見張りが動き出すまでに適用が先に
    // 処理されて世代が進んでいたら、見張りが最初に作り直す（PR #1490 の Codex の指摘）。
    let (first_subscription, tags) = specs
        .as_ref()
        .map(|specs| {
            let watched = specs.borrow();
            (watched.subscription, hub::referenced_tags(&watched.specs))
        })
        .unwrap_or_default();
    let first_link: Option<HubLink> = match &factory {
        Some(factory) if !tags.is_empty() => match factory(&tags) {
            Ok(link) => Some(link),
            Err(err) => {
                pool.close().await;
                return Err(err.into());
            }
        },
        _ => None,
    };

    // 判定の task は待ち受けの前に動かす（ACK の口が入力の口を持つため、P4c-1）。
    let engine = runtime.map(|runtime| {
        let (stop, stopped) = oneshot::channel::<()>();
        let (input, task) = runtime::spawn(runtime, clock, stopped);
        EngineTask { input, stop, task }
    });
    let (stream_shutdown, stream_shutdown_rx) = watch::channel(false);
    let app = api::router(
        Arc::new(AppState {
            status: status.clone(),
            engine: engine_status.clone(),
            hub: hub_status.clone(),
        }),
        &auth,
    )
    .merge(alarms::router(
        AlarmsState {
            view,
            updates,
            auth: auth.clone(),
            shutdown: stream_shutdown_rx,
        },
        &auth,
    ))
    .merge(ack::router(
        AckState {
            input: engine.as_ref().map(|engine| engine.input.clone()),
        },
        &auth,
    ))
    .merge(history::router(HistoryState { pool: pool.clone() }, &auth))
    .merge(apply::router(
        DefinitionsState {
            hub_id: config.hub_id.clone(),
            input: engine.as_ref().map(|engine| engine.input.clone()),
            pool: pool.clone(),
        },
        &auth,
    ));
    // 相手のアドレス（`ConnectInfo<SocketAddr>`）は banto の `serve` が渡す。ログインの
    // 締め出し（banto の `RateLimitPolicy`）の鍵に使う。
    let http = bound.serve(app);

    let supervisor = match (factory, specs, &engine, &config.hub_id) {
        (Some(factory), Some(specs), Some(engine), Some(hub_id)) => Some(hub::spawn_supervisor(
            factory,
            first_link,
            first_subscription,
            hub_id.clone(),
            specs,
            engine.input.clone(),
            Arc::new(hub_status_tx),
        )),
        _ => None,
    };

    Ok(RunningServer {
        local_addr,
        status,
        http: Some(http),
        engine,
        engine_status,
        hub_status,
        stream_shutdown,
        supervisor,
        pool,
        lock: Some(guard),
    })
}

/// 起動して、`shutdown` が終わるまで動かし、止める。
pub async fn run<F>(config: Config, shutdown: F) -> Result<(), RunError>
where
    F: Future<Output = ()>,
{
    let server = start(config).await?;
    log_started(&server);
    shutdown.await;
    eprintln!("banto-alarm-server: 停止します");
    server.shutdown().await.map_err(RunError::Serve)?;
    eprintln!("banto-alarm-server: 停止しました");
    Ok(())
}

/// [`run`] の失敗。
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    Start(#[from] StartError),
    #[error("HTTP の待ち受けが異常に終わりました: {0}")]
    Serve(std::io::Error),
}

fn log_started(server: &RunningServer) {
    let status = server.status();
    eprintln!(
        "banto-alarm-server {}: http://{} で待ち受けています（履歴の id {}、session の世代 {}）。Ctrl-C で止まります",
        status.version,
        server.local_addr(),
        status.history_id,
        status.session.generation
    );
}
