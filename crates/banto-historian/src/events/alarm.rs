//! 警報サーバーの古い順の口（GET /api/v1/alarms/events）から引き取る。
//! ホストの通信中に DB は握らない。応答の確定時に要求時点の履歴と版を再確認する。

use super::{
    feed, types::TIME_RANGE_MS, write, Appended, EventBody, EventCategory, EventRejection,
    EventStore, EventStoreError, FeedCommit, FeedState, GapRange, GapReason, NewEvent, NewGap, Now,
    LOCAL_PRODUCER,
};
use banto_tstore::LocalDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeMap;

const MAX_EVENTS: usize = 1000;
const MARGIN_MS: i64 = 10 * 60_000;
const DAY_MS: i64 = 86_400_000;

/// 1 回の要求の起点。通信の前に取得し、応答には必ずそのときの値を渡す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlarmCursor {
    store_id: String,
    producer: String,
    feed: Option<FeedState>,
    version: i64,
    last_day: Option<LocalDate>,
}

impl AlarmCursor {
    /// クエリの after の値。初回はパラメーターごと省く。
    pub fn after(&self) -> Option<String> {
        let feed = self.feed.as_ref()?;
        Some(format!("{}:{}", feed.history_id, feed.cursor?))
    }
}

/// 履歴が続けられない理由。どちらも旧履歴を閉じ、別の履歴として開く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmReset {
    HistoryChanged,
    CursorAhead,
}

impl AlarmReset {
    fn reason(self) -> &'static str {
        match self {
            Self::HistoryChanged => "history_changed",
            Self::CursorAhead => "cursor_ahead",
        }
    }
}

#[derive(Debug)]
pub struct AlarmPageResult {
    pub next: AlarmCursor,
    pub more: bool,
    pub reset_reason: Option<AlarmReset>,
    /// 消えていた通番の範囲（両端を含む）。
    pub gap: Option<(i64, i64)>,
    /// 応答の順。断った行も、その欠けとカーソルは確定済み。
    pub results: Vec<Result<Appended, EventRejection>>,
}

#[derive(Deserialize)]
struct Page {
    history_id: String,
    reset: bool,
    reset_reason: Option<AlarmReset>,
    gap: Option<Gap>,
    events: Vec<AlarmEvent>,
    next: String,
    more: bool,
}

#[derive(Deserialize, Copy, Clone)]
struct Gap {
    from: i64,
    to: i64,
}

// 警報サーバーの HistoryEvent。復元後の別の履歴で通番が変わっても、同じ出来事は
// 同じ内容として照合する。操作者の経路・Project・発生元の時刻なども payload に残す。
#[derive(Deserialize, Serialize)]
struct AlarmEvent {
    #[serde(skip_serializing)]
    seq: i64,
    event_id: Option<String>,
    wall_time_ms: i64,
    observed_time_ms: Option<i64>,
    source: String,
    hub_id: Option<String>,
    kind: String,
    alarm_id: Option<String>,
    occurrence: Option<String>,
    recurrence: Option<i64>,
    value: Option<Value>,
    quality: Option<String>,
    actor: Option<String>,
    actor_account_id: Option<i64>,
    actor_account_uid: Option<String>,
    actor_source: Option<String>,
    actor_scada_id: Option<String>,
    actor_terminal: Option<String>,
    actor_api_key_id: Option<i64>,
    actor_api_key_label: Option<String>,
    project_id: Option<String>,
    project_revision: Option<i64>,
    // 分類キー。欄なし・null（分からない）は payload に欄を書かず、{}（無い）と分ける。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    labels: Option<BTreeMap<String, String>>,
    detail: Value,
}

impl AlarmEvent {
    fn day(&self, now: Now) -> Option<LocalDate> {
        TIME_RANGE_MS
            .contains(&self.wall_time_ms)
            .then(|| now.day_of(self.wall_time_ms))
    }

