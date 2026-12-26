//! #1669: 順番書き(`POST /api/v1/values/sequence`)の間、同じ接続の収集がどれだけ待つかを、
//! 応答を遅らせる中継を挟んだ模擬 PLC で測る。時間の値は表に出すだけで合否にしない。
//!
//! 走らせ方:
//! `cargo test -p banto-hub-host --test t20_batch_write sequence_wait -- --ignored --nocapture`
//!
//! 測っていないこと: 実機の PLC、PLC が応答しない場合(タイムアウトと再接続)。
//!
//! 全条件の準備を順に済ませてから測る。各条件は順番書きを 1 回通して温めた後(集計に
//! 入れない)、基準の区間を取り、順番書きを繰り返す。
//!
//! 表の「間隔」は中継に読取りが届く間隔。`間隔max`・`max_late`・`over`・`skipped`(後の
//! 2 つは区間内の増分)は「基準 / 順番書き中」の順で、順番書き中は 1 回目の直前から最後の
//! 回の 2.2 秒後まで(回の間の待ちも含む)。区間内に観測が無い値は `-`。
//!
//! 各回の占有の後、次の回の占有が始まるまで(最後の回は記録の終わりまで)に両グループの
//! 読取りが届くことを断言する。回の間は固定の間隔の後、その読取りが出るまで上限 5 秒待つ。
//! 1 回のフレーム数は書き方ごとの期待値を断言する。
//!
//! 「書込み中」は、順番書き 1 回の占有(最初のフレームの受信から最後の応答の返却まで)に
//! 重なる読取りの間隔の、回ごとの最大を取り、その中央値と最大を出す。1000 ms のグループは
//! 周期を引いた伸び(負なら 0)。`書込み外の外れ` は、どの占有にも重ならない 100 ms
//! グループの間隔が 200 ms を超えた件数(基準の区間も含む)。
use super::sequence::{bulk, frame, BULK_READ};
use super::*;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

const PATH: &str = "/api/v1/values/sequence";
/// 100 ms と 1000 ms のグループが読む番地。書込み先とはまとめて読めない距離に置く。
const FAST: u32 = 500;
const SLOW: u32 = 700;

/// 中継を通った要求 1 件。
#[derive(Clone, Copy)]
struct Record {
    /// 0401 の(先頭の番号, 点数)。
    read: Option<(u32, u16)>,
    received: Instant,
    replied: Instant,
}

impl Record {
    /// 収集の読取りか。順番書きの読取りは 1 点ずつで、書込み先のグループ(番地の間が小さい)の
    /// 収集は複数点にまとまる。
    fn is_collection(&self) -> bool {
        self.read
            .is_some_and(|(start, count)| start == FAST || start == SLOW || count > 1)
    }
}

type Log = Arc<Mutex<Vec<Record>>>;

async fn start_relay(device: SocketAddr, delay: Duration) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Log::default();
    let shared = log.clone();
    tokio::spawn(async move {
        while let Ok((hub, _)) = listener.accept().await {
            tokio::spawn(pump(hub, device, delay, shared.clone()));
        }
    });
    (port, log)
}

async fn pump(mut hub: TcpStream, device: SocketAddr, delay: Duration, log: Log) {
    let Ok(mut device) = TcpStream::connect(device).await else {
        return;
    };
    while let Ok(request) = frame(&mut hub).await {
        let received = Instant::now();
        if device.write_all(&request).await.is_err() {
            return;
        }
        let Ok(response) = frame(&mut device).await else {
            return;
        };
        // Windows の tokio のタイマーは約 15 ms 刻みなので、スレッドを眠らせる。
        tokio::task::spawn_blocking(move || std::thread::sleep(delay))
            .await
            .unwrap();
        // 返す直前に記録する(Hub が応答を受けた時点では、記録が済んでいる)。
        log.lock().unwrap().push(Record {
            read: bulk(&request, BULK_READ),
            received,
            replied: Instant::now(),
        });
        if hub.write_all(&response).await.is_err() {
            return;
        }
    }
}

#[derive(Clone, Copy)]
enum Scheme {
    ModeSwitch,
    Words16,
    Bits16,
}

