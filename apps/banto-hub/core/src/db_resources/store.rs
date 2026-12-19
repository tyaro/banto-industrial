use super::{audit, random_hex, validate_definition, validate_postgres, Definition, Error};
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub generation: i64,
    pub draft: Definition,
    pub validated: bool,
    pub contract_version: Option<String>,
    pub draft_version: i64,
    pub active_version: Option<i64>,
    /// 下書きが別の接続を参照していても、有効版が保護する接続を返す。
    pub active_connection_id: Option<i64>,
    pub active_mode: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateResource {
    pub name: String,
    pub kind: String,
    pub definition: Definition,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditResource {
    pub definition: Definition,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    name: String,
    kind: String,
    generation: i64,
    definition: String,
    validated: bool,
    contract_version: Option<String>,
    draft: i64,
    active: Option<i64>,
    active_connection_id: Option<i64>,
    active_mode: Option<String>,
}
impl Row {
    fn resource(self) -> Result<Resource, Error> {
        Ok(Resource {
            id: self.id,
            name: self.name,
            kind: self.kind,
            generation: self.generation,
            draft: serde_json::from_str(&self.definition).map_err(|_| Error::Storage)?,
            validated: self.validated,
            contract_version: self.contract_version,
            draft_version: self.draft,
            active_version: self.active,
            active_connection_id: self.active_connection_id,
            active_mode: self.active_mode,
        })
    }
}
const SELECT: &str = "SELECT r.id,r.name,r.kind,r.generation,r.contract_version,r.draft,r.active,
 v.definition,v.validated,a.connection_id AS active_connection_id,json_extract(a.definition,'$.mode') AS active_mode
 FROM hub_db_resources r JOIN hub_db_resource_versions v ON v.resource_id=r.id AND v.version=r.draft
 LEFT JOIN hub_db_resource_versions a ON a.resource_id=r.id AND a.version=r.active";

pub async fn list(pool: &SqlitePool) -> Result<Vec<Resource>, Error> {
    let mut conn = pool.acquire().await?;
    list_in(&mut conn).await
}

pub async fn list_in(conn: &mut SqliteConnection) -> Result<Vec<Resource>, Error> {
    sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!("{SELECT} ORDER BY r.id")))
        .fetch_all(conn)
        .await?
        .into_iter()
        .map(Row::resource)
        .collect()
}

pub async fn get(pool: &SqlitePool, id: i64) -> Result<Resource, Error> {
    let mut conn = pool.acquire().await?;
    get_in(&mut conn, id).await
}

async fn get_in(conn: &mut SqliteConnection, id: i64) -> Result<Resource, Error> {
    sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE r.id=?")))
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or(Error::NotFound)?
        .resource()
}

fn check_generation(r: &Resource, generation: i64) -> Result<(), Error> {
    if generation != r.generation {
        return Err(Error::Precondition);
    }
    Ok(())
}