    fn into_event(self, producer: &str) -> Result<NewEvent, EventStoreError> {
        let payload = serde_json::to_value(&self).map_err(|_| invalid("出来事を変換できません"))?;
        let mut body = EventBody::new(EventCategory::Alarm, self.kind, self.wall_time_ms);
        body.actor_uid = self.actor_account_uid;
        body.actor_name = self.actor;
        body.value = self.value.as_ref().and_then(Value::as_f64);
        body.limit_value = self
            .detail
            .pointer("/judgement/limit")
            .and_then(Value::as_f64);
        body.payload = Some(payload);
        Ok(NewEvent {
            producer: producer.to_owned(),
            producer_event_id: self.event_id.unwrap_or_default(),
            body,
        })
    }
}

fn invalid(reason: &str) -> EventStoreError {
    EventStoreError::InvalidInput(format!("警報の引き取り: {reason}"))
}

impl Page {
    /// 口の約束上、欠けは先頭の 1 区間だけ。空のページは末尾の欠けを含む場合も最終ページ。
    fn validate(&self, cursor: &AlarmCursor) -> Result<i64, EventStoreError> {
        if self.history_id.trim().is_empty()
            || self.reset != self.reset_reason.is_some()
            || self.events.len() > MAX_EVENTS
            || (self.more && self.events.is_empty())
        {
            return Err(invalid("履歴・作り直し・件数が正しくありません"));
        }
        let previous = cursor.feed.as_ref();
        let after = previous.and_then(|f| f.cursor);
        let changed = previous.is_some_and(|f| f.history_id != self.history_id);
        let mut seq = match self.reset_reason {
            None if !changed => after.unwrap_or(0),
            Some(AlarmReset::HistoryChanged) if changed && after.is_some() => 0,
            Some(AlarmReset::CursorAhead) if !changed && after.is_some() => 0,
            _ => return Err(invalid("要求と履歴の切替理由が合いません")),
        };
        if let Some(gap) = self.gap {
            if seq.checked_add(1) != Some(gap.from) || gap.to < gap.from {
                return Err(invalid("通番の欠けが正しくありません"));
            }
            seq = gap.to;
        }
        for event in &self.events {
            if seq.checked_add(1) != Some(event.seq) {
                return Err(invalid("出来事の通番が連続していません"));
            }
            seq = event.seq;
        }
        // more ならサーバーが振った最大は少なくとも seq + 1。
        let minimum = seq
            .checked_add(i64::from(self.more))
            .ok_or_else(|| invalid("通番が上限を超えています"))?;
        if self.next != format!("{}:{seq}", self.history_id)
            || (self.reset_reason == Some(AlarmReset::CursorAhead) && minimum >= after.unwrap_or(0))
        {
            return Err(invalid("次のカーソルが応答と合いません"));
        }
        Ok(seq)
    }
}

impl EventStore {
    /// 登録済みで使用中の外部の書き手に限る。
    pub async fn alarm_cursor(&self, producer: &str) -> Result<AlarmCursor, EventStoreError> {
        let mut conn = self.pool.acquire().await?;
        self.read_alarm_cursor(&mut conn, producer).await
    }

