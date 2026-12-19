//! MQTT の保持値と削除待ち。MQTT 接続の寿命と独立して記録を保持する。

use std::collections::{HashMap, HashSet};

use banto_core::BantoError;
use banto_storage::storage_error;
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};

use crate::audit::{record_on_sqlite, AuditActor, AuditEntry};
use crate::hub::TagMap;
use crate::settings::MqttSettings;

const INVENTORY_INITIALIZED: &str = "mqtt.retained_inventory_initialized";

#[derive(Clone, Debug)]
pub(super) struct Destination {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) prefix: String,
}

impl From<&MqttSettings> for Destination {
    fn from(config: &MqttSettings) -> Self {
        Self {
            host: config.host.clone(),
            port: config.port,
            prefix: config.prefix.clone(),
        }
    }
}

struct Configured {
    destination: Destination,
    enabled: bool,
}

impl Configured {
    fn can_send(&self, host: &str, port: u16) -> bool {
        self.enabled && self.destination.host == host && self.destination.port == port
    }
}

/// 接続先と有効設定は同じ transaction から読み、パスワードは読まない。
async fn configured(conn: &mut SqliteConnection) -> Result<Configured, BantoError> {
    let mut config = MqttSettings::default();
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT key, value FROM settings WHERE key IN
         ('mqtt.enabled', 'mqtt.host', 'mqtt.port', 'mqtt.prefix')",
    )
    .fetch_all(conn)
    .await
    .map_err(storage_error)?;
    for (key, value) in rows {
        match key.as_str() {
            "mqtt.enabled" => config.enabled = value == "true",
            "mqtt.host" => config.host = value,
            "mqtt.port" => config.port = value.parse().unwrap_or(config.port),
            "mqtt.prefix" => config.prefix = value,
            _ => unreachable!("keys selected by SQL"),
        }
    }
    Ok(Configured {
        destination: Destination::from(&config),
        enabled: config.enabled,
    })
}

// MQTT のトピックとして元から送れないものは削除対象にも入れない。
fn topics(map: &TagMap, prefix: &str) -> HashSet<(String, i64)> {
    map.iter()
        .filter_map(|tag| {
            let topic = super::topic_for(prefix, tag);
            super::valid_topic(&topic).then_some((topic, tag.ids.1))
        })
        .collect()
}

async fn remember(
    conn: &mut SqliteConnection,
    destination: &Destination,
    names: &HashSet<(String, i64)>,
) -> Result<(), BantoError> {
    sqlx::query(
        "INSERT OR IGNORE INTO hub_mqtt_retained_topics(host, port, prefix, topic, group_id)
         SELECT ?, ?, ?, json_extract(value, '$[0]'), json_extract(value, '$[1]')
         FROM json_each(?)",
    )
    .bind(&destination.host)
    .bind(destination.port)
    .bind(&destination.prefix)
    .bind(serde_json::json!(names).to_string())
    .execute(conn)
    .await
    .map_err(storage_error)?;
    Ok(())
}

/// 旧版では保持値の記録がない。最初の catalog 適用時だけ、保存済みの発行先に
/// 元の catalog の値が残っているかもしれないものとして登録する。
pub(crate) async fn catalog_changed(
    pool: &SqlitePool,
    full: &TagMap,
    published: &TagMap,
) -> Result<(), BantoError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_error)?;
    catalog_changed_tx(&mut tx, full, published).await?;
    tx.commit().await.map_err(storage_error)
}

pub(crate) async fn catalog_changed_tx(
    tx: &mut SqliteConnection,
    full: &TagMap,
    published: &TagMap,
) -> Result<(), BantoError> {
    let inserted = sqlx::query("INSERT OR IGNORE INTO settings(key, value) VALUES(?, 'true')")
        .bind(INVENTORY_INITIALIZED)
        .execute(&mut *tx)
        .await
        .map_err(storage_error)?
        .rows_affected()
        != 0;
    if inserted {
        let cfg = configured(tx).await?;
        if !cfg.destination.host.is_empty() {
            let names = topics(full, &cfg.destination.prefix);
            remember(tx, &cfg.destination, &names).await?;
        }
    }
    reconcile(tx, published).await
}

