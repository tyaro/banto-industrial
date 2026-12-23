//! 帳票クレートとホストの試験で使うデータ。
use super::*;
use crate::tag_integration::{TagIntegrationPayload, TagIntegrationService};
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionService, TagInput, TagService,
};

/// `pool` に Modbus 接続 1 つ・収集グループ 1 つを作り、その下にタグ `n` 本。
async fn seed_tags(pool: &SqlitePool, n: usize) -> (TagService, Vec<i64>) {
    let conn = PlcConnectionService::new(pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "plc".to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "127.0.0.1".to_string(),
            port: 502,
            unit_id: 1,
            enabled: true,
            word_order: String::new(),
            simulation: false,
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .expect("create connection");
    let group = CollectionGroupService::new(pool.clone())
        .create(CollectionGroupInput {
            name: "cg".to_string(),
            plc_connection_id: conn.id,
            period_ms: 1000,
            enabled: true,
            default_writable: true,
            query_sql: None,
        })
        .await
        .expect("create collection group");
    let tags = TagService::new(pool.clone());
    let mut ids = Vec::new();
    for i in 0..n {
        let tag = tags
            .create(tag_payload(&format!("tag{i}"), group.id))
            .await
            .expect("create tag");
        ids.push(tag.id);
    }
    (tags, ids)
}

/// タグの本文。JSON から組むのは、`TagInput` に省略できる項目が増えても
/// （#525 のしきい値・`expectedRevision` など）このテストを直さずに済むように。
fn tag_payload(name: &str, collection_group_id: i64) -> TagInput {
    serde_json::from_value(json!({
        "name": name,
        "collection_group_id": collection_group_id,
        "address": "40001",
        "data_type": "u16",
    }))
    .expect("TagInput")
}

/// 試験用のタグ: `numeric`（u16、積算の設定なし）・`rate`（f32、率）・`ring`（u16、
/// リングカウンタ）・`bit`（bit）。
pub struct Fixture {
    pub pool: SqlitePool,
    pub tags: TagService,
    pub numeric: i64,
    pub rate: i64,
    pub ring: i64,
    pub bit: i64,
}

#[cfg(test)]
pub(crate) async fn fixture() -> Fixture {
    let pool = banto_storage::connect_sqlite_memory().await.unwrap();
    // テスト用にホストのスキーマを借りる。製品では呼び出し側が移行を済ませる。
    sqlx::migrate!("../../apps/chronogazer/core/migrations-sqlite")
        .run(&pool)
        .await
        .unwrap();
    banto_tags::migrate(&pool).await.unwrap();
    fixture_on(pool).await
}

/// 既にある DB（REST の試験のルーターと同じ pool）にタグを作る。
pub async fn fixture_on(pool: SqlitePool) -> Fixture {
    let (tags, ids) = seed_tags(&pool, 3).await;
    let group = tags.get(ids[0]).await.unwrap().collection_group_id;
    let bit: TagInput = serde_json::from_value(json!({
        "name": "bit0", "collection_group_id": group, "address": "00001", "data_type": "bit",
    }))
    .unwrap();
    let bit = tags.create(bit).await.expect("create bit tag");
    let integration = TagIntegrationService::new(pool.clone());
    integration
        .update(
            ids[1],
            &TagIntegrationPayload {
                kind: Some("rate".into()),
                rate_unit: Some("perHour".into()),
                ..Default::default()
            },
        )
        .await
        .expect("rate");
    integration
        .update(
            ids[2],
            &TagIntegrationPayload {
                kind: Some("ringCounter".into()),
                ring_size: Some(10000.0),
                ..Default::default()
            },
        )
        .await
        .expect("ring");
    Fixture {
        pool,
        tags,
        numeric: ids[0],
        rate: ids[1],
        ring: ids[2],
        bit: bit.id,
    }
}

/// 項目の JSON（`tail*` などは省略）。
pub fn item(tag_id: i64, aggregation: &str, unit: Option<&str>) -> Value {
    json!({ "tagId": tag_id, "aggregation": aggregation, "unit": unit })
}

/// 帳票の本文。`pages` は項目の並びの並び。
pub fn report_payload(name: &str, kind: &str, pages: Vec<Vec<Value>>) -> ReportPayload {
    serde_json::from_value(json!({
        "name": name,
        "kind": kind,
        "pages": pages.into_iter().map(|items| json!({ "items": items })).collect::<Vec<_>>(),
    }))
    .expect("ReportPayload")
}

/// 履歴と同じタグを帳票の経路でも読む受入試験用。項目は各時の平均。
pub async fn create_daily_report(pool: &SqlitePool, tag_ids: &[i64]) -> i64 {
    let items = tag_ids
        .iter()
        .map(|&id| item(id, AGG_AVERAGE, None))
        .collect();
    ReportService::new(pool.clone())
        .create(&report_payload("受入日報", KIND_DAILY, vec![items]))
        .await
        .expect("日報を登録できる")
        .id
}

pub fn valid_payload(f: &Fixture, name: &str) -> ReportPayload {
    report_payload(
        name,
        "daily",
        vec![vec![
            item(f.numeric, "average", None),
            item(f.rate, "integral", Some("m3")),
            item(f.bit, "on_time", Some("h")),
        ]],
    )
}

/// 1 日の始まりの設定（適用開始日と 0 時からの分）を入れ替え、版を 1 増やす。
#[cfg(test)]
pub(crate) async fn set_day_starts(pool: &SqlitePool, starts: &[(&str, i64)]) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("DELETE FROM report_day_starts")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (date, minute) in starts {
        sqlx::query(
            "INSERT INTO report_day_starts (apply_from, start_minute, changed_by, changed_at_ms)
             VALUES (?, ?, 'test', 0)",
        )
        .bind(date)
        .bind(minute)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE report_day_start_version SET version = version + 1")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