    async fn read_alarm_cursor(
        &self,
        conn: &mut SqliteConnection,
        producer: &str,
    ) -> Result<AlarmCursor, EventStoreError> {
        if producer == LOCAL_PRODUCER {
            return Err(invalid("この PC の書き手は指定できません"));
        }
        let row = sqlx::query(
            "SELECT f.* FROM event_producers p LEFT JOIN event_feeds f
            ON p.producer = f.producer AND f.closed_at_ms IS NULL
            WHERE p.producer = ? AND p.last_day IS NULL",
        )
        .bind(producer)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| invalid("使用中の書き手ではありません"))?;
        let feed = row
            .try_get::<Option<i64>, _>("feed_id")?
            .map(|_| feed::read_feed(&row))
            .transpose()?;
        if feed
            .as_ref()
            .is_some_and(|f| f.history_id.is_empty() || f.cursor.is_some_and(|seq| seq < 0))
        {
            return Err(invalid("履歴の id または通番が正しくありません"));
        }
        let last_day = row
            .try_get::<Option<String>, _>("last_event_day")?
            .map(|text| {
                LocalDate::parse_yyyymmdd(&text)
                    .ok_or_else(|| EventStoreError::Corrupt("警報の直前の日が読めません".into()))
            })
            .transpose()?;
        Ok(AlarmCursor {
            store_id: self.store_id.clone(),
            producer: producer.to_owned(),
            feed,
            version: row
                .try_get::<Option<i64>, _>("page_version")?
                .unwrap_or_default(),
            last_day,
        })
    }

    /// HTTP 成功応答の JSON 1 ページを確定する。呼び出し時点を受信時刻とし、
    /// DB のロック待ちや変換にかかった時間で取り終えた日を繰り上げない。
    pub async fn commit_alarm_page(
        &self,
        cursor: &AlarmCursor,
        json: &[u8],
    ) -> Result<AlarmPageResult, EventStoreError> {
        let received = super::read_clock(self.clock.as_ref())?;
        let page: Page =
            serde_json::from_slice(json).map_err(|_| invalid("応答の JSON が正しくありません"))?;
        let seq = page.validate(cursor)?;
        let producer = &cursor.producer;
        let first_day = page.events.first().and_then(|e| e.day(received));
        let last_day = page.events.iter().rev().find_map(|e| e.day(received));
        let complete_through_day =
            (!page.more).then(|| received.day_of(received.ms - MARGIN_MS - DAY_MS));
        let commit = FeedCommit {
            events: page
                .events
                .into_iter()
                .map(|e| e.into_event(producer))
                .collect::<Result<_, _>>()?,
            cursor: Some(seq),
            complete_through_day,
            gaps: Vec::new(),
        };
        let mut tx = self.begin().await?;
        if self.read_alarm_cursor(&mut tx, producer).await? != *cursor {
            return Err(invalid("要求後に履歴が更新されています"));
        }
        let now = super::read_clock(self.clock.as_ref())?;
        let fallback = cursor
            .feed
            .as_ref()
            .and_then(|f| f.complete_through_day)
            .unwrap_or(received.today());
        let previous_day = cursor.last_day.unwrap_or(fallback);
        let open = match (&cursor.feed, page.reset_reason) {
            (Some(old), Some(reason)) => {
                record_gap(&mut tx, old, previous_day, received.today(), None, now).await?;
                feed::apply(
                    &mut tx,
                    old,
                    &FeedCommit::default(),
                    Some(reason.reason()),
                    now,
                )
                .await?;
                None
            }
            (existing, _) => existing.as_ref(),
        };
        let feed = match open {
            Some(current) => current.clone(),
            None => feed::create(&mut tx, producer, &page.history_id, None, now).await?,
        };
        if let Some(gap) = page.gap {
            record_gap(
                &mut tx,
                &feed,
                if open.is_some() {
                    previous_day
                } else {
                    fallback
                },
                first_day.unwrap_or(received.today()),
                Some(gap),
                now,
            )
            .await?;
        }
        let results = feed::apply(&mut tx, &feed, &commit, None, now).await?;
        if let Some(day) = last_day {
            sqlx::query("UPDATE event_feeds SET last_event_day=? WHERE feed_id=?")
                .bind(day.to_yyyymmdd())
                .bind(feed.feed_id)
                .execute(&mut *tx)
                .await?;
        }
        let next = self.read_alarm_cursor(&mut tx, producer).await?;
        tx.commit().await?;
        write::log_conflicts(&commit.events, &results);
        Ok(AlarmPageResult {
            next,
            results,
            reset_reason: page.reset_reason,
            more: page.more,
            gap: page.gap.map(|gap| (gap.from, gap.to)),
        })
    }
}

async fn record_gap(
    conn: &mut SqliteConnection,
    feed: &FeedState,
    first_day: LocalDate,
    last_day: LocalDate,
    gap: Option<Gap>,
    now: Now,
) -> Result<(), EventStoreError> {
    // 同じ日に同じ通番が欠けても履歴が別なら別の欠け。
    let id = format!("alarm-feed:{}", feed.feed_id);
    let row = NewGap {
        producer: feed.producer.clone(),
        reason: if gap.is_some() {
            GapReason::RetentionExpired
        } else {
            GapReason::HistoryRecreated
        },
        count: gap.map(|g| g.to - g.from + 1),
        range: GapRange::Days {
            first_day,
            last_day,
            seq: gap.map(|g| (g.from, g.to)),
        },
    };
    feed::insert_gap_with_id(conn, &row, now, Some(&id)).await
}
