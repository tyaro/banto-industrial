//! 記録計の側のタグごとの積算の設定（#1306 段 2b ②、2026-12-06 オーナー決定。
//! docs/chronogazer/historian-archive-design.md §5「段 2b の規則」）。
//!
//! ヒストリアンの集計（`banto-tarchive`）は設定に依らない統計だけを持ち、積算の
//! 見方は読み手がこの設定を当てて決める。設定は自分の DB の
//! `recorder_tag_integration`（`migrations-sqlite/0111_recorder_tag_integration.sql`）に持つ。
//! しきい値（`recorder_tag_settings`、[`crate::tag_thresholds`]）とは**別の表・別の版**
//! （しきい値の PUT は全項目置換で、行を共有すると古い画面の保存が巻き込み合うため）。
//!
//! - `kind`: [`KIND_NONE`]（積算しない）| [`KIND_RATE`]（率を時間で積算する。
//!   `rateUnit` が要る）| [`KIND_RING_COUNTER`]（PLC のリングカウンタ。減ったら 1 周
//!   したとみなす。`ringSize` が要る）。
//! - **収集には影響しない**。読むのは将来の集計の読み出しだけ（収集の開始はこの表を
//!   読まない）。
//! - **既定は設定なし**。行が無いタグは `kind: "none"`・版 0。
//! - **検証はこのモジュールの [`validate_integration_for`] 1 か所**（REST・Tauri 共通。
//!   のちの MCP もここを通す）: 対象タグの存在、文字列・bool（`bit`/`bool`）タグには
//!   付けない、`kind` の語、`ringSize`（リングカウンタのとき有限で 0 より大きい。
//!   それ以外では指定しない）、`rateUnit`（率のとき必須。それ以外では指定しない）。
//! - **更新は全項目置換**。`expectedRevision` が今の版と違えば
//!   `{kind:"validation", field_errors:[{field:"expectedRevision"}]}` で拒否する
//!   （`crate::revision`。REST は `409`）。行が無いタグの版は **0**。省略した更新は
//!   版を確かめない。
//! - 「タグの確認 → 版の確認 → 検証 → 書き込み」は `BEGIN IMMEDIATE` の中で行う
//!   （docs/implementation-checklist.md §5）。`kind: "none"` で保存しても行は残して
//!   版を進める（消して作り直すと版が 0 に戻り、古い画面の保存が通るため）。
//! - タグの削除と一緒に消す（[`delete_for_tag_on`]。呼ぶのは
//!   `DisplayGroupService::delete_tag_unless_referenced` のトランザクション）。
//!
//! - **型の変更との整合**（owner review P2）: 積算の設定のあるタグの型を string・bool へ
//!   変える更新は [`ensure_type_change_allowed`] で断る（REST・MCP・Tauri 共通の
//!   `update_tag_checked` が呼ぶ）。ただしこれは banto-tags の更新と**同じ
//!   トランザクションではない**ので、すり抜けや旧い行が残りうる。**集計の読み手は
//!   必ず [`effective_for`] を通し、型に合わない設定は当てない**（段 2b ③）。
//!
//! ## 点の指し方
//!
//! タグ ID（`tags.id`）。FK は張らない（0111 の注記）。

