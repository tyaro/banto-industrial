//! 呼出側の読み取り取引だけを使う。個別サービスから別の接続を借りない。
use super::{external_name, Bundle, Connection, Group, Settings, Tag, WordBlock, ALLOWED, SLMP};
use super::{ownership::Ownership, Resource, VERSION};
use crate::hub::publication::Route;
use banto_driver_api::{DriverRegistry, FieldKind};
use banto_tags::{PlcConnection, PLC_TAG_KIND};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{Error, QueryBuilder, Row, Sqlite, SqliteConnection};
use std::collections::{BTreeMap, HashMap, HashSet};

/// タグの（接続・グループ・名前）。
pub(super) type TagKey = (String, String, String);

pub(super) fn tag_key(t: &Tag) -> TagKey {
    (t.connection.clone(), t.group.clone(), t.name.clone())
}

pub(crate) struct Snapshot {
    pub(super) references: HashMap<(&'static str, i64), Vec<Value>>,
    pub(super) expressions: Vec<(String, String)>,
    pub(super) ownership: Ownership,
    pub(crate) saved: Bundle,
    pub(crate) non_plc: HashSet<String>,
    /// 実効で書けるタグ。
    pub(crate) effective_writable: HashSet<TagKey>,
    /// 「以前の設定で読み取り専用」の印があるタグの行。
    pub(super) marked: BTreeMap<TagKey, banto_tags::Tag>,
    /// 接続名ごとの接続の行。秘密は参照だけで、値は無い。
    pub(super) connection_rows: HashMap<String, PlcConnection>,
    pub(crate) pending: bool,
    pub(crate) revision: String,
}

impl Snapshot {
    /// 宣言したグループと、宣言したタグの所属グループのうち、保存済みのものの内部 ID（重複なし）。
    pub(crate) fn group_ids<'a>(&'a self, desired: &'a Bundle) -> impl Iterator<Item = i64> + 'a {
        let declared: HashSet<(&str, &str)> = desired
            .groups
            .iter()
            .map(|g| (g.connection.as_str(), g.name.as_str()))
            .chain(
                desired
                    .tags
                    .iter()
                    .map(|t| (t.connection.as_str(), t.group.as_str())),
            )
            .collect();
        self.saved
            .groups
            .iter()
            .filter(move |g| declared.contains(&(g.connection.as_str(), g.name.as_str())))
            .filter_map(|g| self.ownership.id(g))
    }
}

/// 正規化した比較対象と、比較には出さない ID・参照・他の保存項目を対にする。
/// 行の境界が曖昧にならないよう各 JSON の後に改行を入れる。
fn record(hash: &mut Sha256, row: impl Serialize) -> Result<(), Error> {
    hash.update(serde_json::to_vec(&row).map_err(|e| Error::Decode(Box::new(e)))?);
    hash.update(b"\n");
    Ok(())
}

/// 束が作成した行の指紋（`hub_config_bundle_owners.definition_hash`）。版をまたいで比べるので、
/// 公開済みの版が保存した値と同じバイト列から作る。宣言の型を変えても、ここに渡す形は変えない
/// （[`GroupPrint`]・[`TagPrint`]）。
fn fingerprint(
    kind: &str,
    id: i64,
    extra: impl Serialize,
    item: impl Serialize,
) -> Result<String, Error> {
    let bytes =
        serde_json::to_vec(&(kind, id, extra, item)).map_err(|e| Error::Decode(Box::new(e)))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

/// 指紋に入れるグループの形。書込みの許可は `extra` の側に入っている。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupPrint<'a> {
    connection: &'a str,
    name: &'a str,
    period_ms: i64,
    enabled: bool,
    publication: Settings,
}

/// 指紋に入れるタグの形。`writable` は保存した印（0 は「以前の設定で読み取り専用」）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TagPrint<'a> {
    connection: &'a str,
    group: &'a str,
    name: &'a str,
    address: &'a str,
    data_type: &'a str,
    enabled: bool,
    writable: bool,
    write_kind: &'a str,
}

fn definition<T: Resource>(
    hash: &mut Sha256,
    ownership: &mut Ownership,
    item: &T,
    id: i64,
    digest: String,
) -> Result<(), Error> {
    let owner = ownership.track(item, id, digest.clone());
    record(hash, (digest, owner))
}

struct GroupRow {
    id: i64,
    group: Group,
    digest: String,
}

