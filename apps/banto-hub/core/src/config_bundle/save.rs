//! #1584 差分と保存版の再照合を通った宣言を、呼出側の BEGIN IMMEDIATE 内で保存する。
//! 監査・最終構成の検査・MQTT の予約・確定は束ごと。個別の commit や反映はしない。
use super::{error, snapshot::Snapshot, word_blocks, Bundle, Resource, Settings, Tag};
use banto_core::BantoError;
use banto_driver_api::DriverRegistry;
use banto_storage::storage_error;
use banto_tags::{
    BatchTagOutcome, BatchTagUpdateOutcome, CollectionGroup, CollectionGroupInput,
    CollectionGroupService, ConnectionSettingsInput, PlcConnection, PlcConnectionService, TagInput,
    TagService, PLC_TAG_KIND,
};
use sqlx::{SqliteConnection, SqlitePool};
use std::{collections::HashMap, sync::Arc};

fn conflict() -> BantoError {
    BantoError::Conflict {
        message: "保存済みの設定を再確認してください".into(),
        current: None,
    }
}

fn invalid(field: &str, message: &'static str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![error(field, message)],
    }
}

pub(crate) async fn save(
    conn: &mut SqliteConnection,
    pool: &SqlitePool,
    registry: &Arc<DriverRegistry>,
    before: &Snapshot,
    desired: &Bundle,
) -> Result<(), BantoError> {
    let saved = &before.saved;
    let connections = PlcConnectionService::with_registry(pool.clone(), registry.clone());
    let groups = CollectionGroupService::with_registry(pool.clone(), registry.clone());
    if desired.prune {
        let plan = super::diff::compare(before, desired).map_err(|_| conflict())?;
        if plan.prune_blocked() {
            return Err(conflict());
        }
        // 親の削除時も子が 0 件であることを再検査する。巻き込み削除は禁止。
        for (kind, sql) in [
            (
                "tag",
                "DELETE FROM tags WHERE id IN (SELECT value FROM json_each(?))",
            ),
            (
                "wordBlock",
                "DELETE FROM hub_word_blocks WHERE id IN (SELECT value FROM json_each(?))",
            ),
        ] {
            if let Some(ids) = plan.deletions.get(kind) {
                let result = sqlx::query(sql)
                    .bind(serde_json::to_string(ids).map_err(|_| conflict())?)
                    .execute(&mut *conn)
                    .await
                    .map_err(storage_error)?;
                if result.rows_affected() != ids.len() as u64 {
                    return Err(conflict());
                }
            }
        }
        // 個別削除の参照保護（push ブリッジを含む）・秘密参照の後始末も共有する。
        for &id in plan.deletions.get("group").into_iter().flatten() {
            groups.delete_tx(conn, id).await?;
        }
        for &id in plan.deletions.get("connection").into_iter().flatten() {
            connections.delete_tx(conn, id).await?;
        }
    }
    save_connections(conn, &connections, saved, desired).await?;
    save_groups(conn, &groups, saved, desired).await?;
    save_tags(
        conn,
        &TagService::with_registry(pool.clone(), registry.clone()),
        saved,
        desired,
    )
    .await?;

    // ブロックは登録後に変更不可。既存行の削除・再登録はしない。
    let old: HashMap<_, _> = saved.word_blocks.iter().map(|b| (b.key(), b)).collect();
    for block in &desired.word_blocks {
        match old.get(&block.key()) {
            Some(b) if *b == block => continue,
            Some(_) => return Err(conflict()),
            None => {}
        }
        word_blocks::insert_tx(conn, block.clone())
            .await
            .map_err(|e| match e {
                word_blocks::Error::Conflict => conflict(),
                word_blocks::Error::Invalid(_) => {
                    invalid("wordBlocks", "ワード列の接続を確認してください")
                }
                word_blocks::Error::Storage => {
                    BantoError::Storage("ワード列を保存できません".into())
                }
            })?;
    }
    Ok(())
}

