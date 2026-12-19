use super::DatasetError;
use sqlx::SqlitePool;
use std::time::Instant;

/// 要求 ID は hub_db_audit.id。引数・検索結果や外部エラーの文字列は渡さない。
pub(in crate::db_resources) struct Audit<'a> {
    pool: &'a SqlitePool,
    action: &'static str,
    start: Instant,
    id: Option<i64>,
    pub key_id: Option<i64>,
    pub resource_id: Option<i64>,
    pub version: Option<String>,
    pub correlation: Option<String>,
    pub count: Option<i64>,
}

impl<'a> Audit<'a> {
    pub fn new(pool: &'a SqlitePool, action: &'static str) -> Self {
        Self {
            pool,
            action,
            start: Instant::now(),
            id: None,
            key_id: None,
            resource_id: None,
            version: None,
            correlation: None,
            count: None,
        }
    }

    /// 受付検査に合格したら、外部 DB の実行枠を取る前に確定する。
    pub async fn pending(&mut self) -> Result<(), DatasetError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // 応答前に切断されて完了処理に届かなかった読取りも、次の受付で中断にする。
        sqlx::query("UPDATE hub_db_audit SET result='interrupted', reason='expired' WHERE category='dataset' AND result='pending' AND at<datetime('now','-1 minute')")
            .execute(&mut *tx).await?;
        let id=sqlx::query("INSERT INTO hub_db_audit(category,actor,action,key_id,resource_id,contract_version,correlation_id,result)
            VALUES ('dataset','db_key',?,?,?,?,?,'pending')")
            .bind(self.action).bind(self.key_id).bind(self.resource_id).bind(&self.version).bind(&self.correlation)
            .execute(&mut *tx).await?.last_insert_rowid();
        tx.commit().await?;
        self.id = Some(id);
        Ok(())
    }

    pub async fn finish<T>(self, result: Result<T, DatasetError>) -> Result<T, DatasetError> {
        let elapsed = self.start.elapsed().as_millis() as i64;
        let reason = result.as_ref().err().map(|e| e.code());
        if let Some(id) = self.id {
            let changed = sqlx::query(
                "UPDATE hub_db_audit SET result=?,reason=?,elapsed_ms=?,row_count=?
                WHERE id=? AND category='dataset' AND result='pending'",
            )
            .bind(if result.is_ok() { "success" } else { "failed" })
            .bind(reason)
            .bind(elapsed)
            .bind(self.count)
            .bind(id)
            .execute(self.pool)
            .await?
            .rows_affected();
            if changed != 1 {
                return Err(DatasetError::Storage);
            }
        } else {
            // 認証・入力拒否で元のエラーを監査障害によって上書きしない。
            let _=sqlx::query("INSERT INTO hub_db_audit(category,actor,action,key_id,resource_id,contract_version,correlation_id,result,reason,elapsed_ms)
             VALUES ('dataset','db_key',?,?,?,?,?,'rejected',?,?)")
                .bind(self.action).bind(self.key_id).bind(self.resource_id).bind(&self.version).bind(&self.correlation)
                .bind(reason).bind(elapsed).execute(self.pool).await;
        }
        result
    }
}

pub(crate) async fn dataset_rejected(
    pool: &SqlitePool,
    action: &str,
    reason: &str,
) -> Result<(), DatasetError> {
    sqlx::query(
        "INSERT INTO hub_db_audit(category,actor,action,result,reason)
        VALUES('dataset','anonymous',?,'rejected',?)",
    )
    .bind(action)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}