async fn group_rows(conn: &mut SqliteConnection) -> Result<Vec<GroupRow>, Error> {
    let mut stops = HashMap::<i64, HashSet<Route>>::new();
    for (id, route) in
        sqlx::query_as::<_, (i64, Route)>("SELECT group_id,route FROM hub_group_publication")
            .fetch_all(&mut *conn)
            .await?
    {
        stops.entry(id).or_default().insert(route);
    }
    let mut rows = Vec::new();
    for r in sqlx::query(
        "SELECT g.id,c.name AS conn,g.name,g.period_ms,g.enabled,g.writable,
                            json_array(g.id,g.plc_connection_id,g.writable,g.query_sql) AS extra
                         FROM collection_groups g JOIN plc_connections c ON c.id=g.plc_connection_id
                         ORDER BY c.name,g.name,g.id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let id = r.try_get::<i64, _>("id")?;
        let group = Group {
            connection: r.try_get("conn")?,
            name: r.try_get("name")?,
            period_ms: r.try_get("period_ms")?,
            enabled: r.try_get("enabled")?,
            writable: r.try_get("writable")?,
            publication: stops
                .get(&id)
                .map_or(Settings::FILTERS_APPLIED, Settings::from_stops),
        };
        let print = GroupPrint {
            connection: &group.connection,
            name: &group.name,
            period_ms: group.period_ms,
            enabled: group.enabled,
            publication: group.publication,
        };
        let digest = fingerprint(Group::KIND, id, r.try_get::<&str, _>("extra")?, print)?;
        rows.push(GroupRow { id, group, digest });
    }
    Ok(rows)
}

struct TagRow {
    id: i64,
    tag: Tag,
    plc: bool,
    expression: Option<String>,
    digest: String,
}

/// `ids`（ID の JSON 配列）があれば、その行だけを読む。
async fn tag_rows(conn: &mut SqliteConnection, ids: Option<&str>) -> Result<Vec<TagRow>, Error> {
    let mut query = QueryBuilder::<Sqlite>::new("SELECT t.id,c.name AS conn,g.name AS grp,t.name,t.address,t.data_type,t.enabled,t.expression,
                         t.writable,t.write_kind,t.tag_kind,
                         json_array(t.id,t.collection_group_id,t.revision,t.tag_kind,t.expression,t.retain,
                           t.string_length,t.string_encoding,t.raw_lo,t.raw_hi,t.eng_lo,t.eng_hi,
                           t.unit,t.decimals,t.comment) AS extra
                         FROM tags t JOIN collection_groups g ON g.id=t.collection_group_id
                         JOIN plc_connections c ON c.id=g.plc_connection_id");
    if let Some(ids) = ids {
        query
            .push(" WHERE t.id IN (SELECT value FROM json_each(")
            .push_bind(ids)
            .push("))");
    }
    query.push(" ORDER BY c.name,g.name,t.name,t.id");
    let mut rows = Vec::new();
    for r in query.build().fetch_all(&mut *conn).await? {
        let id = r.try_get::<i64, _>("id")?;
        let tag = Tag {
            connection: r.try_get("conn")?,
            group: r.try_get("grp")?,
            name: r.try_get("name")?,
            address: r.try_get("address")?,
            data_type: r.try_get("data_type")?,
            enabled: r.try_get("enabled")?,
            write_kind: r.try_get("write_kind")?,
        };
        let print = TagPrint {
            connection: &tag.connection,
            group: &tag.group,
            name: &tag.name,
            address: &tag.address,
            data_type: &tag.data_type,
            enabled: tag.enabled,
            writable: r.try_get("writable")?,
            write_kind: &tag.write_kind,
        };
        let digest = fingerprint(Tag::KIND, id, r.try_get::<&str, _>("extra")?, print)?;
        rows.push(TagRow {
            id,
            tag,
            plc: r.try_get::<&str, _>("tag_kind")? == PLC_TAG_KIND,
            expression: r.try_get("expression")?,
            digest,
        });
    }
    Ok(rows)
}

/// 書込みの可否に関わる変更で指紋の変わる行。
pub(crate) enum Target {
    AllGroups,
    /// 内部 ID の JSON 配列。
    Tags(String),
}

impl Target {
    pub(crate) fn tags(ids: &HashSet<i64>) -> Self {
        Self::Tags(serde_json::to_string(ids).expect("ids serialize"))
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::AllGroups => Group::KIND,
            Self::Tags(_) => Tag::KIND,
        }
    }
}

/// 対象の行の今の指紋（内部 ID ごと）。
pub(super) async fn digests(
    conn: &mut SqliteConnection,
    target: &Target,
) -> Result<HashMap<i64, String>, Error> {
    Ok(match target {
        Target::AllGroups => group_rows(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r.digest))
            .collect(),
        Target::Tags(ids) => tag_rows(conn, Some(ids))
            .await?
            .into_iter()
            .map(|r| (r.id, r.digest))
            .collect(),
    })
}

