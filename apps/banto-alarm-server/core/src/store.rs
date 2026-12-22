//! 警報サーバーの SQLite（設計 §7.1）。
//!
//! 置き場は `<data_dir>/alarm-server.db`。開き方は Hub・ChronoGazer と同じ
//! `banto_storage::connect_sqlite`（無ければ作る・WAL・外部キー）、migration は
//! `migrations-joiner-sqlite/` の 1 組だけを当てる（共通認証 I3）。
//!
//! `0001`〜`0006` は banto `apps/admin-template/core/migrations-joiner-sqlite/` と同じ。
//! 利用者の表は持たない。`0101`〜`0107` は以前の警報サーバーの業務の表の写し。0108 は SCADA の ACK の記録、0109 は確認の
//! 要求 ID、0110 はイベントの分類キー（`events.labels`、#1620。書いた時点の定義の値）。
//! `migrations-sqlite/` は旧版の DB を再現する試験にだけ残す。旧版の DB は変換せず、
//! 別のデータフォルダで新規に始める。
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

use crate::definitions::DisplayInfo;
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
/// - `project`: このイベントが属する Project（書く時点で適用されている版。未適用なら `None`。
///   [`EventProject`]）。
/// - `display`: 判定している定義の表示の情報。警報のイベントに、その時点の分類キー
///   （`events.labels`）を写す（定義に無ければ NULL）。
/// - `while_unavailable`: Engine 単位の評価不能（通信断など）が明けてから、または condition
///   単位の評価不能（PLC の通信断の stale など、P6a）に入ってから、まだ最初に判定できる値
///   （とその値で始まった待ち）で判定し直していない condition（P3b、設計 §3.2
///   「再接続の後の照合」）。この condition の
///   発生・再発報・復帰のイベントは評価不能の間に変わったもの（正確な時刻は分からない）
///   なので、`detail` に `"changedWhileUnavailable": true` を足す。
///
/// 書く前にイベントの id（UUID v7）を全部作り、乱数が取れなければ何も書かない。
/// 戻り値は実際に DB へ書いたか（差分が無ければ DB に触れず `None`）と、書いたイベント
/// （通番つき。P4b の配信が送る。[`StoredEvent`]）。
#[allow(clippy::too_many_arguments)]
pub async fn write_transition(
    pool: &SqlitePool,
    hub_id: &str,
    states: &[(String, Option<LastState>)],
    events: &[Event],
    project: Option<EventProject<'_>>,
    display: &BTreeMap<String, DisplayInfo>,
    while_unavailable: &BTreeSet<String>,
    updated_at_ms: i64,
) -> Result<Option<Vec<StoredEvent>>, StoreError> {
    if states.is_empty() && events.is_empty() {
        return Ok(None);
    }
    let mut rows = event_rows(events, project, display, while_unavailable)?;
    let states_json = states_json(states)?;
    // 読んでから書く文は無いが、Hub の sink と同じく書き込みのロックを最初に取る。
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    write_states_and_events(&mut tx, hub_id, &states_json, &mut rows, updated_at_ms).await?;
    tx.commit().await?;
    Ok(Some(rows))
}

/// イベントが属する Project（`events.project_id`・`events.project_revision`。設計 §6
/// 「P5b で決めたこと」）。そのイベントが起きたときに判定していた定義の版。
///
/// 警報の id は Project の中でだけ一意なので、警報ごとの履歴や期間・ページングで引き継ぎの
/// イベント（`projectTakenOver`）が外れても、各イベントのこの欄で所属を判定する。所属の無い
/// （未適用の間の）イベントと、この欄を足す前（0107 より前）の行は `None`＝不明で、今の
/// Project で埋めない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventProject<'a> {
    pub project_id: &'a str,
    pub revision: u64,
}

/// 適用済みの写しの 1 行（[`write_apply`] が書く。設計 §6「P5a で決めたこと」）。
#[derive(Debug, Clone)]
pub struct AppliedWrite<'a> {
    pub project_id: &'a str,
    pub revision: u64,
    pub hash: &'a str,
    /// 正規化した定義の列（JSON）。
    pub body: &'a str,
    pub applied_at_ms: i64,
    /// 適用した人（利用者名・ローカルの id は無し・発行元の `sub`）。
    pub actor: &'a str,
    pub actor_account_id: Option<i64>,
    pub actor_account_uid: &'a str,
    /// 適用の世代（前の世代 + 1。最初の適用は 1）。
    pub generation: u64,
    /// 最後に書く適用のイベントの種類（[`DEFINITIONS_APPLIED`] か、別の Project への引き継ぎの
    /// [`PROJECT_TAKEN_OVER`]）。
    pub event_kind: &'static str,
}

