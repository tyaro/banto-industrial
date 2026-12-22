//! 出来事を書く（版 1 のまとめ書きと、直す・取り消す）。

use banto_tstore::LocalDate;
use sqlx::sqlite::{SqliteConnection, SqliteRow};
use sqlx::Row;

use super::{
    Appended, EventBody, EventCategory, EventRejection, EventRevision, EventStore, EventStoreError,
    EventVoid, NewEvent, Now, KIND_ARCHIVE_FAILED, KIND_ARCHIVE_REWRITTEN, LOCAL_PRODUCER,
};

/// 在る版 1 つ。
struct Stored {
    event_id: String,
    revision: i64,
    seq: i64,
    producer: String,
    producer_event_id: String,
    day: LocalDate,
    voided: bool,
    body: EventBody,
}

/// 足す版 1 つ（`event_id` が `None` なら新しい id）。
struct NewRow<'a> {
    event_id: Option<&'a str>,
    revision: i64,
    /// 置き換える版（前の版）の `seq`。版 1 なら `None`。
    replaces_seq: Option<i64>,
    producer: &'a str,
    producer_event_id: &'a str,
    day: LocalDate,
    voided: bool,
    body: &'a EventBody,
}

impl EventStore {
    /// 締める巡回が同じ対象・理由（同じ id）を再び検知しても、初回の時刻と日で 1 件だけ残す。
    /// 検知時刻以外は通常の書き込みと同様に照合する。照合と初回の書き込みは同じ排他の中で行う。
    pub(crate) async fn append_store_once(&self, event: &NewEvent) -> Result<(), EventStoreError> {
        if event.producer != LOCAL_PRODUCER
            || event.body.category != EventCategory::Store
            || !matches!(
                event.body.kind.as_str(),
                KIND_ARCHIVE_FAILED | KIND_ARCHIVE_REWRITTEN
            )
        {
            return Err(EventStoreError::InvalidInput(
                "締める処理の出来事ではありません".into(),
            ));
        }
        event.check()?;
        let mut tx = self.begin().await?;
        if let Some(found) = find_key(&mut tx, LOCAL_PRODUCER, &event.producer_event_id, 1).await? {
            let original_time = EventBody {
                time_ms: found.body.time_ms,
                ..event.body.clone()
            };
            let result = resent(&found, &original_time, false);
            log_conflicts(std::slice::from_ref(event), std::slice::from_ref(&result));
            result?;
        } else {
            let now = super::read_clock(self.clock.as_ref())?;
            append_first(&mut tx, event, now).await??;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 新しい出来事をまとめて書く。結果は渡した順。
    ///
    /// 同じ鍵（`producer`・`producer_event_id`）が同じ中身で在れば、何も書かずに成功とする
    /// （[`Appended::duplicate`]。日の版も進まない）。**断るのはその 1 件だけで、ほかの件は書く**
    /// （1 件の食い違いで、まとめの全部を失わせない）。`Err` は DB の失敗で、まとめの全部が戻る。
    pub async fn append(
        &self,
        events: &[NewEvent],
    ) -> Result<Vec<Result<Appended, EventRejection>>, EventStoreError> {
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        let results = append_all(&mut tx, events, now).await?;
        tx.commit().await?;
        log_conflicts(events, &results);
        Ok(results)
    }

    /// 直す（次の版を足す）。日は前の版から引き継ぎ、違う時刻・終わり・分類は断る。
    ///
    /// 見ていた版が最新でなければ [`EventStoreError::Stale`]。ただし、見ていた版の次が同じ操作の
    /// id・同じ中身なら、送り直しとみなして成功とする。
    pub async fn revise(&self, revision: &EventRevision) -> Result<Appended, EventStoreError> {
        self.add_revision(
            &revision.event_id,
            revision.base_revision,
            &revision.producer_event_id,
            false,
            |_| revision.body.clone(),
        )
        .await
    }

    /// 取り消す（取り消しの版を足す）。版の確かめと送り直しの扱いは [`EventStore::revise`] と同じ。
    /// 取り消した後は、直すことも、もう一度取り消すこともできない。
    pub async fn void(&self, void: &EventVoid) -> Result<Appended, EventStoreError> {
        self.add_revision(
            &void.event_id,
            void.base_revision,
            &void.producer_event_id,
            true,
            |base| EventBody {
                actor_uid: void.actor_uid.clone(),
                actor_name: void.actor_name.clone(),
                ..base.clone()
            },
        )
        .await
    }

    async fn add_revision(
        &self,
        event_id: &str,
        base_revision: i64,
        producer_event_id: &str,
        voided: bool,
        make_body: impl FnOnce(&EventBody) -> EventBody,
    ) -> Result<Appended, EventStoreError> {
        let mut tx = self.begin().await?;
        let now = super::read_clock(self.clock.as_ref())?;
        let latest: i64 = sqlx::query("SELECT MAX(revision) FROM events WHERE event_id = ?")
            .bind(event_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get::<Option<i64>, _>(0)?
            .ok_or_else(|| EventStoreError::NotFound(event_id.into()))?;
        if !(1..=latest).contains(&base_revision) {
            return Err(EventStoreError::Stale { latest });
        }
        let base = fetch_revision(&mut tx, event_id, base_revision).await?;
        let next = NewEvent {
            producer: base.producer.clone(),
            producer_event_id: producer_event_id.into(),
            body: make_body(&base.body),
        };
        next.check()?;

        if base_revision < latest {
            let after = fetch_revision(&mut tx, event_id, base_revision + 1).await?;
            if after.producer_event_id != producer_event_id {
                return Err(EventStoreError::Stale { latest });
            }
            return Ok(resent(&after, &next.body, voided)?);
        }
        if base.voided {
            return Err(EventStoreError::Voided);
        }
        if (next.body.time_ms, next.body.end_ms) != (base.body.time_ms, base.body.end_ms) {
            return Err(EventStoreError::TimeChanged);
        }
        if next.body.category != base.body.category {
            return Err(EventStoreError::CategoryChanged);
        }
        // 同じ操作の id が、別の出来事の同じ番号の版で使われている。
        if let Some(other) =
            find_key(&mut tx, &next.producer, producer_event_id, latest + 1).await?
        {
            return Err(conflict(&other).into());
        }
        let row = NewRow {
            event_id: Some(event_id),
            revision: latest + 1,
            replaces_seq: Some(base.seq),
            producer: &next.producer,
            producer_event_id,
            day: base.day,
            voided,
            body: &next.body,
        };
        let appended = insert(&mut tx, row, now).await?;
        tx.commit().await?;
        Ok(appended)
    }
}

/// 渡した順に書く。断った件は飛ばす。
pub(super) async fn append_all(
    conn: &mut SqliteConnection,
    events: &[NewEvent],
    now: Now,
) -> Result<Vec<Result<Appended, EventRejection>>, EventStoreError> {
    let mut results = Vec::with_capacity(events.len());
    for event in events {
        results.push(append_one(conn, event, now).await?);
    }
    Ok(results)
}

pub(super) async fn append_one(
    conn: &mut SqliteConnection,
    event: &NewEvent,
    now: Now,
) -> Result<Result<Appended, EventRejection>, EventStoreError> {
    if let Err(rejection) = event.check() {
        return Ok(Err(rejection));
    }
    if let Some(found) = find_key(conn, &event.producer, &event.producer_event_id, 1).await? {
        return Ok(resent(&found, &event.body, false));
    }
    append_first(conn, event, now).await
}

/// 中身を確かめ、同じ鍵の版 1 が無いと分かった後に呼ぶ。
async fn append_first(
    conn: &mut SqliteConnection,
    event: &NewEvent,
    now: Now,
) -> Result<Result<Appended, EventRejection>, EventStoreError> {
    if !super::feed::producer_exists(conn, &event.producer).await? {
        return Ok(Err(EventRejection::UnknownProducer(event.producer.clone())));
    }
    let row = NewRow {
        event_id: None,
        revision: 1,
        replaces_seq: None,
        producer: &event.producer,
        producer_event_id: &event.producer_event_id,
        day: now.day_of(event.body.time_ms),
        voided: false,
        body: &event.body,
    };
    insert(conn, row, now).await.map(Ok)
}

/// 違う中身で断った件をログに出す。中身は出さない。
pub(super) fn log_conflicts(events: &[NewEvent], results: &[Result<Appended, EventRejection>]) {
    for (event, result) in events.iter().zip(results) {
        if let Err(rejection @ EventRejection::Conflict { .. }) = result {
            eprintln!(
                "banto: 出来事を断りました（書き手 {}、id {}）: {rejection}",
                event.producer, event.producer_event_id
            );
        }
    }
}

/// 同じ鍵がもう一度来た。中身が同じなら、在る版を成功として返す。
fn resent(found: &Stored, body: &EventBody, voided: bool) -> Result<Appended, EventRejection> {
    if found.voided != voided || !same_body(&found.body, body) {
        return Err(conflict(found));
    }
    Ok(Appended {
        event_id: found.event_id.clone(),
        revision: found.revision,
        seq: found.seq,
        day: found.day,
        duplicate: true,
    })
}

fn conflict(found: &Stored) -> EventRejection {
    EventRejection::Conflict {
        event_id: found.event_id.clone(),
        revision: found.revision,
    }
}

/// `given` を書いて読み直せば `stored` と同じになるか。
fn same_body(stored: &EventBody, given: &EventBody) -> bool {
    let mut written = EventBody {
        value: finite(given.value),
        limit_value: finite(given.limit_value),
        // JSON の小数は文字にして読み直すと最後の桁が変わりうるので、同じ道を通してから比べる。
        payload: given
            .payload
            .as_ref()
            .and_then(|p| serde_json::from_str(&p.to_string()).ok()),
        ..given.clone()
    };
    // 分類キーを取り込む前に保存した警報を、警報サーバーの復元後の送り直し（labels 付き）で
    // 断らない。保存した行は書き換えない。
    let stored_without_labels = stored.category == EventCategory::Alarm
        && matches!(&stored.payload, Some(serde_json::Value::Object(p)) if !p.contains_key("labels"));
    if stored_without_labels {
        if let Some(serde_json::Value::Object(p)) = &mut written.payload {
            p.remove("labels");
        }
    }
    *stored == written
}

fn finite(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite())
}

async fn find_key(
    conn: &mut SqliteConnection,
    producer: &str,
    producer_event_id: &str,
    revision: i64,
) -> Result<Option<Stored>, EventStoreError> {
    sqlx::query(
        "SELECT * FROM events WHERE producer = ? AND producer_event_id = ? AND revision = ?",
    )
    .bind(producer)
    .bind(producer_event_id)
    .bind(revision)
    .fetch_optional(conn)
    .await?
    .map(|row| read_row(&row))
    .transpose()
}

/// 在るはずの版。無ければ壊れている（版は 1 から抜けずに足す）。
async fn fetch_revision(
    conn: &mut SqliteConnection,
    event_id: &str,
    revision: i64,
) -> Result<Stored, EventStoreError> {
    let row = sqlx::query("SELECT * FROM events WHERE event_id = ? AND revision = ?")
        .bind(event_id)
        .bind(revision)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| {
            EventStoreError::Corrupt(format!("{event_id} の版 {revision} がありません"))
        })?;
    read_row(&row)
}

fn read_row(row: &SqliteRow) -> Result<Stored, EventStoreError> {
    let seq: i64 = row.try_get("seq")?;
    let corrupt =
        |what: &str| EventStoreError::Corrupt(format!("seq {seq} の {what} が読めません"));
    let category: String = row.try_get("category")?;
    let payload: Option<String> = row.try_get("payload")?;
    let day: String = row.try_get("day")?;
    Ok(Stored {
        event_id: row.try_get("event_id")?,
        revision: row.try_get("revision")?,
        seq,
        producer: row.try_get("producer")?,
        producer_event_id: row.try_get("producer_event_id")?,
        day: LocalDate::parse_yyyymmdd(&day).ok_or_else(|| corrupt("day"))?,
        voided: row.try_get("voided")?,
        body: EventBody {
            category: EventCategory::parse(&category).ok_or_else(|| corrupt("category"))?,
            kind: row.try_get("kind")?,
            time_ms: row.try_get("time_ms")?,
            end_ms: row.try_get("end_ms")?,
            tag_key: row.try_get("tag_key")?,
            tag_name: row.try_get("tag_name")?,
            connection_key: row.try_get("connection_key")?,
            connection_name: row.try_get("connection_name")?,
            level: row.try_get("level")?,
            value: row.try_get("value")?,
            limit_value: row.try_get("limit_value")?,
            unit: row.try_get("unit")?,
            text: row.try_get("text")?,
            actor_uid: row.try_get("actor_uid")?,
            actor_name: row.try_get("actor_name")?,
            payload: payload
                .map(|p| serde_json::from_str(&p).map_err(|_| corrupt("payload")))
                .transpose()?,
            internal_detail: row.try_get("internal_detail")?,
        },
    })
}

/// 1 行足す。日の版はトリガが進める。
async fn insert(
    conn: &mut SqliteConnection,
    row: NewRow<'_>,
    now: Now,
) -> Result<Appended, EventStoreError> {
    let body = row.body;
    let inserted = sqlx::query(
        "INSERT INTO events (event_id, revision, producer, producer_event_id, category, kind, \
           time_ms, end_ms, day, recorded_at_ms, tag_key, tag_name, connection_key, \
           connection_name, level, value, limit_value, unit, text, actor_uid, actor_name, \
           voided, payload, internal_detail, replaces_seq) \
         VALUES (COALESCE(?, lower(hex(randomblob(16)))), \
           ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         RETURNING seq, event_id",
    )
    .bind(row.event_id)
    .bind(row.revision)
    .bind(row.producer)
    .bind(row.producer_event_id)
    .bind(body.category.as_str())
    .bind(&body.kind)
    .bind(body.time_ms)
    .bind(body.end_ms)
    .bind(row.day.to_yyyymmdd())
    .bind(now.ms)
    .bind(&body.tag_key)
    .bind(&body.tag_name)
    .bind(&body.connection_key)
    .bind(&body.connection_name)
    .bind(&body.level)
    .bind(finite(body.value))
    .bind(finite(body.limit_value))
    .bind(&body.unit)
    .bind(&body.text)
    .bind(&body.actor_uid)
    .bind(&body.actor_name)
    .bind(row.voided)
    .bind(body.payload.as_ref().map(|p| p.to_string()))
    .bind(&body.internal_detail)
    .bind(row.replaces_seq)
    .fetch_one(conn)
    .await?;
    Ok(Appended {
        event_id: inserted.try_get("event_id")?,
        revision: row.revision,
        seq: inserted.try_get("seq")?,
        day: row.day,
        duplicate: false,
    })
}