async fn check_connection(
    conn: &mut SqliteConnection,
    kind: &str,
    id: i64,
    for_use: bool,
) -> Result<(), Error> {
    let Some((enabled, simulation)) = sqlx::query_as::<_, (bool, bool)>(
        "SELECT enabled,simulation FROM plc_connections WHERE id=? AND protocol='postgres'",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Err(Error::Invalid(
            "登録済みの PostgreSQL 接続を指定してください".into(),
        ));
    };
    if for_use && (!enabled || simulation || sqlx::query_scalar::<_,bool>(
        "SELECT EXISTS (SELECT 1 FROM pending_changes WHERE state IN ('pending','applying')
         AND source IN ('plc_connections.update','plc_connections.delete') AND json_extract(payload,'$.id')=?)")
        .bind(id).fetch_one(&mut *conn).await?) {return Err(Error::Conflict)}
    let reserved = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM hub_db_command_connections WHERE connection_id=?)",
    )
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    if kind == "command" {
        if !reserved {
            let other:bool=sqlx::query_scalar("SELECT EXISTS(
                 SELECT 1 FROM hub_db_refs WHERE connection_id=?1 AND kind='dataset'
                 UNION ALL SELECT 1 FROM collection_groups WHERE plc_connection_id=?1
                 UNION ALL SELECT 1 FROM hub_sink_groups WHERE db_connection_id=?1
                 UNION ALL SELECT 1 FROM plc_connections WHERE protocol='push' AND json_extract(settings,'$.bridge.db_connection_id')=?1)")
                 .bind(id).fetch_one(&mut *conn).await?;
            if other {
                return Err(Error::Conflict);
            }
            sqlx::query("INSERT INTO hub_db_command_connections(connection_id) VALUES(?)")
                .bind(id)
                .execute(&mut *conn)
                .await?;
        }
    } else if reserved {
        return Err(Error::Conflict);
    }
    // 同じホスト・DB・ユーザーを別 ID にして照会と登録に兼用しない。
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(
        SELECT 1 FROM plc_connections a JOIN plc_connections b ON a.id<>b.id
        JOIN hub_db_refs r ON b.id=r.connection_id
        WHERE a.id=? AND r.kind<>? AND r.active
        AND json_extract(a.settings,'$.host')=json_extract(b.settings,'$.host') COLLATE NOCASE
        AND json_extract(a.settings,'$.port') IS json_extract(b.settings,'$.port')
        AND json_extract(a.settings,'$.database')=json_extract(b.settings,'$.database')
        AND json_extract(a.settings,'$.username')=json_extract(b.settings,'$.username'))",
    )
    .bind(id)
    .bind(kind)
    .fetch_one(conn)
    .await?;
    if shared {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn save(
    conn: &mut SqliteConnection,
    id: i64,
    version: i64,
    draft: &Definition,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO hub_db_resource_versions(resource_id,version,connection_id,definition) VALUES(?,?,?,?)")
        .bind(id).bind(version).bind(draft.connection_id).bind(serde_json::to_string(draft).map_err(|_|Error::Storage)?)
        .execute(conn).await?;
    Ok(())
}

/// 1 定義の作成と接続の専用化、監査を同一のトランザクションで確定する。
async fn create_in(
    conn: &mut SqliteConnection,
    actor: &str,
    input: CreateResource,
) -> Result<Resource, Error> {
    let name = &input.name;
    if !super::model::public_name(name) {
        return Err(Error::Invalid(
            "外部名は英小文字から始まる英小文字・数字・下線の63文字以内です".into(),
        ));
    }
    validate_definition(&input.kind, &input.definition).map_err(Error::Invalid)?;
    check_connection(conn, &input.kind, input.definition.connection_id, false).await?;
    let id = sqlx::query("INSERT INTO hub_db_resources(name,kind) VALUES(?,?)")
        .bind(name)
        .bind(&input.kind)
        .execute(&mut *conn)
        .await?
        .last_insert_rowid();
    save(conn, id, 1, &input.definition).await?;
    audit(conn, actor, "create", Some(id), None, None, Some(1)).await?;
    get_in(conn, id).await
}

pub async fn create(
    pool: &SqlitePool,
    actor: &str,
    input: CreateResource,
) -> Result<Resource, Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let out = create_in(&mut tx, actor, input).await?;
    tx.commit().await?;
    Ok(out)
}

pub async fn update(
    pool: &SqlitePool,
    actor: &str,
    id: i64,
    generation: i64,
    input: EditResource,
) -> Result<Resource, Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let r = get_in(&mut tx, id).await?;
    check_generation(&r, generation)?;
    validate_definition(&r.kind, &input.definition).map_err(Error::Invalid)?;
    check_connection(&mut tx, &r.kind, input.definition.connection_id, false).await?;
    save(&mut tx, id, r.draft_version + 1, &input.definition).await?;
    sqlx::query("UPDATE hub_db_resources SET draft=draft+1,generation=generation+1 WHERE id=?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        actor,
        "edit",
        Some(id),
        None,
        Some(generation),
        Some(generation + 1),
    )
    .await?;
    let out = get_in(&mut tx, id).await?;
    tx.commit().await?;
    Ok(out)
}

