//! 起動と終了（crate doc「起動と終了の順」）。
//!
//! - [`start`]: 起動して待ち受けを開き、[`RunningServer`] を返す（試験はこれで
//!   `local_addr` を知り、[`RunningServer::shutdown`] で止める）。
//! - [`run`]: [`start`] の後、`shutdown` の future が終わるまで動かして止める
//!   （実行ファイルのコンソールは Ctrl-C を渡す。Hub・sink と同じ形）。
//! - TLS の待ち受け（設定の `tls_listen`、P7b-3）は [`start_with_tls`] に確かめた身元
//!   （[`crate::place::tls::listen_identity`]）を渡して開く。平文と同じ router・同じ書き込みの
//!   台帳で、止めるときは 2 つの口を並べて閉じる（[`crate::tls_listen`]）。

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use banto_instance_lock::InstanceLockGuard;
use banto_server::{BoundServer, StopOutcome, WriteLedger};
use sqlx::SqlitePool;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use tokio::sync::watch;

use banto_alarm::{EngineUnavailable, Input};

use crate::ack::{self, AckState};
use crate::alarms::{self, AlarmsState, Snapshot};
use crate::api::{self, AppState, EngineStatus, HubLinkStatus, Status, TlsStatus};
use crate::apply::{self, DefinitionsState};
use crate::auth::Auth;
use crate::config::{Config, ConfigError};
use crate::definitions::{self, DefinitionsError};
use crate::history::{self, HistoryState};
use crate::hub::{self, HubLink, HubLinkError, HubLinkFactory, RunningSupervisor};
use crate::identity::HubIdentity;
use crate::lock::{self, LockError};
use crate::runtime::{self, AlarmRuntime, Clock, InputSender, RuntimeError};
use crate::store::{self, StoreError};
use crate::tls_identity::{
    renewal_guidance, utc_text, validity_at, CheckedIdentity, TlsOrigin, Validity,
};
use crate::tls_listen::TlsListener;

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
    /// `tls_listen` があるのに身元を渡されなかった（[`start`] で TLS の設定を開こうとした）。
    #[error(
        "tls_listen がありますが TLS の証明書と鍵が読まれていません\
         （place::tls::listen_identity で読んで start_with_tls に渡します）"
    )]
    TlsIdentityMissing,
    /// 待ち受けに使う証明書が期限切れか、まだ有効でない（読んだ後・起動の直前の確かめ直し）。
    #[error(
        "TLS の証明書は{}（有効期間 {} 〜 {}）。この証明書では TLS で待ち受けません\
         （この PC の時計を確かめます。{}）",
        if *expired { "期限が切れています" } else { "まだ有効になっていません" },
        utc_text(*not_before_unix),
        utc_text(*not_after_unix),
        renewal_guidance(*origin)
    )]
    TlsOutOfValidity {
        expired: bool,
        origin: TlsOrigin,
        not_before_unix: i64,
        not_after_unix: i64,
    },
}

