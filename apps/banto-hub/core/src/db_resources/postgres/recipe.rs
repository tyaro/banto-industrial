//! 定義済みの照合列に対する等値検索だけを実行する。
use super::{inspect, options_for, slots, statement_budget, CatalogError, Column, Definition};
use crate::db_resources::DatasetError as Error;
use chrono::{DateTime, Datelike, SecondsFormat};
use serde_json::{Map, Value};
use sqlx::{
    postgres::PgRow, AssertSqlSafe, ConnectOptions, Connection, PgConnection, Row, ValueRef,
};
use std::{future::Future, time::Duration};
use tokio::time::{timeout, timeout_at, Instant};

const RESULT_LIMIT: usize = 4 * 1024 * 1024;

pub(crate) async fn recipe_rows<Fut>(
    connections: &banto_tags::PlcConnectionService,
    d: &Definition,
    arg: &Value,
    deadline: Instant,
    recheck: impl Fn() -> Fut + Send + Sync,
) -> Result<Vec<Value>, Error>
where
    Fut: Future<Output = Result<(), Error>> + Send,
{
    timeout_at(deadline, async {
        let local = slots(d.connection_id).map_err(|_| Error::Busy)?;
        let _permits = local.reserve("dataset").await.map_err(|_| Error::Busy)?;
        // Source と別枠。操作の終了・タイムアウト・キャンセルで必ずソケットを破棄し、
        // 変更前の認証や未完了の取引を別の要求に引き継がない。
        let mut pg = timeout(Duration::from_secs(1), async {
            let options = options_for(connections, d, "banto-hub-recipe")
                .await
                .map_err(|_| Error::Storage)?
                .disable_statement_logging();
            recheck().await?;
            PgConnection::connect_with(&options).await.map_err(db_error)
        })
        .await
        .map_err(|_| Error::Timeout)??;
        recheck().await?;
        let mut tx = pg.begin_with("BEGIN READ ONLY").await.map_err(db_error)?;
        let result = select(&mut tx, d, arg, deadline).await;
        tx.rollback().await.map_err(db_error)?;
        result
    })
    .await
    .map_err(|_| Error::Timeout)?
}

fn db_error(error: sqlx::Error) -> Error {
    if let sqlx::Error::Database(e) = &error {
        match e.code().as_deref() {
            Some("55P03" | "57014") => return Error::Timeout,
            Some("42501" | "42P01" | "42703" | "3F000" | "42883" | "42804") => {
                return Error::SchemaChanged
            }
            _ => {}
        }
    }
    Error::Database
}
fn catalog_error(error: CatalogError) -> Error {
    match error {
        CatalogError::Mismatch(_) => Error::SchemaChanged,
        CatalogError::Deadline => Error::Timeout,
        CatalogError::Query(e) => db_error(e),
    }
}

fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

// SQL に入れるのは個別に引用した識別子と固定の構文だけ。番号は SQL に含めない。
// 巨大な text も上限を超えたと分かる長さまでしか受信しない（バイト数は復号後にも検査）。
fn projection(c: &Column) -> String {
    let name = ident(&c.column);
    match c.data_type.as_str() {
        "decimal" => format!("{name}::text"),
        "timestamp" => format!("pg_catalog.timestamptz_send({name})"),
        "string" => format!("pg_catalog.left({name},65537)"),
        _ => name,
    }
}

