//! DB 登録の受付・実行。再試行できるのは確定結果の監査更新だけ。
mod control;
mod input;
mod recovery;
#[cfg(test)]
mod tests;

use super::{
    authorize,
    dataset::{audit::Audit, gate, public_column},
    keys, postgres, AuthorizationError, Definition,
};
use crate::hub::CollectorManager;
pub(crate) use control::*;
use futures_util::FutureExt;
pub(crate) use recovery::spawn_recovery;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::{
    panic::AssertUnwindSafe,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch, OnceCell},
    time::{timeout_at, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandError {
    Unauthorized,
    Forbidden,
    ContractChanged,
    Invalid,
    TooLarge,
    Busy,
    Timeout,
    ClientDisconnected,
    Database,
    Storage,
    SchemaChanged,
    Stopped,
    ReflectionPending,
    /// 中身の区分は `resend: automatic` の定義だけが持つ（#1710）。
    Duplicate(Option<Content>),
    Unknown,
    UnknownTimeout,
}
use CommandError::*;

/// 重複のとき、既にある行が送られた内容と同じか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    Match,
    Mismatch,
    /// 比べる行が見つからなかった。
    Unverified,
}

impl Content {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::Mismatch => "mismatch",
            Self::Unverified => "unverified",
        }
    }
}
impl CommandError {
    pub(crate) fn status(self) -> u16 {
        match self {
            Unauthorized => 401,
            Forbidden => 403,
            ContractChanged | SchemaChanged | Duplicate(_) => 409,
            Invalid | TooLarge => 422,
            Timeout | UnknownTimeout => 504,
            Busy | Database | Storage | Stopped | ReflectionPending | Unknown
            | ClientDisconnected => 503,
        }
    }
    pub(crate) fn code(self) -> &'static str {
        match self {
            Unauthorized => "unauthorized",
            Forbidden => "forbidden",
            ContractChanged => "contract_changed",
            Invalid => "invalid_request",
            Busy => "busy",
            TooLarge => "result_too_large",
            Timeout | UnknownTimeout => "timeout",
            ClientDisconnected => "client_disconnected",
            Database | Unknown => "database_error",
            Storage => "audit_unavailable",
            SchemaChanged => "schema_changed",
            Stopped => "registration_stopped",
            ReflectionPending => "reflection_pending",
            Duplicate(_) => "already_recorded",
        }
    }
}

type Outcome = Result<(), CommandError>;
fn outcome(result: Outcome) -> &'static str {
    match result {
        Ok(()) => "success",
        Err(Duplicate(_)) => "duplicate",
        Err(Unknown | UnknownTimeout) => "unknown",
        Err(_) => "failed",
    }
}
impl From<AuthorizationError> for CommandError {
    fn from(value: AuthorizationError) -> Self {
        match value {
            AuthorizationError::Unauthorized => Unauthorized,
            AuthorizationError::Forbidden => Forbidden,
            AuthorizationError::ContractChanged => ContractChanged,
            AuthorizationError::Storage => Storage,
        }
    }
}
impl From<sqlx::Error> for CommandError {
    fn from(_: sqlx::Error) -> Self {
        Storage
    }
}

pub(crate) async fn command_rejected(pool: &SqlitePool, action: &str, reason: &str) -> Outcome {
    // §8.4 実行前の拒否・一覧・schema は照会の保持枠。受付後の失敗は登録の保持枠。
    super::dataset_rejected(pool, action, reason)
        .await
        .map_err(|_| Storage)
}

struct Command {
    id: i64,
    key_id: i64,
    name: String,
    version: String,
    definition: Definition,
    operations: Vec<String>,
}

async fn resolve(
    pool: &SqlitePool,
    secret: &str,
    name: &str,
    operation: &str,
) -> Result<Command, CommandError> {
    let mut tx = pool.begin().await?;
    let key = keys::authenticate(&mut tx, secret).await?;
    let (id, version, raw) = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT r.id,r.contract_version,v.definition FROM hub_db_resources r
         JOIN hub_db_resource_versions v ON v.resource_id=r.id AND v.version=r.active
         WHERE r.name=? AND r.kind='command'",
    )
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Forbidden)?;
    let grant = key.grant(id, &version, operation).ok_or(Forbidden)?;
    let definition = serde_json::from_str(&raw).map_err(|_| Storage)?;
    super::validate_definition("command", &definition).map_err(|_| SchemaChanged)?;
    Ok(Command {
        id,
        key_id: key.id,
        name: name.into(),
        version,
        definition,
        operations: grant.operations.clone(),
    })
}

async fn finish_read(
    audit: Audit<'_>,
    result: Result<Value, CommandError>,
) -> Result<Value, CommandError> {
    use super::DatasetError;
    let result = result.and_then(|v| {
        if serde_json::to_vec(&v).map_err(|_| Storage)?.len() > 4 * 1024 * 1024 {
            Err(TooLarge)
        } else {
            Ok(v)
        }
    });
    let error = result.as_ref().err().copied();
    let result = result.map_err(|e| match e {
        Unauthorized => DatasetError::Unauthorized,
        Forbidden => DatasetError::Forbidden,
        SchemaChanged => DatasetError::SchemaChanged,
        TooLarge => DatasetError::TooLarge,
        _ => DatasetError::Storage,
    });
    audit
        .finish(result)
        .await
        .map_err(|_| error.unwrap_or(Storage))
}

