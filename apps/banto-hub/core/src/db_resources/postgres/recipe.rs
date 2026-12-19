//! Dataset の読み取り専用取引、レシピ照会、結果の復号。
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

pub(super) enum Read<'a> {
    Recipe(&'a Value),
    Page(&'a crate::db_resources::PageQuery),
}

pub(crate) async fn recipe_rows<Fut>(
    connections: &banto_tags::PlcConnectionService,
    d: &Definition,
    arg: &Value,
    deadline: Instant,
    cancelled: tokio::sync::oneshot::Receiver<()>,
    recheck: impl Fn() -> Fut + Send + Sync,
) -> Result<Vec<Value>, Error>
where
    Fut: Future<Output = Result<(), Error>> + Send,
{
    read_rows(
        connections,
        d,
        Read::Recipe(arg),
        deadline,
        cancelled,
        recheck,
    )
    .await
}

pub(super) async fn read_rows<Fut>(
    connections: &banto_tags::PlcConnectionService,
    d: &Definition,
    read: Read<'_>,
    deadline: Instant,
    mut cancelled: tokio::sync::oneshot::Receiver<()>,
    recheck: impl Fn() -> Fut + Send + Sync,
) -> Result<Vec<Value>, Error>
where
    Fut: Future<Output = Result<(), Error>> + Send,
{
    let local = slots(d.connection_id).map_err(|_| Error::Busy)?;
    let connect = async {
        let permits = local.reserve("dataset").await.map_err(|_| Error::Busy)?;
        let pg = timeout(Duration::from_secs(1), async {
            let app = match &read {
                Read::Recipe(_) => "banto-hub-recipe",
                Read::Page(_) => "banto-hub-page",
            };
            let options = options_for(connections, d, app)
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
    // 待ち行列・接続中なら即座に取り消す。取引に入った後は応答側とは別に
    // 実行枠を保持し、送信済みの文の終了と ROLLBACK を待つ。
    let (_permits, mut pg) = tokio::select! {
        biased;
        _=&mut cancelled=>return Err(Error::Timeout),
        result=timeout_at(deadline,connect)=>result.map_err(|_|Error::Timeout)??,
    };
    // 通信断で応答が来ない場合も、最後に送信できた文の statement_timeout
    // （最大 3 秒）と後始末の猶予を過ぎたら専用接続を破棄する。
    timeout_at(deadline + Duration::from_secs(4), async {
        let mut tx = pg.begin_with("BEGIN READ ONLY").await.map_err(db_error)?;
        let result = tokio::select! {
            biased;
            _=&mut cancelled=>Err(Error::Timeout),
            _=tokio::time::sleep_until(deadline)=>Err(Error::Timeout),
            result=async{
                match read{
                    Read::Recipe(arg)=>select(&mut tx,d,arg,deadline).await,
                    Read::Page(q)=>super::page::select(&mut tx,d,q,deadline).await,
                }
            }=>result,
        };
        tx.rollback().await.map_err(db_error)?;
        result
    })
    .await
    .map_err(|_| Error::Timeout)?
}

pub(super) fn db_error(error: sqlx::Error) -> Error {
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
pub(super) fn catalog_error(error: CatalogError) -> Error {
    match error {
        CatalogError::Mismatch(_) => Error::SchemaChanged,
        CatalogError::Deadline => Error::Timeout,
        CatalogError::Query(e) => db_error(e),
    }
}

pub(super) fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

// SQL に入れるのは個別に引用した識別子と固定の構文だけ。番号は SQL に含めない。
// 巨大な text も上限を超えたと分かる長さまでしか受信しない（バイト数は復号後にも検査）。
pub(super) fn projection(c: &Column) -> String {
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
        [row] => Ok(vec![decode_row(row, &outputs, &mut 0, Mode::Recipe)?]),
        _ => Err(Error::MultipleRows),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Recipe,
    Page,
}

pub(super) fn decode_row(
    row: &PgRow,
    outputs: &[&Column],
    bytes: &mut usize,
    mode: Mode,
) -> Result<Value, Error> {
    let mut object = Map::new();
    // 公開名は ASCII 英数字と下線。引用符・コロン・区切りも含め、エスケープ後の
    // JSON サイズで数える。契約版など外側を含めた最終判定は応答を作る側が行う。
    *bytes += 2;
    for (index, c) in outputs.iter().enumerate() {
        let value = decode(row, index, c, mode)?;
        *bytes += usize::from(index > 0)
            + c.name.len()
            + 3
            + serde_json::to_vec(&value)
                .map_err(|_| Error::Database)?
                .len();
        if *bytes > RESULT_LIMIT {
            return Err(Error::TooLarge);
        }
        object.insert(c.name.clone(), value);
    }
    Ok(Value::Object(object))
}

pub(super) fn decode(row: &PgRow, i: usize, c: &Column, mode: Mode) -> Result<Value, Error> {
    let invalid = |_: sqlx::Error| Error::SchemaChanged;
    if row.try_get_raw(i).map_err(invalid)?.is_null() {
        return if c.nullable {
            Ok(Value::Null)
        } else {
            Err(Error::InvalidValue)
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
                return Err(Error::InvalidValue);
            }
            Value::String(text)
        }
        "timestamp" => {
            // PostgreSQL の日時バイナリは 2000-01-01 UTC からの符号付きマイクロ秒。
            let data: &[u8] = row.try_get(i).map_err(invalid)?;
            let micros = i64::from_be_bytes(data.try_into().map_err(|_| Error::SchemaChanged)?);
            timestamp(micros, mode)?
        }
        _ => return Err(Error::SchemaChanged),
    })
}

fn timestamp(micros: i64, mode: Mode) -> Result<Value, Error> {
    // 一覧では次ページの検索条件として再入力できない年 0 を初回から拒否する。
    let first_year = match mode {
        Mode::Recipe => 0,
        Mode::Page => 1,
    };
    let dt = micros
        .checked_add(946_684_800_000_000)
        .and_then(DateTime::from_timestamp_micros)
        .filter(|dt| (first_year..=9999).contains(&dt.year()))
        .ok_or(Error::InvalidValue)?;
    Ok(Value::String(
        dt.to_rfc3339_opts(SecondsFormat::AutoSi, true),
    ))
}

fn finite(number: f64) -> Result<Value, Error> {
    serde_json::Number::from_f64(number)
        .map(Value::Number)
        .ok_or(Error::InvalidValue)
}

#[cfg(test)]
mod tests;
