//! 所有権の正本は種別と内部 ID。名前は今回の宣言と照合するときだけ使う。
use super::{
    snapshot::{self, Snapshot, Target},
    Bundle, Resource,
};
use banto_core::BantoError;
use banto_driver_api::DriverRegistry;
use sqlx::SqliteConnection;
use std::collections::HashMap;

type Key = (&'static str, String, String, String);

fn key<T: Resource>(item: &T) -> Key {
    let (connection, group, name) = item.key();
    (T::KIND, connection.into(), group.into(), name.into())
}

#[derive(Default)]
pub(super) struct Ownership {
    // (種別, ID) → (管理元, 最後に束から保存した定義の指紋)
    owners: HashMap<(String, i64), (String, String)>,
    rows: HashMap<Key, (i64, String)>,
}

impl Ownership {
    pub(super) fn removable<T: Resource>(&self, row: &T, bundle: &str) -> Option<i64> {
        let (id, hash) = self.rows.get(&key(row))?;
        let (owner, baseline) = self.owners.get(&(T::KIND.to_owned(), *id))?;
        (owner == bundle && hash == baseline).then_some(*id)
    }

    pub(super) async fn load(conn: &mut SqliteConnection) -> Result<Self, sqlx::Error> {
        let rows = sqlx::query_as::<_, (String, i64, String, String)>(
            "SELECT kind,resource_id,bundle,definition_hash FROM hub_config_bundle_owners",
        )
        .fetch_all(conn)
        .await?;
        Ok(Self {
            owners: rows
                .into_iter()
                .map(|(kind, id, bundle, hash)| ((kind, id), (bundle, hash)))
                .collect(),
            rows: HashMap::new(),
        })
    }

    pub(super) fn track<T: Resource>(
        &mut self,
        item: &T,
        id: i64,
        hash: String,
    ) -> Option<&(String, String)> {
        self.rows.insert(key(item), (id, hash));
        self.owners.get(&(T::KIND.to_owned(), id))
    }

    /// 保存済みの行の内部 ID。
    pub(super) fn id<T: Resource>(&self, item: &T) -> Option<i64> {
        self.rows.get(&key(item)).map(|(id, _)| *id)
    }

    pub(super) fn owner<T: Resource>(&self, item: &T) -> Option<&str> {
        let (id, _) = self.rows.get(&key(item))?;
        self.owners
            .get(&(T::KIND.to_owned(), *id))
            .map(|(owner, _)| owner.as_str())
    }
}

/// 保存済みの行には新たな所有権を付けない。手動で変更された行も、
/// 別項目の適用で変更の痕跡が消えないように元の指紋を残す。
pub(crate) async fn claim(
    conn: &mut SqliteConnection,
    before: &Snapshot,
    desired: &Bundle,
    registry: &DriverRegistry,
) -> Result<(), BantoError> {
    let after = snapshot::load(conn, registry)
        .await
        .map_err(banto_storage::storage_error)?;
    let invalid = || BantoError::Storage("設定の管理元を確認できません".into());
    let mut changes = Vec::new();
    for k in desired
        .connections
        .iter()
        .map(key)
        .chain(desired.groups.iter().map(key))
        .chain(desired.tags.iter().map(key))
        .chain(desired.word_blocks.iter().map(key))
    {
        let (id, hash) = after.ownership.rows.get(&k).ok_or_else(invalid)?;
        if let Some((previous, prior)) = before.ownership.rows.get(&k) {
            if id != previous {
                return Err(invalid());
            }
            let Some((owner, baseline)) = before.ownership.owners.get(&(k.0.to_owned(), *id))
            else {
                continue;
            };
            if hash == prior || owner != &desired.bundle || baseline != prior {
                continue;
            }
        }
        changes.push((k.0, *id, hash));
    }
    if changes.is_empty() {
        return Ok(());
    }
    // 大量のタグも 1 文。別の束への所有権の移動は認めない。
    let result=sqlx::query(
        "INSERT INTO hub_config_bundle_owners(kind,resource_id,bundle,definition_hash)
         SELECT json_extract(value,'$[0]'), json_extract(value,'$[1]'), ?, json_extract(value,'$[2]')
         FROM json_each(?) WHERE true
         ON CONFLICT(kind,resource_id) DO UPDATE SET definition_hash=excluded.definition_hash
         WHERE hub_config_bundle_owners.bundle=excluded.bundle"
    ).bind(&desired.bundle).bind(serde_json::to_string(&changes).map_err(|_|invalid())?)
        .execute(conn).await.map_err(banto_storage::storage_error)?;
    if result.rows_affected() != changes.len() as u64 {
        return Err(invalid());
    }
    Ok(())
}

/// 設定の手動の変更ではない変更（更新時の移行・印を外す操作）で、指紋を付け替える。変更と同じ
/// 取引で、前に [`Carry::before`]、後に [`Carry::after`] を呼ぶ。付け替えないと、束の行が「手動で
/// 変更」扱いになり、`prune` の対象から外れたまま戻せない。
pub(crate) struct Carry {
    target: Target,
    /// 対象のうち、束の記録と指紋が合っている行。前から合わない行（手動の変更）は入れない。
    matching: HashMap<i64, String>,
}

impl Carry {
    pub(crate) async fn before(
        conn: &mut SqliteConnection,
        target: Target,
    ) -> Result<Self, sqlx::Error> {
        let owners = match &target {
            Target::AllGroups => sqlx::query_as::<_, (i64, String)>(
                "SELECT resource_id,definition_hash FROM hub_config_bundle_owners WHERE kind=?",
            )
            .bind(target.kind()),
            Target::Tags(ids) => sqlx::query_as(
                "SELECT resource_id,definition_hash FROM hub_config_bundle_owners
                 WHERE kind=? AND resource_id IN (SELECT value FROM json_each(?))",
            )
            .bind(target.kind())
            .bind(ids),
        };
        let mut matching: HashMap<i64, String> =
            owners.fetch_all(&mut *conn).await?.into_iter().collect();
        if !matching.is_empty() {
            let now = snapshot::digests(conn, &target).await?;
            matching.retain(|id, hash| now.get(id) == Some(hash));
        }
        Ok(Self { target, matching })
    }

    pub(crate) async fn after(self, conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
        if self.matching.is_empty() {
            return Ok(());
        }
        let changes: Vec<_> = snapshot::digests(conn, &self.target)
            .await?
            .into_iter()
            .filter(|(id, hash)| self.matching.get(id).is_some_and(|before| before != hash))
            .collect();
        if changes.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE hub_config_bundle_owners SET definition_hash=json_extract(j.value,'$[1]')
             FROM json_each(?) AS j
             WHERE hub_config_bundle_owners.kind=? AND resource_id=json_extract(j.value,'$[0]')",
        )
        .bind(serde_json::to_string(&changes).map_err(|e| sqlx::Error::Encode(Box::new(e)))?)
        .bind(self.target.kind())
        .execute(conn)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_bundle::{diff::compare, parse};

    const ADD: &str = r#"INSERT INTO plc_connections(name,protocol,enabled,simulation,settings)
        VALUES(?,'slmp',1,0,'{"host":"192.0.2.10","port":5007}')"#;

    #[tokio::test]
    async fn only_new_resources_belong_to_the_bundle_and_only_until_deleted() {
        let pool = crate::db::init_db_memory().await.unwrap();
        let registry = crate::test_support::test_drivers().registry;
        let mut tx = pool.begin().await.unwrap();
        let mut desired=parse(&registry, br#"{"version":2,"bundle":"alpha","connections":[
            {"name":"old","protocol":"slmp","enabled":true,"simulation":false,"settings":{"host":"192.0.2.10","port":5007}},
            {"name":"new","protocol":"slmp","enabled":true,"simulation":false,"settings":{"host":"192.0.2.10","port":5007}}
        ]}"#).unwrap();
        sqlx::query(ADD)
            .bind("old")
            .execute(&mut *tx)
            .await
            .unwrap();
        let before = snapshot::load(&mut tx, &registry).await.unwrap();
        sqlx::query(ADD)
            .bind("new")
            .execute(&mut *tx)
            .await
            .unwrap();
        let unclaimed = snapshot::load(&mut tx, &registry).await.unwrap();
        claim(&mut tx, &before, &desired, &registry).await.unwrap();
        let saved = snapshot::load(&mut tx, &registry).await.unwrap();
        assert_ne!(saved.revision, unclaimed.revision);
        assert_eq!(saved.ownership.owners.len(), 1);
        desired.bundle = "beta".into();
        assert!(compare(&saved, &desired).unwrap().change.is_empty());
        desired.connections[1].enabled = false;
        assert_eq!(compare(&saved, &desired).unwrap_err().field, "bundle");
        desired.bundle = "alpha".into();
        assert_eq!(
            compare(&saved, &desired).unwrap().change[0]["manual"],
            false
        );

        // An owned update refreshes the baseline. A later manual edit must not
        // silently become the baseline when another bundle setting changes.
        sqlx::query("UPDATE plc_connections SET enabled=0 WHERE name='new'")
            .execute(&mut *tx)
            .await
            .unwrap();
        claim(&mut tx, &saved, &desired, &registry).await.unwrap();
        let updated = Ownership::load(&mut tx).await.unwrap();
        assert_ne!(saved.ownership.owners, updated.owners);
        sqlx::query("UPDATE plc_connections SET enabled=1 WHERE name='new'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let edited = snapshot::load(&mut tx, &registry).await.unwrap();
        desired.connections[1].simulation = true;
        sqlx::query("UPDATE plc_connections SET enabled=0,simulation=1 WHERE name='new'")
            .execute(&mut *tx)
            .await
            .unwrap();
        claim(&mut tx, &edited, &desired, &registry).await.unwrap();
        assert_eq!(
            Ownership::load(&mut tx).await.unwrap().owners,
            updated.owners
        );

        sqlx::query("DELETE FROM plc_connections WHERE name='new'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(ADD)
            .bind("new")
            .execute(&mut *tx)
            .await
            .unwrap();
        let recreated = snapshot::load(&mut tx, &registry).await.unwrap();
        assert!(recreated.ownership.owners.is_empty());
        assert_eq!(
            compare(&recreated, &desired).unwrap().change[0]["manual"],
            true
        );
    }

    /// 指紋は DB に残り、版をまたいで比べる。v0.3.0-alpha.13 が保存した値から変えると、更新した
    /// Hub で束の行が全部「手動で変更」扱いになり、`prune` の対象から外れたまま戻せない。
    #[tokio::test]
    async fn fingerprints_stay_equal_to_the_ones_v0_3_0_alpha_13_stored() {
        let pool = crate::db::init_db_memory().await.unwrap();
        let registry = crate::test_support::test_drivers().registry;
        sqlx::raw_sql(
            r#"INSERT INTO plc_connections(id,name,protocol,enabled,simulation,settings,settings_version)
                 VALUES(3,'line','slmp',1,0,'{"host":"192.0.2.10","port":5007}',1);
               INSERT INTO collection_groups(id,name,plc_connection_id,period_ms,enabled,writable)
                 VALUES(5,'on',3,1000,1,1),(6,'off',3,500,0,0);
               INSERT INTO hub_group_publication(group_id,route) VALUES(5,'rest');
               INSERT INTO tags(id,name,collection_group_id,address,data_type,enabled,writable,write_kind,revision,unit,decimals,comment)
                 VALUES(7,'open',5,'D100','i16',1,1,'heartbeat',1,NULL,0,''),
                       (8,'marked',5,'D101','u16',0,0,'normal',4,'mm',2,'x');
               INSERT INTO hub_word_blocks(id,name,connection_id,address,word_count,writable,timing)
                 VALUES(9,'line.plan.rows',3,'ZR100',32,1,'{"deadlineMs":2000,"reserveMs":200,"stepMs":35}');"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let saved = snapshot::load(&mut conn, &registry).await.unwrap();
        let mut hashes: Vec<_> = saved
            .ownership
            .rows
            .iter()
            .map(|((kind, ..), (id, hash))| (*id, *kind, hash.as_str()))
            .collect();
        hashes.sort_unstable();
        assert_eq!(
            hashes,
            [
                (
                    3,
                    "connection",
                    "967dbf565e26a2aa7bbc177aec6bb484be7d063cc361a27b1284651010187f3b"
                ),
                (
                    5,
                    "group",
                    "176577f1954e1ef79a04ee8821bec592bdbdfec412f931f2a224f764c0db268d"
                ),
                (
                    6,
                    "group",
                    "6da6b47db0c70094d0edabba19baa529487f5a36fa1692bf6f42d60ab339259d"
                ),
                (
                    7,
                    "tag",
                    "687c3a1a8420ef9cfae747cd3efb293d363ba78f23c997ea51417de11fb78084"
                ),
                (
                    8,
                    "tag",
                    "613b1caa7325efbafd97eac443679810c35e63931cacb00d3f5dcaeb447bbbf0"
                ),
                (
                    9,
                    "wordBlock",
                    "0a7702d6ac6a6e1ddccea5643f62f91e2c70f89d169785e6d0ec4f5103ed3fc7"
                ),
            ]
        );
    }
}
