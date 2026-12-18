//! 出来事の正本（docs/historian/event-store-design.md §3、#1554 H2）。
//!
//! 接続の切断と復帰・収集の開始と停止・上下限の超過・メモ・警報などを、値とは別に長く残す SQLite
//! （`<時系列データの置き場>/events/events.sqlite3`）。[`crate::archive`] が日ごとの控えを作る。
//!
//! ## 開く・閉じる
//!
//! [`EventStore::open`] は、`events/` の専用の排他を取ってから DB を開く。普通のパスと、握った
//! フォルダ（[`DataPlace::Managed`]。本体・`-wal`・`-shm` を握ったまま開く）の両方で開ける。
//! 使用中・知らない形式の版・壊れている、は別の誤りで返し、DB は作り直さない。空（0 バイト）の
//! ファイルだけは、作りかけとみなして初期化する。
//!
//! [`EventStore::close`] は、DB を閉じる → 握りを返す → 排他を返す、の順。
//!
//! ## 約束
//!
//! - 書く関数はどれも 1 つのトランザクションで、`Ok` なら確定している。`Err` なら何も残らない。
//! - `events` は追記だけ。直す・取り消すは次の版を足す。
//! - 日の版（`event_days.version`）は、その日の出来事・欠け・取り終えた日・有効な書き手が変わると、
//!   同じトランザクションで進む。行があるのは、出来事か [`EventStore::mark_alive`] のあった日だけ。
//! - 読む関数（`read.rs`）は書き込みのロックを取らず、書く関数を待たせない。
//! - DB を触る future は途中で捨てない（タスクを `abort()` しない）。
//!
//! ## 前回の異常終了
//!
//! 開くたびに `event_runs` に 1 行足す。閉じられていない前の回があれば、異常終了の出来事と、
//! 確かだった最後の時刻（今より先なら、記録した時刻のうち今以下でいちばん後）から今までの「観測不明」の欠けを、新しい回と同じトランザクションで残す。

use std::sync::{Arc, Mutex};

use banto_instance_lock::{InstanceLockError, InstanceLockGuard};
use banto_safe_root::sqlite::{PinnedSqlite, JOURNAL_SIZE_LIMIT};
use banto_safe_root::ManagedDir;
use banto_tstore::{Clock, DataPlace, LocalDate};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::{Row, Sqlite, Transaction};

mod alarm;
mod feed;
mod read;
mod schema;
mod types;
mod write;

pub(crate) use read::snapshot::{EventSnapshot, SnapshotRow};

pub use alarm::{AlarmCursor, AlarmPageResult, AlarmReset};
pub use read::{
    DayActivity, DayCompletion, DayProducer, DayRecord, DayRecords, EventCursor, EventFilter,
    EventGap, EventGaps, EventList, EventOrder, EventPage, EventPeriod, EventRecord, MAX_COUNT,
    MAX_DAYS, MAX_PAGE,
};
pub use schema::SCHEMA_VERSION;
pub use types::{
    Appended, EventBody, EventCategory, EventRejection, EventRevision, EventStoreError, EventVoid,
    FeedCommit, FeedState, GapRange, GapReason, NewEvent, NewGap,
};

#[cfg(test)]
mod tests;

/// 正本を置くフォルダ（時系列データの置き場の直下）。
pub const EVENTS_DIR: &str = "events";
/// 正本の DB のファイル名。
pub const EVENTS_DB_FILE: &str = "events.sqlite3";
/// 排他のファイル（持ち主の診断。Windows の排他の実体は名前付き mutex）。
pub const EVENTS_LOCK_FILE: &str = "events.lock";
/// この PC の中の書き手（収集・メモ・帳票・締める処理）。開いたときに登録される。
pub const LOCAL_PRODUCER: &str = "local";
/// 異常終了の出来事の `kind`（分類は [`EventCategory::Store`]）。
pub const KIND_ABNORMAL_END: &str = "abnormal_end";
/// 締めた日の値に後から書き込みがあり、締め直した。
pub const KIND_ARCHIVE_REWRITTEN: &str = "archive_rewritten";
/// 2 段目への書き出しに失敗した。
pub const KIND_ARCHIVE_FAILED: &str = "archive_failed";

