//! 出来事を読む（event-store-design §5）。書き込みのロックは取らない。
//!
//! どの口も、読み取りのトランザクション 1 つの中で読むので、返す物は同じ時点のもの。
//!
//! ## 続きの読み方
//!
//! 並びは `(time_ms, seq)`。最初の応答の境界 `as_of_seq` を続きにも渡すと、「最新の版」は
//! `seq <= as_of_seq` の中でいちばん大きい版になり、同じ集合を読み続ける。書き込みは 1 つずつ
//! 確定し、`seq` は再利用しないので、途中で直しても、古い時刻の出来事が遅れて届いても、続きに抜けと
//! 重複は無い。増えた分は、境界を渡さずに読み直すと入る。
//!
//! ## SQL の形
//!
//! 索引を時刻の順にたどる枝を `UNION ALL` で合わせる。どの索引を使うかは絞り込みで決める（[`Arm`]）。
//! 新しい版がある行は小さい索引 `events_replaced` で外すので、期間・分類・種類と、枝の列（タグ・接続・
//! 外の書き手）だけの絞り込みなら、読み飛ばす分も件数も表の行を読まない。期間つきの出来事は、索引
//! `events_by_span` の枝で足す。
//!
//! 冷えたディスクでは索引をたどるだけでも 100 万件に 1 秒余り掛かるので、件数は [`MAX_COUNT`] で
//! 打ち切る（計測は event-store-design §6）。

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use banto_tstore::LocalDate;
use sqlx::sqlite::{SqliteConnection, SqlitePool, SqliteRow};
use sqlx::{Connection, QueryBuilder, Row, Sqlite};

use super::types::{check_time, TIME_RANGE_MS};
use super::{EventCategory, EventStore, EventStoreError, GapReason, Now, LOCAL_PRODUCER};

pub(crate) mod snapshot;

/// 1 回に返す件数（出来事・版・欠け）の上限。
pub const MAX_PAGE: u32 = 500;
/// 数える件数の上限。これより多ければ「[`MAX_COUNT`] 件以上」とする。
pub const MAX_COUNT: i64 = 100_000;
/// 1 回に返す日数の上限。
pub const MAX_DAYS: i64 = 366;
/// 探す文字の長さの上限（文字数）。
const MAX_SEARCH_CHARS: usize = 200;
/// `kinds` の数の上限。
const MAX_KINDS: usize = 100;
/// 一覧を読む時間の上限（接続を待つ時間も含む）。
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// SQLite の中断を確かめる間隔（仮想マシンの命令数）。
const PROGRESS_OPS: i32 = 1_000;

/// 読む期間（両端を含む。`None` は端なし）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventPeriod {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
}

impl EventPeriod {
    /// DB に触れずに期間を検査する。読み取る前の要求の検査にも使う。
    pub fn validate(self) -> Result<(), String> {
        if let Some(ms) = self.from_ms {
            check_time("期間の始まり", ms)?;
        }
        if let Some(ms) = self.to_ms {
            check_time("期間の終わり", ms)?;
        }
        match (self.from_ms, self.to_ms) {
            (Some(from), Some(to)) if from > to => {
                Err(format!("期間の始まりが終わりより後です: {from} から {to}"))
            }
            _ => Ok(()),
        }
    }
}

/// 絞り込み。既定は全部。最新の版の中身に対して効く（直す前の中身には当たらない）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventFilter {
    /// 期間つきの出来事は、`time_ms` から `end_ms` までが少しでも掛かれば返す（時計が戻って順が逆の
    /// ものは、早い方から遅い方まで）。終わりが無いものは `time_ms` だけで見る。
    pub period: EventPeriod,
    /// 空なら全部の分類。
    pub categories: Vec<EventCategory>,
    /// 空なら全部の種類。
    pub kinds: Vec<String>,
    pub producer: Option<String>,
    /// 警報は外の書き手、それ以外はこの PC の行だけに絞る。分類の指定と併用する。
    pub local_or_alarm: bool,
    pub tag_key: Option<String>,
    pub connection_key: Option<String>,
    /// 本文・タグの名前・接続の名前のどれかに含まれる文字（`%` と `_` も文字どおり。英字の
    /// 大文字と小文字は区別しない）。空なら絞らない。索引が効かないので、当たりが少ないと、期間と
    /// ほかの絞り込みに残る行を全部読む。
    pub text: Option<String>,
    /// 取り消した出来事も返す（取り消しの版が 1 行。[`EventRecord::voided`]）。
    pub include_voided: bool,
}

/// 並び。同じ時刻の中は書いた順（[`EventOrder::NewestFirst`] ならその逆）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOrder {
    NewestFirst,
    OldestFirst,
}

/// 続きの位置。同じ絞り込み・同じ並びで使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventCursor {
    pub as_of_seq: i64,
    /// 最後に返した行の `time_ms`・`seq`。
    pub time_ms: i64,
    pub seq: i64,
}

