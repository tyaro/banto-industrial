//! 起動と終了（crate doc「起動と終了の順」）。
//!
//! - [`start`]: 起動して待ち受けを開き、[`RunningServer`] を返す（試験はこれで
//!   `local_addr` を知り、[`RunningServer::shutdown`] で止める）。
//! - [`run`]: [`start`] の後、`shutdown` の future が終わるまで動かして止める
//!   （実行ファイルのコンソールは Ctrl-C を渡す。Hub・sink と同じ形）。

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use banto_instance_lock::InstanceLockGuard;
use sqlx::SqlitePool;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::api::{self, AppState, EngineState, EngineStatus, Status};
use crate::config::{Config, ConfigError};
use crate::lock::{self, LockError};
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
    stop: Option<oneshot::Sender<()>>,
    serve: JoinHandle<std::io::Result<()>>,
    pool: SqlitePool,
    // 最後に放す（DB を閉じた後。`shutdown` は明示的に落とし、落としただけのときもフィールドの
    // 順で `pool` の後になる）。
    lock: Option<InstanceLockGuard>,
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

    /// 起動のときに決まった status（`GET /api/v1/status` と同じ中身）。
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// 止める: HTTP を閉じ（処理中の応答は返し切る）→ DB を閉じ → 排他を放す。
    pub async fn shutdown(mut self) -> std::io::Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let served = match (&mut self.serve).await {
            Ok(result) => result,
            Err(join) => Err(std::io::Error::other(join.to_string())),
        };
        self.pool.close().await;
        drop(self.lock.take());
        served
    }
}

/// 起動する（crate doc「起動と終了の順」）。
pub async fn start(config: Config) -> Result<RunningServer, StartError> {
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
    let local_addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(source) => {
            pool.close().await;
            return Err(StartError::Bind {
                addr: config.listen,
                source,
            });
        }
    };

    let status = Status {
        version: crate::VERSION,
        hub_id: config.hub_id.clone(),
        history_id,
        session,
        engine: EngineStatus {
            state: EngineState::NotApplied,
        },
    };
    let app = api::router(Arc::new(AppState {
        status: status.clone(),
    }));
    let (stop, stopped) = oneshot::channel::<()>();
    let serve = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });

    Ok(RunningServer {
        local_addr,
        status,
        stop: Some(stop),
        serve,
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