pub(crate) async fn command_list(pool: &SqlitePool, secret: &str) -> Result<Value, CommandError> {
    let mut audit = Audit::new(pool, "command_list");
    let result=async {
        let mut tx=pool.begin().await?;
        let key=keys::authenticate(&mut tx,secret).await?;
        audit.key_id=Some(key.id);
        let rows=sqlx::query_as::<_,(i64,String,String)>(
            "SELECT id,name,contract_version FROM hub_db_resources WHERE kind='command' AND active IS NOT NULL ORDER BY name")
           .fetch_all(&mut *tx).await?;
        tx.commit().await?;
        audit.pending().await.map_err(|_|Storage)?;
        let list:Vec<_>=rows.into_iter().filter(|(id,_,v)|key.grant(*id,v,"schema").is_some())
            .map(|(_,name,v)|json!({"name":name,"contractVersion":v})).collect();
        audit.count=Some(list.len() as i64);
        Ok(Value::Array(list))
    }.await;
    finish_read(audit, result).await
}

pub(crate) async fn command_schema(
    pool: &SqlitePool,
    secret: &str,
    name: &str,
) -> Result<Value, CommandError> {
    let mut audit = Audit::new(pool, "command_schema");
    let result = async {
        let c = resolve(pool, secret, name, "schema").await?;
        audit.resource_id = Some(c.id);
        audit.key_id = Some(c.key_id);
        audit.version = Some(c.version.clone());
        audit.pending().await.map_err(|_| Storage)?;
        let mut batch = public_column(
            c.definition
                .columns
                .iter()
                .find(|col| col.role == "batchId")
                .ok_or(SchemaChanged)?,
        );
        batch.as_object_mut().ok_or(Storage)?.remove("name");
        let values = c
            .definition
            .columns
            .iter()
            .filter(|col| col.role == "value")
            .map(public_column)
            .collect::<Vec<_>>();
        Ok(
            json!({"name":name,"contractVersion":c.version,"recordName":c.definition.record_name,
            "batchId":batch,"values":values,"operations":c.operations,
            "resend":if c.definition.resend_automatic() { "automatic" } else { "manual" }}),
        )
    }
    .await;
    finish_read(audit, result).await
}

fn response(result: Outcome, identity: Option<(&str, &str)>) -> (u16, Value) {
    if matches!(result, Err(Timeout | UnknownTimeout)) {
        postgres::record_timeout("command");
    }
    let mut reply = json!({"outcome":outcome(result)});
    if let Err(e) = result {
        reply["code"] = json!(e.code())
    }
    if let Err(Duplicate(Some(content))) = result {
        reply["content"] = json!(content.as_str())
    }
    if let Some((version, correlation)) = identity {
        reply["contractVersion"] = json!(version);
        reply["correlationId"] = json!(correlation);
    } else {
        reply["started"] = json!(false);
    }
    (result.err().map_or(200, CommandError::status), reply)
}

// HTTP の期限と PG の結果確定を直列化。終了待ちのタイムアウトでも
// 開始前の実行は拒否し、開始後の未確認は直ちに全体の受付を閉じる。
// 無人の送り直しを認めた定義（automatic）の未確認では閉じない（#1710）。
#[derive(Default)]
enum Progress {
    #[default]
    Waiting,
    Started,
    Cancelled,
    Unconfirmed,
    Finished(Outcome),
}

impl Progress {
    fn start(&mut self) -> Outcome {
        if matches!(self, Self::Cancelled | Self::Unconfirmed) {
            return Err(Timeout);
        }
        *self = Self::Started;
        Ok(())
    }
    fn interrupt(
        &mut self,
        manager: &CollectorManager,
        automatic: bool,
        reason: CommandError,
    ) -> Outcome {
        match self {
            Self::Finished(r) => *r,
            Self::Waiting | Self::Cancelled => {
                *self = Self::Cancelled;
                Err(Timeout)
            }
            Self::Started | Self::Unconfirmed => {
                if !automatic {
                    manager.command_halted.store(true, Ordering::SeqCst);
                }
                *self = Self::Unconfirmed;
                Err(reason)
            }
        }
    }
    /// 応答が結果不明になる（なった）かを返す。
    fn confirm(&mut self, manager: &CollectorManager, automatic: bool, result: Outcome) -> bool {
        let unknown_reply =
            matches!(self, Self::Unconfirmed) || matches!(result, Err(Unknown | UnknownTimeout));
        if unknown_reply && !automatic {
            manager.command_halted.store(true, Ordering::SeqCst)
        }
        *self = Self::Finished(result);
        unknown_reply
    }
}

// HTTP ハンドラの drop と I/O の EOF は独立して届く。どちらが先でも登録を中止する。
pub(super) struct CommandCancellation {
    caller: oneshot::Receiver<()>,
    transport: watch::Receiver<()>,
}