pub async fn validate(
    pool: &SqlitePool,
    connections: &banto_tags::PlcConnectionService,
    actor: &str,
    id: i64,
    generation: i64,
) -> Result<Resource, Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let r = get_in(&mut tx, id).await?;
    check_generation(&r, generation)?;
    check_connection(&mut tx, &r.kind, r.draft.connection_id, true).await?;
    tx.commit().await?;
    let result = validate_postgres(connections, &r.kind, &r.draft).await;
    finish_validation(pool, actor, id, generation, result).await
}

pub(super) async fn finish_validation(
    pool: &SqlitePool,
    actor: &str,
    id: i64,
    generation: i64,
    result: Result<(), String>,
) -> Result<Resource, Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let r = get_in(&mut tx, id).await?;
    check_generation(&r, generation)?;
    check_connection(&mut tx, &r.kind, r.draft.connection_id, true).await?;
    sqlx::query(
        "UPDATE hub_db_resource_versions SET validated=? WHERE resource_id=? AND version=?",
    )
    .bind(result.is_ok())
    .bind(id)
    .bind(r.draft_version)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE hub_db_resources SET generation=generation+1 WHERE id=?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        actor,
        if result.is_ok() {
            "validate"
        } else {
            "validation_failed"
        },
        Some(id),
        None,
        Some(generation),
        Some(generation + 1),
    )
    .await?;
    let out = get_in(&mut tx, id).await?;
    tx.commit().await?;
    result.map_err(Error::Invalid)?;
    Ok(out)
}

async fn activatable(
    conn: &mut SqliteConnection,
    id: i64,
    generation: i64,
) -> Result<Resource, Error> {
    let r = get_in(conn, id).await?;
    check_generation(&r, generation)?;
    if !r.validated {
        return Err(Error::Conflict);
    }
    check_connection(conn, &r.kind, r.draft.connection_id, true).await?;
    Ok(r)
}

pub async fn activate(
    pool: &SqlitePool,
    actor: &str,
    id: i64,
    generation: i64,
) -> Result<Resource, Error> {
    // 不成立の要求で現行版の読取りを止めない。待機中の変更は取得後にも確かめる。
    let current = {
        let mut tx = pool.begin().await?;
        let r = activatable(&mut tx, id, generation).await?;
        tx.rollback().await?;
        r
    };
    let _switch = super::dataset::switch(&current).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    activatable(&mut tx, id, generation).await?;
    sqlx::query("UPDATE hub_db_resources SET generation=generation+1,active=draft,contract_version=? WHERE id=?")
        .bind(random_hex()?).bind(id).execute(&mut *tx).await?;
    audit(
        &mut tx,
        actor,
        "activate",
        Some(id),
        None,
        Some(generation),
        Some(generation + 1),
    )
    .await?;
    let out = get_in(&mut tx, id).await?;
    tx.commit().await?;
    Ok(out)
}

pub async fn disable(
    pool: &SqlitePool,
    actor: &str,
    id: i64,
    generation: i64,
) -> Result<Resource, Error> {
    let current = get(pool, id).await?;
    check_generation(&current, generation)?;
    if current.active_version.is_none() {
        return Err(Error::Conflict);
    }
    let _switch = super::dataset::switch(&current).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let r = get_in(&mut tx, id).await?;
    check_generation(&r, generation)?;
    if r.active_version.is_none() {
        return Err(Error::Conflict);
    }
    sqlx::query("UPDATE hub_db_resources SET generation=generation+1,active=NULL,contract_version=NULL WHERE id=?").bind(id).execute(&mut *tx).await?;
    audit(
        &mut tx,
        actor,
        "disable",
        Some(id),
        None,
        Some(generation),
        Some(generation + 1),
    )
    .await?;
    let out = get_in(&mut tx, id).await?;
    tx.commit().await?;
    Ok(out)
}

pub async fn delete(pool: &SqlitePool, actor: &str, id: i64, generation: i64) -> Result<(), Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let r = get_in(&mut tx, id).await?;
    check_generation(&r, generation)?;
    if r.active_version.is_some() {
        return Err(Error::Conflict);
    }
    sqlx::query("DELETE FROM hub_db_resources WHERE id=?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        actor,
        "delete",
        Some(id),
        None,
        Some(generation),
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
