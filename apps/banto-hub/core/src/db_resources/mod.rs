//! Hub の Dataset / DB Command の版管理と専用キー。タグ用キーとは相互に
//! 変換しない。外部 DB の検証中に Hub の書込ロックを保持しない。
//! docs/hub/db-resources-design.md §3, §4

mod command;
mod dataset;
mod keys;
pub mod model;
pub mod postgres;
mod store;
#[cfg(test)]
mod tests;

pub(crate) use command::*;
pub(crate) use dataset::{
    dataset_list, dataset_rejected, dataset_rows, dataset_schema, DatasetError, PageCursors,
    PageFilter, PageQuery,
};
pub use keys::*;
pub use model::{validate_definition, Column, Definition, FilterRule, PageDefinition, PageSort};
pub use postgres::validate_postgres;
pub use store::*;

use sqlx::{SqliteConnection, SqlitePool};

/// 設定保存時の制約に加え、稼働用の設定や秘密値を取り出す側でも拒否する。
pub(crate) async fn command_connections<'e>(
    pool: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
) -> Result<std::collections::HashSet<i64>, banto_core::BantoError> {
    Ok(
        sqlx::query_scalar("SELECT connection_id FROM hub_db_command_connections")
            .fetch_all(pool)
            .await
            .map_err(banto_storage::storage_error)?
            .into_iter()
            .collect(),
    )
}

pub(crate) async fn check_other_use<'e>(
    pool: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    ids: impl Iterator<Item = i64>,
) -> Result<(), banto_core::BantoError> {
    let reserved = command_connections(pool).await?;
    for id in ids {
        if reserved.contains(&id) {
            return Err(banto_core::BantoError::Validation {
                field_errors: vec![banto_core::FieldError {
                    field: "connectionId".into(),
                    message: format!("接続 #{id} は DB Command 専用です"),
                }],
            });
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(String),
    Conflict,
    Precondition,
    NotFound,
    Storage,
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(d) = &err {
            if d.is_unique_violation() || d.message().starts_with("hub_db:") {
                return Error::Conflict;
            }
        }
        Error::Storage
    }
}

fn random_hex() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::Storage)?;
    Ok(hex::encode(bytes))
}

// id の再利用を避け、削除後も監査には操作時の識別子を残す。
async fn audit(
    conn: &mut SqliteConnection,
    actor: &str,
    action: &str,
    resource: Option<i64>,
    key: Option<i64>,
    before: Option<i64>,
    after: Option<i64>,
) -> Result<(), Error> {
    let (action, result) = match action {
        "validation_failed" => ("validate", "failed"),
        other => (other, "ok"),
    };
    sqlx::query(
        "INSERT INTO hub_db_audit(actor,action,resource_id,key_id,previous_generation,generation,result)
         VALUES(?,?,?,?,?,?,?)",
    )
    .bind(actor)
    .bind(action)
    .bind(resource)
    .bind(key)
    .bind(before)
    .bind(after)
    .bind(result)
    .execute(conn)
    .await?;
    Ok(())
}

/// 共有テーブルの作り直しが終わった後に、Hub だけに必要な制約を取り付ける。
/// すべて定数の表名・操作名。REST、キュー適用、設定取込のすべてに効く。
pub(crate) async fn install_guards(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("CREATE TRIGGER IF NOT EXISTS hub_db_connection_delete BEFORE DELETE ON plc_connections BEGIN
      SELECT RAISE(ABORT,'hub_db: referenced connection') WHERE EXISTS (SELECT 1 FROM hub_db_refs WHERE connection_id=OLD.id);
      DELETE FROM hub_db_command_connections WHERE connection_id=OLD.id;
    END").execute(&mut *tx).await?;
    // 検証中の世代も進める。設定をいったん変更して戻しても古い検証結果は採用しない。
    for (event, table, id) in [
        ("UPDATE", "plc_connections", "OLD.id"),
        ("INSERT", "plc_connection_secrets", "NEW.connection_id"),
        ("UPDATE", "plc_connection_secrets", "OLD.connection_id"),
        ("DELETE", "plc_connection_secrets", "OLD.connection_id"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER IF NOT EXISTS hub_db_change_{table}_{event}
          BEFORE {event} ON {table} BEGIN
          SELECT RAISE(ABORT,'hub_db: disable active resource first')
          WHERE EXISTS (SELECT 1 FROM hub_db_refs WHERE connection_id={id} AND active);
          UPDATE hub_db_resources SET generation=generation+1 WHERE id IN
            (SELECT id FROM hub_db_refs WHERE connection_id={id});
          UPDATE hub_db_resource_versions SET validated=0 WHERE connection_id={id};
        END"
        )))
        .execute(&mut *tx)
        .await?;
    }
    for (table,reference) in [
        ("collection_groups","NEW.plc_connection_id"),
        ("hub_sink_groups","NEW.db_connection_id"),
        ("plc_connections","CASE WHEN NEW.protocol='push' THEN json_extract(NEW.settings,'$.bridge.db_connection_id') END"),
    ] {
        for event in ["INSERT","UPDATE"]{
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE TRIGGER IF NOT EXISTS hub_db_purpose_{table}_{event}
              BEFORE {event} ON {table}
              WHEN EXISTS (SELECT 1 FROM hub_db_command_connections WHERE connection_id={reference})
              BEGIN SELECT RAISE(ABORT,'hub_db: command-only connection'); END")))
              .execute(&mut *tx).await?;
        }
    }
    tx.commit().await
}