/// 開いた正本。`&self` で並行に書ける（SQLite が 1 つずつにする）。
pub struct EventStore {
    // `close` せずに捨てたときの順（pool → 握り → 排他）のため、この並びを変えない。
    pool: SqlitePool,
    held: Mutex<Option<Held>>,
    clock: Arc<dyn Clock>,
    store_id: String,
    run_id: i64,
    lock_warning: Option<String>,
}

/// DB を閉じ終えるまで持つもの。上から順に返す（排他が最後）。
struct Held {
    _pin: Option<PinnedSqlite>,
    _events_dir: Option<ManagedDir>,
    _place: DataPlace,
    lock: InstanceLockGuard,
}

/// 書き込みの時点の時計。
#[derive(Clone, Copy)]
struct Now {
    ms: i64,
    offset_ms: i64,
}

impl Now {
    fn day_of(self, ms: i64) -> LocalDate {
        LocalDate::from_epoch_ms(ms, self.offset_ms)
    }

    fn today(self) -> LocalDate {
        self.day_of(self.ms)
    }
}

impl EventStore {
    /// `place`（時系列データの置き場）の正本を開く。無ければ作る。`host_kind` は、使用中のときに
    /// 相手へ見せる持ち主の種類（`"desktop"` など）。
    pub async fn open(
        place: &DataPlace,
        clock: Arc<dyn Clock>,
        host_kind: &str,
    ) -> Result<Self, EventStoreError> {
        let (pool, held) = connect(place, host_kind).await?;
        match begin_run(&pool, clock.as_ref()).await {
            Ok((store_id, run_id)) => Ok(Self {
                pool,
                lock_warning: held.lock.diagnostics_warning().map(str::to_owned),
                held: Mutex::new(Some(held)),
                clock,
                store_id,
                run_id,
            }),
            Err(err) => {
                pool.close().await;
                drop(held);
                Err(err)
            }
        }
    }

    /// 正本の id（作ったときの乱数、32 桁の 16 進）。
    pub fn store_id(&self) -> &str {
        &self.store_id
    }

    /// 排他は取れたが、持ち主の診断のファイルを書けなかった理由。呼ぶ側がログに出す。
    pub fn lock_warning(&self) -> Option<&str> {
        self.lock_warning.as_deref()
    }

    /// 正常な終わりを書いて閉じる。終わりを書けなくても DB は閉じて `Err` を返す（次に開いたとき
    /// 異常終了になる）。途中で捨てると、握りと排他は `self` が消えるまで残る。2 回目は何もしない。
    ///
    /// 書けずに残った出来事や、まだ欠けに残していない捨てた分があるときは、代わりに
    /// [`EventStore::close_without_mark`] を使う。
    pub async fn close(&self) -> Result<(), EventStoreError> {
        let marked = if self.pool.is_closed() {
            Ok(())
        } else {
            sqlx::query("UPDATE event_runs SET closed_at_ms = ? WHERE run_id = ?")
                .bind(self.clock.now_ms())
                .bind(self.run_id)
                .execute(&self.pool)
                .await
                .map(|_| ())
        };
        self.close_without_mark().await;
        Ok(marked?)
    }

    /// 正常な終わりを書かずに閉じる。次に開いたとき、確かだった最後の時刻からの欠けが残る。
    pub async fn close_without_mark(&self) {
        self.pool.close().await;
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(held);
    }