/// 削除・改名・非公開でなくなる組を削除待ちにする。トピック文字列を残すので、
/// 適用後の名前や削除されたグループから組み立て直す必要はない。
pub(crate) async fn reconcile(
    conn: &mut SqliteConnection,
    published: &TagMap,
) -> Result<(), BantoError> {
    let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
        "SELECT id, prefix, topic, group_id FROM hub_mqtt_retained_topics
         WHERE pending_since IS NULL",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(storage_error)?;
    let mut by_prefix: HashMap<String, HashSet<_>> = HashMap::new();
    let obsolete: Vec<i64> = rows
        .into_iter()
        .filter_map(|(id, prefix, topic, group)| {
            let current = by_prefix
                .entry(prefix.clone())
                .or_insert_with(|| topics(published, &prefix));
            (!current.contains(&(topic, group))).then_some(id)
        })
        .collect();
    if !obsolete.is_empty() {
        sqlx::query(
            "UPDATE hub_mqtt_retained_topics SET pending_since = datetime('now')
             WHERE id IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::json!(obsolete).to_string())
        .execute(&mut *conn)
        .await
        .map_err(storage_error)?;
    }
    Ok(())
}

/// 再公開で同じ宛先・トピック・所有グループへ送り直すときだけ待ちを取り消す。
/// 他の宛先、旧トピック、同じトピックの別グループの記録は残す。
pub(crate) async fn cancel_republished(
    conn: &mut SqliteConnection,
    published: &TagMap,
    group_id: i64,
) -> Result<(), BantoError> {
    let cfg = configured(&mut *conn).await?;
    if cfg.enabled {
        let names = topics(published, &cfg.destination.prefix);
        let selected: Vec<_> = names
            .into_iter()
            .filter_map(|(topic, id)| (id == group_id).then_some(topic))
            .collect();
        sqlx::query(
            "INSERT OR REPLACE INTO hub_mqtt_retained_topics(host, port, prefix, topic, group_id)
             SELECT host, port, prefix, topic, group_id FROM hub_mqtt_retained_topics
             WHERE pending_since IS NOT NULL AND host = ? AND port = ? AND prefix = ?
             AND group_id = ? AND topic IN (SELECT value FROM json_each(?))",
        )
        .bind(cfg.destination.host)
        .bind(cfg.destination.port)
        .bind(cfg.destination.prefix)
        .bind(group_id)
        .bind(serde_json::json!(selected).to_string())
        .execute(conn)
        .await
        .map_err(storage_error)?;
    }
    Ok(())
}

pub(crate) async fn group_counts(
    conn: &mut SqliteConnection,
    group_id: i64,
) -> Result<(i64, i64), BantoError> {
    let cfg = configured(&mut *conn).await?;
    sqlx::query_as(
        "SELECT count(*), count(CASE WHEN NOT (? AND host = ? AND port = ?) THEN 1 END)
         FROM hub_mqtt_retained_topics WHERE group_id = ? AND pending_since IS NOT NULL",
    )
    .bind(cfg.enabled)
    .bind(cfg.destination.host)
    .bind(cfg.destination.port)
    .bind(group_id)
    .fetch_one(conn)
    .await
    .map_err(storage_error)
}

#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Deletion {
    pub(crate) id: i64,
    host: String,
    port: u16,
    prefix: String,
    pub(crate) topic: String,
    group_id: i64,
    pending_since: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DeletionStatus {
    #[serde(flatten)]
    deletion: Deletion,
    current_destination: bool,
}

