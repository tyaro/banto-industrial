//! 警報サーバーの SQLite（設計 §7.1）。
//!
//! 置き場は `<data_dir>/alarm-server.db`。開き方は Hub・ChronoGazer と同じ
//! `banto_storage::connect_sqlite`（無ければ作る・WAL・外部キー）、migration は
//! `migrations-sqlite/`（`sqlx::migrate!`、Hub と同じ置き方）。
//!
//! `migrations-sqlite/` は Hub・ChronoGazer と同じ 2 種類（P4a）: `0002`〜`0015`（settings・
//! users・user_roles・audit_log・user_auth_epoch・audit_log_pending_id・audit_record_scope・
//! users_version・user_permissions・ui_settings・auth_mode_defaults）は banto の
//! `apps/admin-template/core/migrations-sqlite/` の **byte 等価の写し**（Hub・ChronoGazer の
//! 物と同じ 11 本。中身を書き換えない。上流を上げるときは同じ名前で写し直す）。警報
//! サーバーの表は `0101` から（`0101_alarm_init.sql` は P2・P3 の `0001_init.sql` を P4a で改名した物、
//! `0102_api_keys.sql` は API キー、`0103_event_actor_account.sql` は ACK のイベントの押した人の
//! アカウントの id（P4c-1）。
//! 出す前の版なので、前の DB は作り直す）。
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
//!
//! P3a で足したもの（設計 §7.1）:
//!
//! - **判定の結果**（[`write_transition`]）: Engine が返したイベント（表 `events`）と、
//!   変わった condition の最後の状態（表 `condition_states`、`banto_alarm::LastState` の
//!   JSON）を **1 つのトランザクション**で書く。どれか 1 文でも失敗したら全部を戻す
//!   （呼ぶ側はそのとき `Engine::commit` しない。[`crate::runtime`]）。
//! - **最後の状態の読み出し**（[`load_condition_states`]）: 起動のときの復元に使う。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use banto_alarm::{Event, EventKind, LastState, Unavailable};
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
    #[error("condition {alarm_id} の最後の状態を読めません: {message}")]
    BadState { alarm_id: String, message: String },
    #[error("JSON にできません: {0}")]
    Json(#[from] serde_json::Error),
}

/// イベントの発生元（設計 §7.2: 警報サーバーの出来事は `alarmServer`）。
pub const EVENT_SOURCE: &str = "alarmServer";

/// `hub_id` の condition の最後の状態を読む（起動のときの復元）。
pub async fn load_condition_states(
    pool: &SqlitePool,
    hub_id: &str,
) -> Result<BTreeMap<String, LastState>, StoreError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT alarm_id, state FROM condition_states WHERE hub_id = ?")
            .bind(hub_id)
            .fetch_all(pool)
            .await?;
    rows.into_iter()
        .map(|(alarm_id, state)| match serde_json::from_str(&state) {
            Ok(state) => Ok((alarm_id, state)),
            Err(err) => Err(StoreError::BadState {
                alarm_id,
                message: err.to_string(),
            }),
        })
        .collect()
}