impl CommandCancellation {
    pub(super) fn check(&mut self, deadline: Instant) -> Outcome {
        if !matches!(
            self.caller.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ) || !matches!(self.transport.has_changed(), Ok(false))
        {
            Err(ClientDisconnected)
        } else if Instant::now() >= deadline {
            Err(Timeout)
        } else {
            Ok(())
        }
    }

    pub(super) async fn disconnected(&mut self) {
        tokio::select! {
            _ = &mut self.caller => {},
            _ = self.transport.changed() => {},
        }
    }
}

struct Execution {
    manager: Arc<CollectorManager>,
    command: Command,
    secret: String,
    body: Value,
    deadline: Instant,
    progress: Arc<Mutex<Progress>>,
}

impl Execution {
    async fn run(self, mut cancelled: CommandCancellation) -> Outcome {
        let start = Instant::now();
        let c = &self.command;
        let pool = self.manager.pool();
        if let Err(reason) = cancelled.check(self.deadline) {
            // 受付前に待機期限を過ぎた場合や呼出元を失った場合は pending を作らない。
            let _ = command_rejected(&pool, "execute", reason.code()).await;
            return Err(reason);
        }
        let receipt = begin(
            &self.manager,
            c,
            self.body["correlationId"].as_str().ok_or(Invalid)?,
        )
        .await?;
        let guard = OnceCell::new();
        let result = AssertUnwindSafe(async {
            let lock = gate(&c.version).map_err(|_| Storage)?;
            let connections = self.manager.plc_connections();
            let checked = std::sync::atomic::AtomicBool::new(false);
            postgres::command::execute(
                &connections,
                &c.definition,
                &self.body,
                self.deadline,
                cancelled,
                || async {
                    guard
                        .get_or_try_init(|| async {
                            lock.clone().try_read_owned().map_err(|_| Busy)
                        })
                        .await?;
                    authorize(&pool, &self.secret, &c.name, "execute", Some(&c.version)).await?;
                    let state = self.manager.command_state.lock().await;
                    if !state.enabled
                        || self.manager.command_halted.load(Ordering::SeqCst)
                        || receipt.epoch != state.epoch
                    {
                        return Err(Stopped);
                    }
                    // #1692: 入口の検査の後に再反映待ちになった要求も、登録を始めない。
                    // `start()` の後は見ず、取得した版と接続で完了させる（§3.3）。
                    if self.manager.bundle_pending() {
                        return Err(ReflectionPending);
                    }
                    if Instant::now() >= self.deadline {
                        return Err(Timeout);
                    }
                    if checked.swap(true, Ordering::SeqCst) {
                        self.progress
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .start()?;
                    }
                    Ok(())
                },
            )
            .await
        })
        .catch_unwind()
        .await
        .unwrap_or(Err(Unknown));
        let unknown_reply = self
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .confirm(&self.manager, c.definition.resend_automatic(), result);
        finish(
            &self.manager,
            receipt,
            result,
            start.elapsed(),
            unknown_reply,
        )
        .await;
        result
    }
}

pub(crate) async fn command_execute(
    manager: &Arc<CollectorManager>,
    secret: &str,
    name: &str,
    body: &[u8],
    deadline: Instant,
    transport: watch::Receiver<()>,
) -> (u16, Value) {
    let pool = manager.pool();
    let pg_deadline = deadline - Duration::from_millis(200);
    let prepared = timeout_at(pg_deadline, async {
        let c = resolve(&pool, secret, name, "execute").await?;
        let body = input::parse(body)?;
        Ok::<_, CommandError>((c, body))
    })
    .await
    .unwrap_or(Err(Timeout));
    let (command, body) = match prepared {
        Ok(pair) => pair,
        Err(e) => {
            let _ = timeout_at(deadline, command_rejected(&pool, "execute", e.code())).await;
            return response(Err(e), None);
        }
    };
    let version = body["contractVersion"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let correlation = body["correlationId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let identity = Some((version.as_str(), correlation.as_str()));
    let validation = if version != command.version {
        Err(ContractChanged)
    } else if !postgres::command::validate(&command.definition, &body) {
        Err(Invalid)
    } else {
        Ok(())
    };
    if let Err(e) = validation {
        let _ = timeout_at(deadline, command_rejected(&pool, "execute", e.code())).await;
        return response(Err(e), identity);
    }
    let progress = Arc::new(Mutex::new(Progress::default()));
    let automatic = command.definition.resend_automatic();
    let request = Execution {
        manager: manager.clone(),
        command,
        body,
        secret: secret.into(),
        deadline: pg_deadline,
        progress: progress.clone(),
    };
    let (_client, caller) = oneshot::channel();
    let cancelled = CommandCancellation { caller, transport };
    let Some(work) = manager.detached().spawn(request.run(cancelled)) else {
        let _ = timeout_at(deadline, command_rejected(&pool, "execute", Stopped.code())).await;
        return response(Err(Stopped), identity);
    };
    let result = match timeout_at(deadline, work).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interrupt(manager, automatic, Unknown),
        Err(_) => progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interrupt(manager, automatic, UnknownTimeout),
    };
    response(result, identity)
}
