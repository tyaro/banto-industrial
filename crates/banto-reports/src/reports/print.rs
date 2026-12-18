//! 自動印刷は初版の保存と同時に予約する。送信の途中で接続が切れても
//! 既に印刷されている可能性があるので、引き取った仕事は待ちに戻さない。
use super::{field_error, finals::storage::FinalKey, not_found, storage};
use banto_core::BantoError;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{SqliteConnection, SqlitePool};

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Setting {
    pub report_id: i64,
    pub printer: String,
}

#[derive(Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: i64,
    pub report_id: i64,
    pub kind: String,
    pub period: String,
    pub revision: i64,
    pub printer: String,
    pub state: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct Overview {
    pub settings: Vec<Setting>,
    pub jobs: Vec<Job>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Claim {
    pub job: Job,
    pub token: String,
}

pub async fn overview(pool: &SqlitePool) -> Result<Overview, BantoError> {
    let mut tx = pool.begin().await.map_err(storage)?;
    let settings =
        sqlx::query_as("SELECT report_id, printer FROM report_print_settings ORDER BY report_id")
            .fetch_all(&mut *tx)
            .await
            .map_err(storage)?;
    let jobs = sqlx::query_as(
        "SELECT id,report_id,kind,period,revision,printer,state,updated_at_ms
         FROM report_print_jobs ORDER BY updated_at_ms DESC,id DESC LIMIT 100",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(storage)?;
    tx.commit().await.map_err(storage)?;
    Ok(Overview { settings, jobs })
}

fn validate(printer: &str) -> Result<(), BantoError> {
    if printer.is_empty()
        || printer.trim() != printer
        || printer.chars().any(char::is_control)
        || printer.chars().count() > 255
    {
        return Err(BantoError::Validation {
            field_errors: vec![field_error(
                "printer",
                "前後に空白を含めずプリンター名を1〜255文字で指定してください",
            )],
        });
    }
    Ok(())
}

pub async fn configure(
    pool: &SqlitePool,
    report_id: i64,
    printer: Option<&str>,
) -> Result<(), BantoError> {
    if let Some(name) = printer {
        validate(name)?;
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let current: Option<String> = sqlx::query_scalar(
        "SELECT printer FROM reports LEFT JOIN report_print_settings ON report_id=reports.id WHERE reports.id=?",
    ).bind(report_id).fetch_optional(&mut *tx).await.map_err(storage)?.ok_or_else(|| not_found(report_id))?;
    if current.as_deref() != printer {
        disable(&mut tx, report_id).await?;
        if let Some(name) = printer {
            sqlx::query("INSERT INTO report_print_settings(report_id,printer) VALUES (?,?)")
                .bind(report_id)
                .bind(name)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
    }
    tx.commit().await.map_err(storage)
}

pub(super) async fn disable(conn: &mut SqliteConnection, report_id: i64) -> Result<(), BantoError> {
    sqlx::query("UPDATE report_print_jobs SET state='cancelled',updated_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
                 WHERE report_id=? AND state='queued'")
        .bind(report_id).execute(&mut *conn).await.map_err(storage)?;
    sqlx::query("DELETE FROM report_print_settings WHERE report_id=?")
        .bind(report_id)
        .execute(conn)
        .await
        .map_err(storage)?;
    Ok(())
}

pub(super) async fn cancel_period(
    conn: &mut SqliteConnection,
    key: &FinalKey,
) -> Result<(), BantoError> {
    sqlx::query("UPDATE report_print_jobs SET state='cancelled',updated_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
                 WHERE report_id=? AND kind=? AND period=? AND state='queued'")
        .bind(key.report_id).bind(&key.kind).bind(&key.period).execute(conn).await.map_err(storage)?;
    Ok(())
}

pub(super) async fn on_final(
    conn: &mut SqliteConnection,
    key: &FinalKey,
    revision: i64,
) -> Result<(), BantoError> {
    if revision != 1 {
        return cancel_period(conn, key).await;
    }
    sqlx::query(
        "INSERT INTO report_print_jobs(report_id,kind,period,revision,printer,state,updated_at_ms)
         SELECT report_id,?,?,1,printer,'queued',CAST(unixepoch('subsec')*1000 AS INTEGER)
         FROM report_print_settings WHERE report_id=?",
    )
    .bind(&key.kind)
    .bind(&key.period)
    .bind(key.report_id)
    .execute(conn)
    .await
    .map_err(storage)?;
    Ok(())
}

pub async fn claim(pool: &SqlitePool, printer: &str) -> Result<Option<Claim>, BantoError> {
    validate(printer)?;
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| BantoError::Other(e.to_string()))?;
    let token = format!("{:032x}", u128::from_be_bytes(nonce));
    let job = sqlx::query_as(
        "UPDATE report_print_jobs SET state='processing',token_digest=?,updated_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
         WHERE id=(SELECT id FROM report_print_jobs WHERE printer=? AND state='queued' ORDER BY id LIMIT 1)
         RETURNING id,report_id,kind,period,revision,printer,state,updated_at_ms",
    ).bind(Sha256::digest(token.as_bytes()).to_vec()).bind(printer)
        .fetch_optional(pool).await.map_err(storage)?;
    Ok(job.map(|job| Claim { job, token }))
}

pub async fn finish(
    pool: &SqlitePool,
    id: i64,
    token: &str,
    submitted: bool,
) -> Result<(), BantoError> {
    let result = sqlx::query(
        "UPDATE report_print_jobs SET state=?,token_digest=NULL,updated_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
         WHERE id=? AND state='processing' AND token_digest=?",
    ).bind(if submitted { "submitted" } else { "failed" }).bind(id)
        .bind(Sha256::digest(token.as_bytes()).to_vec()).execute(pool).await.map_err(storage)?;
    if result.rows_affected() != 1 {
        return Err(BantoError::Validation {
            field_errors: vec![field_error("job", "この印刷の結果は登録できません")],
        });
    }
    Ok(())
}
