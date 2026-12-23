//! 完成版の追記と H2 への通知（#1232 段 4b）。
//! 手動操作の actor（不変の UID）・理由と欠測の有無は完成版と一緒に固定する。
//! 操作経路も含む監査ログは段 4d の REST・Tauri 共通の操作層で記録する。
//! 完成版には定義への FK を張らない。定義を消した後も過去の版を開ける。

use crate::reports::{field_error, not_found, storage, REVISION_CONFLICT_MESSAGE};
use crate::revision::revision_conflict_error;
use banto_core::BantoError;
use banto_historian::events::{EventBody, EventCategory, EventStore, NewEvent, LOCAL_PRODUCER};
use banto_tsquery::{SourceChange, UsedSources};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{sqlite::SqliteRow, Row, SqliteConnection, SqlitePool};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalKey {
    pub report_id: i64,
    pub kind: String,
    pub period: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalSnapshot {
    pub key: FinalKey,
    pub revision: i64,
    pub definition_revision: i64,
    pub definition: Value,
    pub table: Value,
    pub sources: UsedSources,
    pub from_ms: i64,
    pub to_ms: i64,
    pub utc_offset_ms: i64,
    pub created_at_ms: i64,
    pub actor: String,
    pub reason: Option<String>,
    pub automatic: bool,
    pub missing: bool,
    pub xlsx_filename: Option<String>,
    pub xlsx_error: Option<String>,
    pub changed_at_ms: Option<i64>,
    pub changes: Vec<SourceChange>,
    /// 計算に使った 1 日の始まりの設定の版（#1628）。[`append`] が今の版と照合するだけで、保存しない。
    /// 保存済みの版を読んだものは `None` で、そのままでは追記できない。
    #[serde(skip)]
    pub day_start_version: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinalSummary {
    pub key: FinalKey,
    pub revision: i64,
    pub definition_revision: i64,
    pub created_at_ms: i64,
    pub changed_at_ms: Option<i64>,
    pub missing: bool,
}

fn json_error(err: serde_json::Error) -> BantoError {
    BantoError::Storage(format!("帳票の完成版の JSON を処理できません: {err}"))
}

fn key(row: &SqliteRow) -> Result<FinalKey, sqlx::Error> {
    Ok(FinalKey {
        report_id: row.try_get("report_id")?,
        kind: row.try_get("kind")?,
        period: row.try_get("period")?,
    })
}

fn summary(row: &SqliteRow) -> Result<FinalSummary, sqlx::Error> {
    Ok(FinalSummary {
        key: key(row)?,
        revision: row.try_get("revision")?,
        definition_revision: row.try_get("definition_revision")?,
        created_at_ms: row.try_get("created_at_ms")?,
        changed_at_ms: row.try_get("at_ms")?,
        missing: row.try_get("missing")?,
    })
}

/// 各期間の最新版だけ。計算結果や元の JSON は一覧に読み込まない。
pub async fn list(
    pool: &SqlitePool,
    report_id: i64,
    limit: i64,
    offset: i64,
) -> Result<Vec<FinalSummary>, BantoError> {
    sqlx::query(
        "SELECT f.report_id, f.kind, f.period, f.revision, f.definition_revision,
                f.created_at_ms, f.missing, n.at_ms
         FROM report_finals f LEFT JOIN report_final_notices n USING (report_id,kind,period,revision)
         WHERE f.report_id=? AND f.revision=(
             SELECT max(revision) FROM report_finals
             WHERE report_id=f.report_id AND kind=f.kind AND period=f.period)
         ORDER BY f.period DESC, f.kind LIMIT ? OFFSET ?")
        .bind(report_id).bind(limit.clamp(1,100)).bind(offset.max(0))
        .fetch_all(pool).await.map_err(storage)?.iter().map(summary).collect::<Result<_,_>>().map_err(storage)
}

pub async fn latest(pool: &SqlitePool, k: &FinalKey) -> Result<Option<FinalSnapshot>, BantoError> {
    read(pool, k, None).await
}

pub async fn get(
    pool: &SqlitePool,
    k: &FinalKey,
    revision: i64,
) -> Result<Option<FinalSnapshot>, BantoError> {
    read(pool, k, Some(revision)).await
}

async fn read(
    pool: &SqlitePool,
    k: &FinalKey,
    revision: Option<i64>,
) -> Result<Option<FinalSnapshot>, BantoError> {
    let Some(row) = sqlx::query(
        "SELECT f.*, n.at_ms, n.changes_json FROM report_finals f
         LEFT JOIN report_final_notices n USING (report_id,kind,period,revision)
         WHERE f.report_id=? AND f.kind=? AND f.period=? AND (? IS NULL OR f.revision=?)
         ORDER BY f.revision DESC LIMIT 1",
    )
    .bind(k.report_id)
    .bind(&k.kind)
    .bind(&k.period)
    .bind(revision)
    .bind(revision)
    .fetch_optional(pool)
    .await
    .map_err(storage)?
    else {
        return Ok(None);
    };
    let s = summary(&row).map_err(storage)?;
    let changes: Option<&str> = row.try_get("changes_json").map_err(storage)?;
    Ok(Some(FinalSnapshot {
        key: s.key,
        revision: s.revision,
        definition_revision: s.definition_revision,
        created_at_ms: s.created_at_ms,
        missing: s.missing,
        changed_at_ms: s.changed_at_ms,
        from_ms: row.try_get("from_ms").map_err(storage)?,
        to_ms: row.try_get("to_ms").map_err(storage)?,
        utc_offset_ms: row.try_get("utc_offset_ms").map_err(storage)?,
        actor: row.try_get("actor").map_err(storage)?,
        reason: row.try_get("reason").map_err(storage)?,
        automatic: row.try_get("automatic").map_err(storage)?,
        xlsx_filename: row.try_get("xlsx_filename").map_err(storage)?,
        xlsx_error: row.try_get("xlsx_error").map_err(storage)?,
        definition: serde_json::from_str(row.try_get("definition_json").map_err(storage)?)
            .map_err(json_error)?,
        table: serde_json::from_str(row.try_get("table_json").map_err(storage)?)
            .map_err(json_error)?,
        sources: serde_json::from_str(row.try_get("sources_json").map_err(storage)?)
            .map_err(json_error)?,
        changes: changes
            .map(serde_json::from_str)
            .transpose()
            .map_err(json_error)?
            .unwrap_or_default(),
        day_start_version: None,
    }))
}

fn invalid(field: &str, message: &str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![field_error(field, message)],
    }
}

/// 計算中に削除・変更があり得るので、書き込みロックの内側で改めて確かめる。
async fn check_definition(
    conn: &mut SqliteConnection,
    k: &FinalKey,
    revision: i64,
    automatic: bool,
    to_ms: i64,
) -> Result<(), BantoError> {
    let current: Option<(String, i64, bool, i64)> = sqlx::query_as(
        "SELECT kind, revision, enabled, unixepoch(created_at)*1000 FROM reports WHERE id=?",
    )
    .bind(k.report_id)
    .fetch_optional(conn)
    .await
    .map_err(storage)?;
    let Some((kind, current, enabled, created)) = current else {
        return Err(not_found(k.report_id));
    };
    if current != revision || kind != k.kind {
        return Err(revision_conflict_error(REVISION_CONFLICT_MESSAGE));
    }
    if automatic && (!enabled || created >= to_ms) {
        return Err(invalid("period", "この期間は自動作成の対象外です"));
    }
    Ok(())
}

/// 初回は expected_revision=0。追記以外で完成版を変更しない。
pub(super) async fn append(
    pool: &SqlitePool,
    s: &FinalSnapshot,
    expected_revision: i64,
) -> Result<(), BantoError> {
    if expected_revision < 0
        || expected_revision.checked_add(1) != Some(s.revision)
        || s.changed_at_ms.is_some()
        || !s.changes.is_empty()
    {
        return Err(invalid("revision", "完成版の版が正しくありません"));
    }
    let definition = serde_json::to_string(&s.definition).map_err(json_error)?;
    let table = serde_json::to_string(&s.table).map_err(json_error)?;
    let sources = serde_json::to_string(&s.sources).map_err(json_error)?;
    let k = &s.key;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    check_definition(&mut tx, k, s.definition_revision, s.automatic, s.to_ms).await?;
    let previous: Option<(i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT revision, from_ms, to_ms, utc_offset_ms FROM report_finals
         WHERE report_id=? AND kind=? AND period=? ORDER BY revision DESC LIMIT 1",
    )
    .bind(k.report_id)
    .bind(&k.kind)
    .bind(&k.period)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage)?;
    if previous.map_or(0, |p| p.0) != expected_revision {
        return Err(revision_conflict_error(
            "完成版が更新されました。読み直してください。",
        ));
    }
    // 期間の両端が同じでも途中の区切りが違いうるので、版で比べる（設計書 §3.3）。
    let day_start_version: Option<i64> =
        sqlx::query_scalar("SELECT version FROM report_day_start_version")
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?;
    if day_start_version.is_none() || day_start_version != s.day_start_version {
        return Err(revision_conflict_error(
            "1 日の始まりの設定が変わりました。完成状況をもう一度確認してください。",
        ));
    }
    if previous.is_some_and(|(_, from, to, offset)| {
        (from, to, offset) != (s.from_ms, s.to_ms, s.utc_offset_ms)
    }) {
        return Err(invalid(
            "period",
            "前の完成版と期間が違うため作り直せません",
        ));
    }
    sqlx::query(
        "INSERT INTO report_finals
         (report_id,kind,period,revision,definition_revision,from_ms,to_ms,utc_offset_ms,
          created_at_ms,actor,reason,automatic,missing,xlsx_filename,definition_json,table_json,sources_json)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
         .bind(k.report_id).bind(&k.kind).bind(&k.period).bind(s.revision)
         .bind(s.definition_revision).bind(s.from_ms).bind(s.to_ms).bind(s.utc_offset_ms)
         .bind(s.created_at_ms).bind(&s.actor).bind(&s.reason).bind(s.automatic).bind(s.missing)
         .bind(&s.xlsx_filename).bind(definition).bind(table).bind(sources)
         .execute(&mut *tx).await.map_err(storage)?;
    crate::reports::print::on_final(&mut tx, k, s.revision).await?;
    tx.commit().await.map_err(storage)
}

/// 最新版の最初の違いだけを記録する。作り直しに追い越された調査結果は捨てる。
pub(super) async fn mark_changed(
    pool: &SqlitePool,
    k: &FinalKey,
    revision: i64,
    at_ms: i64,
    changes: &[SourceChange],
) -> Result<bool, BantoError> {
    if changes.is_empty() || revision <= 0 {
        return Ok(false);
    }
    let reasons = serde_json::to_string(changes).map_err(json_error)?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    let inserted = enqueue(
        &mut tx,
        k,
        revision,
        at_ms,
        "完成版の元のデータが変わりました",
        Some(&reasons),
    )
    .await?;
    if inserted && revision == 1 {
        crate::reports::print::cancel_period(&mut tx, k).await?;
    }
    tx.commit().await.map_err(storage)?;
    Ok(inserted)
}

/// 7 日の判定は呼び出し側。すでに完成した期間や送信済みの期間には足さない。
pub(super) async fn overdue(
    pool: &SqlitePool,
    k: &FinalKey,
    definition_revision: i64,
    to_ms: i64,
    at_ms: i64,
    reason: &str,
) -> Result<bool, BantoError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
    check_definition(&mut tx, k, definition_revision, true, to_ms).await?;
    let inserted = enqueue(
        &mut tx,
        k,
        0,
        at_ms,
        &format!("7 日たっても完成できません: {reason}"),
        None,
    )
    .await?;
    tx.commit().await.map_err(storage)?;
    Ok(inserted)
}

async fn enqueue(
    conn: &mut SqliteConnection,
    k: &FinalKey,
    revision: i64,
    at_ms: i64,
    message: &str,
    changes: Option<&str>,
) -> Result<bool, BantoError> {
    let result = sqlx::query(
        "INSERT INTO report_final_notices
         (report_id,kind,period,revision,at_ms,message,changes_json)
         SELECT ?,?,?,?,?,?,? WHERE ?=(
             SELECT coalesce(max(revision),0) FROM report_finals
             WHERE report_id=? AND kind=? AND period=?)
         ON CONFLICT(report_id,kind,period,revision) DO NOTHING",
    )
    .bind(k.report_id)
    .bind(&k.kind)
    .bind(&k.period)
    .bind(revision)
    .bind(at_ms)
    .bind(format!(
        "帳票 #{} {} {}: {message}",
        k.report_id, k.kind, k.period
    ))
    .bind(changes)
    .bind(revision)
    .bind(k.report_id)
    .bind(&k.kind)
    .bind(&k.period)
    .execute(conn)
    .await
    .map_err(storage)?;
    Ok(result.rows_affected() != 0)
}

/// H2 の commit と送信済みの記録の間に停止しても、同じ ID と同じ内容で再送できる。
/// 送信済みの行も印・重複防止のため消さない。H2 を待つ間は設定 DB をロックしない。
pub async fn dispatch(pool: &SqlitePool, store: &EventStore) -> Result<u64, BantoError> {
    dispatch_while(pool, store, || true).await
}

/// 停止要求は 100 件ごとの送信済み記録を終えたところで受け、残りは次の起動に回す。
pub(in crate::reports) async fn dispatch_while(
    pool: &SqlitePool,
    store: &EventStore,
    should_continue: impl Fn() -> bool,
) -> Result<u64, BantoError> {
    let mut sent = 0;
    // VACUUM で振り直され得る rowid ではなく、送信済みの更新と同じ複合キーで続きを読む。
    let mut cursor = (0_i64, String::new(), String::new(), 0_i64);
    let mut rejected = false;
    while should_continue() {
        let rows = sqlx::query(
            "SELECT report_id,kind,period,revision,at_ms,message
             FROM report_final_notices WHERE sent=0 AND (report_id,kind,period,revision)>(?,?,?,?)
             ORDER BY report_id,kind,period,revision LIMIT 100",
        )
        .bind(cursor.0)
        .bind(&cursor.1)
        .bind(&cursor.2)
        .bind(cursor.3)
        .fetch_all(pool)
        .await
        .map_err(storage)?;
        if rows.is_empty() {
            break;
        }
        let mut events = Vec::with_capacity(rows.len());
        for row in &rows {
            let k = key(row).map_err(storage)?;
            let revision: i64 = row.try_get("revision").map_err(storage)?;
            let kind = if revision == 0 {
                "report_overdue"
            } else {
                "report_source_changed"
            };
            let mut body = EventBody::new(
                EventCategory::Report,
                kind,
                row.try_get("at_ms").map_err(storage)?,
            );
            body.text = Some(row.try_get("message").map_err(storage)?);
            body.payload = Some(
                json!({"reportId":k.report_id,"kind":k.kind,"period":k.period,"revision":revision}),
            );
            events.push(NewEvent {
                producer: LOCAL_PRODUCER.into(),
                producer_event_id: format!(
                    "report:{}:{}:{}:{revision}",
                    k.report_id, k.kind, k.period
                ),
                body,
            });
            cursor = (k.report_id, k.kind, k.period, revision);
        }
        let results = store
            .append(&events)
            .await
            .map_err(|e| BantoError::Storage(format!("帳票の出来事を記録できません: {e}")))?;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(storage)?;
        for (row, result) in rows.iter().zip(results) {
            if result.is_err() {
                rejected = true;
                continue;
            }
            let k = key(row).map_err(storage)?;
            sent += sqlx::query(
                "UPDATE report_final_notices SET sent=1
                WHERE report_id=? AND kind=? AND period=? AND revision=? AND sent=0",
            )
            .bind(k.report_id)
            .bind(k.kind)
            .bind(k.period)
            .bind(row.try_get::<i64, _>("revision").map_err(storage)?)
            .execute(&mut *tx)
            .await
            .map_err(storage)?
            .rows_affected();
        }
        tx.commit().await.map_err(storage)?;
    }
    if rejected {
        return Err(BantoError::Storage(
            "帳票の出来事の一部が拒否されました".into(),
        ));
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{
        test_support::{fixture, fixture_on, valid_payload, Fixture},
        ReportService,
    };
    use crate::revision::is_revision_conflict;
    use banto_historian::events::{EventFilter, EventOrder};
    use banto_tsquery::{ChangeReason, SourceRead};
    use banto_tstore::{DataPlace, ManualClock};
    use std::sync::Arc;

    const T0: i64 = 1_797_552_000_000;

    async fn snapshot(f: &Fixture) -> FinalSnapshot {
        let report = ReportService::new(f.pool.clone())
            .create(&valid_payload(f, "日報"))
            .await
            .unwrap();
        sqlx::query("UPDATE reports SET created_at='2020-01-01 00:00:00' WHERE id=?")
            .bind(report.id)
            .execute(&f.pool)
            .await
            .unwrap();
        FinalSnapshot {
            key: FinalKey {
                report_id: report.id,
                kind: "daily".into(),
                period: "2026-12-17".into(),
            },
            revision: 1,
            definition_revision: report.revision,
            definition: json!(report),
            table: json!({"value":1.23456,"notes":["注記"]}),
            sources: UsedSources::default(),
            from_ms: T0 - 86_400_000,
            to_ms: T0,
            utc_offset_ms: 0,
            created_at_ms: T0 + 100,
            actor: "system".into(),
            reason: None,
            automatic: true,
            missing: false,
            xlsx_filename: None,
            xlsx_error: None,
            changed_at_ms: None,
            changes: vec![],
            day_start_version: Some(0),
        }
    }

    #[tokio::test]
    async fn unrounded_cell_and_tail_values_survive_storage_bit_for_bit() {
        let f = fixture().await;
        let mut s = snapshot(&f).await;
        let integral = 9_100_000_000_000.025_f64;
        let average = 1.0_f64 / 11.0;
        s.table = json!({"pages": [{"items": [{
            "cells": [{"value": integral}],
            "tail": {"avg": {"value": average}}
        }]}]});
        append(&f.pool, &s, 0).await.unwrap();

        let stored = get(&f.pool, &s.key, 1).await.unwrap().unwrap();
        let item = &stored.table["pages"][0]["items"][0];
        assert_eq!(
            [
                item["cells"][0]["value"].as_f64().unwrap().to_bits(),
                item["tail"]["avg"]["value"].as_f64().unwrap().to_bits(),
            ],
            [integral.to_bits(), average.to_bits()]
        );
    }

    #[tokio::test]
    async fn concurrent_first_version_and_rebuild_leave_immutable_history_even_after_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let pool = SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(dir.path().join("joined.sqlite3"))
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::migrate!("../../apps/chronogazer/core/migrations-joiner-sqlite")
            .run(&pool)
            .await
            .unwrap();
        banto_tags::migrate(&pool).await.unwrap();
        let f = fixture_on(pool.clone()).await;
        let first = snapshot(&f).await;
        let k = &first.key;
        let (a, b) = tokio::join!(append(&pool, &first, 0), append(&pool, &first, 0));
        assert!(matches!((&a, &b), (Ok(()), Err(_)) | (Err(_), Ok(()))));
        assert!(is_revision_conflict(&a.and(b).unwrap_err()));
        let mut second = FinalSnapshot {
            revision: 2,
            automatic: false,
            actor: "uid-123".into(),
            reason: Some("点検中の欠測を確認".into()),
            missing: true,
            table: json!({"value":null}),
            ..first.clone()
        };
        second.from_ms += 1;
        assert!(append(&pool, &second, 1).await.is_err());
        second.from_ms = first.from_ms;
        append(&pool, &second, 1).await.unwrap();
        assert!(is_revision_conflict(
            &append(&pool, &second, 1).await.unwrap_err()
        ));
        let service = ReportService::new(pool.clone());
        service.delete(k.report_id).await.unwrap();
        let replacement = service.create(&valid_payload(&f, "日報")).await.unwrap();
        assert_ne!(replacement.id, k.report_id);
        assert!(matches!(
            append(&pool, &first, 0).await,
            Err(BantoError::NotFound { .. })
        ));
        // 1 日の始まりの版は照合だけに使い、保存しない。
        let stored = |s: &FinalSnapshot| FinalSnapshot {
            day_start_version: None,
            ..s.clone()
        };
        assert_eq!(get(&pool, k, 1).await.unwrap(), Some(stored(&first)));
        assert_eq!(latest(&pool, k).await.unwrap(), Some(stored(&second)));
        let rows = list(&pool, k.report_id, 10, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].revision, 2);
        assert!(rows[0].missing);
        assert!(list(&pool, k.report_id, 10, 1).await.unwrap().is_empty());
        pool.close().await;
    }

    #[tokio::test]
    async fn definition_is_rechecked_and_manual_reason_is_mandatory() {
        let f = fixture().await;
        let pool = &f.pool;
        let mut s = snapshot(&f).await;
        let k = &s.key;
        sqlx::query("UPDATE reports SET revision=2,enabled=0 WHERE id=?")
            .bind(k.report_id)
            .execute(pool)
            .await
            .unwrap();
        assert!(is_revision_conflict(
            &append(pool, &s, 0).await.unwrap_err()
        ));
        s.definition_revision = 2;
        assert!(append(pool, &s, 0).await.is_err());
        assert!(overdue(pool, k, 2, T0, T0 + 1, "欠測").await.is_err());
        sqlx::query("UPDATE reports SET enabled=1,created_at=datetime(?, 'unixepoch') WHERE id=?")
            .bind(T0 / 1000)
            .bind(k.report_id)
            .execute(pool)
            .await
            .unwrap();
        assert!(append(pool, &s, 0).await.is_err());
        s.automatic = false;
        s.missing = true;
        assert!(append(pool, &s, 0).await.is_err());
        assert!(latest(pool, k).await.unwrap().is_none());
        s.reason = Some("欠測を確認".into());
        append(pool, &s, 0).await.unwrap();
    }

    #[tokio::test]
    async fn stopped_delivery_leaves_the_next_batch_pending() {
        let f = fixture().await;
        sqlx::query(
            "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<101)
             INSERT INTO report_final_notices(report_id,kind,period,revision,at_ms,message)
             SELECT n,'daily','2026-12-17',0,?,'未完成' FROM ids",
        )
        .bind(T0)
        .execute(&f.pool)
        .await
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let store = EventStore::open(
            &DataPlace::Path(temp.path().into()),
            Arc::new(ManualClock::new(T0, 0)),
            "test",
        )
        .await
        .unwrap();
        let first = std::cell::Cell::new(true);
        assert_eq!(
            dispatch_while(&f.pool, &store, || first.replace(false))
                .await
                .unwrap(),
            100
        );
        assert_eq!(dispatch(&f.pool, &store).await.unwrap(), 1);
        assert_eq!(dispatch(&f.pool, &store).await.unwrap(), 0);
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn durable_notices_keep_the_first_detection_and_retry_after_h2_commit() {
        let f = fixture().await;
        let pool = &f.pool;
        let s = snapshot(&f).await;
        let k = &s.key;
        let at = T0 + 7 * 86_400_000;
        assert!(overdue(pool, k, 1, T0, at, "記録なし").await.unwrap());
        assert!(!overdue(pool, k, 1, T0, at + 1, "別の理由").await.unwrap());
        append(pool, &s, 0).await.unwrap();
        assert!(!overdue(pool, k, 1, T0, at + 2, "締め残し").await.unwrap());
        let changes = vec![SourceChange {
            start_ms: s.from_ms,
            end_ms: s.to_ms,
            name: "追加".into(),
            file_id: None,
            reason: ChangeReason::Added {
                current: SourceRead::Unreadable,
            },
        }];
        assert!(!mark_changed(pool, k, 2, at + 3, &changes).await.unwrap());
        assert!(mark_changed(pool, k, 1, at + 4, &changes).await.unwrap());
        assert!(!mark_changed(pool, k, 1, at + 5, &changes).await.unwrap());
        let saved = latest(pool, k).await.unwrap().unwrap();
        assert_eq!(saved.changed_at_ms, Some(at + 4));
        assert_eq!(saved.changes, changes);
        let temp = tempfile::tempdir().unwrap();
        let store = EventStore::open(
            &DataPlace::Path(temp.path().into()),
            Arc::new(ManualClock::new(at + 10, 0)),
            "test",
        )
        .await
        .unwrap();
        assert_eq!(dispatch(pool, &store).await.unwrap(), 2);
        assert_eq!(dispatch(pool, &store).await.unwrap(), 0);
        // H2 への記録直後、送信済みの更新前に停止した状態を再現する。
        sqlx::query("UPDATE report_final_notices SET sent=0")
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(dispatch(pool, &store).await.unwrap(), 2);
        let page = store
            .read_events(
                &EventFilter {
                    categories: vec![EventCategory::Report],
                    ..Default::default()
                },
                EventOrder::NewestFirst,
                10,
                None,
            )
            .await
            .unwrap();
        assert_eq!(page.events.len(), 2);
        assert_eq!(page.events[0].kind, "report_source_changed");
        assert_eq!(page.events[1].kind, "report_overdue");
        assert!(page.events[1].text.as_deref().unwrap().contains("記録なし"));
        assert_eq!(latest(pool, k).await.unwrap(), Some(saved));
        store.close().await.unwrap();
    }

    #[tokio::test]
    async fn print_first_only_once_and_never_retry_after_claim() {
        use crate::reports::print;
        let f = fixture().await;
        let pool = &f.pool;
        let mut s = snapshot(&f).await;
        let id = s.key.report_id;
        append(pool, &s, 0).await.unwrap();
        assert!(print::configure(pool, id, Some(" ")).await.is_err());
        assert!(print::configure(pool, -1, Some("A")).await.is_err());
        print::configure(pool, id, Some("A")).await.unwrap();
        assert!(print::overview(pool).await.unwrap().jobs.is_empty());

        s.key.period = "2026-12-18".into();
        s.automatic = false;
        s.reason = Some("点検".into());
        append(pool, &s, 0).await.unwrap();
        print::configure(pool, id, Some("A")).await.unwrap();
        assert!(print::claim(pool, "B").await.unwrap().is_none());
        let (a, b) = tokio::join!(print::claim(pool, "A"), print::claim(pool, "A"));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.is_some(), b.is_some());
        let c = a.or(b).unwrap();
        assert_eq!(c.job.state, "processing");
        assert_eq!(c.job.period, s.key.period);
        assert!(print::finish(pool, c.job.id, "invalid", true)
            .await
            .is_err());
        print::configure(pool, id, None).await.unwrap();
        let overview = print::overview(pool).await.unwrap();
        assert!(overview.settings.is_empty());
        assert!(!serde_json::to_string(&overview).unwrap().contains(&c.token));
        print::finish(pool, c.job.id, &c.token, false)
            .await
            .unwrap();
        assert!(print::finish(pool, c.job.id, &c.token, true).await.is_err());
        assert_eq!(print::overview(pool).await.unwrap().jobs[0].state, "failed");
        assert!(print::claim(pool, "A").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cancel_waiting_print_when_invalidated() {
        use crate::reports::print;
        let f = fixture().await;
        let pool = &f.pool;
        let mut s = snapshot(&f).await;
        let id = s.key.report_id;
        print::configure(pool, id, Some("A")).await.unwrap();
        append(pool, &s, 0).await.unwrap();
        let second = FinalSnapshot {
            revision: 2,
            automatic: false,
            reason: Some("訂正".into()),
            ..s.clone()
        };
        append(pool, &second, 1).await.unwrap();
        assert!(print::claim(pool, "A").await.unwrap().is_none());
        s.key.period = "2026-12-18".into();
        append(pool, &s, 0).await.unwrap();
        let changes = [SourceChange {
            start_ms: s.from_ms,
            end_ms: s.to_ms,
            name: "追加".into(),
            file_id: None,
            reason: ChangeReason::Added {
                current: SourceRead::Unreadable,
            },
        }];
        assert!(mark_changed(pool, &s.key, 1, T0 + 500, &changes)
            .await
            .unwrap());
        assert!(print::claim(pool, "A").await.unwrap().is_none());
        s.key.period = "2026-12-19".into();
        append(pool, &s, 0).await.unwrap();
        print::configure(pool, id, Some("B")).await.unwrap();
        s.key.period = "2026-12-20".into();
        append(pool, &s, 0).await.unwrap();
        ReportService::new(pool.clone()).delete(id).await.unwrap();
        let overview = print::overview(pool).await.unwrap();
        assert!(overview.settings.is_empty());
        assert_eq!(overview.jobs.len(), 4);
        assert!(overview.jobs.iter().all(|j| j.state == "cancelled"));
    }
}
