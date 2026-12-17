//! 出来事の正本の計測（event-store-design §6）。件数の多い正本を作り、大きさ・書く速さ・読む時間を
//! 測って、Markdown の表で出す。
//!
//! ```text
//! cargo run --release -p banto-historian --example event_store_bench -- <フォルダ> [件数] [--keep]
//! ```
//!
//! - 正本は `<フォルダ>/event-store-bench/` に作り、終わったら消す（失敗しても消す）。`--keep` なら
//!   残し、次に同じ件数で走らせたときに使い回す。ほかの場所には書かない。
//! - 件数の既定は 1,000 万。1,000 万件で空きが 10 GB ほど要る。
//! - 中身は 10 年分・タグ 200 個。上下限 87 %・収集 8 %・メモ 2 %・警報 2.5 %・ほか 0.5 %。期間つきは
//!   2 % 余り、メモの 4 件に 1 件は直した版（その一部は取り消し）を持つ。まとめて作る分は SQL で直に
//!   入れ、書く速さは [`EventStore::append`] で別に測る。
//! - **冷えた**: 正本を閉じ、OS のファイルの控えを捨ててから開いた後の 1 回目（捨てるのは Windows
//!   だけ。ほかの OS では、閉じて開き直すだけ）。**温まった**: 同じ口で続けて読んだ 2 回目。
//!   一覧（`list_events`）は、件数を数える時間を含む。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use banto_historian::events::{
    EventBody, EventCategory, EventFilter, EventOrder, EventPeriod, EventStore, NewEvent,
    EVENTS_DB_FILE, EVENTS_DIR,
};
use banto_tstore::{DataPlace, LocalDate, ManualClock};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqliteSynchronous};
use sqlx::{Connection, Row};

type AnyError = Box<dyn std::error::Error>;

const DAY: i64 = 86_400_000;
const JST: i64 = 9 * 3_600_000;
/// 測る時点の今（2026-12-18 09:00 JST）。
const NOW: i64 = 1_797_552_000_000;
const SPAN: i64 = 3650 * DAY;
const PAGE: u32 = 50;
const BATCH: usize = 100;

/// `?1` 番から `?2` 番の手前までの出来事。`?3` は始まりの時刻、`?4` は間隔。
const FILL: &str = "
WITH RECURSIVE n (i) AS (SELECT ?1 UNION ALL SELECT i + 1 FROM n WHERE i + 1 < ?2),
r AS (SELECT i, (i * 2654435761) % 4294967296 AS h, (i * 40503 + 12345) % 65536 AS g,
        ?3 + i * ?4 AS t FROM n),
k AS (SELECT *, h % 1000 AS p, ((h / 1000) % 200) * ((g % 200) + 1) / 200 AS tag,
        (h / 7) % 10 AS conn FROM r)
INSERT INTO events (event_id, revision, producer, producer_event_id, category, kind, time_ms,
  end_ms, day, recorded_at_ms, tag_key, tag_name, connection_key, connection_name, level, value,
  limit_value, unit, text, voided, payload)
SELECT lower(hex(randomblob(16))), 1,
  CASE WHEN p BETWEEN 970 AND 994 THEN 'alarm-1' ELSE 'local' END,
  CASE WHEN p BETWEEN 970 AND 994 THEN 'alarm:' || i ELSE lower(hex(randomblob(16))) END,
  CASE WHEN p < 870 THEN 'threshold' WHEN p < 950 THEN 'collection' WHEN p < 970 THEN 'note'
       WHEN p < 995 THEN 'alarm' WHEN p < 999 THEN 'report' ELSE 'store' END,
  CASE WHEN p < 435 THEN 'limit_exceeded' WHEN p < 870 THEN 'limit_cleared'
       WHEN p < 910 THEN 'connection_lost' WHEN p < 950 THEN 'connection_restored'
       WHEN p < 970 THEN 'memo' WHEN p < 995 THEN 'alarm' WHEN p < 999 THEN 'source_changed'
       ELSE 'late_write' END,
  t, CASE WHEN p BETWEEN 960 AND 982 THEN t + 60000 * (1 + g % 600) END,
  strftime('%Y%m%d', (t + 32400000) / 1000, 'unixepoch'), t + 50,
  CASE WHEN p < 870 OR p BETWEEN 950 AND 959 THEN CAST(tag + 1 AS TEXT) END,
  CASE WHEN p < 870 OR p BETWEEN 950 AND 959 THEN '炉' || (tag / 20) || ' 温度 ' || tag END,
  CASE WHEN p < 950 THEN CAST(conn + 1 AS TEXT) END, CASE WHEN p < 950 THEN 'PLC ' || conn END,
  CASE WHEN p < 870 THEN CASE g % 2 WHEN 0 THEN 'high' ELSE 'low' END END,
  CASE WHEN p < 870 THEN 80.0 + (g % 1000) / 37.0 END, CASE WHEN p < 870 THEN 100.5 END,
  CASE WHEN p < 870 THEN '℃' END,
  CASE WHEN p BETWEEN 950 AND 969 THEN 'ロット ' || i || ' の段取り替え。条件を見直した'
       WHEN p BETWEEN 970 AND 994 THEN '警報 ' || (g % 500) || ' ポンプの過負荷' END, 0,
  CASE WHEN p BETWEEN 970 AND 994
       THEN '{\"code\":' || (g % 500) || ',\"priority\":\"high\",\"ack\":false}' END
