//! バッチ登録。再送・暗黙の再試行を行わず、COMMIT の前後で失敗の扱いを分ける。
mod params;
use super::{inspect, options_for, slots, statement_budget, CatalogError, Definition};
use crate::db_resources::{
    command::{CommandCancellation, Content},
    CommandError as Error,
};
use serde_json::Value;
use sqlx::{
    postgres::{PgDatabaseError, PgSeverity},
    AssertSqlSafe, ConnectOptions, Connection, Executor, PgConnection, SqlSafeStr, Statement,
};
use std::{future::Future, time::Duration};
use tokio::time::{timeout, timeout_at, Instant};

pub(crate) fn validate(d: &Definition, body: &Value) -> bool {
    params::parse(d, body).is_some()
}

pub(in crate::db_resources) async fn execute<Fut>(
    connections: &banto_tags::PlcConnectionService,
    d: &Definition,
    body: &Value,
    deadline: Instant,
    mut cancelled: CommandCancellation,
    recheck: impl Fn() -> Fut + Send + Sync,
) -> Result<(), Error>
where
    Fut: Future<Output = Result<(), Error>> + Send,
{
    cancelled.check(deadline)?;
    let params = params::parse(d, body).ok_or(Error::Invalid)?;
    let local = slots(d.connection_id).map_err(|_| Error::Busy)?;
    let connect = async {
        let permits = local.reserve("command").await.map_err(|_| Error::Busy)?;
        let pg = timeout(Duration::from_secs(1), async {
            let options = options_for(connections, d, "banto-hub-command")
                .await
                .map_err(|_| Error::Storage)?
                .disable_statement_logging();
            recheck().await?;
            PgConnection::connect_with(&options).await.map_err(db_error)
        })
        .await
        .map_err(|_| Error::Timeout)??;
        recheck().await?;
        Ok::<_, Error>((permits, pg))
    };
    let (_permits, mut pg) = tokio::select! {
        biased;
        _=cancelled.disconnected()=>return Err(Error::ClientDisconnected),
        result=timeout_at(deadline,connect)=>result.map_err(|_|Error::Timeout)??,
    };
    transaction(&mut pg, d, params, deadline, cancelled).await
}

async fn transaction(
    pg: &mut PgConnection,
    d: &Definition,
    params: params::Params<'_>,
    deadline: Instant,
    mut cancelled: CommandCancellation,
) -> Result<(), Error> {
    // default_transaction_read_only を変えるのはこの 1 取引だけ。
    let mut tx = tokio::select! {
        biased;
        _ = cancelled.disconnected() => return Err(Error::ClientDisconnected),
        result = timeout_at(deadline, pg.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE")) =>
            result.map_err(|_| Error::Timeout)?.map_err(db_error)?,
    };
    let result = tokio::select! {
        biased;
        _=cancelled.disconnected()=>Err(Error::ClientDisconnected),
        _=tokio::time::sleep_until(deadline)=>Err(Error::Timeout),
        result=insert(&mut tx,d,params,deadline)=>result,
    };
    // 実行中の文の終了・後始末まで枠を保持する。通信が戻らなければ操作専用の接続を破棄。
    let cleanup = deadline + Duration::from_secs(4);
    // INSERT と切断が同時に完了しても、COMMIT の直前に両方の通知を再検査する。
    if let Err(reason) = result.and_then(|_| cancelled.check(deadline)) {
        let rollback = timeout_at(cleanup, tx.rollback()).await;
        // COMMIT は送っていない。切断で取り消した操作を後始末の時間切れに数えない。
        if reason != Error::ClientDisconnected {
            rollback.map_err(|_| Error::Timeout)?.map_err(db_error)?;
        }
        return Err(reason);
    }
    // ここから先はクライアントの切断で待機を取りやめない。
    let result = timeout_at(cleanup, tx.commit())
        .await
        .map_err(|_| Error::UnknownTimeout)?;
    #[cfg(test)]
    let result = result.and_then(|()| lost_reply::after_commit(&d.schema));
    result.map_err(commit_error)
}

// 実 PostgreSQL で COMMIT が済んだ後、呼び出し側だけが応答を受け取れなかった
// 状況を作る。実行タスクは別に起動されるため、試験ごとに生成したスキーマで区別する。
#[cfg(test)]
pub(crate) mod lost_reply {
    use std::{collections::BTreeSet, sync::Mutex};

    static ARMED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

    pub(crate) struct Once<'a>(&'a str);

    impl Drop for Once<'_> {
        fn drop(&mut self) {
            ARMED.lock().unwrap().remove(self.0);
        }
    }

    pub(crate) fn arm(schema: &str) -> Once<'_> {
        assert!(schema.starts_with("hub_test_"));
        let inserted = ARMED.lock().unwrap().insert(schema.to_owned());
        assert!(inserted);
        Once(schema)
    }

    pub(super) fn after_commit(schema: &str) -> Result<(), sqlx::Error> {
        if ARMED.lock().unwrap().remove(schema) {
            return Err(sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into()));
        }
        Ok(())
    }
}

fn commit_error(e: sqlx::Error) -> Error {
    if let sqlx::Error::Database(ref db) = e {
        // 遅延制約違反・直列化失敗等はサーバーが取引の失敗を明示した場合だけ確定。
        if let Some(pg) = db.try_downcast_ref::<PgDatabaseError>() {
            if pg.severity() == PgSeverity::Error
                && !pg.code().starts_with("08")
                && pg.code() != "40003"
            {
                return db_error(e);
            }
        }
    }
    Error::Unknown
}