/// 判定の結果を 1 つのトランザクションで書く（モジュール doc）。
///
/// - `states`: 書き換える condition の最後の状態（`None` は行を消す）。
/// - `events`: Engine が返した順のまま（`events.seq` がその順になる）。
/// - `while_unavailable`: Engine 単位の評価不能（通信断など）が明けてから、まだ最初に判定
///   できる値（とその値で始まった待ち）で判定し直していない condition（P3b、設計 §3.2
///   「再接続の後の照合」）。この condition の
///   発生・再発報・復帰のイベントは評価不能の間に変わったもの（正確な時刻は分からない）
///   なので、`detail` に `"changedWhileUnavailable": true` を足す。
///
/// 書く前にイベントの id（UUID v7）を全部作り、乱数が取れなければ何も書かない。
/// 戻り値は実際に DB へ書いたか（差分が無ければ DB に触れず `None`）と、書いたイベント
/// （通番つき。P4b の配信が送る。[`StoredEvent`]）。
pub async fn write_transition(
    pool: &SqlitePool,
    hub_id: &str,
    states: &[(String, Option<LastState>)],
    events: &[Event],
    while_unavailable: &BTreeSet<String>,
    updated_at_ms: i64,
) -> Result<Option<Vec<StoredEvent>>, StoreError> {
    if states.is_empty() && events.is_empty() {
        return Ok(None);
    }
    let mut rows = Vec::with_capacity(events.len());
    for event in events {
        let id = crate::ids::uuid_v7(event.at_wall_ms).map_err(StoreError::Random)?;
        let marked = event
            .condition
            .as_ref()
            .is_some_and(|condition| while_unavailable.contains(condition));
        rows.push(StoredEvent::new(id, event, marked)?);
    }
    let values = rows
        .iter()
        .map(|row| row.value.as_ref().map(serde_json::Value::to_string))
        .collect::<Vec<_>>();
    let mut states_json = Vec::with_capacity(states.len());
    for (alarm_id, state) in states {
        let json = state.as_ref().map(serde_json::to_string).transpose()?;
        states_json.push((alarm_id, json));
    }

    // 読んでから書く文は無いが、Hub の sink と同じく書き込みのロックを最初に取る。
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for (alarm_id, json) in &states_json {
        match json {
            Some(json) => {
                sqlx::query(
                    "INSERT INTO condition_states (hub_id, alarm_id, state, updated_at_ms) \
                     VALUES (?, ?, ?, ?) \
                     ON CONFLICT (hub_id, alarm_id) DO UPDATE SET \
                     state = excluded.state, updated_at_ms = excluded.updated_at_ms",
                )
                .bind(hub_id)
                .bind(alarm_id.as_str())
                .bind(json)
                .bind(updated_at_ms)
                .execute(&mut *tx)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM condition_states WHERE hub_id = ? AND alarm_id = ?")
                    .bind(hub_id)
                    .bind(alarm_id.as_str())
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    for (row, value) in rows.iter_mut().zip(&values) {
        let inserted = sqlx::query(
            "INSERT INTO events (event_id, wall_time_ms, observed_time_ms, source, hub_id, \
             kind, alarm_id, occurrence, recurrence, value, quality, actor, actor_account_id, \
             detail) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.event_id)
        .bind(row.wall_time_ms)
        .bind(row.observed_time_ms)
        .bind(EVENT_SOURCE)
        .bind(hub_id)
        .bind(&row.kind)
        .bind(&row.alarm_id)
        .bind(&row.occurrence)
        .bind(row.recurrence)
        .bind(value)
        .bind(row.quality)
        .bind(&row.actor)
        .bind(row.actor_account_id)
        .bind(row.detail.to_string())
        .execute(&mut *tx)
        .await?;
        row.seq = inserted.last_insert_rowid();
    }
    tx.commit().await?;
    Ok(Some(rows))
}

/// `events` に書いた 1 行（P4b の配信の `events` の 1 つ。設計 §6「P4b で決めたこと」）。
/// 欄は表の列と同じ（`detail` は `EventKind` の JSON、`kind` はその camelCase の名前）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredEvent {
    /// 履歴の通番（`events.seq`。P4c の履歴・追いつきのカーソルと同じ）。
    pub seq: i64,
    pub event_id: String,
    pub wall_time_ms: i64,
    pub observed_time_ms: Option<i64>,
    pub kind: String,
    pub alarm_id: Option<String>,
    pub occurrence: Option<String>,
    pub recurrence: Option<i64>,
    /// 判定に使った値。
    pub value: Option<serde_json::Value>,
    pub quality: Option<&'static str>,
    /// 人（ACK した利用者）の表示用の名前。
    pub actor: Option<String>,
    /// 人のアカウントの id（`users.id`。発行元はこの行の履歴＝`history.history_id`）。
    /// `None` は人の無い出来事か、id 不明（名前だけの古い行）。
    pub actor_account_id: Option<i64>,
    pub detail: serde_json::Value,
}

impl StoredEvent {
    fn new(event_id: String, event: &Event, while_unavailable: bool) -> Result<Self, StoreError> {
        let mut detail = serde_json::to_value(&event.kind)?;
        if while_unavailable
            && matches!(
                event.kind,
                EventKind::Occurred { .. }
                    | EventKind::Reoccurred { .. }
                    | EventKind::Returned { .. }
            )
        {
            if let Some(object) = detail.as_object_mut() {
                object.insert(
                    "changedWhileUnavailable".to_owned(),
                    serde_json::Value::Bool(true),
                );
            }
        }
        let kind = detail
            .get("kind")
            .and_then(|kind| kind.as_str())
            .unwrap_or_default()
            .to_owned();
        let (judgement, quality, actor) = match &event.kind {
            EventKind::Occurred { judgement, .. }
            | EventKind::Reoccurred { judgement, .. }
            | EventKind::Returned { judgement } => (Some(judgement), Some("good"), None),
            EventKind::Acked { user, account_id } => {
                (None, None, Some((user.clone(), *account_id)))
            }
            // 始まりだけに品質を残す（終わりは次に good の値が届いたときとは限らない）。
            EventKind::UnavailableStarted { reason } => {
                let quality = match reason {
                    Unavailable::Stale => Some("stale"),
                    Unavailable::Bad => Some("bad"),
                    _ => None,
                };
                (None, quality, None)
            }
            _ => (None, None, None),
        };
        let value = judgement
            .and_then(|judgement| judgement.value.as_ref())
            .map(serde_json::to_value)
            .transpose()?;
        Ok(Self {
            seq: 0,
            event_id,
            wall_time_ms: event.at_wall_ms,
            observed_time_ms: judgement.and_then(|judgement| judgement.source_timestamp_ms),
            kind,
            alarm_id: event.condition.clone(),
            occurrence: event.occurrence.clone(),
            recurrence: event.recurrence.map(i64::from),
            value,
            quality,
            actor_account_id: actor.as_ref().and_then(|(_, id)| *id),
            actor: actor.map(|(name, _)| name),
            detail,
        })
    }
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

pub(crate) fn now_ms() -> i64 {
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
        // 警報サーバーの表と、P4a の banto の認証の表（上流の写し）・API キー。
        assert_eq!(
            tables,
            [
                "api_keys",
                "applied_definitions",
                "audit_log",
                "condition_states",
                "events",
                "history",
                "sessions",
                "settings",
                "ui_settings",
                "user_permissions",
                "users",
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