/// 定義の適用を 1 つのトランザクションで書く（P5a）: 適用済みの写し（`applied_definitions`
/// の upsert）・変わった condition の最後の状態・定義の変更で終えた回のイベント（`events`）・
/// 適用のイベント（`definitionsApplied`、引き継ぎなら `projectTakenOver`。`detail` は
/// `applied_detail`）。どれか 1 文でも
/// 失敗したら全部を戻す（呼び手は Engine を差し替えない）。書いたイベントを書いた順に返す
/// （`ending_events`・`boundary_events`・適用のイベントの順）。
///
/// イベントの所属（[`EventProject`]、設計 §6「P5b で決めたこと」）:
///
/// - `ending_events`: 回を終える `step` のイベント（`ended` と、その `step` が同時に確定した
///   他の condition のイベント）。適用の**前**の状態の中で起きたので前の版（`previous`。
///   未適用なら `None`）。引き継ぎでは旧い Project。
/// - `boundary_events`: 購読の世代を切り替える未接続のイベント。新しい購読の世代の始まりなので
///   新しい版（`applied`）。
/// - 適用のイベント: 新しい版（分類キーは NULL）。
///
/// 分類キー（`events.labels`）も同じ分け方で、`ending_events` は適用の前の定義
/// （`previous_display`）、`boundary_events` は新しい定義（`display`）の値を写す。
#[allow(clippy::too_many_arguments)]
pub async fn write_apply(
    pool: &SqlitePool,
    hub_id: &str,
    applied: &AppliedWrite<'_>,
    previous: Option<EventProject<'_>>,
    previous_display: &BTreeMap<String, DisplayInfo>,
    display: &BTreeMap<String, DisplayInfo>,
    states: &[(String, Option<LastState>)],
    ending_events: &[Event],
    boundary_events: &[Event],
    applied_detail: serde_json::Value,
    while_unavailable: &BTreeSet<String>,
) -> Result<Vec<StoredEvent>, StoreError> {
    let current = EventProject {
        project_id: applied.project_id,
        revision: applied.revision,
    };
    let mut rows = event_rows(ending_events, previous, previous_display, while_unavailable)?;
    rows.extend(event_rows(
        boundary_events,
        Some(current),
        display,
        while_unavailable,
    )?);
    rows.push(StoredEvent {
        seq: 0,
        event_id: crate::ids::uuid_v7(applied.applied_at_ms).map_err(StoreError::Random)?,
        wall_time_ms: applied.applied_at_ms,
        observed_time_ms: None,
        kind: applied.event_kind.to_owned(),
        alarm_id: None,
        occurrence: None,
        recurrence: None,
        value: None,
        quality: None,
        actor: Some(applied.actor.to_owned()),
        actor_account_id: applied.actor_account_id,
        actor_account_uid: Some(applied.actor_account_uid.to_owned()),
        actor_source: None,
        actor_scada_id: None,
        actor_terminal: None,
        actor_api_key_id: None,
        actor_api_key_label: None,
        request_id: None,
        project_id: Some(current.project_id.to_owned()),
        project_revision: Some(revision_i64(current.revision)?),
        labels: None,
        detail: applied_detail,
    });
    let states_json = states_json(states)?;
    let revision = revision_i64(applied.revision)?;
    let generation = i64::try_from(applied.generation)
        .map_err(|_| StoreError::Sql(sqlx::Error::Protocol("適用の世代が大きすぎます".into())))?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query(
        "INSERT INTO applied_definitions (hub_id, project_id, revision, definition_hash, body, \
         applied_by, applied_by_account_id, applied_by_account_uid, applied_at_ms, \
         apply_generation) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (hub_id) DO UPDATE SET project_id = excluded.project_id, \
         revision = excluded.revision, definition_hash = excluded.definition_hash, \
         body = excluded.body, applied_by = excluded.applied_by, \
         applied_by_account_id = excluded.applied_by_account_id, \
         applied_by_account_uid = excluded.applied_by_account_uid, \
         applied_at_ms = excluded.applied_at_ms, \
         apply_generation = excluded.apply_generation",
    )
    .bind(hub_id)
    .bind(applied.project_id)
    .bind(revision)
    .bind(applied.hash)
    .bind(applied.body)
    .bind(applied.actor)
    .bind(applied.actor_account_id)
    .bind(applied.actor_account_uid)
    .bind(applied.applied_at_ms)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    write_states_and_events(
        &mut tx,
        hub_id,
        &states_json,
        &mut rows,
        applied.applied_at_ms,
    )
    .await?;
    tx.commit().await?;
    Ok(rows)
}

fn revision_i64(revision: u64) -> Result<i64, StoreError> {
    i64::try_from(revision)
        .map_err(|_| StoreError::Sql(sqlx::Error::Protocol("revision が大きすぎます".into())))
}

fn event_rows(
    events: &[Event],
    project: Option<EventProject<'_>>,
    display: &BTreeMap<String, DisplayInfo>,
    while_unavailable: &BTreeSet<String>,
) -> Result<Vec<StoredEvent>, StoreError> {
    let revision = project
        .map(|project| revision_i64(project.revision))
        .transpose()?;
    let mut rows = Vec::with_capacity(events.len() + 1);
    for event in events {
        let id = crate::ids::uuid_v7(event.at_wall_ms).map_err(StoreError::Random)?;
        let marked = event
            .condition
            .as_ref()
            .is_some_and(|condition| while_unavailable.contains(condition));
        let mut row = StoredEvent::new(id, event, marked)?;
        row.project_id = project.map(|project| project.project_id.to_owned());
        row.project_revision = revision;
        row.labels = event
            .condition
            .as_ref()
            .and_then(|condition| display.get(condition))
            .map(|display| display.labels.clone());
        rows.push(row);
    }
    Ok(rows)
}

fn states_json(
    states: &[(String, Option<LastState>)],
) -> Result<Vec<(&String, Option<String>)>, StoreError> {
    let mut json = Vec::with_capacity(states.len());
    for (alarm_id, state) in states {
        json.push((
            alarm_id,
            state.as_ref().map(serde_json::to_string).transpose()?,
        ));
    }
    Ok(json)
}