impl Scheme {
    fn label(self) -> &'static str {
        match self {
            Self::ModeSwitch => "A:モード切替",
            Self::Words16 => "B:16ワード",
            Self::Bits16 => "C:16ビット",
        }
    }

    /// 順番書き 1 回が PLC へ送るフレーム数。
    fn frames(self) -> usize {
        match self {
            Self::ModeSwitch => 5,
            Self::Words16 => 16,
            Self::Bits16 => 48,
        }
    }

    /// 書込み先の(番地, 型)。
    fn targets(self) -> Vec<(String, &'static str)> {
        match self {
            Self::ModeSwitch => vec![("D200.0".into(), "bit"), ("D204".into(), "u16")],
            Self::Words16 => (0..16)
                .map(|i| (format!("D{}", 1000 + i * 5), "u16"))
                .collect(),
            Self::Bits16 => (0..16)
                .map(|i| (format!("D{}.3", 2000 + i * 5), "bit"))
                .collect(),
        }
    }

    fn body(self, names: &[String]) -> Value {
        match self {
            Self::ModeSwitch => json!({
                "only_if": { "tag": names[0], "v": false },
                "writes": [{ "tag": names[1], "v": 7 }, { "tag": names[0], "v": true }],
            }),
            Self::Words16 | Self::Bits16 => {
                let writes: Vec<Value> = names
                    .iter()
                    .map(|name| match self {
                        Self::Words16 => json!({ "tag": name, "v": 7 }),
                        _ => json!({ "tag": name, "v": true }),
                    })
                    .collect();
                json!({ "writes": writes })
            }
        }
    }
}

/// 記録した刻み 1 件の(見た時刻, グループ, 遅れ ms)。
type Lates = Arc<Mutex<Vec<(Instant, String, u64)>>>;

struct Mark {
    at: Instant,
    /// 100 ms、1000 ms のグループの(over_count, skipped)。
    counts: [(u64, u64); 2],
}

fn mark(app: &TestApp, keys: &[String; 2]) -> Mark {
    let timing = app.manager.timing_handle().unwrap().snapshot();
    Mark {
        at: Instant::now(),
        counts: keys
            .each_ref()
            .map(|key| (timing[key].over_count, timing[key].skipped)),
    }
}

/// `(from, to]` に届いた `start` の読取りの、直前の読取りからの間隔の最大(ms)。
fn max_gap(records: &[Record], start: u32, from: Instant, to: Instant) -> Option<u128> {
    intervals(records, start)
        .into_iter()
        .filter(|&(_, b)| b > from && b <= to)
        .map(|(a, b)| (b - a).as_millis())
        .max()
}

/// 観測が無い値は `-` にする。
fn or_dash(value: Option<impl std::fmt::Display>) -> String {
    value.map_or_else(|| "-".to_string(), |v| v.to_string())
}

/// `since` より後に届いた `start` の読取りがあるか(`until` があれば、それより前に限る)。
fn read_between(records: &[Record], start: u32, since: Instant, until: Option<Instant>) -> bool {
    records.iter().any(|r| {
        r.read.is_some_and(|read| read.0 == start)
            && r.received > since
            && until.is_none_or(|until| r.received < until)
    })
}