fn slmp_settings(registry: &DriverRegistry, raw: &str) -> Result<Map<String, Value>, Error> {
    let Some(driver) = registry.get(SLMP) else {
        return Ok(Map::new());
    };
    let mut schema = driver.base().settings_schema();
    schema
        .fields
        .retain(|f| ALLOWED.contains(&f.key.as_str()) && !matches!(f.kind, FieldKind::Secret));
    let mut values: Map<String, Value> =
        serde_json::from_str(raw).map_err(|e| Error::Decode(Box::new(e)))?;
    values.retain(|k, v| {
        schema.fields.iter().any(|f| f.key == *k) && (v.is_string() || v.is_number())
    });
    // 旧設定などで現行 schema を満たさない場合も、無関係な束の確認を妨げない。
    Ok(banto_tags::settings_from_schema(&schema, &values).unwrap_or(values))
}

pub(crate) async fn load(
    conn: &mut SqliteConnection,
    registry: &DriverRegistry,
) -> Result<Snapshot, Error> {
    let mut hash = Sha256::new();
    let mut ownership = Ownership::load(conn).await?;
    let mut saved = Bundle {
        version: VERSION,
        bundle: String::new(),
        prune: false,
        connections: Vec::new(),
        groups: Vec::new(),
        tags: Vec::new(),
        word_blocks: Vec::new(),
    };
    let mut non_plc = HashSet::new();

    // settings の秘密フィールドは参照だけ。秘密本体の表は読まない。
    for r in sqlx::query(
        "SELECT id,name,protocol,enabled,simulation,settings,settings_version
                         FROM plc_connections ORDER BY name,id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let protocol: String = r.try_get("protocol")?;
        let raw: &str = r.try_get("settings")?;
        let settings = if protocol == SLMP {
            slmp_settings(registry, raw)?
        } else {
            Map::new()
        };
        let c = Connection {
            name: r.try_get("name")?,
            protocol,
            enabled: r.try_get("enabled")?,
            simulation: r.try_get("simulation")?,
            settings,
        };
        let id = r.try_get("id")?;
        let extra = (r.try_get::<i64, _>("settings_version")?, raw);
        let digest = fingerprint(Connection::KIND, id, extra, &c)?;
        definition(&mut hash, &mut ownership, &c, id, digest)?;
        saved.connections.push(c);
    }

    for GroupRow { id, group, digest } in group_rows(&mut *conn).await? {
        definition(&mut hash, &mut ownership, &group, id, digest)?;
        saved.groups.push(group);
    }

    let writable_ids =
        crate::write_permission::effective_writable_tags(&mut *conn, registry, None).await?;
    let mut marked_rows: HashMap<i64, banto_tags::Tag> =
        sqlx::query_as::<_, banto_tags::Tag>("SELECT * FROM tags WHERE writable=0")
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut effective_writable = HashSet::new();
    let mut marked = BTreeMap::new();
    let mut expressions = Vec::new();
    for row in tag_rows(&mut *conn, None).await? {
        let TagRow { id, tag, .. } = row;
        if !row.plc {
            let name = external_name(&tag.connection, &tag.group, &tag.name);
            if let Some(source) = row.expression {
                expressions.push((name.clone(), source));
            }
            non_plc.insert(name);
        }
        if writable_ids.contains(&id) {
            effective_writable.insert(tag_key(&tag));
        }
        if let Some(stored) = marked_rows.remove(&id) {
            marked.insert(tag_key(&tag), stored);
        }
        definition(&mut hash, &mut ownership, &tag, id, row.digest)?;
        saved.tags.push(tag);
    }

    for r in sqlx::query(
        "SELECT b.*,c.name AS conn FROM hub_word_blocks b
                         JOIN plc_connections c ON c.id=b.connection_id ORDER BY b.name,b.id",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        let b = WordBlock {
            name: r.try_get("name")?,
            connection: r.try_get("conn")?,
            address: r.try_get("address")?,
            word_count: r.try_get("word_count")?,
            writable: r.try_get("writable")?,
            timing: r
                .try_get::<Option<&str>, _>("timing")?
                .map(serde_json::from_str)
                .transpose()
                .map_err(|e| Error::Decode(Box::new(e)))?,
        };
        let id = r.try_get("id")?;
        let extra = r.try_get::<i64, _>("connection_id")?;
        let digest = fingerprint(WordBlock::KIND, id, extra, &b)?;
        definition(&mut hash, &mut ownership, &b, id, digest)?;
        saved.word_blocks.push(b);
    }

    let mut references = HashMap::<_, Vec<Value>>::new();
    // word_blocks/guards.sql と同じ削除条件。書込みの進捗は設定版に含めず、
    // 該当する削除候補の blockedBy を通じて確認用 ETag にだけ反映する。
    // 監査の本文や操作者は読み出さない。
    for id in sqlx::query_scalar::<_, i64>(
        "SELECT DISTINCT b.id FROM hub_write_audit a JOIN hub_word_blocks b
         ON json_extract(a.detail,'$.blockId')=b.id WHERE a.word_pending=1",
    )
    .fetch_all(&mut *conn)
    .await?
    {
        references.insert(
            ("wordBlock", id),
            vec![serde_json::json!({"kind":"unfinishedWrite"})],
        );
    }
    for reference in sqlx::query_scalar::<_,String>(
        "SELECT json_array('sink',s.id,s.db_connection_id,t.tag_id)
         FROM hub_sink_groups s LEFT JOIN hub_sink_group_tags t ON t.sink_group_id=s.id
         UNION ALL SELECT json_array('clock',connection_id,enabled,schedule_kind,hour,minute) FROM hub_clock_sync
         UNION ALL SELECT json_array('db',id,kind,connection_id,active) FROM hub_db_refs
         UNION ALL SELECT json_array('command',connection_id) FROM hub_db_command_connections
         UNION ALL SELECT json_array('push',id,json_extract(settings,'$.bridge.db_connection_id'))
            FROM plc_connections WHERE protocol='push' AND json_extract(settings,'$.bridge.db_connection_id') IS NOT NULL
         ORDER BY 1")
        .fetch_all(&mut *conn).await? {
        record(&mut hash, ("reference",&reference))?;
        let row:Value=serde_json::from_str(&reference).map_err(|e| Error::Decode(Box::new(e)))?;
        let (id,source) = match row[0].as_str() {
            Some("sink") => {
                if let Some(tag) = row[3].as_i64() {
                    references.entry(("tag",tag)).or_default().push(serde_json::json!({"kind":"sink","id":row[1]}));
                }
                (&row[2],serde_json::json!({"kind":"sink","id":row[1]}))
            }
            Some("db") => (&row[3],serde_json::json!({"kind":"db","id":row[1]})),
            Some("push") => (&row[2],serde_json::json!({"kind":"push","id":row[1]})),
            _ => (&row[1],serde_json::json!({"kind":row[0]})),
        };
        if let Some(id) = id.as_i64() {
            let list = references.entry(("connection",id)).or_default();
            if list.last()!=Some(&source) {list.push(source);}
        }
    }

    // 未適用の範囲は upgrade と同じ。payload には秘密が入り得る。再試行でも ID は不変。
    let pending = sqlx::query_as::<_, (i64, String, String, i64)>(
        "SELECT id,state,source,base_configured_revision FROM pending_changes
         WHERE state IN ('pending','applying','failed') ORDER BY id",
    )
    .fetch_all(&mut *conn)
    .await?;
    record(&mut hash, ("pending", &pending))?;
    let connection_rows = sqlx::query_as::<_, PlcConnection>("SELECT * FROM plc_connections")
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .map(|c| (c.name.clone(), c))
        .collect();
    Ok(Snapshot {
        references,
        expressions,
        ownership,
        saved,
        non_plc,
        effective_writable,
        marked,
        connection_rows,
        pending: !pending.is_empty(),
        revision: hex::encode(hash.finalize()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn snapshot_projects_only_allowed_settings_and_tracks_unapplied_changes() {
        let db = crate::db::init_db_memory().await.unwrap();
        let registry = crate::test_support::test_drivers().registry;
        let mut tx = db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO plc_connections(name,protocol,settings)
                      VALUES('line','slmp',?),('other','postgres',?)",
        )
        .bind(json!({"host":"192.0.2.10","port":5007,"clock_set":true}).to_string())
        .bind(json!({"host":"private","password":{"ref":"private"}}).to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        let s = load(&mut tx, &registry).await.unwrap();
        assert!(!s.pending);
        let view = serde_json::to_value(&s.saved).unwrap();
        assert_eq!(
            view["connections"][0]["settings"],
            json!({
                "host":"192.0.2.10","port":5007,"cpu_type":"R","word_order":"low_high"
            })
        );
        assert_eq!(view["connections"][1]["settings"], json!({}));
        assert_eq!(s.revision, load(&mut tx, &registry).await.unwrap().revision);
        sqlx::query(
            "INSERT INTO pending_changes(state,source,payload,base_configured_revision)
                      VALUES('pending','tags.create','{}',1)",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        let queued = load(&mut tx, &registry).await.unwrap();
        assert!(queued.pending);
        assert_ne!(queued.revision, s.revision);
        sqlx::query("UPDATE pending_changes SET state='failed'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let failed = load(&mut tx, &registry).await.unwrap();
        assert!(failed.pending);
        assert_ne!(failed.revision, queued.revision);
    }
}
