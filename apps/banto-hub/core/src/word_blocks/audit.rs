//! 既存の hub_write_audit で 1 要求を追跡する。送信直前に未確認分を先に記録し、
//! 分割ごとの応答が保存できた場合だけ次の送信を許す。値配列は受け取らない。
use super::{Error, Resolved};
use sqlx::{SqliteConnection, SqlitePool};

#[derive(Clone, Debug)]
pub(crate) struct Audit {
    pool: SqlitePool,
    id: i64,
}

#[allow(clippy::too_many_arguments)] // 監査に残す識別情報と要求範囲だけを受け、値配列は渡さない。
pub(crate) async fn begin(
    pool: &SqlitePool,
    key_id: i64,
    name: &str,
    block: Option<&Resolved>,
    offset: u32,
    count: u32,
    correlation: Option<&str>,
    operator: Option<&str>,
) -> Result<Audit, Error> {
    let detail = serde_json::json!({
        "kind":"wordBlock","blockId":block.map(|b|b.id),"connectionId":block.map(|b|b.connection_id),
        "connection":block.map(|b|&b.block.connection),"address":block.map(|b|&b.block.address),
        "offset":offset,"wordCount":count,"confirmedWords":0,"unknownWords":0,
        "rejectedWords":0,"unsentWords":count,"result":"pending"
    });
    let id=sqlx::query_scalar("INSERT INTO hub_write_audit(channel,api_key_id,api_key_name_snapshot,
        api_key_prefix_snapshot,tag_id,external_name_snapshot,action,result,detail,correlation_id,operator_claim,word_pending)
        SELECT 'rest',id,name,prefix,0,?,'write','failed',?,?,?,1 FROM api_keys WHERE id=? RETURNING id")
        .bind(name).bind(detail.to_string()).bind(correlation).bind(operator).bind(key_id)
        .fetch_one(pool).await?;
    Ok(Audit {
        pool: pool.clone(),
        id,
    })
}

fn checked(changes: u64) -> Result<(), Error> {
    if changes == 1 {
        Ok(())
    } else {
        Err(Error::Storage)
    }
}

impl Audit {
    pub(crate) async fn sending(&self, n: u32) -> Result<(), Error> {
        if !(1..=960).contains(&n) {
            return Err(Error::Invalid("分割語数が範囲外です".into()));
        }
        let changes=sqlx::query("UPDATE hub_write_audit SET result='uncertain',
            detail=json_set(detail,'$.unknownWords',?1,'$.unsentWords',json_extract(detail,'$.unsentWords')-?1)
            WHERE id=?2 AND word_pending=1 AND json_extract(detail,'$.unknownWords')=0
            AND json_extract(detail,'$.unsentWords')>=?1
            AND EXISTS (SELECT 1 FROM hub_word_blocks b WHERE b.id=json_extract(hub_write_audit.detail,'$.blockId')
                AND b.writable=1 AND b.name=hub_write_audit.external_name_snapshot
                AND json_extract(hub_write_audit.detail,'$.offset')+json_extract(hub_write_audit.detail,'$.wordCount')<=b.word_count)
            AND NOT EXISTS (SELECT 1 FROM hub_write_audit p WHERE p.word_pending=1 AND p.id<>?2
                AND json_extract(p.detail,'$.connectionId')=json_extract(hub_write_audit.detail,'$.connectionId')
                AND (json_extract(p.detail,'$.unknownWords')>0 OR json_extract(p.detail,'$.confirmedWords')>0))")
            .bind(i64::from(n)).bind(self.id).execute(&self.pool).await?;
        checked(changes.rows_affected())
    }

    // Broker の正常応答に対応する一分割だけを確定する。期限で await が中断されても
    // SQLite の更新は完了し得るので、再照合時は同じ範囲の確定済みも受け入れる。
    pub(crate) async fn confirmed(&self, offset: u32, n: u32) -> Result<(), Error> {
        let changes = sqlx::query(
            "UPDATE hub_write_audit SET detail=json_set(detail,'$.unknownWords',0,
            '$.confirmedWords',?3+?1)
            WHERE id=?2 AND word_pending=1 AND ?1 BETWEEN 1 AND 960
            AND json_extract(detail,'$.confirmedWords')=?3 AND json_extract(detail,'$.unknownWords')=?1
            AND json_extract(detail,'$.wordCount')=json_extract(detail,'$.unsentWords')+?3+?1",
        )
        .bind(i64::from(n))
        .bind(self.id)
        .bind(i64::from(offset))
        .execute(&self.pool)
        .await?;
        if changes.rows_affected() == 1 {
            return Ok(());
        }
        sqlx::query("SELECT 1 FROM hub_write_audit WHERE id=?1 AND word_pending=1 AND ?3 BETWEEN 1 AND 960
            AND json_extract(detail,'$.confirmedWords')=?2+?3 AND json_extract(detail,'$.unknownWords')=0
            AND json_extract(detail,'$.wordCount')=json_extract(detail,'$.unsentWords')+?2+?3")
            .bind(self.id).bind(i64::from(offset)).bind(i64::from(n))
            .fetch_one(&self.pool).await?;
        Ok(())
    }

    pub(crate) async fn finish(
        &self,
        result: &str,
        reason: &str,
        rejected: u32,
        unknown: u32,
        expected_confirmed: u32,
    ) -> Result<(), Error> {
        let summary = match result {
            "ok" => "ok",
            "unknown" => "uncertain",
            "partial" | "failed" => "failed",
            _ => return Err(Error::Invalid("不正な書き込み結果です".into())),
        };
        let changes=sqlx::query("UPDATE hub_write_audit SET result=?1,word_pending=0,
            detail=json_set(detail,'$.result',?2,'$.reason',?3,'$.rejectedWords',?4,'$.unknownWords',?5,
                '$.unsentWords',json_extract(detail,'$.wordCount')-json_extract(detail,'$.confirmedWords')-?4-?5)
            WHERE id=?6 AND word_pending=1 AND ?4+?5<=json_extract(detail,'$.unknownWords')
            AND json_extract(detail,'$.confirmedWords')=?7
            AND (?5>0)=(?2='unknown')
            AND (?2<>'ok' OR json_extract(detail,'$.confirmedWords')=json_extract(detail,'$.wordCount'))")
            .bind(summary).bind(result).bind(reason).bind(i64::from(rejected)).bind(i64::from(unknown)).bind(self.id)
            .bind(i64::from(expected_confirmed))
            .execute(&self.pool).await?;
        checked(changes.rows_affected())
    }
}

pub(super) async fn recover(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    // COMMIT 前に落ちた応答は確認済みに繰り上げない。最後の確認が既に確定済みなら成功。
    sqlx::query("UPDATE hub_write_audit SET word_pending=0,
        result=CASE WHEN json_extract(detail,'$.unknownWords')>0 THEN 'uncertain'
                    WHEN json_extract(detail,'$.wordCount')>0 AND json_extract(detail,'$.unsentWords')=0 THEN 'ok'
                    ELSE 'failed' END,
        detail=json_set(detail,'$.reason','restart','$.result',
            CASE WHEN json_extract(detail,'$.unknownWords')>0 THEN 'unknown'
                 WHEN json_extract(detail,'$.wordCount')>0 AND json_extract(detail,'$.unsentWords')=0 THEN 'ok'
                 WHEN json_extract(detail,'$.confirmedWords')>0 THEN 'partial' ELSE 'failed' END)
        WHERE word_pending=1").execute(conn).await?;
    Ok(())
}