async fn save_connections(
    conn: &mut SqliteConnection,
    service: &PlcConnectionService,
    saved: &Bundle,
    desired: &Bundle,
) -> Result<(), BantoError> {
    let old: HashMap<_, _> = saved.connections.iter().map(|c| (c.key(), c)).collect();
    for c in &desired.connections {
        let previous = old.get(&c.key()).copied();
        if previous == Some(c) {
            continue;
        }
        let mut input = ConnectionSettingsInput {
            name: c.name.clone(),
            protocol: c.protocol.clone(),
            enabled: c.enabled,
            simulation: c.simulation,
            settings: c.settings.clone(),
            secrets: Default::default(),
        };
        if let Some(prev) = previous {
            if prev.protocol != c.protocol {
                return Err(conflict());
            }
            // settings の字面まで保護されるワード列の親でも有効・無効だけなら切り替えられる。
            if prev.settings == c.settings && prev.simulation == c.simulation {
                sqlx::query("UPDATE plc_connections SET enabled=? WHERE name=?")
                    .bind(c.enabled)
                    .bind(&c.name)
                    .execute(&mut *conn)
                    .await
                    .map_err(storage_error)?;
                continue;
            }
            let row =
                sqlx::query_as::<_, PlcConnection>("SELECT * FROM plc_connections WHERE name=?")
                    .bind(&c.name)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(storage_error)?;
            // 時計設定など、宣言に含めない SLMP の既存設定を残す。
            let mut merged = row.settings;
            merged.extend(input.settings);
            input.settings = merged;
            service.update_settings_tx(conn, row.id, input).await?;
        } else {
            service.create_settings_tx(conn, input).await?;
        }
    }
    Ok(())
}

async fn save_groups(
    conn: &mut SqliteConnection,
    service: &CollectionGroupService,
    saved: &Bundle,
    desired: &Bundle,
) -> Result<(), BantoError> {
    let old: HashMap<_, _> = saved.groups.iter().map(|g| (g.key(), g)).collect();
    for g in &desired.groups {
        let previous = old.get(&g.key()).copied();
        if previous == Some(g) {
            continue;
        }
        let parent: i64 = sqlx::query_scalar("SELECT id FROM plc_connections WHERE name=?")
            .bind(&g.connection)
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_error)?;
        let mut input = CollectionGroupInput {
            name: g.name.clone(),
            plc_connection_id: parent,
            period_ms: g.period_ms,
            enabled: g.enabled,
            default_writable: true,
            query_sql: None,
        };
        let (id, publication) = if let Some(prev) = previous {
            let row = sqlx::query_as::<_, CollectionGroup>(
                "SELECT * FROM collection_groups WHERE plc_connection_id=? AND name=?",
            )
            .bind(parent)
            .bind(&g.name)
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_error)?;
            if prev.period_ms != g.period_ms || prev.enabled != g.enabled {
                input.default_writable = row.default_writable;
                input.query_sql = row.query_sql;
                service.update_tx(conn, row.id, input).await?;
            }
            (row.id, prev.publication)
        } else {
            (
                service.create_tx(conn, input).await?.id,
                Settings::FILTERS_APPLIED,
            )
        };
        if publication != g.publication {
            g.publication
                .save_tx(conn, id, &mut publication.stops())
                .await?;
        }
    }
    Ok(())
}

fn tag_input(t: &Tag, group_id: i64, current: Option<&banto_tags::Tag>) -> TagInput {
    TagInput {
        name: t.name.clone(),
        collection_group_id: group_id,
        address: t.address.clone(),
        data_type: t.data_type.clone(),
        enabled: t.enabled,
        writable: t.writable,
        write_kind: Some(t.write_kind.clone()),
        tag_kind: PLC_TAG_KIND.into(),
        // 変更対象は数値・ビットの PLC タグのみ。コメントは省略で維持。
        comment: None,
        string_length: None,
        expression: None,
        retain: false,
        string_encoding: current.map_or_else(|| "utf8".into(), |v| v.string_encoding.clone()),
        raw_lo: current.and_then(|v| v.raw_lo),
        raw_hi: current.and_then(|v| v.raw_hi),
        eng_lo: current.and_then(|v| v.eng_lo),
        eng_hi: current.and_then(|v| v.eng_hi),
        unit: current.and_then(|v| v.unit.clone()),
        decimals: current.map_or(0, |v| v.decimals),
        expected_revision: current.map(|v| v.revision),
    }
}