fn db_error(e: sqlx::Error) -> Error {
    match e.as_database_error().and_then(|db| db.code()).as_deref() {
        Some("55P03" | "57014") => Error::Timeout,
        Some(
            "42501" | "42P01" | "42703" | "3F000" | "42883" | "42804" | "42704" | "42P10" | "42809",
        ) => Error::SchemaChanged,
        // 23505 は別の一意制約違反。指定制約での重複とみなさない。
        _ => Error::Database,
    }
}
fn catalog_error(e: CatalogError) -> Error {
    match e {
        CatalogError::Mismatch(_) => Error::SchemaChanged,
        CatalogError::Deadline => Error::Timeout,
        CatalogError::Query(e) => db_error(e),
    }
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn statement(d: &Definition) -> Result<sqlx::SqlStr, Error> {
    let columns = d
        .columns
        .iter()
        .map(|c| quote(&c.column))
        .collect::<Vec<_>>();
    let mut placeholders = Vec::with_capacity(columns.len());
    for (i, c) in d.columns.iter().enumerate() {
        // パラメーターを text としてバインドし、検査済みの値を指定の PostgreSQL 型へ変換。
        placeholders.push(super::value::placeholder(c, i + 1).ok_or(Error::SchemaChanged)?);
    }
    let constraint = d.unique_constraint.as_deref().ok_or(Error::SchemaChanged)?;
    Ok(AssertSqlSafe(format!(
        "INSERT INTO {}.{} ({}) VALUES ({}) ON CONFLICT ON CONSTRAINT {} DO NOTHING RETURNING 1",
        quote(&d.schema),
        quote(&d.table),
        columns.join(","),
        placeholders.join(","),
        quote(constraint)
    ))
    .into_sql_str())
}

/// 重複した行を同じ取引の中で比べる文（#1710）。返すのは一致したかだけで、
/// 保存済みの値は取り出さない。パラメーターは INSERT と同じ順。
fn comparison(d: &Definition) -> Result<sqlx::SqlStr, Error> {
    let mut keys = Vec::with_capacity(4);
    let mut same = Vec::with_capacity(d.columns.len());
    for (i, c) in d.columns.iter().enumerate() {
        let column = quote(&c.column);
        let mut value = super::value::placeholder(c, i + 1).ok_or(Error::SchemaChanged)?;
        // 列へ入れたときと同じ桁数・精度にしてから比べる。
        if c.data_type == "decimal" {
            let (Some(precision), Some(scale)) = (c.precision, c.scale) else {
                return Err(Error::SchemaChanged);
            };
            value = format!("{value}({precision},{scale})");
        }
        // 文字列は列の照合順序に頼らずバイト単位で比べる。
        let (exact_column, exact_value) = if c.data_type == "string" {
            (
                format!("{column} COLLATE \"C\""),
                format!("{value} COLLATE \"C\""),
            )
        } else {
            (column.clone(), value.clone())
        };
        if matches!(c.role.as_str(), "recordName" | "batchId") {
            // 普通の等号は一意制約の索引を使うため。
            keys.push(format!("{column}={value}"));
            keys.push(format!("{exact_column}={exact_value}"));
        } else {
            same.push(format!("{exact_column} IS NOT DISTINCT FROM {exact_value}"));
        }
    }
    Ok(AssertSqlSafe(format!(
        "SELECT ({}) FROM {}.{} WHERE {} LIMIT 1",
        same.join(" AND "),
        quote(&d.schema),
        quote(&d.table),
        keys.join(" AND ")
    ))
    .into_sql_str())
}

async fn compare(
    pg: &mut PgConnection,
    d: &Definition,
    params: &params::Params<'_>,
    deadline: Instant,
) -> Result<Content, Error> {
    let sql = comparison(d)?;
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let mut query = sqlx::query_scalar::<_, bool>(sql);
    for p in params {
        query = query.bind(p.as_deref());
    }
    Ok(match query.fetch_optional(pg).await.map_err(db_error)? {
        Some(true) => Content::Match,
        Some(false) => Content::Mismatch,
        None => Content::Unverified,
    })
}

async fn insert(
    pg: &mut PgConnection,
    d: &Definition,
    params: params::Params<'_>,
    deadline: Instant,
) -> Result<(), Error> {
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    // LOCK TABLE は表単位の権限が必要。Parse/Describe で INSERT の RowExclusiveLock を
    // 先に取り、列権限だけで同じ取引中の DDL を防ぐ。ここではまだ実行しない。
    let prepared = pg.prepare(statement(d)?).await.map_err(db_error)?;
    inspect(pg, "command", d, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let mut query = prepared.query();
    for p in &params {
        query = query.bind(p.as_deref());
    }
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let result = query.fetch_all(&mut *pg).await.map_err(db_error)?;
    match result.len() {
        0 if d.resend_automatic() => Err(Error::Duplicate(Some(
            compare(pg, d, &params, deadline).await?,
        ))),
        0 => Err(Error::Duplicate(None)),
        1 => statement_budget(pg, Some(deadline))
            .await
            .map_err(catalog_error),
        _ => Err(Error::Database),
    }
}

#[cfg(test)]
mod tests;