FROM k";

/// `?1` より後に足したメモの 4 件に 1 件を直す（40 件に 1 件は取り消す）。
const REVISE: &str = "
INSERT INTO events (event_id, revision, producer, producer_event_id, category, kind, time_ms,
  end_ms, day, recorded_at_ms, tag_key, tag_name, connection_key, connection_name, text, voided,
  payload, replaces_seq)
SELECT event_id, 2, producer, lower(hex(randomblob(16))), category, kind, time_ms, end_ms, day,
  recorded_at_ms + 3600000, tag_key, tag_name, connection_key, connection_name, '直した ' || text,
  seq % 40 = 0, payload, seq
FROM events WHERE seq > ?1 AND category = 'note' AND seq % 4 = 0 AND revision = 1";

#[tokio::main]
async fn main() -> Result<(), AnyError> {
    let (mut args, mut keep) = (Vec::new(), false);
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--keep" => keep = true,
            _ => args.push(arg),
        }
    }
    let folder = args
        .first()
        .ok_or("使い方: event_store_bench <フォルダ> [件数] [--keep]")?;
    let events: i64 = args.get(1).map_or(Ok(10_000_000), |n| n.parse())?;
    if events < 1 {
        return Err("件数は 1 以上にしてください".into());
    }
    let bench = Bench {
        root: Path::new(folder).join("event-store-bench"),
        clock: Arc::new(ManualClock::new(NOW, JST)),
        events,
    };
    let result = bench.run().await;
    if !keep && bench.root.exists() {
        std::fs::remove_dir_all(&bench.root)?;
    }
    result
}

struct Bench {
    root: PathBuf,
    clock: Arc<ManualClock>,
    events: i64,
}

/// 測る読み方。
enum Reading {
    /// `list_events` と、飛ばす件数。
    List(EventFilter, u64),
    /// `read_events` の最初のページ。
    Cursor(EventFilter),
    /// `day_records` の 366 日。
    Days,
    /// 1 日分の全部の版（Parquet の書き出しと同じ読み方）。
    WholeDay,
}

impl Bench {
    async fn run(&self) -> Result<(), AnyError> {
        let db = self.db();
        if db.exists() {
            println!("前の正本を使います: {}", db.display());
        } else {
            self.measure_writing("空の正本").await?;
            let started = Instant::now();
            self.fill().await?;
            println!("作る時間: {:.0} 秒", started.elapsed().as_secs_f64());
        }
        let bytes = std::fs::metadata(&db)?.len();
        println!(
            "大きさ: {:.2} GB（1 件あたり {} バイト）",
            bytes as f64 / 1e9,
            bytes / self.events as u64
        );
        self.measure_writing(&format!("{} 件の正本", self.events))
            .await?;

        println!("\n| 読み方 | 行 | 件数 | 冷えた | 温まった |");
        println!("| --- | --- | --- | --- | --- |");
        for (name, reading) in readings() {
            self.measure_reading(name, &reading).await?;
        }
        Ok(())
    }

    fn db(&self) -> PathBuf {
        self.root.join(EVENTS_DIR).join(EVENTS_DB_FILE)
    }

    async fn open(&self) -> Result<EventStore, AnyError> {
        let place = DataPlace::Path(self.root.clone());
        Ok(EventStore::open(&place, self.clock.clone(), "bench").await?)
    }

    async fn connect(&self) -> Result<SqliteConnection, AnyError> {
        let options = SqliteConnectOptions::new()
            .filename(self.db())
            .synchronous(SqliteSynchronous::Off)
            .pragma("cache_size", "-1000000");
        Ok(SqliteConnection::connect_with(&options).await?)
    }

