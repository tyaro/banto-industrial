//! #1583 周期収集とは別に範囲で扱う SLMP ワード列。定義 ID は削除しても再利用しない。
mod audit;
mod budget;
pub(crate) use budget::{reserve, reserve_until, Reservation, WordSlots};
#[cfg(test)]
mod tests;
use crate::audit::AuditActor;
pub(crate) use audit::{begin, Audit};
use banto_driver_api::{DataType, DriverBase, DriverRegistry, TagKind};
use banto_plc::{slmp::address, SlmpDevice};
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WordTiming {
    pub deadline_ms: u32,
    pub reserve_ms: u32,
    pub step_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WordBlock {
    pub name: String,
    pub connection: String,
    pub address: String,
    pub word_count: u32,
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<WordTiming>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub id: i64,
    pub connection_id: i64,
    pub block: WordBlock,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Invalid(String),
    Conflict,
    Storage,
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::Database(d)
                if d.is_unique_violation() || d.message().starts_with("word_block:") =>
            {
                Self::Conflict
            }
            _ => Self::Storage,
        }
    }
}

pub(crate) async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for statement in include_str!("word_blocks/guards.sql")
        .trim()
        .split_inclusive("END;")
    {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&mut *tx)
            .await?;
    }
    audit::recover(&mut tx).await?;
    tx.commit().await
}

// 登録時と実行時で同じドライバの解釈を使う。ラベルには数値位置がない。
pub(crate) fn word_origin(driver: &dyn DriverBase, text: &str) -> Option<(SlmpDevice, u32)> {
    let parsed = driver
        .parse_address(text, &TagKind::numeric(DataType::U16))
        .ok()?;
    if parsed.bit.is_some() || parsed.word_count != 1 {
        return None;
    }
    let device = SlmpDevice::all()
        .iter()
        .copied()
        .find(|device| device.mnemonic() == parsed.area)?;
    Some((device, u32::try_from(parsed.index?).ok()?))
}

pub(crate) fn validate(
    registry: &DriverRegistry,
    input: &mut WordBlock,
) -> Result<(), banto_core::FieldError> {
    let invalid = |field: &str, message: String| banto_core::FieldError {
        field: field.into(),
        message,
    };
    if input.name.trim().is_empty()
        || input.name.trim() != input.name
        || input.name.chars().count() > 302
        || input
            .name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '?' | '#' | '*' | '\\'))
        || matches!(input.name.as_str(), "." | ".." | "batch")
    {
        return Err(invalid("name", "有効な外部名を指定してください".into()));
    }
    if let Some(t) = input.timing {
        let minimum = u64::from(t.step_ms) + u64::from(t.reserve_ms);
        if !(1..=60_000).contains(&t.deadline_ms)
            || t.step_ms == 0
            || t.reserve_ms == 0
            || minimum > u64::from(t.deadline_ms)
        {
            return Err(invalid(
                "timing",
                "期限は 1〜60000 ms、分割時間と余裕はともに正で合計を期限以内にしてください".into(),
            ));
        }
    }
    let driver = registry
        .get("slmp")
        .ok_or_else(|| invalid("connection", "SLMP ドライバが登録されていません".into()))?;
    let Some((device, start)) = word_origin(driver.base(), &input.address) else {
        return Err(invalid(
            "address",
            "SLMP のワード先頭番地を指定してください".into(),
        ));
    };
    address::check_word_span(device, start, input.word_count).map_err(|e| {
        invalid(
            if input.word_count == 0 {
                "wordCount"
            } else {
                "address"
            },
            e.to_string(),
        )
    })?;
    input.address = address::format(device, start, None);
    Ok(())
}

async fn record(
    conn: &mut SqliteConnection,
    actor: &AuditActor,
    action: &str,
    id: i64,
    name: &str,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO audit_log(actor_username,actor_id,actor_uid,actor_kind,actor_role,action,resource,entity_id,origin,detail)
        VALUES(?,?,?,?,?,?,'word_blocks',?,'rest',?)")
        .bind(&actor.username).bind(actor.id).bind(&actor.uid).bind(&actor.kind).bind(&actor.role)
        .bind(action).bind(id.to_string()).bind(serde_json::json!({"name":name}).to_string()).execute(conn).await?;
    Ok(())
}

pub(crate) async fn create(
    pool: &SqlitePool,
    registry: &DriverRegistry,
    actor: &AuditActor,
    mut input: WordBlock,
) -> Result<Resolved, Error> {
    validate(registry, &mut input).map_err(|e| Error::Invalid(e.message))?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let created = insert_tx(&mut tx, input).await?;
    record(&mut tx, actor, "create", created.id, &created.block.name).await?;
    tx.commit().await?;
    Ok(created)
}