    /// 生きている印（1 分ごと）。今日の「動いていた時間」を進め、無ければ今日の行を作る。これでは
    /// 日の版を進めない。動いていた分は、最後の印より後の分が来たときだけ数えるので、時計が戻っている間は
    /// 増えない。
    ///
    /// `confirmed_through_ms` は、**その時刻までの出来事と欠けを全部確定した**と呼ぶ側が言える時刻
    /// （言えなければ `None`）。今より先は今までとする。前の値より前でもそのまま入れる（戻すと
    /// 前回の異常終了の欠けが広がるだけで、時計が先へ飛んだ後に直ったときも欠けが今を越えない）。
    ///
    /// 今日より先まで延びている欠けがあれば、終わりを今までに縮める（元の範囲は控える）。縮めた欠けの
    /// 書いた時刻が今以前になれば（時計が直れば）、元の範囲に戻す。掛かる日の版は進む。開いたときにも
    /// 同じことをする。
    pub async fn mark_alive(
        &self,
        confirmed_through_ms: Option<i64>,
    ) -> Result<(), EventStoreError> {
        let mut tx = self.begin().await?;
        let now = read_clock(self.clock.as_ref())?;
        feed::follow_clock_for_gaps(&mut tx, now).await?;
        sqlx::query(
            "INSERT INTO event_days (day, version, first_alive_ms, last_alive_ms, alive_minutes) \
             VALUES (?1, 1, ?2, ?2, 1) \
             ON CONFLICT (day) DO UPDATE SET \
               alive_minutes = alive_minutes \
                 + (last_alive_ms IS NULL OR ?2 / 60000 > last_alive_ms / 60000), \
               first_alive_ms = MIN(COALESCE(first_alive_ms, ?2), ?2), \
               last_alive_ms = MAX(COALESCE(last_alive_ms, ?2), ?2)",
        )
        .bind(now.today().to_yyyymmdd())
        .bind(now.ms)
        .execute(&mut *tx)
        .await?;
        if let Some(through) = confirmed_through_ms {
            sqlx::query("UPDATE event_runs SET confirmed_through_ms = ? WHERE run_id = ?")
                .bind(through.min(now.ms))
                .bind(self.run_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 書くトランザクション。読んでから書くので、初めに書き込みのロックを取る。
    async fn begin(&self) -> Result<Transaction<'static, Sqlite>, EventStoreError> {
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }
}

fn read_clock(clock: &dyn Clock) -> Result<Now, EventStoreError> {
    let now = Now {
        ms: clock.now_ms(),
        offset_ms: clock.utc_offset_ms(),
    };
    types::check_time("PC の時計", now.ms).map_err(EventStoreError::InvalidInput)?;
    Ok(now)
}

/// 排他 → 握り → DB の順に開く。失敗したら、取った物は逆の順で返る。
async fn connect(
    place: &DataPlace,
    host_kind: &str,
) -> Result<(SqlitePool, Held), EventStoreError> {
    let storage = |err: &dyn std::fmt::Display| {
        EventStoreError::Storage(format!(
            "{}: {err}",
            place.path().join(EVENTS_DIR).display()
        ))
    };
    let locked = |err: InstanceLockError| match err {
        InstanceLockError::AlreadyHeld { owner } => EventStoreError::AlreadyOpen { owner },
        InstanceLockError::Io(err) => storage(&err),
    };
    let mutex_name = |scope: &str| format!("Global\\BantoHistorianEvents.{scope}");
    match place {
        DataPlace::Path(root) => {
            let dir = root.join(EVENTS_DIR);
            let db = dir.join(EVENTS_DB_FILE);
            // 親（`events/`）もここで作られる。
            let (scope, _) = banto_instance_lock::path_scope_id(&db).map_err(|e| storage(&e))?;
            let lock = banto_instance_lock::try_acquire(
                &mutex_name(&scope),
                &dir.join(EVENTS_LOCK_FILE),
                host_kind,
            )
            .map_err(locked)?;
            let options = SqliteConnectOptions::new()
                .filename(&db)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true)
                .pragma("journal_size_limit", JOURNAL_SIZE_LIMIT.to_string());
            let pool = SqlitePoolOptions::new().connect_with(options).await?;
            let held = Held {
                _pin: None,
                _events_dir: None,
                _place: place.clone(),
                lock,
            };
            Ok((pool, held))
        }
        DataPlace::Managed { dir, expected } => {
            // `expected` の確かめはこのフォルダの記述子も見るので、作るときに同じ形を付ける。
            let events = dir
                .ensure_child_dir(EVENTS_DIR, expected.as_ref())
                .map_err(|e| storage(&e))?;
            let (scope, _) = banto_instance_lock::path_scope_id_in(
                events.final_path(),
                std::ffi::OsStr::new(EVENTS_DB_FILE),
            )
            .map_err(|e| storage(&e))?;
            let lock = banto_instance_lock::try_acquire_in(
                &mutex_name(&scope),
                &events,
                EVENTS_LOCK_FILE,
                host_kind,
            )
            .map_err(locked)?;
            let pin = match expected {
                Some(expected) => events.pin_sqlite_checked(EVENTS_DB_FILE, expected),
                None => events.pin_sqlite(EVENTS_DB_FILE),
            }
            .map_err(|e| storage(&e))?;
            let pool = pin.connect().await?;
            let held = Held {
                _pin: Some(pin),
                _events_dir: Some(events),
                _place: place.clone(),
                lock,
            };
            Ok((pool, held))
        }
    }
}

/// 形式を確かめ（空なら作り）、閉じられていない前の回を始末して、新しい回を始める。全部で 1 つの
/// トランザクションなので、途中で落ちても、次に開いたときに初めからやり直すだけになる。
async fn begin_run(pool: &SqlitePool, clock: &dyn Clock) -> Result<(String, i64), EventStoreError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = read_clock(clock)?;
    let store_id = schema::create_or_check(&mut tx, now.ms).await?;
    feed::register(&mut tx, LOCAL_PRODUCER, "この PC", now).await?;
    feed::follow_clock_for_gaps(&mut tx, now).await?;

