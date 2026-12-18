//! 日ごとの控え。日の版・印の中身・全ての版の行を同じ時点で読む。

use banto_tstore::LocalDate;
use sqlx::{Row, Sqlite, Transaction};

use super::{fetch_producers, read_activity, read_day, read_gap, read_record, COLUMNS};
use crate::events::{
    feed, read_clock, DayActivity, DayProducer, EventGap, EventRecord, EventStore, EventStoreError,
};

pub(crate) struct SnapshotRow {
    pub(crate) record: EventRecord,
    pub(crate) is_latest: bool,
}

pub(crate) struct EventSnapshot {
    pub(crate) day: LocalDate,
    pub(crate) activity: DayActivity,
    pub(crate) producers: Vec<DayProducer>,
    pub(crate) gaps: Vec<EventGap>,
    tx: Transaction<'static, Sqlite>,
    after_seq: i64,
}

impl EventStore {
    /// 締める候補。境界の日は含めず、正本に実際にある日だけを古い順に返す。
    pub(crate) async fn archive_days(
        &self,
        cutoff: LocalDate,
    ) -> Result<Vec<(LocalDate, DayActivity)>, EventStoreError> {
        feed::check_day(cutoff)?;
        sqlx::query("SELECT * FROM event_days WHERE day < ? ORDER BY day")
            .bind(cutoff.to_yyyymmdd())
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| Ok((read_day(row, "day")?, read_activity(row)?)))
            .collect()
    }

    /// 候補の列挙後にも書き込みがあるため、印にはここで読み直した版を使う。
    pub(crate) async fn archive_snapshot(
        &self,
        day: LocalDate,
    ) -> Result<Option<EventSnapshot>, EventStoreError> {
        feed::check_day(day)?;
        let key = day.to_yyyymmdd();
        let today = read_clock(self.clock.as_ref())?.today();
        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query("SELECT * FROM event_days WHERE day = ?")
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        let activity = read_activity(&row)?;
        let producers = fetch_producers(&mut tx, &key, &key, today)
            .await?
            .iter()
            .filter_map(|p| p.on(day))
            .collect();
        // 一覧の件数制限は印に適用しない。前日以前に始まった欠けも含める。
        let gaps = sqlx::query(
            "SELECT * FROM event_gaps WHERE first_day <= ? AND last_day >= ? \
             ORDER BY first_day, gap_id",
        )
        .bind(&key)
        .bind(&key)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(read_gap)
        .collect::<Result<_, _>>()?;
        Ok(Some(EventSnapshot {
            day,
            activity,
            producers,
            gaps,
            tx,
            after_seq: 0,
        }))
    }
}

impl EventSnapshot {
    /// 取消も含む全ての版を seq 順に読み、末尾では空を返す。
    pub(crate) async fn next_chunk(&mut self) -> Result<Vec<SnapshotRow>, EventStoreError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS}, NOT EXISTS (SELECT 1 FROM events n WHERE n.replaces_seq = e.seq) AS is_latest \
             FROM events e WHERE e.day = ? AND e.seq > ? ORDER BY e.seq LIMIT 8192"
        )))
        .bind(self.day.to_yyyymmdd())
        .bind(self.after_seq)
        .fetch_all(&mut *self.tx)
        .await?
        .into_iter()
        .map(|row| {
            Ok(SnapshotRow {
                record: read_record(&row)?,
                is_latest: row.try_get("is_latest")?,
            })
        })
        .collect::<Result<Vec<_>, EventStoreError>>()?;
        if let Some(last) = rows.last() {
            self.after_seq = last.record.seq;
        }
        Ok(rows)
    }
}