/// 初回発行に先立ち、プロセスを止めても掃除できるよう保持トピックを登録する。
/// 再接続や宛先の復帰時は、今回の発行で置き換わる削除待ちだけを取り消す。
pub(super) async fn dispatch_plan(
    pool: &SqlitePool,
    destination: &Destination,
    prepare: Option<&TagMap>,
) -> Result<Vec<(i64, String)>, BantoError> {
    let mut tx = if prepare.is_some() {
        pool.begin_with("BEGIN IMMEDIATE").await
    } else {
        pool.begin().await
    }
    .map_err(storage_error)?;
    if let Some(map) = prepare {
        let names = topics(map, &destination.prefix);
        sqlx::query(
            "INSERT OR REPLACE INTO hub_mqtt_retained_topics(host, port, prefix, topic, group_id)
             SELECT t.host, t.port, t.prefix, t.topic, t.group_id
             FROM hub_mqtt_retained_topics t
             WHERE t.pending_since IS NOT NULL AND t.host = ? AND t.port = ? AND t.prefix = ?
             AND EXISTS (SELECT 1 FROM json_each(?) s
                         WHERE json_extract(s.value, '$[0]') = t.topic
                         AND json_extract(s.value, '$[1]') = t.group_id)",
        )
        .bind(&destination.host)
        .bind(destination.port)
        .bind(&destination.prefix)
        .bind(serde_json::json!(names).to_string())
        .execute(&mut *tx)
        .await
        .map_err(storage_error)?;
        remember(&mut tx, destination, &names).await?;
    }
    let pending = sqlx::query_as(
        "SELECT id, topic
         FROM hub_mqtt_retained_topics
         WHERE host = ? AND port = ? AND pending_since IS NOT NULL ORDER BY id",
    )
    .bind(&destination.host)
    .bind(destination.port)
    .fetch_all(&mut *tx)
    .await
    .map_err(storage_error)?;
    tx.commit().await.map_err(storage_error)?;
    Ok(pending)
}

/// 再公開時は INSERT OR REPLACE で新しい番号になる。古い PUBACK で
/// 同じトピックの次の削除待ちを消さないよう、再利用しない番号でまとめて消す。
pub(super) async fn acknowledge(pool: &SqlitePool, ids: &[i64]) -> Result<(), BantoError> {
    sqlx::query(
        "DELETE FROM hub_mqtt_retained_topics
         WHERE id IN (SELECT value FROM json_each(?)) AND pending_since IS NOT NULL",
    )
    .bind(serde_json::json!(ids).to_string())
    .execute(pool)
    .await
    .map_err(storage_error)?;
    Ok(())
}

pub(crate) async fn list_deletions(
    pool: &SqlitePool,
    after_id: i64,
    limit: i64,
) -> Result<Vec<DeletionStatus>, BantoError> {
    let mut tx = pool.begin().await.map_err(storage_error)?;
    let cfg = configured(&mut tx).await?;
    let rows: Vec<Deletion> = sqlx::query_as(
        "SELECT id, host, port, prefix, topic, group_id, pending_since
         FROM hub_mqtt_retained_topics WHERE pending_since IS NOT NULL AND id > ?
         ORDER BY id LIMIT ?",
    )
    .bind(after_id)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await
    .map_err(storage_error)?;
    tx.commit().await.map_err(storage_error)?;
    Ok(rows
        .into_iter()
        .map(|deletion| DeletionStatus {
            current_destination: cfg.can_send(&deletion.host, deletion.port),
            deletion,
        })
        .collect())
}

/// 以前の宛先や無効化した MQTT に残った記録を管理者が破棄する。
/// 発行中の接続で送れるものは自動削除に任せ、手動では破棄しない。
pub(crate) async fn discard(
    pool: &SqlitePool,
    id: i64,
    actor: &AuditActor,
) -> Result<(), BantoError> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(storage_error)?;
    let cfg = configured(&mut tx).await?;
    let deletion: Deletion = sqlx::query_as(
        "SELECT id, host, port, prefix, topic, group_id, pending_since
         FROM hub_mqtt_retained_topics WHERE id = ? AND pending_since IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_error)?
    .ok_or_else(|| BantoError::NotFound {
        resource: "mqtt_retain_deletions".into(),
        id: id.to_string(),
    })?;
    if cfg.can_send(&deletion.host, deletion.port) {
        return Err(BantoError::Conflict {
            message: "現在の発行先の削除待ちは接続後に自動で処理します".into(),
            current: None,
        });
    }
    record_on_sqlite(
        &mut tx,
        &AuditEntry::by(
            Some(actor),
            "rest",
            "discard",
            "mqtt_retain_deletions",
            Some(&id.to_string()),
            Some(serde_json::json!(deletion)),
            "ok",
        ),
    )
    .await?;
    sqlx::query("DELETE FROM hub_mqtt_retained_topics WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(storage_error)?;
    tx.commit().await.map_err(storage_error)
}
