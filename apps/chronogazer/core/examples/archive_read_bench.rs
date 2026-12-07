//! 2 段目（Parquet）の読み出しの重さを測る道具（#1306 読み出し ③c の前、2026-12-07）。
//!
//! 画面へつなぐ前に、本番に近い量のデータで **読みの時間とプロセスのピークのメモリ**を測る。
//! 本番と同じ書き手（`banto_tstore::TsWriter`）で行を書き、`chronogazer_core::archive` の締める巡回で
//! 2 段目へ書き出し、読みは本番の口（`TsQuery::with_place(..).with_archive(archive_root(..))`。
//! 期間 CSV と同じ組み立て）だけを使う。**製品コード（`src/`）はこの example を知らない。**
//!
//! ## サブコマンド
//!
//! ```text
//! archive_read_bench generate <dir> <scenario>   # <dir> に SQLite だけ（締める前）を作る
//! archive_read_bench close    <dir>              # 日を締めて 2 段目へ書き出す（SQLite は残す）
//! archive_read_bench prune    <dir>              # tstore の SQLite を消す（保持の削除の代わり）
//! archive_read_bench read     <dir> <case>       # 1 ケースを 1 回読み、1 行の JSON を出す
//! ```
//!
//! シナリオ: `s16x31`（16 タグ・1 秒周期・31 日）、`w500x1`（500 タグ・1 秒周期・1 日・1 グループ `g1`）、
//! `w500s100`（`w500x1` と同じ値・タグ・種で、100 タグのグループ `g0`〜`g4` に分けて書く）。
//! 値は決まった種の正弦＋小さなノイズ（再現できる）。
//!
//! ケース: `<scenario>:<kind>:<span>:<param>[:noarchive][:tags=N | :sel=...]`（`tags=N` は先頭 N タグだけ読む。
//! 複数グループのシナリオは `sel=g0.16`＝g0 の先頭 16、`sel=spread.16`＝全グループへ均等に計 16、`sel=all`＝全タグ。
//! グループごとに読みを呼び、時間は合計、ピークはプロセス全体）。`kind` は `decimated`（param =
//! 目標の本数）・`stats`（和あり。param = 幅 `1h`/`1m`/`1s`）・`minmax`（同）・`range`（param は
//! `cap`＝期間 CSV の 10 万行の上限、`nocap`＝上限なし）。`span` は `1d`・`7d`・`31d`・`1h`・`6h`。
//! 1 プロセス 1 ケース（ピークが混ざらない）。読む前のピークも出す。
//!
//! 実行は release で: `cargo build --release -p chronogazer-core --example archive_read_bench`。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use banto_tsquery::TsQuery;
use banto_tstore::{
    DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter, WriterOptions,
};
use chronogazer_core::archive::{archive_root, close_pass};
use tokio::sync::watch;

const DAY_MS: i64 = 86_400_000;
/// 2026-07-12T00:00:00Z（UTC オフセット 0 で書くので現地日付もこの日）。
const BASE_MS: i64 = 20_646 * DAY_MS;

struct Scenario {
    tags: usize,
    /// 1 グループあたりのタグ数（`tags` を割り切る）。グループのキーは 1 つなら `g1`、複数なら `g0`〜。
    group_size: usize,
    days: i64,
    max_buffered_rows: usize,
}

fn scenario(name: &str) -> Scenario {
    match name {
        "s16x31" => Scenario {
            tags: 16,
            group_size: 16,
            days: 31,
            max_buffered_rows: 5_000,
        },
        "w500x1" => Scenario {
            tags: 500,
            group_size: 500,
            days: 1,
            max_buffered_rows: 200,
        },
        "w500s100" => Scenario {
            tags: 500,
            group_size: 100,
            days: 1,
            max_buffered_rows: 200,
        },
        other => panic!("未知のシナリオ: {other}"),
    }
}

impl Scenario {
    fn group_count(&self) -> usize {
        self.tags / self.group_size
    }
    fn group_key(&self, g: usize) -> String {
        if self.group_count() == 1 {
            "g1".into()
        } else {
            format!("g{g}")
        }
    }
}

fn tag_keys(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("t{i}")).collect()
}

/// 決まった種の小さな乱数（xorshift64*）。
struct Rng(u64);
impl Rng {
    fn next_unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn mem() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: `counters` はこの関数のスタック上にあり、`cb` に大きさを入れて渡す。
    // `GetCurrentProcess` の疑似ハンドルは閉じなくてよい。
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0 {
            (c.PeakWorkingSetSize as u64, c.PeakPagefileUsage as u64)
        } else {
            (0, 0)
        }
    }
}