/// 検証済みの定義を保存する。監査と確定は単独登録または設定一括適用の呼び出し側が行う。
pub(crate) async fn insert_tx(
    conn: &mut SqliteConnection,
    input: WordBlock,
) -> Result<Resolved, Error> {
    let connection_id=sqlx::query_scalar::<_,i64>("SELECT id FROM plc_connections WHERE name=? AND protocol='slmp' AND enabled=1 AND simulation=0")
        .bind(&input.connection).fetch_optional(&mut *conn).await?
        .ok_or_else(||Error::Invalid("有効な非模擬 SLMP 接続を指定してください".into()))?;
    let timing = input
        .timing
        .map(|t| serde_json::to_string(&t))
        .transpose()
        .map_err(|_| Error::Storage)?;
    let id = sqlx::query_scalar(
        "INSERT INTO hub_word_blocks(name,connection_id,address,word_count,writable,timing)
        VALUES(?,?,?,?,?,?) RETURNING id",
    )
    .bind(&input.name)
    .bind(connection_id)
    .bind(&input.address)
    .bind(i64::from(input.word_count))
    .bind(input.writable)
    .bind(timing)
    .fetch_one(conn)
    .await?;
    Ok(Resolved {
        id,
        connection_id,
        block: input,
    })
}

pub(crate) async fn delete(
    pool: &SqlitePool,
    actor: &AuditActor,
    name: &str,
) -> Result<bool, Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let Some(id) = sqlx::query_scalar("DELETE FROM hub_word_blocks WHERE name=? RETURNING id")
        .bind(name)
        .fetch_optional(&mut *tx)
        .await?
    else {
        return Ok(false);
    };
    record(&mut tx, actor, "delete", id, name).await?;
    tx.commit().await?;
    Ok(true)
}

type Stored = (i64, i64, String, String, String, i64, bool, Option<String>);
fn decode(
    (id, connection_id, name, connection, address, count, writable, timing): Stored,
) -> Result<Resolved, Error> {
    let word_count = u32::try_from(count).map_err(|_| Error::Storage)?;
    let timing = timing
        .map(|v| serde_json::from_str(&v))
        .transpose()
        .map_err(|_| Error::Storage)?;
    Ok(Resolved {
        id,
        connection_id,
        block: WordBlock {
            name,
            connection,
            address,
            word_count,
            writable,
            timing,
        },
    })
}

pub(crate) async fn list(pool: &SqlitePool) -> Result<Vec<WordBlock>, Error> {
    sqlx::query_as::<_, Stored>(
        "SELECT b.id,c.id,b.name,c.name,b.address,b.word_count,b.writable,b.timing
        FROM hub_word_blocks b JOIN plc_connections c ON c.id=b.connection_id ORDER BY b.name",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|r| decode(r).map(|r| r.block))
    .collect()
}

pub(crate) async fn lookup(pool: &SqlitePool, name: &str) -> Result<Option<Resolved>, Error> {
    sqlx::query_as::<_,Stored>("SELECT b.id,c.id,b.name,c.name,b.address,b.word_count,b.writable,b.timing
        FROM hub_word_blocks b JOIN plc_connections c ON c.id=b.connection_id WHERE b.name=? AND c.protocol='slmp' AND c.enabled=1 AND c.simulation=0")
        .bind(name).fetch_optional(pool).await?.map(decode).transpose()
}

pub(crate) async fn recheck(pool: &SqlitePool, block: &Resolved) -> Result<(), Error> {
    if lookup(pool, &block.block.name).await?.as_ref() != Some(block) {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(crate) async fn connection_ids(pool: &SqlitePool) -> Result<HashSet<i64>, Error> {
    Ok(
        sqlx::query_scalar("SELECT DISTINCT connection_id FROM hub_word_blocks")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

pub(crate) async fn period_ms(pool: &SqlitePool, connection_id: i64) -> Result<Option<u32>, Error> {
    let period: Option<i64> = sqlx::query_scalar(
        "SELECT min(g.period_ms) FROM collection_groups g
         WHERE g.enabled=1 AND g.plc_connection_id=? AND EXISTS (
             SELECT 1 FROM tags t WHERE t.collection_group_id=g.id AND t.enabled=1 AND t.data_type<>?
         )",
    )
    .bind(connection_id)
    .bind(banto_tags::STRING_DATA_TYPE)
    .fetch_one(pool)
    .await?;
    period
        .map(u32::try_from)
        .transpose()
        .map_err(|_| Error::Storage)
}