async fn write_states_and_events(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    hub_id: &str,
    states_json: &[(&String, Option<String>)],
    rows: &mut [StoredEvent],
    updated_at_ms: i64,
) -> Result<(), StoreError> {
    for (alarm_id, json) in states_json {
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
                .execute(&mut **tx)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM condition_states WHERE hub_id = ? AND alarm_id = ?")
                    .bind(hub_id)
                    .bind(alarm_id.as_str())
                    .execute(&mut **tx)
                    .await?;
            }
        }
    }
    for row in rows.iter_mut() {
        let value = row.value.as_ref().map(serde_json::Value::to_string);
        let inserted = sqlx::query(
            "INSERT INTO events (event_id, wall_time_ms, observed_time_ms, source, hub_id, \
             kind, alarm_id, occurrence, recurrence, value, quality, actor, actor_account_id, \
             actor_account_uid, actor_source, actor_scada_id, actor_terminal, actor_api_key_id, \
             actor_api_key_label, project_id, project_revision, detail, request_id, labels) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
        .bind(&row.actor_account_uid)
        .bind(&row.actor_source)
        .bind(&row.actor_scada_id)
        .bind(&row.actor_terminal)
        .bind(row.actor_api_key_id)
        .bind(&row.actor_api_key_label)
        .bind(&row.project_id)
        .bind(row.project_revision)
        .bind(row.detail.to_string())
        .bind(&row.request_id)
        .bind(row.labels.as_ref().map(serde_json::to_string).transpose()?)
        .execute(&mut **tx)
        .await?;
        row.seq = inserted.last_insert_rowid();
    }
    Ok(())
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
    /// 旧 API のローカルのアカウント id。共通認証では None。
    pub actor_account_id: Option<i64>,
    /// 人の使い回さないアカウントの識別子（発行元の `sub`）。長期の集約で操作者を同定する
    /// 鍵。`None` は人の無い出来事か、不明（0104 より前の行）。
    pub actor_account_uid: Option<String>,
    /// ACK の経路。session は発行元で確認した利用者、scada はキーだけを確認した申告。
    pub actor_source: Option<String>,
    pub actor_scada_id: Option<String>,
    pub actor_terminal: Option<String>,
    pub actor_api_key_id: Option<i64>,
    pub actor_api_key_label: Option<String>,
    /// 確認の要求に送った側が付けた ID。`None` は指定なしか、確認以外の出来事。
    pub request_id: Option<String>,
    /// このイベントが属する Project の id（[`EventProject`]。設計 §6「P5b で決めたこと」）。
    /// 警報の id は Project の中でだけ一意なので、警報ごとの履歴では所属をこの欄で判定する。
    /// `None` は所属なし（未適用の間）か不明（0107 より前の行。今の Project で埋めない）。
    pub project_id: Option<String>,
    /// このイベントが起きたときに判定していた定義の revision（`project_id` と同じく `None` あり）。
    pub project_revision: Option<i64>,
    /// このイベントを書いた時点で判定していた定義の分類キー（#1620）。分類キーの無い定義は
    /// 空。`None` は警報でない出来事・表示の情報が無い・0110 より前の行（今の定義で埋めない）。
    pub labels: Option<BTreeMap<String, String>>,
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
        let (judgement, quality) = match &event.kind {
            EventKind::Occurred { judgement, .. }
            | EventKind::Reoccurred { judgement, .. }
            | EventKind::Returned { judgement } => (Some(judgement), Some("good")),
            // 始まりだけに品質を残す（終わりは次に good の値が届いたときとは限らない）。
            EventKind::UnavailableStarted { reason } => {
                let quality = match reason {
                    Unavailable::Stale => Some("stale"),
                    Unavailable::Bad => Some("bad"),
                    _ => None,
                };
                (None, quality)
            }
            _ => (None, None),
        };
        let value = judgement
            .and_then(|judgement| judgement.value.as_ref())
            .map(serde_json::to_value)
            .transpose()?;
        let mut row = Self {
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
            actor: None,
            actor_account_id: None,
            actor_account_uid: None,
            actor_source: None,
            actor_scada_id: None,
            actor_terminal: None,
            actor_api_key_id: None,
            actor_api_key_label: None,
            request_id: None,
            project_id: None,
            project_revision: None,
            labels: None,
            detail,
        };
        if let EventKind::Acked {
            user,
            account_id,
            account_uid,
            actor_source,
            actor_scada_id,
            actor_terminal,
            actor_api_key_id,
            actor_api_key_label,
            request_id,
        } = &event.kind
        {
            row.actor = Some(user.clone());
            row.actor_account_id = *account_id;
            row.actor_account_uid = account_uid.clone();
            row.actor_source = actor_source.clone();
            row.actor_scada_id = actor_scada_id.clone();
            row.actor_terminal = actor_terminal.clone();
            row.actor_api_key_id = *actor_api_key_id;
            row.actor_api_key_label = actor_api_key_label.clone();
            row.request_id = request_id.clone();
        }
        Ok(row)
    }
}

/// この版の migration の一覧（`sqlx::migrate!`）。open・復元の候補の検査・更新の判定がここを使う。
/// feature `update-test-fixture` のときだけ、試験用の migration 9000001 を末尾に足す（lib.rs 冒頭）。
pub fn migrator() -> sqlx::migrate::Migrator {
    #[allow(unused_mut)]
    let mut migrator = sqlx::migrate!("./migrations-joiner-sqlite");
    #[cfg(feature = "update-test-fixture")]
    {
        use sqlx::SqlSafeStr;
        migrator
            .migrations
            .to_mut()
            .push(sqlx::migrate::Migration::new(
                9_000_001,
                "update_test_fixture".into(),
                sqlx::migrate::MigrationType::Simple,
                "CREATE TABLE update_test_fixture (id INTEGER PRIMARY KEY);".into_sql_str(),
                false,
            ));
    }
    migrator
}