    /// 出来事を作る。表と書き手は、正本を開いて作った物を使う。
    async fn fill(&self) -> Result<(), AnyError> {
        let store = self.open().await?;
        store.register_producer("alarm-1", "警報サーバー").await?;
        store.close().await?;
        let mut conn = self.connect().await?;
        const CHUNK: i64 = 50_000;
        let mut from = 0;
        while from < self.events {
            let to = (from + CHUNK).min(self.events);
            let mut tx = conn.begin().await?;
            let last: i64 = sqlx::query("SELECT COALESCE(MAX(seq), 0) FROM events")
                .fetch_one(&mut *tx)
                .await?
                .try_get(0)?;
            sqlx::query(FILL)
                .bind(from)
                .bind(to)
                .bind(NOW - SPAN)
                .bind(SPAN / self.events)
                .execute(&mut *tx)
                .await?;
            sqlx::query(REVISE).bind(last).execute(&mut *tx).await?;
            tx.commit().await?;
            from = to;
        }
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&mut conn)
            .await?;
        conn.close().await?;
        Ok(())
    }

    /// 100 件ずつのまとめを、空なら 2,000 件、あるなら 2 万件書く。
    async fn measure_writing(&self, name: &str) -> Result<(), AnyError> {
        let store = self.open().await?;
        let batches = if name.starts_with('空') { 20 } else { 200 };
        let run = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let mut times = Vec::with_capacity(batches);
        for batch in 0..batches {
            let events: Vec<NewEvent> =
                (0..BATCH).map(|n| sample(run, batch * BATCH + n)).collect();
            let started = Instant::now();
            for result in store.append(&events).await? {
                result?;
            }
            times.push(started.elapsed());
        }
        store.close().await?;
        times.sort();
        let total: Duration = times.iter().sum();
        println!(
            "書く（{name}、{BATCH} 件ずつ）: {:.0} 件/秒、1 まとめの中央 {}・最大 {}",
            (batches * BATCH) as f64 / total.as_secs_f64(),
            ms(times[times.len() / 2]),
            ms(times[times.len() - 1]),
        );
        Ok(())
    }

    async fn measure_reading(&self, name: &str, reading: &Reading) -> Result<(), AnyError> {
        drop_os_cache(&self.db())?;
        let store = self.open().await?;
        let (cold, rows, total) = self.read(&store, reading).await?;
        let (warm, ..) = self.read(&store, reading).await?;
        store.close().await?;
        println!(
            "| {name} | {rows} | {total} | {} | {} |",
            ms(cold),
            ms(warm)
        );
        Ok(())
    }

    /// 1 回読み、時間・行の数・件数を返す。
    async fn read(
        &self,
        store: &EventStore,
        reading: &Reading,
    ) -> Result<(Duration, usize, String), AnyError> {
        let newest = EventOrder::NewestFirst;
        let started = Instant::now();
        Ok(match reading {
            Reading::List(filter, offset) => {
                let list = store
                    .list_events(filter, newest, *offset, PAGE, None)
                    .await?;
                let more = if list.count_capped { " 以上" } else { "" };
                let total = format!("{}{more}", list.total_count);
                (started.elapsed(), list.events.len(), total)
            }
            Reading::Cursor(filter) => {
                let page = store.read_events(filter, newest, PAGE, None).await?;
                (started.elapsed(), page.events.len(), "-".into())
            }
            Reading::Days => {
                let last = LocalDate::from_epoch_ms(NOW, JST);
                let first = LocalDate::from_epoch_ms(NOW - 365 * DAY, JST);
                let records = store.day_records(first, last).await?;
                (started.elapsed(), records.days.len(), "-".into())
            }
            Reading::WholeDay => {
                let mut conn = self.connect().await?;
                let day = LocalDate::from_epoch_ms(NOW - 1000 * DAY, JST);
                let started = Instant::now();
                let rows = sqlx::query("SELECT * FROM events WHERE day = ? ORDER BY seq")
                    .bind(day.to_yyyymmdd())
                    .fetch_all(&mut conn)
                    .await?;
                let elapsed = started.elapsed();
                conn.close().await?;
                (elapsed, rows.len(), "-".into())
            }
        })
    }
}