async fn save_tags(
    conn: &mut SqliteConnection,
    service: &TagService,
    saved: &Bundle,
    desired: &Bundle,
) -> Result<(), BantoError> {
    if desired.tags.is_empty() {
        return Ok(());
    }
    let old: HashMap<_, _> = saved.tags.iter().map(|t| (t.key(), t)).collect();
    let parents=sqlx::query_as::<_,(String,String,i64)>("SELECT c.name,g.name,g.id FROM collection_groups g JOIN plc_connections c ON c.id=g.plc_connection_id")
        .fetch_all(&mut *conn).await.map_err(storage_error)?;
    let groups: HashMap<_, _> = parents.iter().map(|(c, g, id)| ((c, g), *id)).collect();
    let mut updates = Vec::new();
    let mut creates = Vec::new();
    for t in &desired.tags {
        let previous = old.get(&t.key()).copied();
        if previous == Some(t) {
            continue;
        }
        let id = *groups
            .get(&(&t.connection, &t.group))
            .ok_or_else(conflict)?;
        if previous.is_some() {
            let row = sqlx::query_as::<_, banto_tags::Tag>(
                "SELECT * FROM tags WHERE collection_group_id=? AND name=?",
            )
            .bind(id)
            .bind(&t.name)
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_error)?;
            updates.push((row.id, tag_input(t, id, Some(&row))));
        } else {
            creates.push(tag_input(t, id, None));
        }
    }

    // IN 句の変数数を抑える。上限いっぱいのグループでの入替は無効化から進める。
    updates.sort_by_key(|(_, t)| t.enabled);
    for rows in updates.chunks(500) {
        if let BatchTagUpdateOutcome::Invalid(_) = service.update_batch_tx(conn, rows).await? {
            return Err(invalid(
                "tags",
                "既存のタグ設定と変更内容を確認してください",
            ));
        }
    }
    for rows in creates.chunks(500) {
        if let BatchTagOutcome::Invalid(_) = service.create_batch_tx(conn, rows).await? {
            return Err(invalid("tags", "追加するタグの設定を確認してください"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_bundle::{parse, snapshot::load};
    use serde_json::json;

    #[tokio::test]
    async fn update_keeps_unmanaged_columns_and_skips_unchanged_tags() {
        let pool = crate::db::init_db_memory().await.unwrap();
        let registry = crate::test_support::test_drivers().registry;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let settings = r#"{"host":"192.0.2.10","port":5007,"clock_set":true}"#;
        sqlx::query(
            "INSERT INTO plc_connections(id,name,protocol,settings) VALUES(1,'line','slmp',?)",
        )
        .bind(settings)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO collection_groups(id,name,plc_connection_id,period_ms,default_writable)
            VALUES(1,'g',1,1000,0)",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO tags(name,collection_group_id,address,data_type,enabled,unit,decimals,comment,revision)
            VALUES('edit',1,'D1','i16',1,'mm',2,'設備',3),('keep',1,'D2','i16',1,NULL,0,'',7)")
            .execute(&mut *tx).await.unwrap();
        let input = json!({
            "version":1,"bundle":"line",
            "connections":[{"name":"line","protocol":"slmp","settings":{"host":"192.0.2.10","port":5007},"enabled":false,"simulation":false}],
            "groups":[{"connection":"line","name":"g","periodMs":500,"enabled":true,
                "publication":{"opcua":true,"grpc":true,"rest":false,"mcp":true,"mqtt":true}}],
            "tags":[
                {"connection":"line","group":"g","name":"edit","dataType":"i16","address":"D3","enabled":true,"writable":false,"writeKind":"normal"},
                {"connection":"line","group":"g","name":"keep","dataType":"i16","address":"D2","enabled":true,"writable":false,"writeKind":"normal"}
            ]
        });
        let desired = parse(&registry, &serde_json::to_vec(&input).unwrap()).unwrap();
        let before = load(&mut tx, &registry).await.unwrap();
        save(&mut tx, &pool, &registry, &before, &desired)
            .await
            .unwrap();
        let after = load(&mut tx, &registry).await.unwrap();
        assert!(after.saved.groups == desired.groups);
        assert!(after.saved.tags == desired.tags);
        let c = sqlx::query_as::<_, (bool, String)>(
            "SELECT enabled,settings FROM plc_connections WHERE id=1",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(c, (false, settings.to_owned()));
        let defaults: bool =
            sqlx::query_scalar("SELECT default_writable FROM collection_groups WHERE id=1")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert!(!defaults);
        let rows = sqlx::query_as::<_, banto_tags::Tag>("SELECT * FROM tags ORDER BY name")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(rows[0].unit.as_deref(), Some("mm"));
        assert_eq!(rows[0].decimals, 2);
        assert_eq!(rows[0].comment, "設備");
        assert_eq!(rows[0].revision, 4);
        assert_eq!(rows[1].revision, 7);
    }
}