use banto_core::{BantoError, FieldError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{SqliteConnection, SqlitePool};

use crate::revision::revision_conflict_error;

/// 監査の `resource`（REST・Tauri 共通）。
pub const AUDIT_RESOURCE: &str = "tag_integration";

/// 版の食い違いの案内（画面にそのまま出る）。
pub const REVISION_CONFLICT_MESSAGE: &str = "他の人（または別の画面）がこのタグの積算の設定を先に更新しました。再読み込みしてから、もう一度編集して保存してください。";

/// 積算しない（既定）。
pub const KIND_NONE: &str = "none";
/// 率（例: m³/h）を時間で積算する。
pub const KIND_RATE: &str = "rate";
/// PLC のリングカウンタ（減ったら 1 周）。
pub const KIND_RING_COUNTER: &str = "ringCounter";

/// 率の単位: 毎秒。
pub const RATE_PER_SECOND: &str = "perSecond";
/// 率の単位: 毎分。
pub const RATE_PER_MINUTE: &str = "perMinute";
/// 率の単位: 毎時。
pub const RATE_PER_HOUR: &str = "perHour";

/// 1 つのタグの積算の設定（読み取りの応答）。`revision` は楽観ロックの版で、行が
/// 無い（一度も設定していない）タグは 0。
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct TagIntegration {
    pub tag_id: i64,
    /// `none` | `rate` | `ringCounter`。
    pub kind: String,
    /// リングカウンタの一周の大きさ（記録した値の単位）。`ringCounter` のときだけ。
    pub ring_size: Option<f64>,
    /// `perSecond` | `perMinute` | `perHour`。`rate` のときだけ。
    pub rate_unit: Option<String>,
    pub revision: i64,
}

impl TagIntegration {
    /// 一度も設定していないタグ（行が無い）の形。
    pub fn unset(tag_id: i64) -> Self {
        Self {
            tag_id,
            kind: KIND_NONE.to_string(),
            ring_size: None,
            rate_unit: None,
            revision: 0,
        }
    }
}

/// 更新の本文（全項目置換）。読み取りの応答（[`TagIntegration`]）をそのまま送り
/// 返せる（`tagId`/`revision` は無視し、版は `expectedRevision` で渡す）。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct TagIntegrationPayload {
    /// `none` | `rate` | `ringCounter`。省略は `none`。
    #[serde(default)]
    pub kind: Option<String>,
    /// リングカウンタの一周の大きさ。`ringCounter` のとき必須（有限で 0 より大きい）。
    #[serde(default)]
    pub ring_size: Option<f64>,
    /// `perSecond` | `perMinute` | `perHour`。`rate` のとき必須。
    #[serde(default)]
    pub rate_unit: Option<String>,
    /// 楽観ロック: 編集を始めたときの `revision`（行が無ければ 0）。省略すると
    /// 版を確かめない。
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

/// 更新の結果（監査の `detail` にタグ名を残すため、名前も返す）。
#[derive(Debug, Clone, PartialEq)]
pub struct UpdatedIntegration {
    pub integration: TagIntegration,
    pub tag_name: String,
}

/// 監査の `detail`（REST・Tauri 共通）。
pub fn audit_detail(updated: &UpdatedIntegration) -> Value {
    let t = &updated.integration;
    json!({
        "name": updated.tag_name,
        "kind": t.kind,
        "ringSize": t.ring_size,
        "rateUnit": t.rate_unit,
    })
}

fn storage(err: sqlx::Error) -> BantoError {
    banto_storage::storage_error(err)
}

fn tag_not_found(tag_id: i64) -> BantoError {
    BantoError::NotFound {
        resource: "tags".to_string(),
        id: tag_id.to_string(),
    }
}

fn field_error(field: &str, message: &str) -> FieldError {
    FieldError {
        field: field.to_string(),
        message: message.to_string(),
    }
}

/// bool として集計するタグか（`banto_tarchive::is_bool_data_type` と同じ語。
/// この crate はそれだけのために依存を足さない）。
fn is_bool_data_type(data_type: &str) -> bool {
    matches!(data_type, "bit" | "bool")
}

/// 積算の設定の検証（純関数。DB を見る部分 - タグの存在と型 - は呼び出し側が
/// `data_type` を渡す）。誤りはすべて `field_errors` に並べる。
///
/// `kind` が `none`（省略を含む）のときは `ringSize`・`rateUnit` を指定できない。
/// 文字列・bool タグは `none` 以外にできない。
pub fn validate_integration_for(
    data_type: &str,
    payload: &TagIntegrationPayload,
) -> Result<(), BantoError> {
    let kind = payload.kind.as_deref().unwrap_or(KIND_NONE);
    let mut errors = Vec::new();
    if !matches!(kind, KIND_NONE | KIND_RATE | KIND_RING_COUNTER) {
        errors.push(field_error(
            "kind",
            "none・rate・ringCounter のどれかにしてください",
        ));
    } else if kind != KIND_NONE {
        if data_type == banto_tags::STRING_DATA_TYPE {
            errors.push(field_error("kind", "string 型では積算を設定できません"));
        } else if is_bool_data_type(data_type) {
            errors.push(field_error("kind", "bool 型では積算を設定できません"));
        }
    }
    let ring_ok = kind == KIND_RING_COUNTER;
    match payload.ring_size {
        Some(v) if ring_ok && !(v.is_finite() && v > 0.0) => errors.push(field_error(
            "ringSize",
            "0 より大きい有限の数値を入力してください",
        )),
        Some(_) if matches!(kind, KIND_NONE | KIND_RATE) => errors.push(field_error(
            "ringSize",
            "ringCounter 以外では ringSize を指定できません",
        )),
        None if ring_ok => errors.push(field_error(
            "ringSize",
            "ringCounter では ringSize が必要です",
        )),
        _ => {}
    }
    match payload.rate_unit.as_deref() {
        Some(unit)
            if kind == KIND_RATE
                && !matches!(unit, RATE_PER_SECOND | RATE_PER_MINUTE | RATE_PER_HOUR) =>
        {
            errors.push(field_error(
                "rateUnit",
                "perSecond・perMinute・perHour のどれかにしてください",
            ))
        }
        Some(_) if matches!(kind, KIND_NONE | KIND_RING_COUNTER) => errors.push(field_error(
            "rateUnit",
            "rate 以外では rateUnit を指定できません",
        )),
        None if kind == KIND_RATE => {
            errors.push(field_error("rateUnit", "rate では rateUnit が必要です"))
        }
        _ => {}
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(BantoError::Validation {
            field_errors: errors,
        })
    }
}

/// 集計の読み手が実際に当てる積算の見方（[`effective_for`] の結果）。
#[derive(Debug, Clone, PartialEq)]
pub enum EffectiveIntegration {
    /// 率を時間で積算する。
    Rate { unit: String },
    /// リングカウンタ（減ったら 1 周したとみなす）。
    RingCounter { ring_size: f64 },
}

/// 保存されている設定を、**今のタグの型**に当てられるときだけ返す（純関数）。
/// 集計の読み出し（段 2b ③）は設定をこの関数越しにだけ使い、string・bool の型や、
/// 値が `kind` に合わない行（型の変更のすり抜け・手編集）は積算しない（`None`）。
/// `kind: "none"` も `None`。検証は [`validate_integration_for`] と同じ規則。
pub fn effective_for(
    data_type: &str,
    integration: &TagIntegration,
) -> Option<EffectiveIntegration> {
    let payload = TagIntegrationPayload {
        kind: Some(integration.kind.clone()),
        ring_size: integration.ring_size,
        rate_unit: integration.rate_unit.clone(),
        ..Default::default()
    };
    validate_integration_for(data_type, &payload).ok()?;
    match integration.kind.as_str() {
        KIND_RATE => Some(EffectiveIntegration::Rate {
            unit: integration.rate_unit.clone()?,
        }),
        KIND_RING_COUNTER => Some(EffectiveIntegration::RingCounter {
            ring_size: integration.ring_size?,
        }),
        _ => None,
    }
}

/// タグの型の変更の前の確認: 積算の設定（`none` 以外）があるタグを string・bool へ
/// 変える更新は、`dataType` の誤りで断る。**best-effort**（banto-tags の更新と同じ
/// トランザクションではない）なので、読み手側の [`effective_for`] が最後の守り。
pub async fn ensure_type_change_allowed(
    pool: &SqlitePool,
    tag_id: i64,
    new_data_type: &str,
) -> Result<(), BantoError> {
    if new_data_type != banto_tags::STRING_DATA_TYPE && !is_bool_data_type(new_data_type) {
        return Ok(());
    }
    let kind: Option<(String,)> =
        sqlx::query_as("SELECT kind FROM recorder_tag_integration WHERE tag_id = ?")
            .bind(tag_id)
            .fetch_optional(pool)
            .await
            .map_err(storage)?;
    match kind {
        Some((kind,)) if kind != KIND_NONE => Err(BantoError::Validation {
            field_errors: vec![field_error(
                "dataType",
                "このタグには積算の設定があります。積算を「なし」にしてから型を変えてください",
            )],
        }),
        _ => Ok(()),
    }
}

/// `recorder_tag_integration` を [`TagIntegration`] の形で読む SELECT。
macro_rules! select_integration {
    ($tail:literal) => {
        concat!(
            "SELECT tag_id, kind, ring_size, rate_unit, revision \
             FROM recorder_tag_integration",
            $tail
        )
    };
}

pub(crate) async fn row_on(
    conn: &mut SqliteConnection,
    tag_id: i64,
) -> Result<Option<TagIntegration>, BantoError> {
    sqlx::query_as::<_, TagIntegration>(select_integration!(" WHERE tag_id = ?"))
        .bind(tag_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(storage)
}

/// タグの名前とデータ型（存在の確認を兼ねる）。
async fn tag_on(
    conn: &mut SqliteConnection,
    tag_id: i64,
) -> Result<Option<(String, String)>, BantoError> {
    sqlx::query_as::<_, (String, String)>("SELECT name, data_type FROM tags WHERE id = ?")
        .bind(tag_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(storage)
}

/// タグの削除と一緒に、そのタグの積算の設定の行を消す。タグの削除と**同じ
/// トランザクション**の中で呼ぶ（`DisplayGroupService::delete_tag_unless_referenced`）。
pub(crate) async fn delete_for_tag_on(
    conn: &mut SqliteConnection,
    tag_id: i64,
) -> Result<(), BantoError> {
    sqlx::query("DELETE FROM recorder_tag_integration WHERE tag_id = ?")
        .bind(tag_id)
        .execute(&mut *conn)
        .await
        .map_err(storage)?;
    Ok(())
}

/// 積算の設定のサービス（REST・Tauri 共通）。`Clone` で同じ pool を共有する。
#[derive(Clone)]
pub struct TagIntegrationService {
    pool: SqlitePool,
}

impl TagIntegrationService {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 設定のあるタグ（行のあるタグ）の一覧（タグ ID 順）。
    pub async fn list(&self) -> Result<Vec<TagIntegration>, BantoError> {
        sqlx::query_as::<_, TagIntegration>(select_integration!(" ORDER BY tag_id"))
            .fetch_all(&self.pool)
            .await
            .map_err(storage)
    }

    /// 1 つのタグの設定。タグが無ければ `NotFound`、行が無ければ
    /// [`TagIntegration::unset`]（版 0）。
    pub async fn get(&self, tag_id: i64) -> Result<TagIntegration, BantoError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        if tag_on(&mut tx, tag_id).await?.is_none() {
            return Err(tag_not_found(tag_id));
        }
        let row = row_on(&mut tx, tag_id).await?;
        tx.commit().await.map_err(storage)?;
        Ok(row.unwrap_or_else(|| TagIntegration::unset(tag_id)))
    }

    /// 全項目の置き換え（モジュール doc）。「タグの確認 → 版の確認 → 検証 →
    /// 書き込み」を 1 つの `BEGIN IMMEDIATE` の中で行う。
    pub async fn update(
        &self,
        tag_id: i64,
        payload: &TagIntegrationPayload,
    ) -> Result<UpdatedIntegration, BantoError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage)?;
        let Some((tag_name, data_type)) = tag_on(&mut tx, tag_id).await? else {
            return Err(tag_not_found(tag_id));
        };
        let current = row_on(&mut tx, tag_id).await?.map_or(0, |row| row.revision);
        if let Some(expected) = payload.expected_revision {
            if expected != current {
                return Err(revision_conflict_error(REVISION_CONFLICT_MESSAGE));
            }
        }
        validate_integration_for(&data_type, payload)?;
        let kind = payload.kind.as_deref().unwrap_or(KIND_NONE);
        sqlx::query(
            "INSERT INTO recorder_tag_integration \
             (tag_id, kind, ring_size, rate_unit) VALUES (?, ?, ?, ?) \
             ON CONFLICT(tag_id) DO UPDATE SET \
             kind = excluded.kind, ring_size = excluded.ring_size, \
             rate_unit = excluded.rate_unit, \
             revision = revision + 1, updated_at = datetime('now')",
        )
        .bind(tag_id)
        .bind(kind)
        .bind(payload.ring_size)
        .bind(payload.rate_unit.as_deref())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
        let integration = row_on(&mut tx, tag_id)
            .await?
            .ok_or_else(|| BantoError::Storage("積算の設定の行を書けませんでした".to_string()))?;
        tx.commit().await.map_err(storage)?;
        Ok(UpdatedIntegration {
            integration,
            tag_name,
        })
    }
}

#[cfg(test)]
mod tests;
