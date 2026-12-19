//! レシピと一覧の照会。操作の許可はキーと有効版を同じ SQLite スナップショットで判定する。
pub(super) mod audit;
mod cursor;
mod input;
mod page;
pub(crate) use cursor::PageCursors;
pub(crate) use page::{PageFilter, PageQuery};
#[cfg(test)]
mod tests;

use super::{authorize, keys, postgres, AuthorizationError, Column, Definition, Error};
pub(crate) use audit::dataset_rejected;
use audit::Audit;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::{OnceCell, OwnedRwLockWriteGuard, RwLock},
    time::{timeout, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DatasetError {
    Unauthorized,
    Forbidden,
    ContractChanged,
    CursorExpired,
    Invalid,
    InvalidValue,
    MultipleRows,
    TooLarge,
    Busy,
    Timeout,
    Database,
    Storage,
    SchemaChanged,
}

impl DatasetError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::ContractChanged => "contract_changed",
            Self::CursorExpired => "cursor_expired",
            Self::Invalid => "invalid_request",
            Self::InvalidValue => "invalid_value",
            Self::MultipleRows => "multiple_rows",
            Self::TooLarge => "result_too_large",
            Self::Busy => "busy",
            Self::Timeout => "timeout",
            Self::Database => "database_error",
            Self::Storage => "audit_unavailable",
            Self::SchemaChanged => "schema_changed",
        }
    }
}

impl From<sqlx::Error> for DatasetError {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}
impl From<AuthorizationError> for DatasetError {
    fn from(e: AuthorizationError) -> Self {
        match e {
            AuthorizationError::Unauthorized => Self::Unauthorized,
            AuthorizationError::Forbidden => Self::Forbidden,
            AuthorizationError::ContractChanged => Self::ContractChanged,
            AuthorizationError::Storage => Self::Storage,
        }
    }
}

// 管理側は版切替前に書込権を待つ。待機中は新しい照会の try_read が失敗する。
// 同一プロセスの別の Hub が同じ内部 ID を持つ場合も、契約版は有効化ごとに異なる。
pub(super) type Gate = RwLock<()>;
static GATES: LazyLock<Mutex<HashMap<String, Weak<Gate>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub(super) fn gate(version: &str) -> Result<Arc<Gate>, Error> {
    let mut gates = GATES.lock().map_err(|_| Error::Storage)?;
    gates.retain(|_, weak| weak.strong_count() > 0);
    if let Some(lock) = gates.get(version).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(RwLock::new(()));
    gates.insert(version.to_owned(), Arc::downgrade(&lock));
    Ok(lock)
}

pub(super) async fn switch(
    current: &super::Resource,
) -> Result<Option<OwnedRwLockWriteGuard<()>>, Error> {
    let Some(version) = &current.contract_version else {
        return Ok(None);
    };
    timeout(Duration::from_secs(5), gate(version)?.write_owned())
        .await
        .map(Some)
        .map_err(|_| Error::Conflict)
}

struct Recipe {
    id: i64,
    version: String,
    definition: Definition,
    operations: Vec<String>,
}

async fn resolve(
    pool: &SqlitePool,
    secret: &str,
    name: &str,
    operation: &str,
    audit: &mut Audit<'_>,
) -> Result<Recipe, DatasetError> {
    let mut tx = pool.begin().await?;
    let key = keys::authenticate(&mut tx, secret).await?;
    audit.key_id = Some(key.id);
    let (id, version, raw) = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT r.id,r.contract_version,v.definition FROM hub_db_resources r
         JOIN hub_db_resource_versions v ON v.resource_id=r.id AND v.version=r.active
         WHERE r.name=? AND r.kind='dataset' AND json_extract(v.definition,'$.mode') IN ('zeroOrOne','page')",
    )
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(DatasetError::Forbidden)?;
    let grant = key
        .grant(id, &version, operation)
        .ok_or(DatasetError::Forbidden)?;
    audit.resource_id = Some(id);
    audit.version = Some(version.clone());
    let definition = serde_json::from_str(&raw).map_err(|_| DatasetError::Storage)?;
    super::validate_definition("dataset", &definition).map_err(|_| DatasetError::SchemaChanged)?;
    Ok(Recipe {
        id,
        version,
        definition,
        operations: grant.operations.clone(),
    })
}

fn bounded(value: Value) -> Result<Value, DatasetError> {
    if serde_json::to_vec(&value)
        .map_err(|_| DatasetError::Storage)?
        .len()
        > 4 * 1024 * 1024
    {
        return Err(DatasetError::TooLarge);
    }
    Ok(value)
}