/// 読んだ版 1 つ。内部の詳しい理由（`internal_detail`）は持たない。
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    pub seq: i64,
    pub event_id: String,
    pub revision: i64,
    pub producer: String,
    pub producer_event_id: String,
    pub category: EventCategory,
    pub kind: String,
    pub time_ms: i64,
    pub end_ms: Option<i64>,
    pub day: LocalDate,
    pub recorded_at_ms: i64,
    pub tag_key: Option<String>,
    pub tag_name: Option<String>,
    pub connection_key: Option<String>,
    pub connection_name: Option<String>,
    pub level: Option<String>,
    pub value: Option<f64>,
    pub limit_value: Option<f64>,
    pub unit: Option<String>,
    pub text: Option<String>,
    pub actor_uid: Option<String>,
    pub actor_name: Option<String>,
    /// この版が取り消しか。
    pub voided: bool,
    pub payload: Option<serde_json::Value>,
}

/// カーソルで読んだ 1 ページ。
#[derive(Debug, Clone, PartialEq)]
pub struct EventPage {
    pub events: Vec<EventRecord>,
    pub as_of_seq: i64,
    /// 続きの位置。`None` なら、これで全部。
    pub next: Option<EventCursor>,
    /// 期間に欠けが掛かる（今の欠け。境界では絞らない。書き手で絞ったときは、その書き手の欠け
    /// だけ）。`events` が空でも、これが `true` なら「出来事なし」とは言えない。記録側が動いて
    /// いなかった日は欠けにならないので、[`EventStore::day_records`] で見る。
    pub gap_in_period: bool,
}

/// `offset` で読んだ 1 ページと全件数。
#[derive(Debug, Clone, PartialEq)]
pub struct EventList {
    pub events: Vec<EventRecord>,
    pub as_of_seq: i64,
    /// 境界と絞り込みに合う全部の件数。[`MAX_COUNT`] までしか数えない。
    pub total_count: u64,
    /// 数えるのを打ち切った（本当の件数は `total_count` より多い）。
    pub count_capped: bool,
    /// [`EventPage::gap_in_period`] と同じ。
    pub gap_in_period: bool,
}

/// 欠け 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventGap {
    pub gap_id: i64,
    pub producer: String,
    pub reason: GapReason,
    pub first_day: LocalDate,
    pub last_day: LocalDate,
    /// 書き手の側の通番の範囲（分かるとき）。
    pub seq: Option<(i64, i64)>,
    /// 時刻の範囲（分かるとき）。
    pub time_ms: Option<(i64, i64)>,
    /// 欠けた件数（分かるとき）。
    pub count: Option<i64>,
    /// 断った出来事の、書き手の側の id と理由（[`GapReason::Rejected`] だけ）。
    pub producer_event_id: Option<String>,
    pub detail: Option<String>,
    pub recorded_at_ms: i64,
}

/// 欠けの一覧（始まりの日の順）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventGaps {
    pub gaps: Vec<EventGap>,
    /// [`MAX_PAGE`] 件で打ち切った。
    pub more: bool,
}

/// `event_days` の行の中身。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayActivity {
    pub version: i64,
    /// 記録側が最初と最後に生きていた時刻（出来事が後から入っただけの日は `None`）。
    pub first_alive_ms: Option<i64>,
    pub last_alive_ms: Option<i64>,
    /// 動いていた分の数。
    pub alive_minutes: i64,
}

/// 書き手がその日を取り終えたか。
///
/// 取り終えた日を持つのは外の書き手だけ。外の書き手には相手の側に「まだ取っていない分」があるので、
/// どこまで取ったかを記録しないと分からない。この PC の中の書き手（[`LOCAL_PRODUCER`]）は、出来事が
/// 起きた時に自分で書くので、後から取る分が無い。書けなかった分と、書けたか分からない分は欠けに、
/// 動いていなかった時間は [`DayActivity`] に出る。取り終えた日も持たせると、同じことを 2 か所で
/// 言って食い違いうる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DayCompletion {
    /// この PC の中の書き手。欠けと動いていた時間で見る。
    ByGaps,
    Complete,
    Incomplete,
}

/// その日に有効だった書き手。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayProducer {
    pub producer: String,
    pub label: String,
    pub completion: DayCompletion,
}

/// 1 日の情報。締めたか（Parquet の印）は持たない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayRecord {
    pub day: LocalDate,
    /// `None` は記録なし（動いていなかったので、出来事の有無は分からない）。
    pub activity: Option<DayActivity>,
    pub producers: Vec<DayProducer>,
    pub has_gap: bool,
}

/// 日ごとの情報と、その範囲に掛かる欠け。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayRecords {
    /// 範囲の全部の日（古い順）。
    pub days: Vec<DayRecord>,
    pub gaps: EventGaps,
}

impl EventStore {
    /// カーソルで読む。初めは `after` を `None` に、続きは前の応答の `next` を渡す。
    pub async fn read_events(
        &self,
        filter: &EventFilter,
        order: EventOrder,
        limit: u32,
        after: Option<EventCursor>,
    ) -> Result<EventPage, EventStoreError> {
        check_filter(filter)?;
        check_limit(limit)?;
        if let Some(cursor) = after {
            check_time("続きの位置", cursor.time_ms).map_err(EventStoreError::InvalidInput)?;
        }
        let now = super::read_clock(self.clock.as_ref())?;
        let mut tx = self.pool.begin().await?;
        let as_of_seq = match after {
            Some(cursor) => cursor.as_of_seq,
            None => latest_seq(&mut tx).await?,
        };
        let selection = Selection {
            filter,
            order,
            as_of_seq,
            after: after.map(|c| (c.time_ms, c.seq)),
        };
        // 続きが在るかを見るため、1 件多く読む。
        let mut events = fetch(&mut tx, &selection, i64::from(limit) + 1, 0).await?;
        let more = events.len() > limit as usize;
        events.truncate(limit as usize);
        let next = events.last().filter(|_| more).map(|last| EventCursor {
            as_of_seq,
            time_ms: last.time_ms,
            seq: last.seq,
        });
        Ok(EventPage {
            gap_in_period: gap_exists(&mut tx, filter, now).await?,
            events,
            as_of_seq,
            next,
        })
    }