/// 動いている警報サーバー。[`RunningServer::shutdown`] で止める（落としただけでも
/// HTTP の task は止まるが、DB を閉じ切るのを待たない）。
pub struct RunningServer {
    local_addr: SocketAddr,
    tls_addr: Option<SocketAddr>,
    status: Status,
    /// 待ち受け（banto の `BoundServer::serve`。平文と、あれば TLS）。`shutdown` で止めて空にする。
    http: Vec<banto_server::RunningServer>,
    /// TLS の証明書の期限の見張り（`tls_listen` があるときだけ。ログの行を出すだけで判定は止めない）。
    tls_watch: Option<crate::tls_watch::TlsWatch>,
    /// TLS の身元の出どころ（起動の警告の案内を分ける）。
    tls_origin: TlsOrigin,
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
            .field("tls_addr", &self.tls_addr)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl RunningServer {
    /// 実際に待ち受けているアドレス（設定のポートが 0 なら OS が選んだもの）。
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// TLS で実際に待ち受けているアドレス（`tls_listen` が無ければ `None`）。
    pub fn tls_addr(&self) -> Option<SocketAddr> {
        self.tls_addr
    }

    /// 今走っている書き込みの数（切り離した先で走っているものを含む。平文と TLS の口は同じ枠を
    /// 数える）。試験が「書き込みが handler に入った」のを時間に頼らず待つためのもの。
    pub fn running_writes(&self) -> usize {
        self.http
            .first()
            .map_or(0, |http| http.write_budget().running())
    }

    /// 起動を知らせる行（待ち受けのアドレス。TLS の証明書が 30 日以内に切れるなら警告の行も）。
    /// コンソールとサービスのログが出す。
    pub fn started_lines(&self) -> Vec<String> {
        let mut lines = vec![format!("http://{} で待ち受けています", self.local_addr)];
        if let Some(tls) = &self.status.tls {
            lines.push(format!(
                "https://{} で待ち受けています（証明書の SHA-256 の指紋 {}）",
                tls.listen, tls.fingerprint
            ));
            if tls.expires_soon {
                lines.push(format!(
                    "警告: TLS の証明書の期限が近づいています（{}）。{}",
                    utc_text(tls.not_after_unix),
                    renewal_guidance(self.tls_origin)
                ));
            }
        }
        lines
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

    /// 止める: HTTP を閉じ（平文と TLS の口を並べて。処理中の応答は返し切る。新しい書き込みは 503 で断り、受けた
    /// 書き込みは切り離した先で終わるのを待つ）→ Hub の購読を閉じる → 判定の task を止める →
    /// DB を閉じ → 排他を放す。書き込みを待つのは DB を閉じる前（変更と監査の行の両方を
    /// 書き切らせる）。待ちの上限を過ぎても終わらない書き込みは捨てられないので、
    /// [`WRITES_EXTRA_WAIT`] だけ待ち足し、それでも残れば `Err` を返す（DB は閉じに行く。
    /// sqlx の `close` は使用中の接続が返るのを待つ）。
    pub async fn shutdown(mut self) -> std::io::Result<()> {
        // 開いている配信を先に閉じる（upgrade した接続は HTTP の終わりを待たないため）。
        self.stream_shutdown.send_replace(true);
        let mut served = Ok(());
        for outcome in banto_server::RunningServer::stop_all(std::mem::take(&mut self.http)).await {
            let waited = wait_writes(outcome).await;
            if served.is_ok() {
                served = waited;
            }
        }
        if let Some(watch) = self.tls_watch.take() {
            watch.shutdown().await;
        }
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
/// 設定に `tls_listen` があれば [`StartError::TlsIdentityMissing`]（[`start_with_tls`] を使う）。
pub async fn start(config: Config) -> Result<RunningServer, StartError> {
    start_inner(config, None, None).await
}

/// [`start`] と同じだが、`tls_listen` の TLS の待ち受けに `tls` の身元を使う（`tls_listen` が
/// 無ければ使わない）。身元は [`crate::place::tls::listen_identity`] で確かめて読んだ物を渡す。
/// 期限切れ・まだ有効でなければ起動しない（[`StartError::TlsOutOfValidity`]）。
pub async fn start_with_tls(
    config: Config,
    tls: Option<CheckedIdentity>,
) -> Result<RunningServer, StartError> {
    start_inner(config, None, tls).await
}

/// [`start`] と同じだが、Hub の購読を差し替える（試験。`[hub]` の設定は使わない）。
/// 定義の適用で参照するタグが変わったら、同じ差し替えの写し（[`HubLink::try_clone`]）で
/// 作り直す。
pub async fn start_with_hub_link(
    config: Config,
    link: HubLink,
) -> Result<RunningServer, StartError> {
    start_inner(config, Some(hub::clone_factory(link)), None).await
}

/// [`start`] と同じだが、購読を作る口を差し替える（試験。作り直しのたびに参照するタグの
/// 集まりで呼ばれる）。
pub async fn start_with_hub_links(
    config: Config,
    factory: HubLinkFactory,
) -> Result<RunningServer, StartError> {
    start_inner(config, Some(factory), None).await
}

async fn start_inner(
    config: Config,
    factory: Option<HubLinkFactory>,
    tls: Option<CheckedIdentity>,
) -> Result<RunningServer, StartError> {
    start_server(config, factory, tls, IdentitySource::Protected).await
}

enum IdentitySource {
    Protected,
    Injected(Option<Box<HubIdentity>>),
}

/// 結合試験用。発行元との通信を差し替えた参加の役を渡す。起動の排他と
/// 平文の loopback 制限は本番と同じ。None なら利用者のログインは受け付けない。
pub async fn start_with_identity(
    config: Config,
    factory: Option<HubLinkFactory>,
    tls: Option<CheckedIdentity>,
    identity: Option<HubIdentity>,
) -> Result<RunningServer, StartError> {
    start_server(
        config,
        factory,
        tls,
        IdentitySource::Injected(identity.map(Box::new)),
    )
    .await
}

async fn start_server(
    config: Config,
    factory: Option<HubLinkFactory>,
    tls: Option<CheckedIdentity>,
    source: IdentitySource,
) -> Result<RunningServer, StartError> {
    config.validate()?;
    // TLS の身元は DB を開く前に確かめ直す（読んでから起動までの間に切れた物も断る）。
    let tls = match (config.tls_listen, tls) {
        (None, _) => None,
        (Some(_), None) => return Err(StartError::TlsIdentityMissing),
        (Some(addr), Some(identity)) => {
            match validity_at(
                crate::place::tls::now_unix(),
                identity.not_before_unix,
                identity.not_after_unix,
            ) {
                validity @ (Validity::Expired | Validity::NotYetValid) => {
                    return Err(StartError::TlsOutOfValidity {
                        expired: validity == Validity::Expired,
                        origin: identity.origin,
                        not_before_unix: identity.not_before_unix,
                        not_after_unix: identity.not_after_unix,
                    })
                }
                Validity::Valid | Validity::ExpiresSoon { .. } => Some((addr, identity)),
            }
        }
    };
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
    // CLI との排他を取ってから参加の設定を読む。発行元が不通でも API キーは独立して扱う。
    let identity = match source {
        IdentitySource::Protected => crate::join::load(&config.data_dir, &pool).await,
        IdentitySource::Injected(identity) => identity.map(|identity| *identity),
    };
    let auth = match Auth::open_with_identity(&pool, identity).await {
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
    // TLS の待ち受け（P7b-3）。平文と同じく bind 済みの listener を banto の `serve` に通す。
    let tls_bound = match &tls {
        Some((addr, identity)) => {
            let bound = match TlsListener::bind(*addr, identity).await {
                Ok(listener) => BoundServer::from_listener(listener)
                    .map_err(|err| std::io::Error::other(err.to_string())),
                Err(err) => Err(err),
            };
            match bound {
                Ok(bound) => Some(bound),
                Err(source) => {
                    pool.close().await;
                    return Err(StartError::Bind {
                        addr: *addr,
                        source,
                    });
                }
            }
        }
        None => None,
    };
    let tls_status = match (&tls, &tls_bound) {
        (Some((_, identity)), Some(bound)) => Some(TlsStatus::new(
            bound.local_addr(),
            identity,
            crate::place::tls::now_unix(),
        )),
        _ => None,
    };

    // 判定しない起動の snapshot の `history_seq`（判定するときは runtime が持つ）。
    let history_seq = match store::last_event_seq(&pool).await {
        Ok(seq) => seq,
        Err(err) => {
            pool.close().await;
            return Err(err.into());
        }
    };
    let status = Status {
        version: crate::VERSION,
        hub_id: config.hub_id.clone(),
        history_id,
        session,
        engine: engine_status.borrow().clone(),
        hub: None,
        tls: tls_status,
    };
    let (hub_status_tx, hub_status) = watch::channel::<Option<HubLinkStatus>>(None);
    // snapshot と配信（P4b）。定義が無ければ空の snapshot のまま、配信は来ない。
    let (view, updates) = match &runtime {
        Some(runtime) => (runtime.subscribe_view(), runtime.updates()),
        None => (
            watch::channel(Arc::new(Snapshot::not_applied(
                &status.session,
                config.hub_id.clone(),
                (status.history_id.clone(), history_seq),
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
            hub_id: config.hub_id.clone(),
            pool: pool.clone(),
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
    // 相手のアドレス（`ConnectInfo<SocketAddr>`）は banto の `serve` が渡す（TLS の口も同じ）。
    // ログインの締め出し（banto の `RateLimitPolicy`）の鍵に使う。平文と TLS の口は同じ台帳に
    // 入れ、書き込みの枠を共有する（`crate::tls_listen` のモジュール doc）。
    let ledger = WriteLedger::new();
    let tls_addr = tls_bound.as_ref().map(BoundServer::local_addr);
    let mut http = vec![bound.with_write_ledger(&ledger).serve(app.clone())];
    if let Some(tls_bound) = tls_bound {
        http.push(tls_bound.with_write_ledger(&ledger).serve(app));
    }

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

    let tls_origin = tls
        .as_ref()
        .map_or(TlsOrigin::Place, |(_, identity)| identity.origin);
    let tls_watch = tls.as_ref().map(|(_, identity)| {
        crate::tls_watch::TlsWatch::spawn(
            identity.origin,
            identity.not_before_unix,
            identity.not_after_unix,
            crate::tls_watch::CHECK_INTERVAL,
            Arc::new(crate::place::tls::now_unix),
            Arc::new(|line| eprintln!("banto-alarm-server: {line}")),
        )
    });

    Ok(RunningServer {
        local_addr,
        tls_addr,
        status,
        http,
        tls_watch,
        tls_origin,
        engine,
        engine_status,
        hub_status,
        stream_shutdown,
        supervisor,
        pool,
        lock: Some(guard),
    })
}

/// 起動して、`shutdown` が終わるまで動かし、止める。`tls` は TLS の待ち受けの身元
/// （[`start_with_tls`]）。
pub async fn run<F>(
    config: Config,
    tls: Option<CheckedIdentity>,
    shutdown: F,
) -> Result<(), RunError>
where
    F: Future<Output = ()>,
{
    let server = start_with_tls(config, tls).await?;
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
        "banto-alarm-server {}: 起動しました（履歴の id {}、session の世代 {}）。Ctrl-C で止まります",
        status.version, status.history_id, status.session.generation
    );
    for line in server.started_lines() {
        eprintln!("banto-alarm-server: {line}");
    }
}