/// DB を開いて migration を当てる。
pub async fn open(data_dir: &Path) -> Result<SqlitePool, StoreError> {
    // SQLx は版 1 の無い旧 DB に新しい版 1 を流し得る。書き込み用に開く前に
    // 読み取り専用で履歴・利用者の表を調べ、違う組に手を加えない。
    if let crate::update::MigrationPlan::Refused(reason)
    | crate::update::MigrationPlan::Unknown(reason) =
        crate::update::migration_plan(data_dir).await
    {
        return Err(StoreError::Open(reason));
    }
    let pool = banto_storage::connect_sqlite(data_dir.join(DB_FILE_NAME))
        .await
        .map_err(|err| StoreError::Open(err.to_string()))?;
    if let Err(err) = migrator().run(&pool).await {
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

/// 定義の適用のイベントの種類（P5a。警報サーバーが書く。`banto_alarm::EventKind` には無い）。
pub const DEFINITIONS_APPLIED: &str = "definitionsApplied";

/// 別の Project への引き継ぎのイベントの種類（P5b。警報サーバーが書く。`banto_alarm::EventKind`
/// には無い）。
pub const PROJECT_TAKEN_OVER: &str = "projectTakenOver";

/// 警報サーバー自身が書くイベントの種類（`banto_alarm::EventKind` に無いもの）。
pub const HOST_EVENT_KINDS: &[&str] = &[DEFINITIONS_APPLIED, PROJECT_TAKEN_OVER];

/// イベントの種類の名前（`events.kind`。`banto_alarm::EventKind` の serde の名前と
/// [`HOST_EVENT_KINDS`]）。履歴の口の種類の絞り込みはこの名前だけを受ける（P4c-2）。種類を
/// 足したらここにも足す（`EventKind` の全種類と警報サーバーの種類の和と一致することは試験
/// `event_kinds_match_every_engine_event_kind` が確かめる）。
pub const EVENT_KINDS: &[&str] = &[
    "occurred",
    "reoccurred",
    "returned",
    "acked",
    "autoAcked",
    "unavailableStarted",
    "unavailableEnded",
    "engineUnavailableStarted",
    "engineUnavailableEnded",
    "ended",
    DEFINITIONS_APPLIED,
    PROJECT_TAKEN_OVER,
];

/// 履歴・追いつきの口が返すイベント 1 件（`events` の 1 行の全部。P4c-2）。
///
/// ヒストリアンが取り込むのに足りるよう、列を全部出す（`value`・`detail` は JSON の値）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryEvent {
    /// 履歴の通番（`events.seq`）。
    pub seq: i64,
    /// 重複を除ける id（UUID v7）。
    pub event_id: String,
    pub wall_time_ms: i64,
    pub observed_time_ms: Option<i64>,
    pub source: String,
    pub hub_id: Option<String>,
    pub kind: String,
    pub alarm_id: Option<String>,
    pub occurrence: Option<String>,
    pub recurrence: Option<i64>,
    pub value: Option<serde_json::Value>,
    pub quality: Option<String>,
    pub actor: Option<String>,
    /// 旧 API のローカルのアカウント id。共通認証では None。
    pub actor_account_id: Option<i64>,
    /// ACK を押した人の使い回さないアカウントの識別子（発行元の `sub`）。長期の集約で
    /// 操作者を同定する鍵（応答の今の `history_id` は、復元の前に記録した ACK の操作者の
    /// 発行元ではない）。0104 より前の行・人の操作でないイベントは `None`。
    pub actor_account_uid: Option<String>,
    /// ACK の経路。session は発行元で確認した利用者、scada はキーだけを確認した申告。
    pub actor_source: Option<String>,
    pub actor_scada_id: Option<String>,
    pub actor_terminal: Option<String>,
    pub actor_api_key_id: Option<i64>,
    pub actor_api_key_label: Option<String>,
    /// 確認の要求に送った側が付けた ID。`None` は指定なしか、確認以外の出来事。
    pub request_id: Option<String>,
    /// このイベントが属する Project の id（[`EventProject`]。設計 §6「P5b で決めたこと」）。
    /// 警報の id は Project の中でだけ一意なので、警報ごとの履歴では所属をこの欄で判定する。
    /// `None` は所属なし（未適用の間）か不明（0107 より前の行。今の Project で埋めない）。
    pub project_id: Option<String>,
    /// このイベントが起きたときに判定していた定義の revision（`project_id` と同じく `None` あり）。
    pub project_revision: Option<i64>,
    /// このイベントを書いた時点で判定していた定義の分類キー（#1620）。分類キーの無い定義は
    /// 空。`None` は警報でない出来事・表示の情報が無い・0110 より前の行（今の定義で埋めない）。
    pub labels: Option<BTreeMap<String, String>>,
    pub detail: serde_json::Value,
}

/// 履歴・追いつきの口が読む列（[`history_event`] が読む名前）。SQL を静的な文字列のまま
/// 組めるよう（`concat!`）マクロにする。
macro_rules! event_columns {
    () => {
        "seq, event_id, wall_time_ms, observed_time_ms, source, hub_id, kind, alarm_id, \
         occurrence, recurrence, value, quality, actor, actor_account_id, actor_account_uid, \
         actor_source, actor_scada_id, actor_terminal, actor_api_key_id, actor_api_key_label, \
         project_id, project_revision, detail, request_id, labels"
    };
}

fn history_event(row: &sqlx::sqlite::SqliteRow) -> Result<HistoryEvent, StoreError> {
    use sqlx::Row;
    let value: Option<String> = row.try_get("value")?;
    let detail: String = row.try_get("detail")?;
    let labels: Option<String> = row.try_get("labels")?;
    Ok(HistoryEvent {
        seq: row.try_get("seq")?,
        event_id: row.try_get("event_id")?,
        wall_time_ms: row.try_get("wall_time_ms")?,
        observed_time_ms: row.try_get("observed_time_ms")?,
        source: row.try_get("source")?,
        hub_id: row.try_get("hub_id")?,
        kind: row.try_get("kind")?,
        alarm_id: row.try_get("alarm_id")?,
        occurrence: row.try_get("occurrence")?,
        recurrence: row.try_get("recurrence")?,
        value: value.as_deref().map(serde_json::from_str).transpose()?,
        quality: row.try_get("quality")?,
        actor: row.try_get("actor")?,
        actor_account_id: row.try_get("actor_account_id")?,
        actor_account_uid: row.try_get("actor_account_uid")?,
        actor_source: row.try_get("actor_source")?,
        actor_scada_id: row.try_get("actor_scada_id")?,
        actor_terminal: row.try_get("actor_terminal")?,
        actor_api_key_id: row.try_get("actor_api_key_id")?,
        actor_api_key_label: row.try_get("actor_api_key_label")?,
        request_id: row.try_get("request_id")?,
        project_id: row.try_get("project_id")?,
        project_revision: row.try_get("project_revision")?,
        labels: labels.as_deref().map(serde_json::from_str).transpose()?,
        detail: serde_json::from_str(&detail)?,
    })
}

/// ある回を確認したイベント（ACK の口の結果の `acknowledgement`。#1620）。欄の名前と中身は
/// `events` の列と同じ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Acknowledgement {
    pub event_id: String,
    pub seq: i64,
    pub wall_time_ms: i64,
    /// `acked` か `autoAcked`。
    pub kind: String,
    pub actor: Option<String>,
    pub actor_source: Option<String>,
    pub actor_scada_id: Option<String>,
    pub actor_terminal: Option<String>,
    pub request_id: Option<String>,
}