    /// 先頭から `offset` 件を飛ばして読み、件数も返す。`as_of_seq` は、初めは `None`（今の最後の
    /// `seq` を境界にする。空なら 0）、続きは前の応答の値を渡す。行き過ぎた `offset` は 0 件。
    ///
    /// `offset` は [`MAX_COUNT`] より後でも読むが、深いほど遅い。文字で絞るときは、件数のために当たりを
    /// 探し続けるので、[`EventStore::read_events`] を使う。
    /// 10 秒で打ち切る。待つのをやめた場合も SQLite の処理を中断する。
    pub async fn list_events(
        &self,
        filter: &EventFilter,
        order: EventOrder,
        offset: u64,
        limit: u32,
        as_of_seq: Option<i64>,
    ) -> Result<EventList, EventStoreError> {
        check_filter(filter)?;
        check_limit(limit)?;
        let now = super::read_clock(self.clock.as_ref())?;
        let filter = filter.clone();
        bounded_read(&self.pool, LIST_TIMEOUT, move |conn| {
            Box::pin(async move {
                let as_of_seq = match as_of_seq {
                    Some(seq) => seq,
                    None => latest_seq(conn).await?,
                };
                let selection = Selection {
                    filter: &filter,
                    order,
                    as_of_seq,
                    after: None,
                };
                let offset = i64::try_from(offset).unwrap_or(i64::MAX);
                let counted: i64 = selection
                    .count_query()
                    .build()
                    .fetch_one(&mut *conn)
                    .await?
                    .try_get(0)?;
                Ok(EventList {
                    events: fetch(conn, &selection, i64::from(limit), offset).await?,
                    as_of_seq,
                    total_count: counted.min(MAX_COUNT).unsigned_abs(),
                    count_capped: counted > MAX_COUNT,
                    gap_in_period: gap_exists(conn, &filter, now).await?,
                })
            })
        })
        .await
    }

    /// 1 つの出来事の版を古い順に、`after_revision` より後（初めからなら 0）の `limit` 件まで返す。
    /// 出来事が無ければ [`EventStoreError::NotFound`]。
    pub async fn event_history(
        &self,
        event_id: &str,
        after_revision: i64,
        limit: u32,
    ) -> Result<Vec<EventRecord>, EventStoreError> {
        check_limit(limit)?;
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM events e WHERE e.event_id = ? AND e.revision > ? \
             ORDER BY e.revision LIMIT ?"
        )))
        .bind(event_id)
        .bind(after_revision)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            let found = sqlx::query("SELECT 1 FROM events WHERE event_id = ? LIMIT 1")
                .bind(event_id)
                .fetch_optional(&mut *tx)
                .await?;
            if found.is_none() {
                return Err(EventStoreError::NotFound(event_id.into()));
            }
        }
        rows.iter().map(read_record).collect()
    }

    /// 期間に掛かる欠け。時刻の分かる欠けは時刻で、分からない欠けは日で比べる。
    pub async fn gaps_in_period(
        &self,
        period: EventPeriod,
        producer: Option<&str>,
    ) -> Result<EventGaps, EventStoreError> {
        check_period(period)?;
        let now = super::read_clock(self.clock.as_ref())?;
        let mut conn = self.pool.acquire().await?;
        let mut query = QueryBuilder::new("SELECT *");
        push_gaps_in_period(&mut query, period, producer, now);
        fetch_gaps(&mut conn, query).await
    }

    /// 警報の引き取りで生じた欠け。ほかの欠けでページが埋まらないよう上限の前に絞る。
    pub async fn alarm_gaps_in_period(
        &self,
        period: EventPeriod,
    ) -> Result<EventGaps, EventStoreError> {
        check_period(period)?;
        let now = super::read_clock(self.clock.as_ref())?;
        let mut conn = self.pool.acquire().await?;
        let mut query = QueryBuilder::new("SELECT *");
        push_gaps_in_period(&mut query, period, None, now);
        query.push(" AND producer <> 'local' AND reason IN ('retention_expired','history_recreated','rejected')");
        fetch_gaps(&mut conn, query).await
    }

    /// `first` から `last` まで（両端を含み、[`MAX_DAYS`] 日まで）の日ごとの情報。欠けは日の範囲で
    /// 引く（日の版が進む範囲と同じ）。
    pub async fn day_records(
        &self,
        first: LocalDate,
        last: LocalDate,
    ) -> Result<DayRecords, EventStoreError> {
        super::feed::check_day(first)?;
        super::feed::check_day(last)?;
        let span = last.to_days_since_epoch() - first.to_days_since_epoch() + 1;
        let (first_key, last_key) = (first.to_yyyymmdd(), last.to_yyyymmdd());
        if !(1..=MAX_DAYS).contains(&span) {
            return Err(EventStoreError::InvalidInput(format!(
                "日の範囲は 1〜{MAX_DAYS} 日にしてください: {first_key} から {last_key}"
            )));
        }
        let today = super::read_clock(self.clock.as_ref())?.today();
        let mut tx = self.pool.begin().await?;

        let activity = sqlx::query("SELECT * FROM event_days WHERE day BETWEEN ? AND ?")
            .bind(&first_key)
            .bind(&last_key)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|row| Ok((read_day(row, "day")?, read_activity(row)?)))
            .collect::<Result<BTreeMap<_, _>, EventStoreError>>()?;
        let producers = fetch_producers(&mut tx, &first_key, &last_key, today).await?;
        let gap_days = sqlx::query(
            "SELECT DISTINCT first_day, last_day FROM event_gaps \
             WHERE first_day <= ? AND last_day >= ?",
        )
        .bind(&last_key)
        .bind(&first_key)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|row| Ok((read_day(row, "first_day")?, read_day(row, "last_day")?)))
        .collect::<Result<Vec<_>, EventStoreError>>()?;
        let mut query = QueryBuilder::new("SELECT * FROM event_gaps WHERE first_day <= ");
        query.push_bind(&last_key);
        query.push(" AND last_day >= ").push_bind(&first_key);
        let gaps = fetch_gaps(&mut tx, query).await?;

        let days = (0..span)
            .map(|n| {
                let ms = (first.to_days_since_epoch() + n) * 86_400_000;
                let day = LocalDate::from_epoch_ms(ms, 0);
                DayRecord {
                    day,
                    activity: activity.get(&day).copied(),
                    producers: producers.iter().filter_map(|p| p.on(day)).collect(),
                    has_gap: gap_days.iter().any(|(a, b)| (*a..=*b).contains(&day)),
                }
            })
            .collect();
        Ok(DayRecords { days, gaps })
    }
}

