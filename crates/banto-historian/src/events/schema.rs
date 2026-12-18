//! 正本の DB の表（形式の版 [`SCHEMA_VERSION`]）。移行を持つのもこの crate だけで、アプリの設定の
//! DB の migration には足さない（event-store-design §3.1）。

use sqlx::sqlite::SqliteConnection;
use sqlx::Row;

use super::EventStoreError;

/// `PRAGMA user_version` に書く形式の版。
pub const SCHEMA_VERSION: i64 = 2;

// 同じ通番の空ページ同士でも古い応答を断る。復元後の共通部分は events に再度書かれない
// ので、次の欠けを挟む直前の日を正本の挿入順から推測せず、履歴ごとに持つ。
const UPGRADE_V2: &str = "
ALTER TABLE event_feeds ADD COLUMN page_version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE event_feeds ADD COLUMN last_event_day TEXT;
PRAGMA user_version = 2;
";

/// 版 1 の表・索引・トリガ。
///
/// - `events` は追記だけ。更新と削除はトリガで断る。追加のたびに `event_days` の行を作るか
///   `version` を進める（同じトランザクションなので一緒に確定し、一緒に戻る）。
/// - `day`・`*_day` は `YYYYMMDD` の文字列（並びが日付の順と同じ）。
/// - `event_gaps`・`event_feeds` の変更は日の版を進める必要があり、書くのは [`super`] の関数だけ。
const SCHEMA_V1: &str = "
CREATE TABLE event_store_meta (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    store_id      TEXT    NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE event_producers (
    producer  TEXT PRIMARY KEY NOT NULL CHECK (producer <> ''),
    label     TEXT NOT NULL,
    first_day TEXT NOT NULL,
    last_day  TEXT
);

CREATE TABLE events (
    seq               INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id          TEXT    NOT NULL,
    revision          INTEGER NOT NULL CHECK (revision >= 1),
    producer          TEXT    NOT NULL REFERENCES event_producers (producer),
    producer_event_id TEXT    NOT NULL CHECK (producer_event_id <> ''),
    category          TEXT    NOT NULL,
    kind              TEXT    NOT NULL,
    time_ms           INTEGER NOT NULL,
    end_ms            INTEGER,
    day               TEXT    NOT NULL,
    recorded_at_ms    INTEGER NOT NULL,
    tag_key           TEXT,
    tag_name          TEXT,
    connection_key    TEXT,
    connection_name   TEXT,
    level             TEXT,
    value             REAL,
    limit_value       REAL,
    unit              TEXT,
    text              TEXT,
    actor_uid         TEXT,
    actor_name        TEXT,
    voided            INTEGER NOT NULL CHECK (voided IN (0, 1)),
    payload           TEXT,
    internal_detail   TEXT,
    -- 置き換えた版（前の版）の `seq`。版 1 だけ空。
    replaces_seq      INTEGER CHECK ((replaces_seq IS NULL) = (revision = 1)),
    UNIQUE (event_id, revision),
    UNIQUE (producer, producer_event_id, revision)
);
CREATE INDEX events_by_day ON events (day, seq);
-- 読む口の枝（`read.rs`）。どれも `(time_ms, seq)` の順にたどれ、数えるだけなら表を読まない。
CREATE INDEX events_by_time ON events (time_ms, seq, category, voided, kind);
CREATE INDEX events_by_category ON events (category, time_ms, seq, voided);
CREATE INDEX events_by_tag ON events (tag_key, time_ms, seq, voided) WHERE tag_key IS NOT NULL;
CREATE INDEX events_by_connection ON events (connection_key, time_ms, seq, voided)
    WHERE connection_key IS NOT NULL;
CREATE INDEX events_by_outside_producer ON events (producer, time_ms, seq, voided)
    WHERE producer <> 'local';
CREATE INDEX events_by_span
    ON events (MAX(time_ms, end_ms), MIN(time_ms, end_ms), time_ms) WHERE end_ms IS NOT NULL;
-- 新しい版がある行を見分ける。
CREATE UNIQUE INDEX events_replaced ON events (replaces_seq) WHERE replaces_seq IS NOT NULL;

CREATE TABLE event_feeds (
    feed_id              INTEGER PRIMARY KEY AUTOINCREMENT,
    producer             TEXT    NOT NULL REFERENCES event_producers (producer),
    history_id           TEXT    NOT NULL,
    cursor               INTEGER,
    started_at_ms        INTEGER NOT NULL,
    closed_at_ms         INTEGER,
    close_reason         TEXT,
    complete_through_day TEXT
);
CREATE UNIQUE INDEX event_feeds_one_open ON event_feeds (producer) WHERE closed_at_ms IS NULL;

CREATE TABLE event_gaps (
    gap_id         INTEGER PRIMARY KEY AUTOINCREMENT,
    producer       TEXT    NOT NULL REFERENCES event_producers (producer),
    reason         TEXT    NOT NULL,
    first_day      TEXT    NOT NULL,
    last_day       TEXT    NOT NULL CHECK (last_day >= first_day),
    from_seq       INTEGER,
    to_seq         INTEGER,
    from_ms        INTEGER,
    to_ms          INTEGER,
    missing_count  INTEGER,
    -- 書き手の側の id（`rejected`、または id 付きの `dropped`）と、断った理由（`rejected`）。
    producer_event_id TEXT,
    detail         TEXT,
    recorded_at_ms INTEGER NOT NULL,
    -- 時計が過去へ戻ったとき、先に書いた欠けを今までに縮める。縮める前の範囲（縮めていなければ全部 NULL）。
    original_first_day TEXT,
    original_last_day  TEXT,
    original_from_ms   INTEGER,
    original_to_ms     INTEGER
);
CREATE INDEX event_gaps_by_day ON event_gaps (first_day, last_day);
CREATE INDEX event_gaps_by_recorded ON event_gaps (recorded_at_ms);
CREATE INDEX event_gaps_by_shrunk ON event_gaps (recorded_at_ms)
    WHERE original_last_day IS NOT NULL;
CREATE INDEX event_gaps_by_original_day ON event_gaps (original_first_day, original_last_day)
    WHERE original_last_day IS NOT NULL;
CREATE INDEX event_gaps_by_event_id ON event_gaps (producer, producer_event_id)
    WHERE producer_event_id IS NOT NULL;

CREATE TABLE event_days (
    day            TEXT PRIMARY KEY NOT NULL,
    version        INTEGER NOT NULL,
    first_alive_ms INTEGER,
    last_alive_ms  INTEGER,
    alive_minutes  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE event_runs (
    run_id               INTEGER PRIMARY KEY AUTOINCREMENT,
    opened_at_ms         INTEGER NOT NULL,
    confirmed_through_ms INTEGER NOT NULL,
    closed_at_ms         INTEGER,
    abnormal_found_at_ms INTEGER
);
CREATE INDEX event_runs_unsettled ON event_runs (run_id)
    WHERE closed_at_ms IS NULL AND abnormal_found_at_ms IS NULL;

CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events は書き換えられません'); END;

CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events は削除できません'); END;

CREATE TRIGGER events_bump_day AFTER INSERT ON events
BEGIN
    INSERT INTO event_days (day, version) VALUES (NEW.day, 1)
    ON CONFLICT (day) DO UPDATE SET version = version + 1;
END;

PRAGMA user_version = 1;
";

/// 版 1 に在るはずの物（SQLite が自分で作る `sqlite_*` は除く）。欠けていれば壊れているとみなす。
pub(super) const OBJECTS_V1: [&str; 25] = [
    "event_days",
    "event_feeds",
    "event_feeds_one_open",
    "event_gaps",
    "event_gaps_by_day",
    "event_gaps_by_event_id",
    "event_gaps_by_original_day",
    "event_gaps_by_recorded",
    "event_gaps_by_shrunk",
    "event_producers",
    "event_runs",
    "event_runs_unsettled",
    "event_store_meta",
    "events",
    "events_bump_day",
    "events_by_category",
    "events_by_connection",
    "events_by_day",
    "events_by_outside_producer",
    "events_by_span",
    "events_by_tag",
    "events_by_time",
    "events_no_delete",
    "events_no_update",
    "events_replaced",
];

/// 空なら作り、版 1 なら版 2 に移行する。正本の id を返す。呼ぶ側の `BEGIN IMMEDIATE` の中で呼ぶ。
/// 知らない版・別の DB・物の欠けは、何も変えずに誤りを返す。
pub(super) async fn create_or_check(
    conn: &mut SqliteConnection,
    now_ms: i64,
) -> Result<String, EventStoreError> {
    let version: i64 = sqlx::query("PRAGMA user_version")
        .fetch_one(&mut *conn)
        .await?
        .try_get(0)?;
    let names: Vec<String> =
        sqlx::query("SELECT name FROM sqlite_master WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")
            .fetch_all(&mut *conn)
            .await?
            .iter()
            .map(|row| row.try_get(0))
            .collect::<Result<_, _>>()?;
    match version {
        0 if names.is_empty() => {
            sqlx::raw_sql(SCHEMA_V1).execute(&mut *conn).await?;
            // 乱数は SQLite に作らせる（banto-tstore の `file_id` と同じ 32 桁の 16 進）。
            sqlx::query(
                "INSERT INTO event_store_meta (id, store_id, created_at_ms) \
                 VALUES (1, lower(hex(randomblob(16))), ?)",
            )
            .bind(now_ms)
            .execute(&mut *conn)
            .await?;
        }
        0 => {
            return Err(EventStoreError::Corrupt(
                "形式の版が無いのに表があります（出来事の置き場ではない DB）".into(),
            ))
        }
        1 | SCHEMA_VERSION => {
            if let Some(missing) = OBJECTS_V1.iter().find(|o| !names.iter().any(|n| n == *o)) {
                return Err(EventStoreError::Corrupt(format!("{missing} がありません")));
            }
        }
        found => {
            return Err(EventStoreError::UnsupportedVersion {
                found,
                supported: SCHEMA_VERSION,
            })
        }
    }
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('event_feeds')")
            .fetch_all(&mut *conn)
            .await?;
    if ["page_version", "last_event_day"]
        .iter()
        .any(|field| columns.iter().any(|c| c == field) != (version == SCHEMA_VERSION))
    {
        return Err(EventStoreError::Corrupt(
            "event_feeds の列が形式の版と一致しません".into(),
        ));
    }
    if version < SCHEMA_VERSION {
        sqlx::raw_sql(UPGRADE_V2).execute(&mut *conn).await?;
    }
    let row = sqlx::query("SELECT store_id FROM event_store_meta WHERE id = 1")
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| EventStoreError::Corrupt("正本の id がありません".into()))?;
    Ok(row.try_get(0)?)
}