// `kind IN (…)` は 0109 の部分索引の WHERE と同じ式にする（違うと索引が使われず全件を読む）。
const ACKNOWLEDGEMENT_SQL: &str =
    "SELECT event_id, seq, wall_time_ms, kind, actor, actor_source, actor_scada_id, \
     actor_terminal, request_id FROM events \
     WHERE kind IN ('acked','autoAcked') AND occurrence = ? AND recurrence = ? \
     AND hub_id = ? AND alarm_id = ? ORDER BY seq LIMIT 1";

/// 回（`occurrence`・`recurrence`）を確認したイベントを読む。無ければ `None`。
pub async fn read_acknowledgement(
    pool: &SqlitePool,
    hub_id: &str,
    alarm_id: &str,
    occurrence: &str,
    recurrence: u32,
) -> Result<Option<Acknowledgement>, StoreError> {
    use sqlx::Row;
    let row = sqlx::query(ACKNOWLEDGEMENT_SQL)
        .bind(occurrence)
        .bind(i64::from(recurrence))
        .bind(hub_id)
        .bind(alarm_id)
        .fetch_optional(pool)
        .await?;
    row.map(|row| {
        Ok(Acknowledgement {
            event_id: row.try_get("event_id")?,
            seq: row.try_get("seq")?,
            wall_time_ms: row.try_get("wall_time_ms")?,
            kind: row.try_get("kind")?,
            actor: row.try_get("actor")?,
            actor_source: row.try_get("actor_source")?,
            actor_scada_id: row.try_get("actor_scada_id")?,
            actor_terminal: row.try_get("actor_terminal")?,
            request_id: row.try_get("request_id")?,
        })
    })
    .transpose()
}

/// 分類キーの条件（キー → 値）。キーごとの値のどれかに完全一致し（OR）、全部のキーを満たす
/// （AND）。
pub type LabelConditions = BTreeMap<String, Vec<String>>;

/// 履歴の口（新しい順）の絞り込み。どれも `None`（空）なら絞らない。
#[derive(Debug, Clone, Default)]
pub struct HistoryFilter {
    /// `wall_time_ms` がこれ以上（含む）。
    pub from_ms: Option<i64>,
    /// `wall_time_ms` がこれ未満（含まない）。
    pub to_ms: Option<i64>,
    /// 種類（[`EVENT_KINDS`] の名前）のどれか。空なら全部。
    pub kinds: Vec<String>,
    /// 警報の id。
    pub alarm_id: Option<String>,
    /// イベントが属する Project の id（`events.project_id`。所属なし・不明の行は合わない）。
    pub project_id: Option<String>,
    /// 分類キー（[`LabelConditions`]）。`labels` が NULL の行と、そのキーの無い行は合わない。
    pub labels: LabelConditions,
    /// 通番がこれ未満（続きのカーソル）。
    pub before: Option<i64>,
}

/// 履歴の口の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPage {
    pub history_id: String,
    /// 新しい順（通番の降順）。
    pub events: Vec<HistoryEvent>,
    /// 絞り込みに合う、もっと古いイベントがあるか。
    pub more: bool,
}

/// 履歴を新しい順（通番の降順）に `limit` 件まで読む（`GET /api/v1/alarms/history`）。
///
/// 並びは通番（確定の順）。期間は壁時計の時刻（`wall_time_ms`）で絞る。
pub async fn read_history(
    pool: &SqlitePool,
    filter: &HistoryFilter,
    limit: u32,
) -> Result<HistoryPage, StoreError> {
    let kinds = if filter.kinds.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&filter.kinds)?)
    };
    let mut tx = pool.begin().await?;
    let history_id: String =
        sqlx::query_scalar("SELECT history_id FROM history WHERE singleton = 1")
            .fetch_one(&mut *tx)
            .await?;
    // 組むのは静的な断片だけで、値は全部バインドする（[`history_sql`]）。
    let mut query = sqlx::query(sqlx::AssertSqlSafe(history_sql(filter)));
    // 値のバインドは [`history_sql`] が書いた順（渡された絞り込みだけ）。
    if let Some(from_ms) = filter.from_ms {
        query = query.bind(from_ms);
    }
    if let Some(to_ms) = filter.to_ms {
        query = query.bind(to_ms);
    }
    if let Some(kinds) = kinds {
        query = query.bind(kinds);
    }
    if let Some(alarm_id) = filter.alarm_id.as_deref() {
        query = query.bind(alarm_id);
    }
    if let Some(project_id) = filter.project_id.as_deref() {
        query = query.bind(project_id);
    }
    for (key, values) in &filter.labels {
        // キーは形を確かめた英数字・`_`・`-` だけだが、SQL には埋めずに path として渡す。
        query = query
            .bind(format!("$.\"{key}\""))
            .bind(serde_json::to_string(values)?);
    }
    if let Some(before) = filter.before {
        query = query.bind(before);
    }
    let rows = query.bind(i64::from(limit) + 1).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let more = rows.len() > limit as usize;
    let events = rows
        .iter()
        .take(limit as usize)
        .map(history_event)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(HistoryPage {
        history_id,
        events,
        more,
    })
}