fn check_period(period: EventPeriod) -> Result<(), EventStoreError> {
    period.validate().map_err(EventStoreError::InvalidInput)
}

/// 呼ぶ側が Future を捨てても、SQLite の処理と接続の片付けは別のタスクで続ける。
struct CancelRead(Arc<AtomicBool>);

impl Drop for CancelRead {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn list_timeout() -> EventStoreError {
    EventStoreError::Storage("出来事の一覧の読取りが時間切れになりました".into())
}

async fn bounded_read<T, F>(
    pool: &SqlitePool,
    timeout: Duration,
    read: F,
) -> Result<T, EventStoreError>
where
    T: Send + 'static,
    F: for<'a> FnOnce(
            &'a mut SqliteConnection,
        )
            -> Pin<Box<dyn Future<Output = Result<T, EventStoreError>> + Send + 'a>>
        + Send
        + 'static,
{
    let deadline = Instant::now() + timeout;
    let mut conn = tokio::time::timeout_at(deadline.into(), pool.acquire())
        .await
        .map_err(|_| list_timeout())??;
    let cancel = CancelRead(Arc::new(AtomicBool::new(false)));
    let interrupted = cancel.0.clone();
    let task = tokio::spawn(async move {
        let mut tx = conn.begin().await?;
        tx.lock_handle()
            .await?
            .set_progress_handler(PROGRESS_OPS, move || {
                !interrupted.load(Ordering::Relaxed) && Instant::now() < deadline
            });

        let result = read(&mut tx).await;
        // 中断した接続をそのままプールに戻さない。ROLLBACK も中断されないよう、先にハンドラを外す。
        let removed = tx
            .lock_handle()
            .await
            .map(|mut handle| handle.remove_progress_handler());
        let rolled_back = tx.rollback().await;
        if removed.is_err() || rolled_back.is_err() {
            conn.close_on_drop();
        }
        removed?;
        rolled_back?;
        if Instant::now() >= deadline {
            return Err(list_timeout());
        }
        result
    });
    tokio::time::timeout_at(deadline.into(), task)
        .await
        .map_err(|_| list_timeout())?
        .map_err(|err| EventStoreError::Storage(err.to_string()))?
}

fn check_filter(filter: &EventFilter) -> Result<(), EventStoreError> {
    check_period(filter.period)?;
    if filter.kinds.len() > MAX_KINDS {
        return Err(EventStoreError::InvalidInput(format!(
            "種類は {MAX_KINDS} 個までです"
        )));
    }
    let search = filter.text.as_deref().unwrap_or_default();
    if search.chars().count() > MAX_SEARCH_CHARS {
        return Err(EventStoreError::InvalidInput(format!(
            "探す文字は {MAX_SEARCH_CHARS} 文字までです"
        )));
    }
    Ok(())
}

fn check_limit(limit: u32) -> Result<(), EventStoreError> {
    if (1..=MAX_PAGE).contains(&limit) {
        Ok(())
    } else {
        Err(EventStoreError::InvalidInput(format!(
            "件数は 1〜{MAX_PAGE} にしてください: {limit}"
        )))
    }
}

/// 最後の `seq`（空なら 0）。
async fn latest_seq(conn: &mut SqliteConnection) -> Result<i64, EventStoreError> {
    Ok(sqlx::query("SELECT COALESCE(MAX(seq), 0) FROM events")
        .fetch_one(conn)
        .await?
        .try_get(0)?)
}

