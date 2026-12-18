//! 書き手・外の書き手の履歴・欠け。日の版に効く表なので、書くのはこのモジュールの関数だけ。

use banto_tstore::LocalDate;
use sqlx::sqlite::{SqliteConnection, SqliteRow};
use sqlx::Row;

use super::types::check_time;
use super::{
    write, Appended, EventRejection, EventStore, EventStoreError, FeedCommit, FeedState, GapRange,
    GapReason, NewEvent, NewGap, Now,
};

impl EventStore {
    /// 書き手を使い始める（警報サーバーは履歴ではなく設備ごとに 1 つ）。既に使っていれば名前だけを
    /// 合わせる。やめた書き手なら、やめた日を消して続きとして使う（間の日も有効になる）。
    pub async fn register_producer(
        &self,
        producer: &str,
        label: &str,
    ) -> Result<(), EventStoreError> {
        if producer.is_empty() {
            return Err(EventStoreError::InvalidInput("書き手の id が空です".into()));
        }
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        register(&mut tx, producer, label, now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 書き手を使うのをやめる。今日が最後の日になる（使い始めが先なら、その日）。既にやめていれば
    /// 何もしない。終えた時に、最後の日より後で行のある日の版を進める。
    pub async fn retire_producer(&self, producer: &str) -> Result<(), EventStoreError> {
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        require_producer(&mut tx, producer).await?;
        let retired = sqlx::query(
            "UPDATE event_producers SET last_day = MAX(first_day, ?) \
             WHERE producer = ? AND last_day IS NULL RETURNING last_day",
        )
        .bind(now.today().to_yyyymmdd())
        .bind(producer)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(row) = retired {
            // 時計が先へ飛んで作られた、最後の日より後の行は、有効でなくなる。
            let last_day: String = row.try_get(0)?;
            sqlx::query("UPDATE event_days SET version = version + 1 WHERE day > ?")
                .bind(last_day)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 欠けを残し、範囲の中で行のある日の版を進める（行の無い日は作らない）。全く同じ欠けが既に
    /// 在れば何もしない（送り直しで増やさない）。
    pub async fn write_gap(&self, gap: &NewGap) -> Result<(), EventStoreError> {
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        insert_gap(&mut tx, gap, now).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 収集の待ち行列から捨てた分を、書き手が採番した id 付きで残す。
    /// 違う id なら範囲・件数が同じでも別の欠け。同じ id と内容の送り直しは何もせず、
    /// 同じ id で内容が変わったときは断る。id と内容は書けるまで変えなくてよい。
    pub async fn write_dropped_gap(
        &self,
        loss_id: &str,
        gap: &NewGap,
    ) -> Result<(), EventStoreError> {
        if loss_id.is_empty()
            || gap.reason != GapReason::Dropped
            || !matches!(gap.range, GapRange::Time { .. })
        {
            return Err(EventStoreError::InvalidInput(
                "id 付きの欠けは、空でない id と捨てた出来事の時刻範囲が必要です".into(),
            ));
        }
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        insert_gap_with_id(&mut tx, gap, now, Some(loss_id)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// 書き手の、開いている履歴（引き取りを続きから始めるため）。
    pub async fn open_feed(&self, producer: &str) -> Result<Option<FeedState>, EventStoreError> {
        let mut conn = self.pool.acquire().await?;
        find_open_feed(&mut conn, producer).await
    }

    /// 外の書き手の履歴を始める。同じ履歴が開いていれば、それをそのまま返す（`cursor` は見ない）。
    /// 別の履歴が開いていれば断る（先に [`EventStore::close_feed`]）。
    pub async fn start_feed(
        &self,
        producer: &str,
        history_id: &str,
        cursor: Option<i64>,
    ) -> Result<FeedState, EventStoreError> {
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        require_producer(&mut tx, producer).await?;
        if let Some(open) = find_open_feed(&mut tx, producer).await? {
            if open.history_id == history_id {
                return Ok(open);
            }
            return Err(EventStoreError::AnotherFeedOpen {
                feed_id: open.feed_id,
                history_id: open.history_id,
            });
        }
        let feed = create(&mut tx, producer, history_id, cursor, now).await?;
        tx.commit().await?;
        Ok(feed)
    }

    /// 取った 1 回分（出来事・カーソル・取り終えた日・欠け）を 1 つのトランザクションで確定する。
    ///
    /// 断った出来事の扱いは [`EventStore::append`] と同じで、**残りとカーソルは進む**（1 件のために
    /// 引き取りを止めない）。断った件は、同じトランザクションで 1 件ごとに欠け（`rejected`）として
    /// 残るので、呼ぶ側が別に欠けを書く必要は無い。結果は件ごとに返す。書き手が履歴と違う出来事・欠けや、
    /// 正しくない欠け・カーソル・日は、全部を断る。
    pub async fn advance_feed(
        &self,
        feed_id: i64,
        commit: &FeedCommit,
    ) -> Result<Vec<Result<Appended, EventRejection>>, EventStoreError> {
        self.commit_feed(feed_id, commit, None).await
    }

    /// 履歴を閉じる（相手の履歴が作り直された・使うのをやめた）。最後の 1 回分と欠けも一緒に
    /// 確定する。
    pub async fn close_feed(
        &self,
        feed_id: i64,
        last: &FeedCommit,
        reason: &str,
    ) -> Result<Vec<Result<Appended, EventRejection>>, EventStoreError> {
        self.commit_feed(feed_id, last, Some(reason)).await
    }

    async fn commit_feed(
        &self,
        feed_id: i64,
        commit: &FeedCommit,
        close_reason: Option<&str>,
    ) -> Result<Vec<Result<Appended, EventRejection>>, EventStoreError> {
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        let row =
            sqlx::query("SELECT * FROM event_feeds WHERE feed_id = ? AND closed_at_ms IS NULL")
                .bind(feed_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(EventStoreError::FeedNotOpen(feed_id))?;
        let feed = read_feed(&row)?;
        let results = apply(&mut tx, &feed, commit, close_reason, now).await?;
        tx.commit().await?;
        write::log_conflicts(&commit.events, &results);
        Ok(results)
    }
}

pub(super) async fn create(
    conn: &mut SqliteConnection,
    producer: &str,
    history_id: &str,
    cursor: Option<i64>,
    now: Now,
) -> Result<FeedState, EventStoreError> {
    let row = sqlx::query(
        "INSERT INTO event_feeds (producer, history_id, cursor, started_at_ms) \
             VALUES (?, ?, ?, ?) RETURNING *",
    )
    .bind(producer)
    .bind(history_id)
    .bind(cursor)
    .bind(now.ms)
    .fetch_one(conn)
    .await?;
    read_feed(&row)
}

/// 履歴切替時は旧履歴を閉じ、新履歴を作って最初のページを書くまで同じトランザクションにする。
pub(super) async fn apply(
    conn: &mut SqliteConnection,
    feed: &FeedState,
    commit: &FeedCommit,
    close_reason: Option<&str>,
    now: Now,
) -> Result<Vec<Result<Appended, EventRejection>>, EventStoreError> {
    let events = commit.events.iter().map(|e| &e.producer);
    let gaps = commit.gaps.iter().map(|g| &g.producer);
    if let Some(other) = events.chain(gaps).find(|p| **p != feed.producer) {
        return Err(EventStoreError::InvalidInput(format!(
            "書き手 {other} は、この履歴の書き手（{}）ではありません",
            feed.producer
        )));
    }
    if let (Some(current), Some(given)) = (feed.cursor, commit.cursor) {
        if given < current {
            return Err(EventStoreError::CursorWentBack { current, given });
        }
    }

    let results = write::append_all(conn, &commit.events, now).await?;
    for (event, result) in commit.events.iter().zip(&results) {
        if let Err(rejection) = result {
            insert_rejected_gap(conn, feed, event, rejection, now).await?;
        }
    }
    for gap in &commit.gaps {
        insert_gap(conn, gap, now).await?;
    }
    if let Some(day) = commit.complete_through_day {
        complete_through(conn, feed, day, now).await?;
    }
    sqlx::query(
        "UPDATE event_feeds SET cursor = COALESCE(?1, cursor), close_reason = ?2, \
               page_version = page_version + 1, \
               closed_at_ms = CASE WHEN ?2 IS NULL THEN NULL ELSE ?3 END \
             WHERE feed_id = ?4",
    )
    .bind(commit.cursor)
    .bind(close_reason)
    .bind(now.ms)
    .bind(feed.feed_id)
    .execute(&mut *conn)
    .await?;
    Ok(results)
}

pub(super) async fn producer_exists(
    conn: &mut SqliteConnection,
    producer: &str,
) -> Result<bool, EventStoreError> {
    let found = sqlx::query("SELECT 1 FROM event_producers WHERE producer = ?")
        .bind(producer)
        .fetch_optional(conn)
        .await?;
    Ok(found.is_some())
}

async fn require_producer(
    conn: &mut SqliteConnection,
    producer: &str,
) -> Result<(), EventStoreError> {
    if producer_exists(conn, producer).await? {
        Ok(())
    } else {
        Err(EventRejection::UnknownProducer(producer.into()).into())
    }
}

/// 書き手を足すか、使い直す。新しく有効になる日の版を進める。足すなら今日から。使い直すなら、新しい
/// 使い始めの日（古い使い始めの日と今日の早い方）以降で、古い使い始めの日より前か、やめた日より後の
/// 日。使い始めの日が今日より後なのは、時計が先へ飛んでいたときに登録した場合で、今日に直す。
pub(super) async fn register(
    conn: &mut SqliteConnection,
    producer: &str,
    label: &str,
    now: Now,
) -> Result<(), EventStoreError> {
    let today = now.today().to_yyyymmdd();
    let found = sqlx::query("SELECT first_day, last_day FROM event_producers WHERE producer = ?")
        .bind(producer)
        .fetch_optional(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO event_producers (producer, label, first_day) VALUES (?1, ?2, ?3) \
         ON CONFLICT (producer) DO UPDATE SET label = excluded.label, last_day = NULL, \
           first_day = MIN(first_day, excluded.first_day)",
    )
    .bind(producer)
    .bind(label)
    .bind(&today)
    .execute(&mut *conn)
    .await?;
    let newly_active = match found {
        None => {
            sqlx::query("UPDATE event_days SET version = version + 1 WHERE day >= ?1").bind(&today)
        }
        Some(row) => {
            let old_first: String = row.try_get(0)?;
            let last_day: Option<String> = row.try_get(1)?;
            if last_day.is_none() && old_first <= today {
                return Ok(());
            }
            let new_first = old_first.clone().min(today);
            sqlx::query(
                "UPDATE event_days SET version = version + 1 \
                 WHERE day >= ?1 AND (day < ?2 OR (?3 IS NOT NULL AND day > ?3))",
            )
            .bind(new_first)
            .bind(old_first)
            .bind(last_day)
        }
    };
    newly_active.execute(conn).await?;
    Ok(())
}

/// 欠けを残し、範囲の中で行のある日の版を進める。
pub(super) async fn insert_gap(
    conn: &mut SqliteConnection,
    gap: &NewGap,
    now: Now,
) -> Result<(), EventStoreError> {
    insert_gap_with_id(conn, gap, now, None).await
}

pub(super) async fn insert_gap_with_id(
    conn: &mut SqliteConnection,
    gap: &NewGap,
    now: Now,
    loss_id: Option<&str>,
) -> Result<(), EventStoreError> {
    let invalid = EventStoreError::InvalidInput;
    require_producer(conn, &gap.producer).await?;
    if gap.count.is_some_and(|count| count < 0) {
        return Err(invalid("欠けの件数が負です".into()));
    }
    let (first_day, last_day, seq, ms) = match gap.range {
        GapRange::Time { from_ms, to_ms } => {
            check_time("欠けの始まり", from_ms).map_err(invalid)?;
            check_time("欠けの終わり", to_ms).map_err(invalid)?;
            let (from, to) = (from_ms.min(to_ms), from_ms.max(to_ms));
            (now.day_of(from), now.day_of(to), None, Some((from, to)))
        }
        GapRange::Days {
            first_day,
            last_day,
            seq,
        } => {
            check_day(first_day)?;
            check_day(last_day)?;
            let seq = seq.map(|(a, b)| (a.min(b), a.max(b)));
            (first_day.min(last_day), first_day.max(last_day), seq, None)
        }
    };
    let row = GapRow {
        producer: &gap.producer,
        reason: gap.reason,
        first_day: first_day.to_yyyymmdd(),
        last_day: last_day.to_yyyymmdd(),
        seq,
        ms,
        count: gap.count,
        producer_event_id: loss_id,
        detail: None,
    };
    insert_gap_row(conn, &row, now).await
}

/// 欠けの行（日の範囲は `YYYYMMDD`）。
struct GapRow<'a> {
    producer: &'a str,
    reason: GapReason,
    first_day: String,
    last_day: String,
    seq: Option<(i64, i64)>,
    ms: Option<(i64, i64)>,
    count: Option<i64>,
    producer_event_id: Option<&'a str>,
    detail: Option<&'a str>,
}

/// 書き手の側の id がある欠けが在るか（時刻は、縮めてあれば元の時刻と比べる）。索引
/// `event_gaps_by_event_id` で引く。
pub(super) const GAP_EXISTS_BY_EVENT_ID: &str = "SELECT EXISTS (SELECT 1 FROM event_gaps \
     WHERE producer = ?1 AND producer_event_id = ?2 AND reason = ?3 AND detail IS ?4 \
       AND COALESCE(original_from_ms, from_ms) IS ?5 \
       AND COALESCE(original_to_ms, to_ms) IS ?6)";

/// 全部の列が同じ欠けが在るか。縮めていない行は今の範囲（日・時刻）で、時計に合わせて縮めた行は
/// 元の範囲で比べる（縮めている間に元と同じ欠けを送り直しても 2 行にしない）。縮めた行の仮の範囲とは
/// 同じとみなさない。索引 `event_gaps_by_day`（縮めていない側）と `event_gaps_by_original_day`
/// （縮めた側）で引く。
pub(super) const GAP_EXISTS_BY_ALL: &str = "SELECT EXISTS (SELECT 1 FROM event_gaps \
     WHERE first_day = ?1 AND last_day = ?2 AND producer = ?3 AND reason = ?4 \
       AND from_seq IS ?5 AND to_seq IS ?6 AND from_ms IS ?7 AND to_ms IS ?8 \
       AND missing_count IS ?9 AND producer_event_id IS ?10 AND detail IS ?11 \
       AND original_last_day IS NULL) \
     OR EXISTS (SELECT 1 FROM event_gaps \
     WHERE original_first_day = ?1 AND original_last_day = ?2 AND producer = ?3 AND reason = ?4 \
       AND from_seq IS ?5 AND to_seq IS ?6 AND original_from_ms IS ?7 AND original_to_ms IS ?8 \
       AND missing_count IS ?9 AND producer_event_id IS ?10 AND detail IS ?11 \
       AND original_last_day IS NOT NULL)";

/// 欠けの行を足す。同じ欠けが在れば何も書かず、版も進めない。
///
/// 書き手の側の id がある `rejected` の欠けは、同じ件の送り直しで日の範囲（処理した日・取り終えた日で
/// 決まる）が変わっても 1 行のままにするため、日の範囲と件数を見ず、書き手・理由・id・詳細・出来事の
/// 時刻だけで同じかを決める。初めに書いた範囲が残る。id 付きの `dropped` は書き手・id・理由で
/// 同じ受け取りを引き、元の時刻範囲と件数を照合する。それ以外は全部の列で決める。
async fn insert_gap_row(
    conn: &mut SqliteConnection,
    gap: &GapRow<'_>,
    now: Now,
) -> Result<(), EventStoreError> {
    let from_ms = gap.ms.map(|m| m.0);
    let to_ms = gap.ms.map(|m| m.1);
    let exists: bool = match gap.producer_event_id {
        Some(id) if gap.reason == GapReason::Dropped => {
            let same: Option<bool> = sqlx::query_scalar(
                "SELECT COALESCE(original_from_ms, from_ms) IS ?3 \
                     AND COALESCE(original_to_ms, to_ms) IS ?4 AND missing_count IS ?5 \
                 FROM event_gaps WHERE producer = ?1 AND producer_event_id = ?2 AND reason = 'dropped'",
            )
            .bind(gap.producer)
            .bind(id)
            .bind(from_ms)
            .bind(to_ms)
            .bind(gap.count)
            .fetch_optional(&mut *conn)
            .await?;
            match same {
                Some(false) => {
                    return Err(EventStoreError::InvalidInput(
                        "同じ id の欠けが違う中身で既にあります".into(),
                    ))
                }
                Some(true) => true,
                None => false,
            }
        }
        Some(id) if gap.reason == GapReason::Rejected => sqlx::query(GAP_EXISTS_BY_EVENT_ID)
            .bind(gap.producer)
            .bind(id)
            .bind(gap.reason.as_str())
            .bind(gap.detail)
            .bind(from_ms)
            .bind(to_ms)
            .fetch_one(&mut *conn)
            .await?
            .try_get(0)?,
        _ => sqlx::query(GAP_EXISTS_BY_ALL)
            .bind(&gap.first_day)
            .bind(&gap.last_day)
            .bind(gap.producer)
            .bind(gap.reason.as_str())
            .bind(gap.seq.map(|s| s.0))
            .bind(gap.seq.map(|s| s.1))
            .bind(from_ms)
            .bind(to_ms)
            .bind(gap.count)
            .bind(gap.producer_event_id)
            .bind(gap.detail)
            .fetch_one(&mut *conn)
            .await?
            .try_get(0)?,
    };
    if exists {
        return Ok(());
    }
    let inserted = sqlx::query(
        "INSERT INTO event_gaps (producer, reason, first_day, last_day, from_seq, to_seq, \
           from_ms, to_ms, missing_count, producer_event_id, detail, recorded_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )
    .bind(gap.producer)
    .bind(gap.reason.as_str())
    .bind(&gap.first_day)
    .bind(&gap.last_day)
    .bind(gap.seq.map(|s| s.0))
    .bind(gap.seq.map(|s| s.1))
    .bind(gap.ms.map(|m| m.0))
    .bind(gap.ms.map(|m| m.1))
    .bind(gap.count)
    .bind(gap.producer_event_id)
    .bind(gap.detail)
    .bind(now.ms)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if inserted > 0 {
        sqlx::query("UPDATE event_days SET version = version + 1 WHERE day BETWEEN ? AND ?")
            .bind(&gap.first_day)
            .bind(&gap.last_day)
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// 時計が先へ飛んでいた間に書いたとみなす欠けのうち、今日より先まで延びていて、まだ縮めていない物
/// （索引 `event_gaps_by_recorded` で引く。普段は 0 件）。`?1` は今、`?2` は今日。
pub(super) const FUTURE_GAPS: &str =
    "g.recorded_at_ms > ?1 AND g.last_day > ?2 AND g.original_last_day IS NULL";

/// 縮めてあって、書いた時刻が今以前になった欠け（索引 `event_gaps_by_shrunk` で引く。普段は 0 件）。
/// `?1` は今。
pub(super) const RESTORABLE_GAPS: &str =
    "g.original_last_day IS NOT NULL AND g.recorded_at_ms <= ?1";

/// 欠けの範囲を、今の時計に合わせる。
///
/// - [`FUTURE_GAPS`] は、終わりを今までに縮める（始まりが今より後なら、始まりも今にする）。元の範囲は
///   `original_*` に控え、縮めた行は 2 度は縮めない。
/// - [`RESTORABLE_GAPS`] は、控えた元の範囲に戻し、`original_*` を空にする。
///
/// どちらも、掛かる日（元の範囲と縮めた範囲、縮めるときは今日も）のうち行のある日の版を 1 回進める。
/// 該当が無ければ何も書かない。時計が誤って過去へ戻った間は、正しく書いた欠けも縮むが、時計が直れば
/// 戻る（event-store-design §9）。
pub(super) async fn follow_clock_for_gaps(
    conn: &mut SqliteConnection,
    now: Now,
) -> Result<(), EventStoreError> {
    let today = now.today().to_yyyymmdd();
    let (shrink, restore): (bool, bool) = {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM event_gaps g WHERE {FUTURE_GAPS}), \
                    EXISTS (SELECT 1 FROM event_gaps g WHERE {RESTORABLE_GAPS})"
        )))
        .bind(now.ms)
        .bind(&today)
        .fetch_one(&mut *conn)
        .await?;
        (row.try_get(0)?, row.try_get(1)?)
    };
    if restore {
        for statement in [
            format!(
                "UPDATE event_days SET version = version + 1 \
                 WHERE EXISTS (SELECT 1 FROM event_gaps g WHERE {RESTORABLE_GAPS} \
                   AND (event_days.day BETWEEN g.first_day AND g.last_day \
                     OR event_days.day BETWEEN g.original_first_day AND g.original_last_day))"
            ),
            format!(
                "UPDATE event_gaps AS g SET first_day = original_first_day, \
                   last_day = original_last_day, from_ms = original_from_ms, \
                   to_ms = original_to_ms, original_first_day = NULL, original_last_day = NULL, \
                   original_from_ms = NULL, original_to_ms = NULL WHERE {RESTORABLE_GAPS}"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .bind(now.ms)
                .execute(&mut *conn)
                .await?;
        }
    }
    if shrink {
        for statement in [
            format!(
                "UPDATE event_days SET version = version + 1 \
                 WHERE day = ?2 OR EXISTS (SELECT 1 FROM event_gaps g \
                   WHERE {FUTURE_GAPS} AND event_days.day BETWEEN g.first_day AND g.last_day)"
            ),
            format!(
                "UPDATE event_gaps AS g SET original_first_day = first_day, \
                   original_last_day = last_day, original_from_ms = from_ms, \
                   original_to_ms = to_ms, from_ms = MIN(from_ms, ?1), to_ms = MIN(to_ms, ?1), \
                   first_day = MIN(first_day, ?2), last_day = ?2 WHERE {FUTURE_GAPS}"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .bind(now.ms)
                .bind(&today)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

/// 断った出来事 1 件を欠けとして残す（id のある件は、送り直しても 1 行のまま）。時刻が扱えるなら、
/// その時刻と日。扱えないなら、時刻は無しで、日は書き手が取り終えた日（今日より前）の翌日（無ければ
/// 使い始めの日）から今日まで。
async fn insert_rejected_gap(
    conn: &mut SqliteConnection,
    feed: &FeedState,
    event: &NewEvent,
    rejection: &EventRejection,
    now: Now,
) -> Result<(), EventStoreError> {
    let time_ms = event.body.time_ms;
    let (first_day, last_day, ms) = if check_time("出来事の時刻", time_ms).is_ok() {
        let day = now.day_of(time_ms).to_yyyymmdd();
        (day.clone(), day, Some((time_ms, time_ms)))
    } else {
        let today = now.today().to_yyyymmdd();
        let done: Option<String> = sqlx::query(
            "SELECT MAX(complete_through_day) FROM event_feeds WHERE producer = ?1 \
               AND complete_through_day < ?2",
        )
        .bind(&feed.producer)
        .bind(&today)
        .fetch_one(&mut *conn)
        .await?
        .try_get(0)?;
        let start = match done {
            Some(done) => {
                let done = LocalDate::parse_yyyymmdd(&done).ok_or_else(|| {
                    EventStoreError::Corrupt(format!("取り終えた日が読めません: {done}"))
                })?;
                let next = (done.to_days_since_epoch() + 1) * 86_400_000;
                LocalDate::from_epoch_ms(next, 0).to_yyyymmdd()
            }
            None => sqlx::query("SELECT first_day FROM event_producers WHERE producer = ?")
                .bind(&feed.producer)
                .fetch_one(&mut *conn)
                .await?
                .try_get(0)?,
        };
        (start.min(today.clone()), today, None)
    };
    let detail = rejection.to_string();
    let row = GapRow {
        producer: &feed.producer,
        reason: GapReason::Rejected,
        first_day,
        last_day,
        seq: None,
        ms,
        // id が空の件は同じ件かを見分けられないので、件数は不明にする。
        count: (!event.producer_event_id.is_empty()).then_some(1),
        producer_event_id: Some(&event.producer_event_id)
            .filter(|id| !id.is_empty())
            .map(|s| s.as_str()),
        detail: Some(&detail),
    };
    insert_gap_row(conn, &row, now).await
}

/// 取り終えた日を進め、新しく取り終えた日の版を進める。書き手が取り終えた日は、その書き手の履歴
/// （閉じた物も含む）の中でいちばん後の日とみなす。履歴が作り直されて新しい行が前の日からたどり
/// 直しても、既に取り終えた日の版は進まない。書き手を使い始める前の日も進まない。
///
/// 今日以降の日が入っている行は、時計が先へ飛んでいたときの誤りなので、`day`（今日より前の残りの
/// 最大のほうが後ならそれ）に直す。取り終えたことでなくなる日の版も進める。
async fn complete_through(
    conn: &mut SqliteConnection,
    feed: &FeedState,
    day: LocalDate,
    now: Now,
) -> Result<(), EventStoreError> {
    check_day(day)?;
    if day >= now.today() {
        return Err(EventStoreError::InvalidInput(format!(
            "まだ終わっていない日は取り終えられません: {}",
            day.to_yyyymmdd()
        )));
    }
    let today = now.today().to_yyyymmdd();
    let day = day.to_yyyymmdd();
    let max_all: Option<String> =
        sqlx::query("SELECT MAX(complete_through_day) FROM event_feeds WHERE producer = ?")
            .bind(&feed.producer)
            .fetch_one(&mut *conn)
            .await?
            .try_get(0)?;
    let good_max: Option<String> = sqlx::query(
        "SELECT MAX(complete_through_day) FROM event_feeds WHERE producer = ?1 \
           AND complete_through_day < ?2",
    )
    .bind(&feed.producer)
    .bind(&today)
    .fetch_one(&mut *conn)
    .await?
    .try_get(0)?;
    let good_max = good_max.unwrap_or_default();
    let new_max = day.clone().max(good_max.clone());
    // 誤りの日（今日以降）まで取り終えたことになっていた分は、直すと取り終えていない日に戻る。
    let wrong_max = max_all.filter(|m| *m >= today).unwrap_or_default();
    sqlx::query(
        "UPDATE event_days SET version = version + 1 \
         WHERE (day <= ?1 \
                AND day >= (SELECT first_day FROM event_producers WHERE producer = ?2) \
                AND day > ?3) \
            OR (day > ?4 AND day <= ?5)",
    )
    .bind(&day)
    .bind(&feed.producer)
    .bind(&good_max)
    .bind(&new_max)
    .bind(&wrong_max)
    .execute(&mut *conn)
    .await?;
    if !wrong_max.is_empty() {
        sqlx::query(
            "UPDATE event_feeds SET complete_through_day = ?1 \
             WHERE producer = ?2 AND complete_through_day >= ?3",
        )
        .bind(&new_max)
        .bind(&feed.producer)
        .bind(&today)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(
        "UPDATE event_feeds \
         SET complete_through_day = MAX(COALESCE(complete_through_day, ''), ?) \
         WHERE feed_id = ?",
    )
    .bind(&day)
    .bind(feed.feed_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// 暦に在る、4 桁の年の日付か（`LocalDate` は月日の範囲を確かめない）。
pub(super) fn check_day(day: LocalDate) -> Result<(), EventStoreError> {
    let in_calendar = (1..=9999).contains(&day.year)
        && (1..=12).contains(&day.month)
        && (1..=31).contains(&day.day)
        && LocalDate::from_epoch_ms(day.to_days_since_epoch() * 86_400_000, 0) == day;
    if in_calendar {
        Ok(())
    } else {
        Err(EventStoreError::InvalidInput(format!(
            "暦に無い日付です: {day:?}"
        )))
    }
}

async fn find_open_feed(
    conn: &mut SqliteConnection,
    producer: &str,
) -> Result<Option<FeedState>, EventStoreError> {
    sqlx::query("SELECT * FROM event_feeds WHERE producer = ? AND closed_at_ms IS NULL")
        .bind(producer)
        .fetch_optional(conn)
        .await?
        .map(|row| read_feed(&row))
        .transpose()
}

pub(super) fn read_feed(row: &SqliteRow) -> Result<FeedState, EventStoreError> {
    let day: Option<String> = row.try_get("complete_through_day")?;
    let complete_through_day = day
        .map(|day| {
            LocalDate::parse_yyyymmdd(&day)
                .ok_or_else(|| EventStoreError::Corrupt(format!("取り終えた日が読めません: {day}")))
        })
        .transpose()?;
    Ok(FeedState {
        feed_id: row.try_get("feed_id")?,
        producer: row.try_get("producer")?,
        history_id: row.try_get("history_id")?,
        cursor: row.try_get("cursor")?,
        started_at_ms: row.try_get("started_at_ms")?,
        complete_through_day,
    })
}