async fn select(
    pg: &mut PgConnection,
    d: &Definition,
    arg: &Value,
    deadline: Instant,
) -> Result<Vec<Value>, Error> {
    let key = d
        .columns
        .iter()
        .find(|c| c.role == "argument")
        .ok_or(Error::Invalid)?;
    let outputs: Vec<_> = d.columns.iter().filter(|c| c.role == "output").collect();
    let table = format!("{}.{}", ident(&d.schema), ident(&d.table));
    let lock_col = ident(&key.column);
    // 照合列の SELECT 権限だけで AccessShareLock を取り、列の検査と取得の間の DDL を防ぐ。
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    sqlx::query(AssertSqlSafe(format!(
        "SELECT {lock_col} FROM {table} LIMIT 0"
    )))
    .execute(&mut *pg)
    .await
    .map_err(db_error)?;
    inspect(pg, "dataset", d, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let columns = outputs
        .iter()
        .map(|c| projection(c))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!("SELECT {columns} FROM {table} WHERE {lock_col}=$1 LIMIT 2");
    let q = sqlx::query(AssertSqlSafe(sql));
    let bound = match key.data_type.as_str() {
        "int16" => q.bind(
            arg.as_i64()
                .and_then(|n| i16::try_from(n).ok())
                .ok_or(Error::Invalid)?,
        ),
        "int32" => q.bind(
            arg.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or(Error::Invalid)?,
        ),
        "int64" => q.bind(
            arg.as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or(Error::Invalid)?,
        ),
        "string" => q.bind(arg.as_str().ok_or(Error::Invalid)?),
        _ => return Err(Error::Invalid),
    };
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let rows = bound.fetch_all(&mut *pg).await.map_err(db_error)?;
    match rows.as_slice() {
        [] => Ok(vec![]),
        [row] => Ok(vec![decode_row(row, &outputs)?]),
        _ => Err(Error::MultipleRows),
    }
}

fn decode_row(row: &PgRow, outputs: &[&Column]) -> Result<Value, Error> {
    let mut object = Map::new();
    // 公開名は ASCII 英数字と下線。引用符・コロン・区切りも含め、エスケープ後の
    // JSON サイズで数える。契約版など外側を含めた最終判定は応答を作る側が行う。
    let mut bytes = 2;
    for (index, c) in outputs.iter().enumerate() {
        let value = decode(row, index, c)?;
        bytes += usize::from(index > 0)
            + c.name.len()
            + 3
            + serde_json::to_vec(&value)
                .map_err(|_| Error::Database)?
                .len();
        if bytes > RESULT_LIMIT {
            return Err(Error::TooLarge);
        }
        object.insert(c.name.clone(), value);
    }
    Ok(Value::Object(object))
}

fn decode(row: &PgRow, i: usize, c: &Column) -> Result<Value, Error> {
    let invalid = |_: sqlx::Error| Error::SchemaChanged;
    if row.try_get_raw(i).map_err(invalid)?.is_null() {
        return if c.nullable {
            Ok(Value::Null)
        } else {
            Err(Error::SchemaChanged)
        };
    }
    Ok(match c.data_type.as_str() {
        "bool" => Value::from(row.try_get::<bool, _>(i).map_err(invalid)?),
        "int16" => Value::from(row.try_get::<i16, _>(i).map_err(invalid)?),
        "int32" => Value::from(row.try_get::<i32, _>(i).map_err(invalid)?),
        "int64" => Value::String(row.try_get::<i64, _>(i).map_err(invalid)?.to_string()),
        "float32" => finite(f64::from(row.try_get::<f32, _>(i).map_err(invalid)?))?,
        "float64" => finite(row.try_get::<f64, _>(i).map_err(invalid)?)?,
        "string" => {
            let text: String = row.try_get(i).map_err(invalid)?;
            if text.len() > c.max_bytes.ok_or(Error::SchemaChanged)? as usize {
                return Err(Error::TooLarge);
            }
            Value::String(text)
        }
        "decimal" => {
            // numeric(p,s) の桁・小数桁はカタログで照合済み。NaN 等の特殊値を通さない。
            let text: String = row.try_get(i).map_err(invalid)?;
            if !text
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.'))
            {
                return Err(Error::SchemaChanged);
            }
            Value::String(text)
        }
        "timestamp" => {
            // PostgreSQL の日時バイナリは 2000-01-01 UTC からの符号付きマイクロ秒。
            let data: &[u8] = row.try_get(i).map_err(invalid)?;
            let micros = i64::from_be_bytes(data.try_into().map_err(|_| Error::SchemaChanged)?);
            let dt = micros
                .checked_add(946_684_800_000_000)
                .and_then(DateTime::from_timestamp_micros)
                .filter(|dt| (0..=9999).contains(&dt.year()))
                .ok_or(Error::SchemaChanged)?;
            Value::String(dt.to_rfc3339_opts(SecondsFormat::AutoSi, true))
        }
        _ => return Err(Error::SchemaChanged),
    })
}

fn finite(number: f64) -> Result<Value, Error> {
    serde_json::Number::from_f64(number)
        .map(Value::Number)
        .ok_or(Error::SchemaChanged)
}

#[cfg(test)]
mod tests;