/// 読む版の集合と並び。
#[derive(Clone, Copy)]
pub(super) struct Selection<'a> {
    pub(super) filter: &'a EventFilter,
    pub(super) order: EventOrder,
    pub(super) as_of_seq: i64,
    /// 並びの向きで、この `(time_ms, seq)` より後ろだけ。
    pub(super) after: Option<(i64, i64)>,
}

/// 1 つの索引でたどる枝。どの版も、多くて 1 つの枝にだけ入る。
#[derive(Clone, Copy)]
enum Arm<'a> {
    /// 全部を時刻の順に。
    Time,
    Category(EventCategory),
    Tag(&'a str),
    Connection(&'a str),
    /// この PC の外の書き手。
    Outside(&'a str),
    /// `time_ms` は期間の外だが、`end_ms` までが期間に掛かる。
    Span,
}

impl Arm<'_> {
    fn index(self) -> &'static str {
        match self {
            Self::Time => "events_by_time",
            Self::Category(_) => "events_by_category",
            Self::Tag(_) => "events_by_tag",
            Self::Connection(_) => "events_by_connection",
            Self::Outside(_) => "events_by_outside_producer",
            Self::Span => "events_by_span",
        }
    }
}

impl<'a> Selection<'a> {
    fn arms(&self) -> Vec<Arm<'a>> {
        let filter = self.filter;
        let outside = filter.producer.as_deref().filter(|p| *p != LOCAL_PRODUCER);
        let mut arms = if let Some(tag) = &filter.tag_key {
            vec![Arm::Tag(tag)]
        } else if let Some(producer) = outside {
            vec![Arm::Outside(producer)]
        } else if let Some(connection) = &filter.connection_key {
            vec![Arm::Connection(connection)]
        } else if self.merges_categories() {
            EventCategory::ALL
                .into_iter()
                .filter(|c| filter.categories.contains(c))
                .map(Arm::Category)
                .collect()
        } else {
            vec![Arm::Time]
        };
        if filter.period != EventPeriod::default() {
            arms.push(Arm::Span);
        }
        arms
    }

    /// 分類ごとの枝で読むか。少ない分類（メモなど）を、多い分類の間から探さずに済む。
    ///
    /// 枝を時刻の順に合わせるには、どの枝も次の 1 件を先に見つける。だから、分類が 2 つ以上で、当たりの
    /// 無い枝ができうる絞り込み（種類・文字・書き手）があるときは使わない（その枝を終わりまで読む）。
    /// 1 つだけなら、索引に無い種類で絞るときのほかは使う。
    fn merges_categories(&self) -> bool {
        let filter = self.filter;
        let searches = filter.text.as_deref().is_some_and(|t| !t.is_empty());
        match filter.categories.len() {
            0 => false,
            1 => filter.kinds.is_empty(),
            _ => filter.kinds.is_empty() && !searches && filter.producer.is_none(),
        }
    }

    /// 全部の枝を `UNION ALL` でつなぐ（`seq`・`time_ms` の 2 列）。
    fn push_arms(&self, query: &mut QueryBuilder<Sqlite>) {
        for (i, arm) in self.arms().into_iter().enumerate() {
            if i > 0 {
                query.push(" UNION ALL ");
            }
            self.push_arm(query, arm);
        }
    }

    fn push_arm(&self, query: &mut QueryBuilder<Sqlite>, arm: Arm<'_>) {
        let filter = self.filter;
        query
            .push("SELECT e.seq AS seq, e.time_ms AS time_ms FROM events e INDEXED BY ")
            .push(arm.index())
            .push(" WHERE ");
        match arm {
            Arm::Time => query.push("1"),
            Arm::Category(category) => query.push("e.category = ").push_bind(category.as_str()),
            Arm::Tag(key) => query.push("e.tag_key = ").push_bind(key.to_owned()),
            Arm::Connection(key) => query.push("e.connection_key = ").push_bind(key.to_owned()),
            // 部分索引を使わせるため、索引の条件もそのまま書く。
            Arm::Outside(producer) => query
                .push("e.producer <> 'local' AND e.producer = ")
                .push_bind(producer.to_owned()),
            Arm::Span => query.push("e.end_ms IS NOT NULL"),
        };
        if matches!(arm, Arm::Span) {
            self.push_span(query);
        } else {
            self.push_time_bounds(query);
        }
        query
            .push(" AND e.seq <= ")
            .push_bind(self.as_of_seq)
            .push(
                " AND NOT EXISTS (SELECT 1 FROM events n INDEXED BY events_replaced \
                 WHERE n.replaces_seq = e.seq AND n.seq <= ",
            )
            .push_bind(self.as_of_seq)
            .push(")");
        if !filter.include_voided {
            query.push(" AND e.voided = 0");
        }
        if !matches!(arm, Arm::Category(_)) {
            self.push_categories(query);
        }
        // 行を数えるときも同じ条件を使う。取得後に除くとページ境界がずれる。
        if filter.local_or_alarm {
            query.push(" AND ((e.producer = 'local' AND e.category <> 'alarm') OR (e.producer <> 'local' AND e.category = 'alarm'))");
        }
        if !filter.kinds.is_empty() {
            push_in(query, "e.kind", filter.kinds.iter().cloned());
        }
        for (column, value) in [
            ("e.producer", &filter.producer),
            ("e.tag_key", &filter.tag_key),
            ("e.connection_key", &filter.connection_key),
        ] {
            if let Some(value) = value {
                query.push(" AND ").push(column).push(" = ");
                query.push_bind(value.clone());
            }
        }
        if let Some(text) = filter.text.as_deref().filter(|t| !t.is_empty()) {
            let pattern = like_pattern(text);
            query.push(" AND (0");
            for column in ["e.text", "e.tag_name", "e.connection_name"] {
                query.push(" OR ").push(column).push(" LIKE ");
                query.push_bind(pattern.clone()).push(" ESCAPE '\\'");
            }
            query.push(")");
        }
    }

    /// `time_ms` が期間の中で、`after` より後ろ。進む側の端は、期間の端と `after` の厳しい方だけを
    /// 書く（両方を書くと、SQLite が期間の端から読み始めて `after` まで読み飛ばしうる）。
    fn push_time_bounds(&self, query: &mut QueryBuilder<Sqlite>) {
        let EventPeriod { from_ms, to_ms } = self.filter.period;
        let after_ms = self.after.map(|(time_ms, _)| time_ms);
        let (from, to, after_wins) = match (self.order, after_ms) {
            (_, None) => (from_ms, to_ms, false),
            (EventOrder::NewestFirst, Some(after)) => {
                let to = to_ms.filter(|to| *to < after);
                (from_ms, to, to.is_none())
            }
            (EventOrder::OldestFirst, Some(after)) => {
                let from = from_ms.filter(|from| *from > after);
                (from, to_ms, from.is_none())
            }
        };
        if let Some(from) = from {
            query.push(" AND e.time_ms >= ").push_bind(from);
        }
        if let Some(to) = to {
            query.push(" AND e.time_ms <= ").push_bind(to);
        }
        if after_wins {
            self.push_after(query);
        }
    }

    fn push_after(&self, query: &mut QueryBuilder<Sqlite>) {
        if let Some((time_ms, seq)) = self.after {
            let compare = match self.order {
                EventOrder::NewestFirst => " < (",
                EventOrder::OldestFirst => " > (",
            };
            query.push(" AND (e.time_ms, e.seq)").push(compare);
            query.push_bind(time_ms).push(", ").push_bind(seq).push(")");
        }
    }

    /// 期間つきで、`time_ms` は期間の外、`end_ms` までは期間に掛かるもの。
    fn push_span(&self, query: &mut QueryBuilder<Sqlite>) {
        let EventPeriod { from_ms, to_ms } = self.filter.period;
        // 始まりの端が無ければ、残るのは `time_ms` が終わりの端より後のものなので、遅い方もそれより後。
        if let Some(bound) = from_ms.or(to_ms) {
            query.push(" AND MAX(e.time_ms, e.end_ms) >= ");
            query.push_bind(bound);
        }
        if let Some(to) = to_ms {
            query
                .push(" AND MIN(e.time_ms, e.end_ms) <= ")
                .push_bind(to);
        }
        query.push(" AND (0");
        if let Some(from) = from_ms {
            query.push(" OR e.time_ms < ").push_bind(from);
        }
        if let Some(to) = to_ms {
            query.push(" OR e.time_ms > ").push_bind(to);
        }
        query.push(")");
        self.push_after(query);
    }

    /// 1 ページを読む SQL。並べて飛ばすのは枝の 2 列だけで行い、返す行だけを全部の列で読む。
    pub(super) fn page_query(&self, limit: i64, offset: i64) -> QueryBuilder<Sqlite> {
        let direction = match self.order {
            EventOrder::NewestFirst => "DESC",
            EventOrder::OldestFirst => "ASC",
        };
        let mut query = QueryBuilder::new(format!("SELECT {COLUMNS} FROM ("));
        self.push_arms(&mut query);
        query.push(format!(
            " ORDER BY time_ms {direction}, seq {direction} LIMIT "
        ));
        query.push_bind(limit).push(" OFFSET ").push_bind(offset);
        query.push(format!(
            ") p CROSS JOIN events e ON e.seq = p.seq \
             ORDER BY p.time_ms {direction}, p.seq {direction}"
        ));
        query
    }

    /// 件数の SQL。[`MAX_COUNT`] を 1 件でも超えたら、そこで数えるのをやめる。
    pub(super) fn count_query(&self) -> QueryBuilder<Sqlite> {
        let mut query = QueryBuilder::new("SELECT COUNT(*) FROM (");
        self.push_arms(&mut query);
        query.push(" LIMIT ").push_bind(MAX_COUNT + 1).push(")");
        query
    }

    fn push_categories(&self, query: &mut QueryBuilder<Sqlite>) {
        let categories = &self.filter.categories;
        if !categories.is_empty() {
            let names = categories.iter().map(|c| c.as_str().to_owned());
            push_in(query, "e.category", names);
        }
    }
}

