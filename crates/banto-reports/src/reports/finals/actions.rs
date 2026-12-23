//! 完成版の画面・REST・Tauri で共有する形式。元ファイルや認証主体の内部 ID は返さない。
use super::*;
use crate::reports::{storage as db_error, KIND_DAILY, KIND_MONTHLY, KIND_YEARLY};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;

#[derive(Clone, Debug, Default, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FinalFilter {
    pub report_id: Option<i64>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}
#[derive(Clone, Debug, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FinalTarget {
    pub report_id: i64,
    pub kind: String,
    pub period: String,
}
impl FinalTarget {
    fn key(self) -> Result<FinalKey, BantoError> {
        match self.kind.as_str() {
            KIND_DAILY => {
                compute::parse_report_date(&self.period)?;
            }
            KIND_MONTHLY => {
                compute::parse_report_month(&self.period)?;
            }
            KIND_YEARLY => {
                compute::parse_report_year(&self.period)?;
            }
            _ => return Err(invalid("kind", "帳票の種類が正しくありません。")),
        }
        Ok(FinalKey {
            report_id: self.report_id,
            kind: self.kind,
            period: self.period,
        })
    }
}
#[derive(Clone, Debug, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompleteRequest {
    pub report_id: i64,
    pub kind: String,
    pub period: String,
    pub expected_revision: i64,
    pub expected_definition_revision: i64,
    pub reason: String,
    pub accept_missing: bool,
    /// 完成状況の確認時に返された集計結果の識別子。
    pub confirmation_id: String,
}
#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FinalRow {
    pub report_id: i64,
    pub kind: String,
    pub period: String,
    pub name: String,
    /// 0 は未完成の通知。そのとき createdAtMs は初回の通知時刻。
    pub revision: i64,
    pub definition_revision: i64,
    pub created_at_ms: i64,
    pub changed_at_ms: Option<i64>,
    pub missing: bool,
    pub automatic: bool,
    pub message: Option<String>,
    /// 出力済みのときだけ、データフォルダからの相対名。
    pub xlsx_path: Option<String>,
    /// 未出力で前回の試行が失敗した場合の案内。
    pub xlsx_error: Option<String>,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FinalDetail {
    pub row: FinalRow,
    #[schema(value_type = Report)]
    pub definition: Value,
    #[schema(value_type = Object)]
    pub table: Value,
    pub changes: Vec<String>,
    pub reason: Option<String>,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct FinalStatus {
    pub definition_revision: i64,
    pub revision: i64,
    pub can_complete: bool,
    pub confirmation_id: Option<String>,
    pub missing_fields: Vec<String>,
    pub missing: bool,
    pub message: String,
}

/// 過去の版は定義削除後も対象。期限超過の通知は同じ種類・期間が未完成の間だけ出す。
pub async fn list(pool: &SqlitePool, filter: FinalFilter) -> Result<Vec<FinalRow>, BantoError> {
    let rows = sqlx::query(
        "SELECT f.report_id,f.kind,f.period,json_extract(f.definition_json,'$.name') AS name,
 f.revision,f.definition_revision,f.created_at_ms,n.at_ms AS changed_at_ms,
 f.missing,f.automatic,n.message,f.xlsx_filename,f.xlsx_error
 FROM report_finals f LEFT JOIN report_final_notices n USING(report_id,kind,period,revision)
 WHERE (?1 IS NULL OR f.report_id=?1)
 AND f.revision=(SELECT max(revision) FROM report_finals
 WHERE report_id=f.report_id AND kind=f.kind AND period=f.period)
 UNION ALL
 SELECT n.report_id,n.kind,n.period,r.name,0,r.revision,n.at_ms,NULL,0,0,n.message,NULL,NULL
 FROM report_final_notices n JOIN reports r ON r.id=n.report_id AND r.kind=n.kind
 WHERE n.revision=0 AND (?1 IS NULL OR n.report_id=?1)
 AND NOT EXISTS (SELECT 1 FROM report_finals f
 WHERE f.report_id=n.report_id AND f.kind=n.kind AND f.period=n.period)
 ORDER BY created_at_ms DESC,report_id,kind,period DESC LIMIT ?2 OFFSET ?3",
    )
    .bind(filter.report_id)
    .bind(filter.limit.unwrap_or(50).clamp(1, 100))
    .bind(filter.offset.unwrap_or(0).max(0))
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    rows.into_iter()
        .map(|row| {
            Ok(FinalRow {
                report_id: row.try_get("report_id")?,
                kind: row.try_get("kind")?,
                period: row.try_get("period")?,
                name: row.try_get("name")?,
                revision: row.try_get("revision")?,
                definition_revision: row.try_get("definition_revision")?,
                created_at_ms: row.try_get("created_at_ms")?,
                changed_at_ms: row.try_get("changed_at_ms")?,
                missing: row.try_get("missing")?,
                automatic: row.try_get("automatic")?,
                message: row.try_get("message")?,
                xlsx_path: row.try_get("xlsx_filename")?,
                xlsx_error: row.try_get("xlsx_error")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(db_error)
}

fn summary(s: &FinalSnapshot) -> FinalRow {
    FinalRow {
        report_id: s.key.report_id,
        kind: s.key.kind.clone(),
        period: s.key.period.clone(),
        name: s.definition["name"].as_str().unwrap_or_default().to_owned(),
        revision: s.revision,
        definition_revision: s.definition_revision,
        created_at_ms: s.created_at_ms,
        changed_at_ms: s.changed_at_ms,
        missing: s.missing,
        automatic: s.automatic,
        xlsx_path: s.xlsx_filename.clone(),
        xlsx_error: s.xlsx_error.clone(),
        message: s
            .changed_at_ms
            .map(|_| "完成版の元のデータが変わりました。".to_owned()),
    }
}
pub(super) async fn load(
    pool: &SqlitePool,
    target: FinalTarget,
    revision: i64,
) -> Result<FinalSnapshot, BantoError> {
    if revision < 1 {
        return Err(invalid("revision", "版は 1 以上で指定してください。"));
    }
    let key = target.key()?;
    storage::get(pool, &key, revision)
        .await?
        .ok_or_else(|| BantoError::NotFound {
            resource: "report_finals".into(),
            id: format!("{}:{}:{revision}", key.report_id, key.period),
        })
}

pub async fn get(
    pool: &SqlitePool,
    target: FinalTarget,
    revision: i64,
) -> Result<FinalDetail, BantoError> {
    let s = load(pool, target, revision).await?;
    let changes = s
        .changes
        .iter()
        .map(|c| match c.reason {
            ChangeReason::Added { .. } => "期間に新しい元が加わりました。",
            ChangeReason::Vanished { .. } => "以前の元が見つかりません。",
            ChangeReason::Unreadable { .. } => "元を読み取れません。",
            ChangeReason::NowReadable { .. } => "元を再び読み取れるようになりました。",
            ChangeReason::NowTstore { .. } => "元の締め直しが必要です。",
            ChangeReason::VersionChanged { .. } => "元のデータの版が変わりました。",
            ChangeReason::GenerationChanged { .. } => "締め直しで世代が変わりました。",
            ChangeReason::GroupsChanged { .. } => "対象の収集グループが変わりました。",
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect();
    Ok(FinalDetail {
        row: summary(&s),
        definition: s.definition,
        table: s.table,
        reason: s.reason,
        changes,
    })
}

impl FinalService<'_> {
    pub async fn status(&self, target: FinalTarget, now: i64) -> Result<FinalStatus, BantoError> {
        let key = target.key()?;
        let report = ReportService::new(self.pool.clone())
            .get(key.report_id)
            .await?;
        if report.kind != key.kind {
            return Err(invalid(
                "kind",
                "帳票の種類が変わりました。読み直してください。",
            ));
        }
        let old = storage::latest(self.pool, &key).await?;
        let starts = DayStarts::load(self.pool).await?;
        let mut confirmation = None;
        let mut missing_fields = Vec::new();
        let (can_complete, missing, message) = match self
            .assess(&starts, &report, &key.period, now, old.as_ref(), true)
            .await
        {
            Ok(Ok(c)) => {
                confirmation = Some(confirmation_id(&c)?);
                missing_fields = c.missing_fields;
                let message = if c.missing {
                    PendingReason::NoRecord.message()
                } else {
                    "締めを確認しました。"
                };
                (true, c.missing, message.to_owned())
            }
            Ok(Err(reason)) => (false, false, reason.message().to_owned()),
            Err(BantoError::Validation { field_errors }) => (
                false,
                false,
                field_errors
                    .into_iter()
                    .map(|e| e.message)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            Err(e) => return Err(e),
        };
        Ok(FinalStatus {
            definition_revision: report.revision,
            revision: old.map_or(0, |s| s.revision),
            can_complete,
            confirmation_id: confirmation,
            missing_fields,
            missing,
            message,
        })
    }
}

/// 長い読み出しの時間制限を抜けてから保存する。成功後に再読込の失敗で結果を失わない。
pub async fn commit(pool: &SqlitePool, s: FinalSnapshot) -> Result<FinalRow, BantoError> {
    storage::append(pool, &s, s.revision - 1).await?;
    Ok(summary(&s))
}