fn readings() -> Vec<(&'static str, Reading)> {
    let all = EventFilter::default;
    // 今の ChronoGazer の一覧と同じ、収集と上下限。
    let listed = || EventFilter {
        categories: vec![EventCategory::Collection, EventCategory::Threshold],
        ..all()
    };
    let last = |days: i64, filter: EventFilter| EventFilter {
        period: EventPeriod {
            from_ms: Some(NOW - days * DAY),
            to_ms: Some(NOW),
        },
        ..filter
    };
    let search = |text: &str| EventFilter {
        text: Some(text.into()),
        ..all()
    };
    let of = |category: EventCategory, filter: EventFilter| EventFilter {
        categories: vec![category],
        ..filter
    };
    let kind = |name: &str| EventFilter {
        kinds: vec![name.into()],
        ..all()
    };
    let note = EventCategory::Note;
    let tag = EventFilter {
        tag_key: Some("1".into()),
        ..all()
    };
    let connection = EventFilter {
        connection_key: Some("1".into()),
        ..all()
    };
    let outside = EventFilter {
        producer: Some("alarm-1".into()),
        ..all()
    };
    use Reading::{Cursor, Days, List, WholeDay};
    vec![
        ("一覧 全期間", List(listed(), 0)),
        ("一覧 直近 1 日", List(last(1, listed()), 0)),
        ("一覧 直近 30 日", List(last(30, listed()), 0)),
        ("一覧 直近 1 年", List(last(365, listed()), 0)),
        ("一覧 offset 99,950", List(listed(), 99_950)),
        ("一覧 offset 100 万", List(listed(), 1_000_000)),
        ("一覧 offset 500 万", List(listed(), 5_000_000)),
        ("全分類 全期間", List(all(), 0)),
        ("全分類 直近 1 年", List(last(365, all()), 0)),
        ("全分類 offset 99,950", List(all(), 99_950)),
        ("メモだけ 全期間", List(of(note, all()), 0)),
        ("タグ 1 個", List(tag, 0)),
        ("接続 1 本", List(connection, 0)),
        ("外の書き手", List(outside, 0)),
        ("種類 多いもの", List(kind("limit_exceeded"), 0)),
        ("種類 0.1 % のもの", List(kind("late_write"), 0)),
        ("カーソル 全分類", Cursor(all())),
        ("カーソル 直近 30 日", Cursor(last(30, all()))),
        ("カーソル 種類 0.1 %", Cursor(kind("late_write"))),
        ("文字 2 % に当たる", Cursor(search("段取り"))),
        ("文字 当たり無し 30 日", Cursor(last(30, search("zz")))),
        ("文字 当たり無し 1 年", Cursor(last(365, search("zz")))),
        ("文字 当たり無し 全期間", Cursor(search("zz"))),
        (
            "文字 当たり無し メモだけ 1 年",
            Cursor(of(note, last(365, search("zz")))),
        ),
        (
            "文字 当たり無し メモだけ 全期間",
            Cursor(of(note, search("zz"))),
        ),
        ("日ごとの情報 366 日", Days),
        ("1 日分の全部の版", WholeDay),
    ]
}

/// 書く速さを測るための、上下限の出来事。
fn sample(run: u128, n: usize) -> NewEvent {
    let mut body = EventBody::new(EventCategory::Threshold, "limit_exceeded", NOW + n as i64);
    let tag = n % 200;
    body.tag_key = Some((tag + 1).to_string());
    body.tag_name = Some(format!("炉{} 温度 {tag}", tag / 20));
    body.connection_key = Some((n % 10 + 1).to_string());
    body.connection_name = Some(format!("PLC {}", n % 10));
    body.level = Some("high".into());
    body.value = Some(101.25);
    body.limit_value = Some(100.5);
    body.unit = Some("℃".into());
    // 収集の書き手の id は UUID なので、並びがばらける形にする。
    let mixed = (run ^ n as u128).wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835);
    NewEvent {
        producer: "local".into(),
        producer_event_id: format!("{mixed:032x}"),
        body,
    }
}

fn ms(time: Duration) -> String {
    let ms = time.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.2} 秒", ms / 1000.0)
    }
}

/// OS が持っているファイルの控えを捨てる。Windows は、控えを使わない指定でファイルを開くと、ほかに
/// 開いている口が無ければ、そのファイルの控えを捨てる。閉じた直後は残っていることがあるので、間を
/// 置いて繰り返す。
#[cfg(windows)]
fn drop_os_cache(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(400));
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(path)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn drop_os_cache(_path: &Path) -> std::io::Result<()> {
    Ok(())
}