fn push_in(query: &mut QueryBuilder<Sqlite>, column: &str, values: impl Iterator<Item = String>) {
    query.push(" AND ").push(column).push(" IN (");
    let mut list = query.separated(", ");
    for value in values {
        list.push_bind(value);
    }
    query.push(")");
}

/// 部分一致の LIKE の形。`%`・`_` と、逃がす文字そのものを逃がす。
fn like_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

async fn fetch(
    conn: &mut SqliteConnection,
    selection: &Selection<'_>,
    limit: i64,
    offset: i64,
) -> Result<Vec<EventRecord>, EventStoreError> {
    let mut query = selection.page_query(limit, offset);
    let rows = query.build().fetch_all(conn).await?;
    rows.iter().map(read_record).collect()
}

/// 返す列（`e` は `events`）。`internal_detail` は読まない。
const COLUMNS: &str = "e.seq, e.event_id, e.revision, e.producer, e.producer_event_id, \
     e.category, e.kind, e.time_ms, e.end_ms, e.day, e.recorded_at_ms, e.tag_key, e.tag_name, \
     e.connection_key, e.connection_name, e.level, e.value, e.limit_value, e.unit, e.text, \
     e.actor_uid, e.actor_name, e.voided, e.payload";

fn read_record(row: &SqliteRow) -> Result<EventRecord, EventStoreError> {
    let seq: i64 = row.try_get("seq")?;
    let corrupt =
        |what: &str| EventStoreError::Corrupt(format!("seq {seq} の {what} が読めません"));
    let category: String = row.try_get("category")?;
    let payload: Option<String> = row.try_get("payload")?;
    Ok(EventRecord {
        seq,
        event_id: row.try_get("event_id")?,
        revision: row.try_get("revision")?,
        producer: row.try_get("producer")?,
        producer_event_id: row.try_get("producer_event_id")?,
        category: EventCategory::parse(&category).ok_or_else(|| corrupt("category"))?,
        kind: row.try_get("kind")?,
        time_ms: row.try_get("time_ms")?,
        end_ms: row.try_get("end_ms")?,
        day: read_day(row, "day")?,
        recorded_at_ms: row.try_get("recorded_at_ms")?,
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
        voided: row.try_get("voided")?,
        payload: payload
            .map(|p| serde_json::from_str(&p).map_err(|_| corrupt("payload")))
            .transpose()?,
    })
}