pub(crate) async fn dataset_list(pool: &SqlitePool, secret: &str) -> Result<Value, DatasetError> {
    let mut audit = Audit::new(pool, "list");
    let result=async{
        let mut tx=pool.begin().await?;
        let key=keys::authenticate(&mut tx,secret).await?;
        audit.key_id=Some(key.id);
        let rows=sqlx::query_as::<_,(i64,String,String)>(
            "SELECT r.id,r.name,r.contract_version FROM hub_db_resources r
             JOIN hub_db_resource_versions v ON v.resource_id=r.id AND v.version=r.active
             WHERE r.kind='dataset' AND json_extract(v.definition,'$.mode') IN ('zeroOrOne','page') ORDER BY r.name")
            .fetch_all(&mut *tx).await?;
        tx.commit().await?;
        audit.pending().await?;
        let list:Vec<_>=rows.into_iter().filter(|(id,_,v)|key.grant(*id,v,"schema").is_some())
            .map(|(_,name,v)|json!({"name":name,"contractVersion":v})).collect();
        audit.count=Some(list.len() as i64);
        bounded(Value::Array(list))
    }.await;
    audit.finish(result).await
}

pub(super) fn public_column(c: &Column) -> Value {
    let mut column = json!({"name":c.name,"type":c.data_type,"nullable":c.nullable});
    for (name, limit) in [
        ("maxBytes", c.max_bytes),
        ("precision", c.precision),
        ("scale", c.scale),
    ] {
        if let Some(n) = limit {
            column[name] = json!(n)
        }
    }
    column
}

pub(crate) async fn dataset_schema(
    pool: &SqlitePool,
    secret: &str,
    name: &str,
) -> Result<Value, DatasetError> {
    let mut audit = Audit::new(pool, "schema");
    let result=async{
        let r=resolve(pool,secret,name,"schema",&mut audit).await?;
        audit.pending().await?;
        let columns=|role:&str|r.definition.columns.iter().filter(|c|c.role==role).map(public_column).collect::<Vec<_>>();
        let mut schema=json!({"name":name,"contractVersion":r.version,"mode":r.definition.mode,
            "args":columns("argument"),"columns":columns("output"),"operations":r.operations,"maxRows":1});
        if let Some(page)=&r.definition.page {
            schema["page"]=json!(page);
            schema["maxRows"]=json!(page.max_page_size);
            schema["maxFilters"]=json!(page::MAX_FILTERS);
        }
        bounded(schema)
    }.await;
    audit.finish(result).await
}

async fn recheck(
    pool: &SqlitePool,
    secret: &str,
    name: &str,
    recipe: &Recipe,
) -> Result<(), DatasetError> {
    let access = authorize(pool, secret, name, "rows", Some(&recipe.version)).await?;
    if access.resource_id != recipe.id {
        return Err(DatasetError::Forbidden);
    }
    Ok(())
}

enum Query {
    Recipe(Value),
    Page(PageQuery),
}

pub(crate) async fn dataset_rows(
    manager: &Arc<crate::hub::CollectorManager>,
    secret: &str,
    name: &str,
    body: &[u8],
    request_deadline: Instant,
) -> Result<Value, DatasetError> {
    // 本文受信や認可の時間も含めた受付時の期限から、監査確定用の時間を残す。
    let deadline = request_deadline - Duration::from_millis(200);
    let check_time = move || {
        if Instant::now() >= deadline {
            Err(DatasetError::Timeout)
        } else {
            Ok(())
        }
    };
    let pool = &manager.pool();
    let mut audit = Audit::new(pool, "rows");
    let result = async {
        check_time()?;
        let r = resolve(pool, secret, name, "rows", &mut audit).await?;
        let (correlation, query, continuation) = if r.definition.page.is_some() {
            let key_id = audit.key_id.ok_or(DatasetError::Unauthorized)?;
            let (id, q, next) = page::parse(body, &r, key_id, &manager.page_cursors)?;
            (id, Query::Page(q), Some(next))
        } else {
            let (id, arg) = input::parse(body, &r)?;
            (id, Query::Recipe(arg), None)
        };
        audit.correlation = Some(correlation);
        audit.pending().await?;
        check_time()?;
        let lock = gate(&r.version).map_err(|_| DatasetError::Storage)?;
        // 枠待ち中は切替を妨げない。接続開始直前から読取完了まで同じ版を保持する。
        // HTTP 側の中断時も、実行中の取引が閉じるまでは枠と版を離さない。
        // 送信側は応答待ちと同じ寿命。切断されるとタスクに中断を通知する。
        let (_caller, cancelled) = tokio::sync::oneshot::channel();
        let pool = pool.clone();
        let connections = manager.plc_connections();
        let secret = secret.to_owned();
        let name = name.to_owned();
        let version = r.version.clone();
        let work = manager
            .detached()
            .spawn(async move {
                let guard = OnceCell::new();
                let check = || async {
                    guard
                        .get_or_try_init(|| async {
                            lock.clone()
                                .try_read_owned()
                                .map_err(|_| DatasetError::Busy)
                        })
                        .await?;
                    recheck(&pool, &secret, &name, &r).await?;
                    check_time()
                };
                match query {
                    Query::Recipe(arg) => {
                        postgres::recipe_rows(
                            &connections,
                            &r.definition,
                            &arg,
                            deadline,
                            cancelled,
                            check,
                        )
                        .await
                    }
                    Query::Page(q) => {
                        postgres::page_rows(
                            &connections,
                            &r.definition,
                            &q,
                            deadline,
                            cancelled,
                            check,
                        )
                        .await
                    }
                }
            })
            .ok_or(DatasetError::Busy)?;
        let mut rows = tokio::time::timeout_at(deadline, work)
            .await
            .map_err(|_| DatasetError::Timeout)?
            .map_err(|_| DatasetError::Database)??;
        if let Some(next) = continuation {
            if rows.len() > next.limit {
                rows.truncate(next.limit);
                audit.count = Some(rows.len() as i64);
                return next.issue(&manager.page_cursors, &version, rows);
            }
        } else if rows.len() > 1 {
            return Err(DatasetError::MultipleRows);
        }
        audit.count = Some(rows.len() as i64);
        bounded(json!({"contractVersion":version,"rows":rows,"nextCursor":null}))
    }
    .await;
    let result = audit.finish(result).await;
    if matches!(result, Err(DatasetError::Timeout)) {
        postgres::record_timeout("dataset");
    }
    result
}