/// 履歴の口の SQL。絞り込みは**渡されたものだけ**を WHERE に書く（`?n IS NULL OR …` の
/// 形にすると、SQLite は続きのカーソル `seq < ?` を integer primary key の範囲検索に使えず、
/// 表を全部なめる。Codex のレビュー、2026-12-09）。プレースホルダの順は
/// from・to・kinds・alarm・project・labels（キーの順に path と値の列）・before・limit
/// （渡されたものだけ）。
fn history_sql(filter: &HistoryFilter) -> String {
    let mut clauses: Vec<&str> = Vec::new();
    if filter.from_ms.is_some() {
        clauses.push("wall_time_ms >= ?");
    }
    if filter.to_ms.is_some() {
        clauses.push("wall_time_ms < ?");
    }
    if !filter.kinds.is_empty() {
        clauses.push("kind IN (SELECT value FROM json_each(?))");
    }
    if filter.alarm_id.is_some() {
        clauses.push("alarm_id = ?");
    }
    if filter.project_id.is_some() {
        clauses.push("project_id = ?");
    }
    clauses.extend(
        filter
            .labels
            .iter()
            .map(|_| "json_extract(labels, ?) IN (SELECT value FROM json_each(?))"),
    );
    if filter.before.is_some() {
        clauses.push("seq < ?");
    }
    let mut sql = concat!("SELECT ", event_columns!(), " FROM events").to_owned();
    if !clauses.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&clauses.join(" AND "));
    }
    sql.push_str(" ORDER BY seq DESC LIMIT ?");
    sql
}

/// 追いつきの口が「続けられない」と答えた理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetReason {
    /// カーソルの履歴の id が今の履歴の id と違う（DB の作り直し・置き換え・`restore` での復元）。
    HistoryChanged,
    /// 履歴の id は同じだが、カーソルの通番がこの履歴でまだ振っていない番号（サポートしない
    /// 手のコピーで古い控えに戻したなど。一部しか検知できない）。続けると同じ通番に別のイベントが来る。
    CursorAhead,
}

/// 消えた通番の範囲（両端を含む）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Gap {
    pub from: i64,
    pub to: i64,
}

/// 追いつきの口の結果。
#[derive(Debug, Clone, PartialEq)]
pub struct CatchUp {
    pub history_id: String,
    /// 続けられない（`Some`）。イベントは今の履歴の最初から返している。
    pub reset: Option<ResetReason>,
    /// 返したイベントの前に消えた通番（読み始めの位置から最初に返すイベントの前まで）。
    pub gap: Option<Gap>,
    /// 古い順（通番の昇順）。
    pub events: Vec<HistoryEvent>,
    /// 次に渡す通番（返した最後の通番。返すものが無ければ欠けの終わりか読み始めの位置）。
    pub next_seq: i64,
    /// まだ続きがあるか（すぐ次を読んでよい）。
    pub more: bool,
}