    let unsettled = sqlx::query(
        "SELECT run_id, opened_at_ms, confirmed_through_ms FROM event_runs \
         WHERE closed_at_ms IS NULL AND abnormal_found_at_ms IS NULL ORDER BY run_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    for run in &unsettled {
        let run_id: i64 = run.try_get("run_id")?;
        let opened_at_ms: i64 = run.try_get("opened_at_ms")?;
        let confirmed_through_ms: i64 = run.try_get("confirmed_through_ms")?;
        // 確かだった時刻が今より先（時計が先へ飛んでいた）なら、今以下でいちばん後の記録した時刻から。
        let gap_from_ms = if confirmed_through_ms <= now.ms {
            confirmed_through_ms
        } else {
            sqlx::query(
                "SELECT MAX(t) FROM (\
                   SELECT opened_at_ms AS t FROM event_runs \
                   UNION ALL SELECT confirmed_through_ms FROM event_runs \
                   UNION ALL SELECT closed_at_ms FROM event_runs) WHERE t <= ?",
            )
            .bind(now.ms)
            .fetch_one(&mut *tx)
            .await?
            .try_get::<Option<i64>, _>(0)?
            .unwrap_or(now.ms)
        };
        let mut body = EventBody::new(EventCategory::Store, KIND_ABNORMAL_END, now.ms);
        body.text = Some("前回は正常に終わっていません".into());
        body.payload = Some(serde_json::json!({
            "runId": run_id,
            "openedAtMs": opened_at_ms,
            "confirmedThroughMs": confirmed_through_ms,
        }));
        let event = NewEvent {
            producer: LOCAL_PRODUCER.into(),
            producer_event_id: format!("{KIND_ABNORMAL_END}:{run_id}"),
            body,
        };
        write::append_one(&mut tx, &event, now).await??;
        let gap = NewGap {
            producer: LOCAL_PRODUCER.into(),
            reason: GapReason::Unobserved,
            range: GapRange::Time {
                from_ms: gap_from_ms,
                to_ms: now.ms,
            },
            count: None,
        };
        feed::insert_gap(&mut tx, &gap, now).await?;
        sqlx::query("UPDATE event_runs SET abnormal_found_at_ms = ? WHERE run_id = ?")
            .bind(now.ms)
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
    }

    let run_id = sqlx::query(
        "INSERT INTO event_runs (opened_at_ms, confirmed_through_ms) VALUES (?1, ?1) \
         RETURNING run_id",
    )
    .bind(now.ms)
    .fetch_one(&mut *tx)
    .await?
    .try_get(0)?;
    tx.commit().await?;
    Ok((store_id, run_id))
}