async fn generate(dir: PathBuf, name: &str) {
    let sc = scenario(name);
    std::fs::create_dir_all(&dir).unwrap();
    let config = StoreConfig {
        groups: (0..sc.group_count())
            .map(|g| GroupConfig {
                key: sc.group_key(g),
                name: format!("G{g}"),
                period_ms: 1_000,
                tags: tag_keys(sc.tags)[g * sc.group_size..(g + 1) * sc.group_size]
                    .iter()
                    .map(|k| TagColumn {
                        name: format!("Tag {k}"),
                        key: k.clone(),
                        data_type: "f32".into(),
                        unit: Some("MPa".into()),
                        decimals: 2,
                    })
                    .collect(),
            })
            .collect(),
    };
    let clock = Arc::new(ManualClock::new(BASE_MS, 0));
    let options = WriterOptions {
        max_buffered_rows: sc.max_buffered_rows,
        flush_interval_ms: 3_600_000,
    };
    let writer = TsWriter::open_with_options(&dir, config, clock.clone(), options)
        .await
        .expect("open");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let started = Instant::now();
    for day in 0..sc.days {
        for s in 0..86_400i64 {
            let t = BASE_MS + day * DAY_MS + s * 1_000;
            clock.set_now_ms(t);
            let values: Vec<Option<f64>> = (0..sc.tags)
                .map(|k| {
                    let phase = (t as f64 / 1000.0) / (600.0 + 37.0 * k as f64);
                    let v = 50.0 + 10.0 * phase.sin() + 0.05 * (rng.next_unit() - 0.5);
                    Some((v * 100.0).round() / 100.0)
                })
                .collect();
            for g in 0..sc.group_count() {
                let vs = &values[g * sc.group_size..(g + 1) * sc.group_size];
                writer
                    .append(&sc.group_key(g), t, vs)
                    .await
                    .expect("append");
            }
        }
        eprintln!("day {day} done ({:.0}s)", started.elapsed().as_secs_f64());
    }
    writer.close().await.expect("close");
    println!(
        "{{\"cmd\":\"generate\",\"scenario\":\"{name}\",\"secs\":{:.1}}}",
        started.elapsed().as_secs_f64()
    );
}

async fn close(dir: PathBuf) {
    let place = DataPlace::Path(dir);
    // 最後の日の 2 日後の昼（UTC）: 全部の日が「締めてよい」になる。
    let clock = ManualClock::new(BASE_MS + 40 * DAY_MS + 12 * 3_600_000, 0);
    let (_tx, rx) = watch::channel(false);
    let started = Instant::now();
    let report = close_pass(&place, &clock, &[], &rx).await;
    println!(
        "{{\"cmd\":\"close\",\"secs\":{:.1},\"exported\":{},\"failed\":{:?},\"corrections\":{},\"skipped\":{:?}}}",
        started.elapsed().as_secs_f64(),
        report.exported.len(),
        report.failed,
        report.corrections.len(),
        report.corrections_skipped
    );
}

fn prune(dir: PathBuf) {
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if name.contains(".sqlite3") {
            std::fs::remove_file(&p).unwrap();
            n += 1;
        }
    }
    println!("{{\"cmd\":\"prune\",\"removed\":{n}}}");
}

fn parse_span(s: &str) -> i64 {
    match s {
        "1h" => 3_600_000,
        "6h" => 6 * 3_600_000,
        "1d" => DAY_MS,
        "7d" => 7 * DAY_MS,
        "31d" => 31 * DAY_MS,
        other => panic!("未知の span: {other}"),
    }
}

fn parse_bin(s: &str) -> i64 {
    match s {
        "1s" => 1_000,
        "1m" => 60_000,
        "1h" => 3_600_000,
        other => panic!("未知の幅: {other}"),
    }
}

/// `sel=g0.16`（グループ g0 の先頭 16 タグ）・`sel=spread.16`（全グループから均等に合計 16。
/// 各グループの先頭から取る）・`sel=all`（全タグ）。なければ `tags=N`（先頭 N タグ、1 グループだけのシナリオ用）。
fn read_targets(sc: &Scenario, extras: &[&str]) -> Vec<(String, Vec<String>)> {
    let all = tag_keys(sc.tags);
    let group_keys = |g: usize, n: usize| -> Vec<String> {
        all[g * sc.group_size..g * sc.group_size + n].to_vec()
    };
    if let Some(sel) = extras.iter().find_map(|e| e.strip_prefix("sel=")) {
        if sel == "all" {
            return (0..sc.group_count())
                .map(|g| (sc.group_key(g), group_keys(g, sc.group_size)))
                .collect();
        }
        let (name, n) = sel.split_once('.').expect("sel=<g?|spread>.<N>");
        let n: usize = n.parse().unwrap();
        if name == "spread" {
            let gc = sc.group_count();
            return (0..gc)
                .map(|g| (g, n / gc + usize::from(g < n % gc)))
                .filter(|(_, c)| *c > 0)
                .map(|(g, c)| (sc.group_key(g), group_keys(g, c)))
                .collect();
        }
        let g: usize = name.strip_prefix('g').expect("g<N>").parse().unwrap();
        return vec![(sc.group_key(g), group_keys(g, n))];
    }
    let n = extras
        .iter()
        .find_map(|e| e.strip_prefix("tags="))
        .map_or(sc.tags, |n| n.parse().unwrap());
    assert!(
        sc.group_count() == 1,
        "複数グループのシナリオは sel= を指定"
    );
    vec![(sc.group_key(0), tag_keys(n))]
}