/// 古い順の追いつき（`GET /api/v1/alarms/events`）。`after` は (履歴の id, 通番)、
/// `None` は今の履歴の最初から。
///
/// **欠けの判定**: `events` の通番は `AUTOINCREMENT` で、書くのは [`write_transition`]
/// だけ（失敗はトランザクションごと戻り、`sqlite_sequence` も戻る）なので、振った番号は
/// 1 から `sqlite_sequence` の値（今までに振った最大。行が無ければ 0）まで欠けずに並ぶ。
/// だから「読み始めの通番 + 1」から「今ある次の行の通番 − 1」（次の行が無ければ振った
/// 最大）までが空いていれば、それは消した（保持・件数の上限、または手で消した）番号で、
/// [`Gap`] にする。空の表・最初からの取得（振った最大が 0、または読み始めの直後に行が
/// ある）では欠けは出ない。返す行の途中で通番が飛んだら（真ん中を消した）そこで止め、
/// 次の呼び出しの最初で欠けとして返す（1 つの応答の欠けは先頭の 1 つだけ）。`more` は
/// 返した最後（または欠けの終わり）が振った最大に届いていなければ真（末尾の欠けも示す）。
///
/// 読みは 1 つの読みのトランザクション（WAL のスナップショット）で行い、行と振った
/// 最大を同じ時点で見る（読んでいる間に足されたイベントを欠けと見誤らないため）。
pub async fn read_events_after(
    pool: &SqlitePool,
    after: Option<(&str, i64)>,
    limit: u32,
) -> Result<CatchUp, StoreError> {
    let mut tx = pool.begin().await?;
    let history_id: String =
        sqlx::query_scalar("SELECT history_id FROM history WHERE singleton = 1")
            .fetch_one(&mut *tx)
            .await?;
    let assigned: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq), 0) FROM sqlite_sequence WHERE name = 'events'",
    )
    .fetch_one(&mut *tx)
    .await?;
    let (reset, start) = match after {
        None => (None, 0),
        Some((id, _)) if id != history_id => (Some(ResetReason::HistoryChanged), 0),
        Some((_, seq)) if seq > assigned => (Some(ResetReason::CursorAhead), 0),
        Some((_, seq)) => (None, seq),
    };
    let rows = sqlx::query(concat!(
        "SELECT ",
        event_columns!(),
        " FROM events WHERE seq > ? ORDER BY seq LIMIT ?"
    ))
    .bind(start)
    .bind(i64::from(limit) + 1)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut events: Vec<HistoryEvent> = Vec::with_capacity(rows.len().min(limit as usize));
    for row in &rows {
        let event = history_event(row)?;
        let contiguous = events.last().is_none_or(|last| event.seq == last.seq + 1);
        if events.len() == limit as usize || !contiguous {
            // 上限、または途中の欠け（ここで止め、次の呼び出しの先頭で欠けとして返す）。
            break;
        }
        events.push(event);
    }
    // 読み始めの次から、最初に返す行の前（無ければ振った最大）までが空いていれば欠け。
    let gap_end = events.first().map_or(assigned, |first| first.seq - 1);
    let gap = (gap_end > start).then_some(Gap {
        from: start + 1,
        to: gap_end,
    });
    let next_seq = match (events.last(), gap) {
        (Some(last), _) => last.seq,
        (None, Some(gap)) => gap.to,
        (None, None) => start,
    };
    // 続きの有無は「返した最後（または欠けの終わり）が、同じ読みの時点で振った最大に
    // 届いたか」で決める。上限・途中の欠けで止めたときに加え、行は尽きたが末尾が消えて
    // いる（振った最大 5 で残りが 1〜3）ときも続きがあり、次の呼び出しで末尾の欠けを
    // 返す（2026-12-09 オーナー・Codex のレビュー）。
    let more = next_seq < assigned;
    Ok(CatchUp {
        history_id,
        reset,
        gap,
        events,
        next_seq,
        more,
    })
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

    /// `EVENT_KINDS` が `banto_alarm::EventKind` の全種類（`StoredEvent::new` が書く
    /// `events.kind`）と一致する。`EventKind` に種類が足されると下の match が網羅でなくなって
    /// コンパイルが落ち、番号を足して見本を足さないと試験が落ちる。
    #[test]
    fn event_kinds_match_every_engine_event_kind() {
        use banto_alarm::{EndReason, EngineUnavailable, Judgement, Sound};
        let judgement = || Judgement {
            limit: None,
            deadband: None,
            value: None,
            source_timestamp_ms: None,
        };
        let samples = vec![
            EventKind::Occurred {
                sound: Sound::Continuous,
                judgement: judgement(),
            },
            EventKind::Reoccurred {
                sound: Sound::Continuous,
                judgement: judgement(),
            },
            EventKind::Returned {
                judgement: judgement(),
            },
            EventKind::Acked {
                user: "op".into(),
                account_id: None,
                account_uid: None,
                actor_source: None,
                actor_scada_id: None,
                actor_terminal: None,
                actor_api_key_id: None,
                actor_api_key_label: None,
                request_id: None,
            },
            EventKind::AutoAcked,
            EventKind::UnavailableStarted {
                reason: Unavailable::Stale,
            },
            EventKind::UnavailableEnded {
                reason: Unavailable::Stale,
            },
            EventKind::EngineUnavailableStarted {
                reason: EngineUnavailable::Disconnected,
            },
            EventKind::EngineUnavailableEnded {
                reason: EngineUnavailable::Disconnected,
            },
            EventKind::Ended {
                reason: EndReason::DefinitionDeleted,
                unacked: false,
            },
        ];
        const VARIANTS: usize = 10;
        let mut covered: Vec<usize> = samples
            .iter()
            .map(|kind| match kind {
                EventKind::Occurred { .. } => 0,
                EventKind::Reoccurred { .. } => 1,
                EventKind::Returned { .. } => 2,
                EventKind::Acked { .. } => 3,
                EventKind::AutoAcked => 4,
                EventKind::UnavailableStarted { .. } => 5,
                EventKind::UnavailableEnded { .. } => 6,
                EventKind::EngineUnavailableStarted { .. } => 7,
                EventKind::EngineUnavailableEnded { .. } => 8,
                EventKind::Ended { .. } => 9,
            })
            .collect();
        covered.sort_unstable();
        covered.dedup();
        assert_eq!(covered, (0..VARIANTS).collect::<Vec<_>>(), "見本が足りない");
        let mut written: Vec<String> = samples
            .into_iter()
            .map(|kind| {
                let event = Event {
                    at_wall_ms: 0,
                    condition: None,
                    occurrence: None,
                    recurrence: None,
                    kind,
                };
                StoredEvent::new("e".into(), &event, false).unwrap().kind
            })
            .collect();
        written.extend(HOST_EVENT_KINDS.iter().map(|k| (*k).to_owned()));
        written.sort();
        let mut allowed: Vec<String> = EVENT_KINDS.iter().map(|k| (*k).to_owned()).collect();
        allowed.sort();
        assert_eq!(written, allowed);
    }

    #[tokio::test]
    async fn migration_0108_marks_only_previous_manual_acks_as_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let pool = banto_storage::connect_sqlite(dir.path().join(DB_FILE_NAME))
            .await
            .unwrap();
        let mut previous = sqlx::migrate!("./migrations-joiner-sqlite");
        previous.migrations = previous
            .iter()
            .filter(|m| m.version < 108)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        previous.run(&pool).await.unwrap();
        let history = history_id(&pool).await.unwrap();
        for (kind, actor, uid) in [
            ("autoAcked", None, None),
            ("acked", Some("op1"), None),
            ("acked", Some("op1"), Some("old-sub")),
        ] {
            sqlx::query("INSERT INTO events (event_id,wall_time_ms,source,kind,actor,actor_account_uid,detail) VALUES (?,1,'alarmServer',?,?,?,'{}')")
                .bind(format!("{kind}-{uid:?}")).bind(kind).bind(actor).bind(uid).execute(&pool).await.unwrap();
        }
        pool.close().await;
        let pool = open(dir.path()).await.unwrap();
        let page = read_history(&pool, &HistoryFilter::default(), 10)
            .await
            .unwrap();
        assert_eq!(page.history_id, history);
        assert_eq!(page.events.len(), 3);
        assert_eq!(page.events[0].actor_account_uid.as_deref(), Some("old-sub"));
        assert!(page.events[1].actor_account_uid.is_none());
        for event in &page.events {
            assert_eq!(
                event.actor_source.as_deref(),
                (event.kind == "acked").then_some("session")
            );
            assert!(
                event.actor_scada_id.is_none()
                    && event.actor_api_key_id.is_none()
                    && event.actor_api_key_label.is_none()
                    && event.actor_terminal.is_none()
            );
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn migration_0109_keeps_previous_events_without_a_request_id() {
        let dir = tempfile::tempdir().unwrap();
        let pool = banto_storage::connect_sqlite(dir.path().join(DB_FILE_NAME))
            .await
            .unwrap();
        let mut previous = sqlx::migrate!("./migrations-joiner-sqlite");
        previous.migrations = previous
            .iter()
            .filter(|m| m.version < 109)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        previous.run(&pool).await.unwrap();
        history_id(&pool).await.unwrap();
        sqlx::query("INSERT INTO events (event_id,wall_time_ms,source,hub_id,kind,alarm_id,occurrence,recurrence,actor,actor_source,detail) VALUES ('old',1,'alarmServer','hub-a','acked','alarm-1','run',0,'op1','session','{}')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let pool = open(dir.path()).await.unwrap();
        let page = read_history(&pool, &HistoryFilter::default(), 10)
            .await
            .unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].event_id, "old");
        assert!(page.events[0].request_id.is_none());
        let found = read_acknowledgement(&pool, "hub-a", "alarm-1", "run", 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found.actor.as_deref(), Some("op1"));
        assert!(found.request_id.is_none());
        assert!(read_acknowledgement(&pool, "hub-b", "alarm-1", "run", 0)
            .await
            .unwrap()
            .is_none());
        pool.close().await;
    }

    #[tokio::test]
    async fn migration_0110_keeps_previous_events_without_labels() {
        let dir = tempfile::tempdir().unwrap();
        let pool = banto_storage::connect_sqlite(dir.path().join(DB_FILE_NAME))
            .await
            .unwrap();
        let mut previous = sqlx::migrate!("./migrations-joiner-sqlite");
        previous.migrations = previous
            .iter()
            .filter(|m| m.version < 110)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        previous.run(&pool).await.unwrap();
        history_id(&pool).await.unwrap();
        sqlx::query("INSERT INTO events (event_id,wall_time_ms,source,hub_id,kind,alarm_id,detail) VALUES ('old',1,'alarmServer','hub-a','occurred','alarm-1','{}')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let pool = open(dir.path()).await.unwrap();
        let page = read_history(&pool, &HistoryFilter::default(), 10)
            .await
            .unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].labels, None);
        let filter = HistoryFilter {
            labels: BTreeMap::from([("process".to_owned(), vec!["pretreat".to_owned()])]),
            ..HistoryFilter::default()
        };
        let page = read_history(&pool, &filter, 10).await.unwrap();
        assert!(page.events.is_empty());
        pool.close().await;
    }

    #[tokio::test]
    async fn the_acknowledgement_lookup_uses_the_partial_index() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(dir.path()).await.unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {ACKNOWLEDGEMENT_SQL}");
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind("run")
            .bind(0_i64)
            .bind("hub-a")
            .bind("alarm-1")
            .fetch_all(&pool)
            .await
            .unwrap();
        let plan: Vec<String> = rows
            .iter()
            .map(|row| sqlx::Row::get::<String, _>(row, "detail"))
            .collect();
        assert!(
            plan.iter().any(|step| step.contains(
                "SEARCH events USING INDEX events_ack_occurrence (occurrence=? AND recurrence=?)"
            )),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|step| step.starts_with("SCAN")),
            "{plan:?}"
        );
        pool.close().await;
    }

    #[test]
    fn migrated_alarm_tables_match_the_previous_schema() {
        let current = migrator();
        for old in sqlx::migrate!("./migrations-sqlite")
            .iter()
            .filter(|m| (101..=107).contains(&m.version))
        {
            let new = current.iter().find(|m| m.version == old.version).unwrap();
            assert_eq!(new.checksum, old.checksum);
        }
    }

    #[tokio::test]
    async fn a_local_account_database_is_refused_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE_NAME);
        let pool = banto_storage::connect_sqlite(&path).await.unwrap();
        sqlx::migrate!("./migrations-sqlite")
            .run(&pool)
            .await
            .unwrap();
        let _id = history_id(&pool).await.unwrap();
        pool.close().await;
        let before = std::fs::read(&path).unwrap();
        assert!(matches!(
            crate::update::migration_plan(dir.path()).await,
            crate::update::MigrationPlan::Refused(_)
        ));
        assert!(matches!(open(dir.path()).await, Err(StoreError::Open(_))));
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let other = tempfile::tempdir().unwrap();
        let pool = open(other.path()).await.unwrap();
        pool.close().await;
        assert!(crate::restore::run_restore(other.path(), &path)
            .await
            .is_err());
        assert!(
            crate::restore::run_restore(dir.path(), &other.path().join(DB_FILE_NAME))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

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
        // feature `update-test-fixture` の試験用の表は数えない。
        tables.retain(|name| name != "update_test_fixture");
        // 警報サーバーの表と、参加用の banto の表（上流の写し）・API キー。
        assert_eq!(
            tables,
            [
                "api_keys",
                "applied_definitions",
                "attachments",
                "audit_log",
                "condition_states",
                "config_drafts",
                "config_history",
                "config_locks",
                "config_published",
                "events",
                "history",
                "sessions",
                "settings",
                "ui_settings",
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

    /// 履歴の口の続きのカーソル（`before`）が integer primary key の範囲検索になり、表を
    /// 全部なめない（Codex のレビュー、2026-12-09）。ほかの絞り込みと組んでも同じ。
    #[tokio::test]
    async fn the_history_cursor_uses_the_primary_key_range() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open(dir.path()).await.unwrap();
        let filters = [
            HistoryFilter {
                before: Some(10),
                ..HistoryFilter::default()
            },
            HistoryFilter {
                before: Some(10),
                from_ms: Some(0),
                to_ms: Some(1),
                ..HistoryFilter::default()
            },
            HistoryFilter {
                before: Some(10),
                kinds: vec!["acked".into()],
                ..HistoryFilter::default()
            },
        ];
        for filter in &filters {
            let sql = format!("EXPLAIN QUERY PLAN {}", history_sql(filter));
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .fetch_all(&pool)
                .await
                .unwrap();
            let plan: Vec<String> = rows
                .iter()
                .map(|row| sqlx::Row::get::<String, _>(row, "detail"))
                .collect();
            assert!(
                plan.iter()
                    .any(|step| step.contains("events USING INTEGER PRIMARY KEY (rowid<?)")),
                "{filter:?}: {plan:?}"
            );
            assert!(
                !plan.iter().any(|step| step == "SCAN events"),
                "{filter:?}: {plan:?}"
            );
        }
        // 絞らなければ WHERE は無い（通番の降順に読むだけ）。
        assert!(!history_sql(&HistoryFilter::default()).contains("WHERE"));
        pool.close().await;
    }
}