fn read_activity(row: &SqliteRow) -> Result<DayActivity, EventStoreError> {
    Ok(DayActivity {
        version: row.try_get("version")?,
        first_alive_ms: row.try_get("first_alive_ms")?,
        last_alive_ms: row.try_get("last_alive_ms")?,
        alive_minutes: row.try_get("alive_minutes")?,
    })
}

fn read_day(row: &SqliteRow, column: &str) -> Result<LocalDate, EventStoreError> {
    read_optional_day(row, column)?
        .ok_or_else(|| EventStoreError::Corrupt(format!("{column} がありません")))
}

fn read_optional_day(row: &SqliteRow, column: &str) -> Result<Option<LocalDate>, EventStoreError> {
    row.try_get::<Option<String>, _>(column)?
        .map(|day| {
            LocalDate::parse_yyyymmdd(&day)
                .ok_or_else(|| EventStoreError::Corrupt(format!("{column} が読めません: {day}")))
        })
        .transpose()
}

/// ` FROM event_gaps WHERE ...`（期間に掛かる欠け）を足す。
fn push_gaps_in_period(
    query: &mut QueryBuilder<Sqlite>,
    period: EventPeriod,
    producer: Option<&str>,
    now: Now,
) {
    // 書いた時と今の時差が違っても落とさないよう、日は余裕を付けて索引で引き、時刻で絞る。
    const SLACK_MS: i64 = 2 * 86_400_000;
    let (min, max) = (*TIME_RANGE_MS.start(), *TIME_RANGE_MS.end());
    let from = period.from_ms.unwrap_or(min);
    let to = period.to_ms.unwrap_or(max);
    let day = |ms: i64| now.day_of(ms.clamp(min, max)).to_yyyymmdd();
    query
        .push(" FROM event_gaps WHERE first_day <= ")
        .push_bind(day(to + SLACK_MS))
        .push(" AND last_day >= ")
        .push_bind(day(from - SLACK_MS))
        .push(" AND CASE WHEN from_ms IS NULL THEN first_day <= ")
        .push_bind(day(to))
        .push(" AND last_day >= ")
        .push_bind(day(from))
        .push(" ELSE from_ms <= ")
        .push_bind(to)
        .push(" AND to_ms >= ")
        .push_bind(from)
        .push(" END");
    if let Some(producer) = producer {
        query
            .push(" AND producer = ")
            .push_bind(producer.to_owned());
    }
}

async fn gap_exists(
    conn: &mut SqliteConnection,
    filter: &EventFilter,
    now: Now,
) -> Result<bool, EventStoreError> {
    let mut query = QueryBuilder::new("SELECT EXISTS (SELECT 1");
    push_gaps_in_period(&mut query, filter.period, filter.producer.as_deref(), now);
    query.push(")");
    Ok(query.build().fetch_one(conn).await?.try_get(0)?)
}

/// 欠けを読む SQL（`WHERE` の終わりまで）に、並びと上限を足して読む。
async fn fetch_gaps(
    conn: &mut SqliteConnection,
    mut query: QueryBuilder<Sqlite>,
) -> Result<EventGaps, EventStoreError> {
    query
        .push(" ORDER BY first_day, gap_id LIMIT ")
        .push_bind(i64::from(MAX_PAGE) + 1);
    let mut gaps = query
        .build()
        .fetch_all(conn)
        .await?
        .iter()
        .map(read_gap)
        .collect::<Result<Vec<_>, _>>()?;
    let more = gaps.len() > MAX_PAGE as usize;
    gaps.truncate(MAX_PAGE as usize);
    Ok(EventGaps { gaps, more })
}

