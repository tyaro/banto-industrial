use super::{audit, random_hex, Error};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::collections::HashSet;
use utoipa::ToSchema;

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grant {
    pub resource_id: i64,
    pub contract_version: String,
    pub operations: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueKey {
    pub name: String,
    pub expires_at: String,
    pub grants: Vec<Grant>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Key {
    pub id: i64,
    pub name: String,
    pub expires_at: String,
    pub revoked: bool,
    pub grants: Vec<Grant>,
}

// 意図せずログに残さないよう Debug を実装しない。
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IssuedKey {
    pub key: Key,
    pub secret: String,
}

#[derive(sqlx::FromRow)]
struct KeyRow {
    id: i64,
    name: String,
    expires_at: i64,
    revoked: bool,
    grants: String,
}
impl KeyRow {
    fn key(self) -> Result<Key, Error> {
        Ok(Key {
            id: self.id,
            name: self.name,
            expires_at: DateTime::from_timestamp_millis(self.expires_at)
                .ok_or(Error::Storage)?
                .to_rfc3339(),
            revoked: self.revoked,
            grants: serde_json::from_str(&self.grants).map_err(|_| Error::Storage)?,
        })
    }
}

pub async fn list_keys(pool: &SqlitePool) -> Result<Vec<Key>, Error> {
    sqlx::query_as::<_, KeyRow>(
        "SELECT id,name,expires_at,revoked,grants FROM hub_db_keys ORDER BY id",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(KeyRow::key)
    .collect()
}

fn allowed(kind: &str, op: &str) -> bool {
    matches!(
        (kind, op),
        ("dataset", "schema" | "rows") | ("command", "schema" | "execute")
    )
}

pub async fn issue(pool: &SqlitePool, actor: &str, input: IssueKey) -> Result<IssuedKey, Error> {
    if input.name.trim().is_empty()
        || input.name.chars().any(char::is_control)
        || input.grants.is_empty()
    {
        return Err(Error::Invalid("キー名と許可を指定してください".into()));
    }
    let expiry = DateTime::parse_from_rfc3339(&input.expires_at)
        .map_err(|_| Error::Invalid("期限をタイムゾーン付きで指定してください".into()))?
        .timestamp_millis();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut ids = HashSet::new();
    for g in &input.grants {
        let kind:String=sqlx::query_scalar("SELECT kind FROM hub_db_resources WHERE id=? AND active IS NOT NULL AND contract_version=?")
            .bind(g.resource_id).bind(&g.contract_version).fetch_optional(&mut *tx).await?.ok_or(Error::Conflict)?;
        let mut ops = HashSet::new();
        if !ids.insert(g.resource_id)
            || g.operations.is_empty()
            || !g
                .operations
                .iter()
                .all(|op| allowed(&kind, op) && ops.insert(op))
        {
            return Err(Error::Invalid(
                "許可する資源と操作、重複を確認してください".into(),
            ));
        }
    }
    if expiry <= Utc::now().timestamp_millis() {
        return Err(Error::Invalid(
            "有効期限は未来の日時を指定してください".into(),
        ));
    }
    let secret = format!("bdb_{}", random_hex()?);
    let key = sqlx::query_as::<_, KeyRow>(
        "INSERT INTO hub_db_keys(name,secret_hash,expires_at,grants)
       VALUES(?,?,?,?) RETURNING id,name,expires_at,revoked,grants",
    )
    .bind(input.name)
    .bind(Sha256::digest(secret.as_bytes()).to_vec())
    .bind(expiry)
    .bind(serde_json::to_string(&input.grants).map_err(|_| Error::Storage)?)
    .fetch_one(&mut *tx)
    .await?
    .key()?;
    audit(&mut tx, actor, "issue", None, Some(key.id), None, None).await?;
    tx.commit().await?;
    Ok(IssuedKey { key, secret })
}

pub async fn revoke(pool: &SqlitePool, actor: &str, id: i64) -> Result<(), Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if sqlx::query("UPDATE hub_db_keys SET revoked=1 WHERE id=? AND revoked=0")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 0
    {
        return Err(Error::NotFound);
    }
    audit(&mut tx, actor, "revoke", None, Some(id), None, None).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthorizationError {
    Unauthorized,
    Forbidden,
    ContractChanged,
    Storage,
}

#[derive(Debug)]
pub struct Access {
    pub key_id: i64,
    pub resource_id: i64,
    pub contract_version: String,
}

/// 受付時と実行枠取得後に呼ぶ。現在の許可を確認するまで要求版の違いを開示しない。
pub async fn authorize(
    pool: &SqlitePool,
    secret: &str,
    name: &str,
    operation: &str,
    requested_version: Option<&str>,
) -> Result<Access, AuthorizationError> {
    use AuthorizationError::*;
    if secret.len() != 68 || !secret.starts_with("bdb_") {
        return Err(Unauthorized);
    }
    let (key_id, raw, expiry, id, version, kind) = sqlx::query_as::<
        _,
        (
            i64,
            String,
            i64,
            Option<i64>,
            Option<String>,
            Option<String>,
        ),
    >(
        "SELECT k.id,k.grants,k.expires_at,r.id,r.contract_version,r.kind FROM hub_db_keys k
        LEFT JOIN hub_db_resources r ON r.name=? AND r.active IS NOT NULL
        WHERE k.secret_hash=? AND k.revoked=0",
    )
    .bind(name)
    .bind(Sha256::digest(secret.as_bytes()).to_vec())
    .fetch_optional(pool)
    .await
    .map_err(|_| Storage)?
    .ok_or(Unauthorized)?;
    if expiry <= Utc::now().timestamp_millis() {
        return Err(Unauthorized);
    }
    let (Some(resource_id), Some(contract_version), Some(kind)) = (id, version, kind) else {
        return Err(Forbidden);
    };
    let grants: Vec<Grant> = serde_json::from_str(&raw).map_err(|_| Storage)?;
    if !allowed(&kind, operation)
        || !grants.iter().any(|g| {
            g.resource_id == resource_id
                && g.contract_version == contract_version
                && g.operations.iter().any(|op| op == operation)
        })
    {
        return Err(Forbidden);
    }
    if operation != "schema" && requested_version != Some(contract_version.as_str()) {
        return Err(ContractChanged);
    }
    Ok(Access {
        key_id,
        resource_id,
        contract_version,
    })
}