async fn read(dir: PathBuf, case: &str) {
    let parts: Vec<&str> = case.split(':').collect();
    assert!(
        parts.len() >= 4,
        "case = <scenario>:<kind>:<span>:<param>[:noarchive][:tags=N]"
    );
    let sc = scenario(parts[0]);
    let (kind, span_s, param) = (parts[1], parts[2], parts[3]);
    let extras = &parts[4.min(parts.len())..];
    let no_archive = extras.contains(&"noarchive");
    // 読む組（グループのキー, タグ）。`sel=` がなければ先頭の `tags=N` を 1 グループ（g1）で読む。
    let targets = read_targets(&sc, extras);
    let span = parse_span(span_s);
    // 31 日は先頭から。それ以外は 10 日目（w500x1 は 1 日だけなので先頭）。時間の幅は 3 時から。
    let mut from = if sc.days == 1 || span == 31 * DAY_MS {
        BASE_MS
    } else {
        BASE_MS + 10 * DAY_MS
    };
    if span < DAY_MS {
        from += 3 * 3_600_000;
    }
    let to = from + span - 1;
    let place = DataPlace::Path(dir);
    let mut q = TsQuery::with_place(place.clone());
    if !no_archive {
        q = q.with_archive(archive_root(&place));
    }
    let (peak_ws0, peak_pf0) = mem();
    let started = Instant::now();
    // グループごとに 1 回ずつ読む（画面・期間 CSV の読みもグループごと）。時間は合計、詳細は合算。
    let mut outcome: Result<String, String> = Ok(String::new());
    let (mut a_total, mut b_total) = (0usize, 0usize);
    for (group, keys) in &targets {
        let r: Result<(usize, usize), String> = match kind {
            "decimated" => q
                .read_decimated(group, keys, from, to, param.parse().unwrap())
                .await
                .map(|r| (r.bins.len(), 0))
                .map_err(|e| e.to_string()),
            "stats" | "minmax" => {
                let bin = parse_bin(param);
                let r = if kind == "stats" {
                    q.read_binned_stats(group, keys, from, to, bin).await
                } else {
                    q.read_binned_min_max(group, keys, from, to, bin).await
                };
                r.map(|r| (r.bins.len(), r.gaps.len()))
                    .map_err(|e| e.to_string())
            }
            "range" => {
                // `None` は tsquery の既定の上限（10 万行）になるので、`nocap` は上限を外す大きな値を渡す。
                let cap = if param == "cap" {
                    Some(100_000)
                } else {
                    Some(usize::MAX)
                };
                q.read_range(group, keys, from, to, cap)
                    .await
                    .map(|r| (r.rows.len(), r.gaps.len()))
                    .map_err(|e| e.to_string())
            }
            other => panic!("未知の kind: {other}"),
        };
        match r {
            Ok((x, y)) => {
                a_total += x;
                b_total += y;
            }
            Err(e) => {
                outcome = Err(format!("{group}: {e}"));
                break;
            }
        }
    }
    if outcome.is_ok() {
        let label = if kind == "range" { "rows" } else { "bins" };
        outcome = Ok(format!(
            "groups={} {label}={a_total} gaps={b_total}",
            targets.len()
        ));
    }
    let secs = started.elapsed().as_secs_f64();
    let (peak_ws1, peak_pf1) = mem();
    let (ok, detail) = match &outcome {
        Ok(s) => (true, s.clone()),
        Err(e) => (false, e.clone()),
    };
    println!(
        "{}",
        serde_json::json!({
            "cmd": "read", "case": case, "ok": ok, "detail": detail, "secs": secs,
            "peak_ws_before_mb": peak_ws0 as f64 / 1048576.0,
            "peak_ws_after_mb": peak_ws1 as f64 / 1048576.0,
            "peak_pf_before_mb": peak_pf0 as f64 / 1048576.0,
            "peak_pf_after_mb": peak_pf1 as f64 / 1048576.0,
        })
    );
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("generate") => generate(PathBuf::from(&args[2]), &args[3]).await,
        Some("close") => close(PathBuf::from(&args[2])).await,
        Some("prune") => prune(PathBuf::from(&args[2])),
        Some("read") => read(PathBuf::from(&args[2]), &args[3]).await,
        _ => eprintln!("usage: archive_read_bench generate|close|prune|read ..."),
    }
}