/// `since` より後の読取りが両グループとも記録に出るまで、上限 5 秒で待つ。出なくても戻る
/// (測定の終わりの断言で落とす)。
async fn wait_for_reads(log: &Log, since: Instant) {
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while ![FAST, SLOW]
            .iter()
            .all(|&start| read_between(&log.lock().unwrap(), start, since, None))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// `start` の読取りの受信時刻の、隣り合う組。
fn intervals(records: &[Record], start: u32) -> Vec<(Instant, Instant)> {
    let arrivals: Vec<Instant> = records
        .iter()
        .filter(|r| r.read.is_some_and(|read| read.0 == start))
        .map(|r| r.received)
        .collect();
    arrivals.windows(2).map(|w| (w[0], w[1])).collect()
}

fn overlaps(interval: (Instant, Instant), span: (Instant, Instant)) -> bool {
    interval.0 <= span.1 && interval.1 >= span.0
}

/// 占有の区間ごとの、重なる間隔の最大から `period` を引いた値の「中央値/最大」(ms)。
fn during(
    intervals: &[(Instant, Instant)],
    spans: &[(Instant, Instant)],
    period: Duration,
) -> String {
    let worst: Vec<Duration> = spans
        .iter()
        .map(|&span| {
            intervals
                .iter()
                .filter(|&&interval| overlaps(interval, span))
                .map(|&(a, b)| (b - a).saturating_sub(period))
                .max()
                .expect("占有の区間に重なる読取りの間隔がある")
        })
        .collect();
    let max = worst.iter().max().unwrap().as_secs_f64() * 1000.0;
    format!("{:.0}/{max:.0}", median(worst))
}

fn median(mut values: Vec<Duration>) -> f64 {
    values.sort();
    values[values.len() / 2].as_secs_f64() * 1000.0
}

/// 準備が済み、収集が回っている 1 条件。
struct Prepared {
    app: TestApp,
    sim: Simulator,
    log: Log,
    scheme: Scheme,
    key: String,
    body: Value,
    /// 100 ms、1000 ms のグループの収集時刻のキー。
    keys: [String; 2],
}

async fn prepare(delay_ms: u64, scheme: Scheme) -> Prepared {
    let app = test_app(&format!("seqwait-{delay_ms}-{}", scheme as u8)).await;
    let sim = Simulator::start().await;
    let (port, log) = start_relay(sim.addr, Duration::from_millis(delay_ms)).await;
    let (fast_id, _) = setup_connection(&app, "line1", port).await;
    let groups = CollectionGroupService::new(app.pool.clone());
    let conn_id = groups.get(fast_id).await.unwrap().plc_connection_id;
    let slow = groups
        .create(group_input("slow", conn_id, 1_000))
        .await
        .unwrap();
    let target = groups
        .create(group_input("target", conn_id, 60_000))
        .await
        .unwrap();
    let tags = TagService::new(app.pool.clone());
    for (name, group, number) in [("fast", fast_id, FAST), ("slow", slow.id, SLOW)] {
        let address = format!("D{number}");
        tags.create(tag_input(name, group, &address, "u16", false, true))
            .await
            .unwrap();
    }
    let mut names = Vec::new();
    for (i, (address, data_type)) in scheme.targets().iter().enumerate() {
        let name = format!("t{i}");
        tags.create(tag_input(&name, target.id, address, data_type, true, true))
            .await
            .unwrap();
        names.push(format!("line1.target.{name}"));
    }
    app.commit_and_start().await;
    app.write_control.enable();
    let (key, _) = common::published_key(&app.pool, "writer", &[]).await;
    let body = scheme.body(&names);
    let keys = [format!("grp:{fast_id}"), format!("grp:{}", slow.id)];
    Prepared {
        app,
        sim,
        log,
        scheme,
        key,
        body,
        keys,
    }
}

/// 順番書きを 1 回通す。
async fn write_once(app: &TestApp, key: &str, body: &Value) {
    let (status, reply) = v1_post(&app.router, PATH, key, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["outcome"], "completed", "{reply}");
}

/// 1 条件を測り、表の 1 行を返す。戻るときに収集を止める。
async fn measure(delay_ms: u64, prepared: Prepared, runs: u64) -> String {
    let Prepared {
        app,
        sim,
        log,
        scheme,
        key,
        body,
        keys,
    } = prepared;
    let lates = Lates::default();
    let poller = {
        let (handle, keys, lates) = (
            app.manager.timing_handle().unwrap(),
            keys.clone(),
            lates.clone(),
        );
        tokio::spawn(async move {
            let mut seen = [0; 2];
            loop {
                let timing = handle.snapshot();
                for (key, seen) in keys.iter().zip(&mut seen) {
                    if let Some(group) = timing.get(key).filter(|g| g.recorded != *seen) {
                        *seen = group.recorded;
                        let late = (Instant::now(), key.clone(), group.last_late_ms);
                        lates.lock().unwrap().push(late);
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let timing = app.manager.timing_handle().unwrap().snapshot();
            if keys
                .iter()
                .all(|k| timing.get(k).is_some_and(|g| g.recorded >= 2))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("収集が回り始める");
    // 初回の重さを除く。書いた値は戻す。
    write_once(&app, &key, &body).await;
    if matches!(scheme, Scheme::ModeSwitch) {
        sim.set_word(SlmpDevice::D, 200, 0);
        sim.set_word(SlmpDevice::D, 204, 0);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;

    let base = mark(&app, &keys);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let first = mark(&app, &keys);

    let mut frames = Vec::new();
    let mut occupied = Vec::new();
    let mut spans: Vec<(Instant, Instant)> = Vec::new();
    let mut intruders = 0;
    for run in 0..runs {
        if run > 0 {
            tokio::time::sleep(Duration::from_millis(1_100 + run * 37)).await;
            // 前の回の後の読取りが、次の占有より前に届くようにする。
            wait_for_reads(&log, spans.last().unwrap().1).await;
        }
        if matches!(scheme, Scheme::ModeSwitch) {
            sim.set_word(SlmpDevice::D, 200, 0);
        }
        let before = log.lock().unwrap().len();
        write_once(&app, &key, &body).await;
        let records = log.lock().unwrap()[before..].to_vec();
        let own: Vec<usize> = (0..records.len())
            .filter(|&i| !records[i].is_collection())
            .collect();
        let (head, tail) = (own[0], own[own.len() - 1]);
        intruders += tail - head + 1 - own.len();
        frames.push(own.len());
        occupied.push(records[tail].replied - records[head].received);
        spans.push((records[head].received, records[tail].replied));
    }
    // 最後の回の後の、1000 ms グループの次の読取りを待つ。
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    wait_for_reads(&log, spans.last().unwrap().1).await;
    let last = mark(&app, &keys);
    poller.abort();

    assert_eq!(intruders, 0, "順番書きの占有中に収集が割り込んだ");
    assert!(
        frames.iter().all(|&n| n == scheme.frames()),
        "delay {delay_ms} ms {}: フレーム数 {frames:?}、期待値 {}",
        scheme.label(),
        scheme.frames(),
    );

    let records = log.lock().unwrap().clone();
    for (run, span) in spans.iter().enumerate() {
        let next = spans.get(run + 1).map(|next| next.0);
        for (group, start) in [("100 ms", FAST), ("1000 ms", SLOW)] {
            assert!(
                read_between(&records, start, span.1, next),
                "delay {delay_ms} ms {}: {} 回目の占有の後、{group} グループの読取りが届いていない",
                scheme.label(),
                run + 1,
            );
        }
    }
    let trip = median(records.iter().map(|r| r.replied - r.received).collect());
    let max_occupied = occupied.iter().max().unwrap().as_secs_f64() * 1000.0;
    let mut row = format!(
        "{delay_ms}\t{trip:.1}\t{}\t{runs}\t{}\t{:.0}/{max_occupied:.0}\t{intruders}",
        scheme.label(),
        frames[0],
        median(occupied),
    );
    let lates = lates.lock().unwrap();
    for (g, start) in [FAST, SLOW].into_iter().enumerate() {
        let gap = |a: &Mark, b: &Mark| max_gap(&records, start, a.at, b.at);
        let late = |a: &Mark, b: &Mark| {
            lates
                .iter()
                .filter(|(at, key, _)| *key == keys[g] && *at > a.at && *at <= b.at)
                .map(|(_, _, ms)| *ms)
                .max()
        };
        row += &format!(
            "\t{}/{}\t{}/{}\t{}/{}\t{}/{}",
            or_dash(gap(&base, &first)),
            or_dash(gap(&first, &last)),
            or_dash(late(&base, &first)),
            or_dash(late(&first, &last)),
            first.counts[g].0 - base.counts[g].0,
            last.counts[g].0 - first.counts[g].0,
            first.counts[g].1 - base.counts[g].1,
            last.counts[g].1 - first.counts[g].1,
        );
    }
    let fast = intervals(&records, FAST);
    let base_gaps = fast
        .iter()
        .filter(|&&(_, b)| b > base.at && b <= first.at)
        .map(|&(a, b)| b - a)
        .collect();
    let outliers = fast
        .iter()
        .filter(|&&(a, b)| b > base.at && b <= last.at && b - a > Duration::from_millis(200))
        .filter(|&&interval| !spans.iter().any(|&span| overlaps(interval, span)))
        .count();
    row += &format!(
        "\t{:.0}\t{}\t{}\t{outliers}",
        median(base_gaps),
        during(&fast, &spans, Duration::ZERO),
        during(&intervals(&records, SLOW), &spans, Duration::from_secs(1)),
    );
    sim.stop();
    row
}

async fn measure_delay(delay_ms: u64, conditions: Vec<Prepared>, runs: u64) -> Vec<String> {
    let mut rows = Vec::new();
    for prepared in conditions {
        rows.push(measure(delay_ms, prepared, runs).await);
    }
    rows
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "計測。手で走らせる"]
async fn sequence_wait_for_collection() {
    // 準備(debug のパスワードのハッシュなど)が測定に重ならないように、全部を先に済ませる。
    let mut prepared = Vec::new();
    for delay_ms in [10, 30, 100] {
        let mut conditions = Vec::new();
        for scheme in [Scheme::ModeSwitch, Scheme::Words16, Scheme::Bits16] {
            conditions.push(prepare(delay_ms, scheme).await);
        }
        prepared.push(conditions);
    }
    let [short, middle, long]: [Vec<Prepared>; 3] =
        prepared.try_into().unwrap_or_else(|_| unreachable!());
    // 遅れごとに別々のタスクにして並行に測る。
    let (short, middle, long) = tokio::join!(
        tokio::spawn(measure_delay(10, short, 12)),
        tokio::spawn(measure_delay(30, middle, 12)),
        tokio::spawn(measure_delay(100, long, 6)),
    );
    let mut header =
        "delay_ms\t往復中央値_ms\t書き方\t回数\tフレーム/回\t占有_ms(中央値/最大)\t割込み"
            .to_string();
    for group in ["100ms", "1000ms"] {
        header +=
            &format!("\t{group}_間隔max_ms\t{group}_max_late_ms\t{group}_over\t{group}_skipped");
    }
    header += "\t100ms_基準の間隔中央値_ms\t100ms_書込み中の間隔(中央値/最大)\
        \t1000ms_書込み中の伸び(中央値/最大)\t書込み外の外れ";
    println!("{header}");
    for row in [short, middle, long].into_iter().flat_map(Result::unwrap) {
        println!("{row}");
    }
}