fn read_gap(row: &SqliteRow) -> Result<EventGap, EventStoreError> {
    let reason: String = row.try_get("reason")?;
    let reason = GapReason::parse(&reason)
        .ok_or_else(|| EventStoreError::Corrupt(format!("欠けの理由が読めません: {reason}")))?;
    let pair = |a: &str, b: &str| -> Result<Option<(i64, i64)>, EventStoreError> {
        let (a, b): (Option<i64>, Option<i64>) = (row.try_get(a)?, row.try_get(b)?);
        Ok(a.zip(b))
    };
    Ok(EventGap {
        gap_id: row.try_get("gap_id")?,
        producer: row.try_get("producer")?,
        reason,
        first_day: read_day(row, "first_day")?,
        last_day: read_day(row, "last_day")?,
        seq: pair("from_seq", "to_seq")?,
        time_ms: pair("from_ms", "to_ms")?,
        count: row.try_get("missing_count")?,
        // 捨てた件数を再送するための id は内部の控えなので、外には出さない。
        producer_event_id: if reason == GapReason::Rejected {
            row.try_get("producer_event_id")?
        } else {
            None
        },
        detail: row.try_get("detail")?,
        recorded_at_ms: row.try_get("recorded_at_ms")?,
    })
}

/// 書き手と、有効な日・取り終えた日。
struct ProducerSpan {
    producer: String,
    label: String,
    first_day: LocalDate,
    last_day: Option<LocalDate>,
    complete_through_day: Option<LocalDate>,
}

impl ProducerSpan {
    /// `day` に有効なら、その日の分。
    fn on(&self, day: LocalDate) -> Option<DayProducer> {
        if day < self.first_day || self.last_day.is_some_and(|last| day > last) {
            return None;
        }
        let completion = if self.producer == LOCAL_PRODUCER {
            DayCompletion::ByGaps
        } else if self.complete_through_day.is_some_and(|done| day <= done) {
            DayCompletion::Complete
        } else {
            DayCompletion::Incomplete
        };
        Some(DayProducer {
            producer: self.producer.clone(),
            label: self.label.clone(),
            completion,
        })
    }
}

/// 範囲のどこかで有効な書き手。取り終えた日は、その書き手の履歴（閉じた物も含む）の中でいちばん後の
/// 日。今日以降の日は、時計が先へ飛んでいたときの誤りなので見ない（次に書くときに直る）。
async fn fetch_producers(
    conn: &mut SqliteConnection,
    first_day: &str,
    last_day: &str,
    today: LocalDate,
) -> Result<Vec<ProducerSpan>, EventStoreError> {
    sqlx::query(
        "SELECT producer, label, first_day, last_day, \
           (SELECT MAX(f.complete_through_day) FROM event_feeds f \
            WHERE f.producer = p.producer AND f.complete_through_day < ?1) AS complete_day \
         FROM event_producers p \
         WHERE first_day <= ?3 AND (last_day IS NULL OR last_day >= ?2) ORDER BY producer",
    )
    .bind(today.to_yyyymmdd())
    .bind(first_day)
    .bind(last_day)
    .fetch_all(conn)
    .await?
    .iter()
    .map(|row| {
        Ok(ProducerSpan {
            producer: row.try_get("producer")?,
            label: row.try_get("label")?,
            first_day: read_day(row, "first_day")?,
            last_day: read_optional_day(row, "last_day")?,
            complete_through_day: read_optional_day(row, "complete_day")?,
        })
    })
    .collect()
}

#[cfg(test)]
mod bounded_read_tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    const SLOW_QUERY: &str = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL \
        SELECT x+1 FROM n WHERE x < 1000000000) SELECT max(x) FROM n";

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true))
            .await
            .unwrap();
        sqlx::query("CREATE TEMP TABLE marker (id INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn assert_reusable(pool: &SqlitePool) {
        // 同じ接続を再利用する。残ったハンドラがあればこの SQL も中断される。
        let count: i64 = tokio::time::timeout(
            Duration::from_secs(3),
            sqlx::query_scalar(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL \
                SELECT x+1 FROM n WHERE x < 10000) SELECT count(*) FROM n",
            )
            .fetch_one(pool),
        )
        .await
        .expect("中断した接続がプールに戻らない")
        .unwrap();
        assert_eq!(count, 10_000);
        sqlx::query("INSERT INTO marker VALUES (1)")
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn deadline_interrupts_sql_and_cleans_up_connection() {
        let pool = pool().await;
        let result = bounded_read(&pool, Duration::from_millis(100), |conn| {
            Box::pin(async move {
                Ok(sqlx::query_scalar::<_, i64>(SLOW_QUERY)
                    .fetch_one(conn)
                    .await?)
            })
        })
        .await;
        assert!(matches!(result, Err(EventStoreError::Storage(msg)) if msg.contains("時間切れ")));
        assert_reusable(&pool).await;
    }

    #[tokio::test]
    async fn dropping_waiter_interrupts_sql_and_cleans_up_connection() {
        let pool = pool().await;
        let reader_pool = pool.clone();
        let (started, running) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(async move {
            bounded_read(&reader_pool, Duration::from_secs(30), move |conn| {
                Box::pin(async move {
                    started.send(()).unwrap();
                    Ok(sqlx::query_scalar::<_, i64>(SLOW_QUERY)
                        .fetch_one(conn)
                        .await?)
                })
            })
            .await
        });
        running.await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_reusable(&pool).await;
    }
}
