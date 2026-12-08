//! 警報サーバーの SQLite（設計 §7.1）。
//!
//! 置き場は `<data_dir>/alarm-server.db`。開き方は Hub・ChronoGazer と同じ
//! `banto_storage::connect_sqlite`（無ければ作る・WAL・外部キー）、migration は
//! `migrations-sqlite/`（`sqlx::migrate!`、Hub と同じ置き方）。
//!
//! P2 で読み書きするのは次の 2 つだけ。
//!
//! - **履歴の id**（表 `history`、1 行）: 無ければ 1 度だけ決めて入れる。再起動では
//!   変わらず、DB の作り直し・置き換えで変わる。
//! - **session**（表 `sessions`）: 起動ごとに 1 行足す。世代番号は前の最大 + 1（単調に
//!   増える）、session id は起動ごとに新しい UUID v4。
//!
//! どちらも 1 文で書く（SQLite が書き込みを直列にするので、二重起動を [`crate::lock`] が
//! 断れなかった場合でも、同じ世代番号を 2 度出さず、履歴の id を 2 度決めない）。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sqlx::SqlitePool;

/// データのフォルダに置く DB の名前。
pub const DB_FILE_NAME: &str = "alarm-server.db";

/// この起動の session（`GET /api/v1/status` の `session`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    /// 起動ごとの session id。
    pub id: String,
    /// 単調に増える世代番号（1 から）。
    pub generation: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("DB を開けません: {0}")]
    Open(String),
    #[error("DB の migration に失敗しました: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("DB の読み書きに失敗しました: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("id を作る乱数が取れません: {0}")]
    Random(getrandom::Error),
}

/// DB を開いて migration を当てる。
pub async fn open(data_dir: &Path) -> Result<SqlitePool, StoreError> {
    let pool = banto_storage::connect_sqlite(data_dir.join(DB_FILE_NAME))
        .await
        .map_err(|err| StoreError::Open(err.to_string()))?;
    if let Err(err) = sqlx::migrate!("./migrations-sqlite").run(&pool).await {
        pool.close().await;
        return Err(err.into());
    }
    Ok(pool)
}

/// 履歴の id を読む。無ければ決めて入れる（1 度だけ）。
pub async fn history_id(pool: &SqlitePool) -> Result<String, StoreError> {
    let candidate = crate::ids::random_uuid_v4().map_err(StoreError::Random)?;
    // 既にあれば何もしない（`OR IGNORE`）。あるものを読み直すので、決めるのは最初の 1 度だけ。
    sqlx::query(
        "INSERT OR IGNORE INTO history (singleton, history_id, created_at_ms) VALUES (1, ?, ?)",
    )
    .bind(&candidate)
    .bind(now_ms())
    .execute(pool)
    .await?;
    let id: String = sqlx::query_scalar("SELECT history_id FROM history WHERE singleton = 1")
        .fetch_one(pool)
        .await?;
    Ok(id)
}

/// session を 1 つ進める（新しい行を足し、その session を返す）。
pub async fn begin_session(pool: &SqlitePool) -> Result<SessionInfo, StoreError> {
    let id = crate::ids::random_uuid_v4().map_err(StoreError::Random)?;
    // 1 文で「前の最大 + 1」を入れる（同じ DB への書き込みは SQLite が直列にする）。
    let generation: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (generation, session_id, started_at_ms) \
         SELECT COALESCE(MAX(generation), 0) + 1, ?, ? FROM sessions \
         RETURNING generation",
    )
    .bind(&id)
    .bind(now_ms())
    .fetch_one(pool)
    .await?;
    Ok(SessionInfo { id, generation })
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_skeleton_tables_exist_after_the_migration() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(dir.path()).await.unwrap();
        let mut tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' \
             AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_sqlx_%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        tables.sort();
        assert_eq!(
            tables,
            [
                "applied_definitions",
                "condition_states",
                "events",
                "history",
                "sessions"
            ]
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn the_history_id_is_decided_once_and_sessions_count_up() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(dir.path()).await.unwrap();
        let first = history_id(&pool).await.unwrap();
        assert_eq!(history_id(&pool).await.unwrap(), first);
        let a = begin_session(&pool).await.unwrap();
        let b = begin_session(&pool).await.unwrap();
        assert_eq!(a.generation, 1);
        assert_eq!(b.generation, 2);
        assert_ne!(a.id, b.id);
        pool.close().await;
    }
}
