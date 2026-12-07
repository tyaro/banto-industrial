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
//! 安全: `generate` は空のフォルダにだけ作り、目印 `.archive-read-bench`（シナリオ・日数・作ったデータファイルの
//! 一覧の JSON）を置く。`close` は目印の中身（型・既知のシナリオ・一覧）とフォルダの記録ファイル（`.sqlite3`）の一致を確かめてから締め（誤りなら
//! フォルダを一切変えずに止まる）、目印へ巡回の結果（書き出した日の数・失敗の数）を追記する。`prune` は目印が無い・
//! close の記録が無い・失敗がある・書き出した日の数が作った日の数と合わないときは 1 件も消さずに止まり、
//! 消すのは目印に載ったデータファイルとその `-wal`・`-shm` だけ（レジストリ・設定の DB などは消さない）。
//! 各日の 2 段目の印が読めることまでは確かめない（公開の口が無いので、close の記録で足りるとする）。
//! メモリの計測は Windows だけ（ほかは `null`）。
//!
//! 実行は release で: `cargo build --release -p chronogazer-core --example archive_read_bench`。

use std::path::{Path, PathBuf};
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

/// プロセスのピークの（ワーキングセット, ページファイル）バイト。Windows 以外は測れない（`None`）。
#[cfg(windows)]
fn mem() -> Option<(u64, u64)> {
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
            Some((c.PeakWorkingSetSize as u64, c.PeakPagefileUsage as u64))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
fn mem() -> Option<(u64, u64)> {
    None
}

/// 目印のファイル名。`generate` が作り、`close` が追記し、`prune` が読む。
const MARKER: &str = ".archive-read-bench";

fn marker_path(dir: &Path) -> PathBuf {
    dir.join(MARKER)
}

/// 目印の中身。`generate` が書き、`close` が `closed` を足し、`close`・`prune` が型で読む。
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct Marker {
    scenario: String,
    days: u64,
    files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed: Option<Closed>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct Closed {
    exported: u64,
    failed: u64,
}

fn is_known_scenario(name: &str) -> bool {
    matches!(name, "s16x31" | "w500x1" | "w500s100")
}

/// 目印のデータファイル名が正しいか（区切り文字を含まず `.sqlite3` で終わる）。
fn check_file_name(f: &str) -> Result<(), String> {
    if f.contains(['/', '\\']) || !f.ends_with(".sqlite3") {
        return Err(format!("目印のファイル名が不正: {f}"));
    }
    Ok(())
}

/// `close` が締める前の確かめ（純関数）。目印が無い・形が違う・シナリオが未知・一覧が空・
/// 一覧のファイル名が不正・フォルダの記録ファイル（`.sqlite3` で終わるもの。`-wal`・`-shm` は
/// 除く）の集合が目印の一覧と一致しない、は誤り。誤りなら何も変えずに止まる。
fn close_check(marker: Option<&str>, present: &[String]) -> Result<Marker, String> {
    let text = marker.ok_or("目印（.archive-read-bench）が無い: この道具が作ったデータではない")?;
    let m: Marker = serde_json::from_str(text).map_err(|e| format!("目印の形が違う: {e}"))?;
    if !is_known_scenario(&m.scenario) {
        return Err(format!("目印のシナリオが未知: {}", m.scenario));
    }
    if m.files.is_empty() {
        return Err("目印のファイルの一覧が空".into());
    }
    for f in &m.files {
        check_file_name(f)?;
    }
    let mut listed: Vec<&str> = m.files.iter().map(String::as_str).collect();
    listed.sort_unstable();
    listed.dedup();
    let mut found: Vec<&str> = present
        .iter()
        .map(String::as_str)
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    found.sort_unstable();
    if listed != found {
        return Err(format!(
            "フォルダの記録ファイル {found:?} が目印の一覧 {listed:?} と一致しない"
        ));
    }
    Ok(m)
}

/// 目印と今ある名前から、`prune` が消してよいファイル名を決める（純関数）。
/// 目印が無い・`close` の記録が無い・失敗がある・書き出した日の数が作った日の数と合わない、は誤り。
/// 消すのは目印に載ったデータファイルとその `-wal`・`-shm` だけ。
fn prune_plan(marker: Option<&Marker>, present: &[String]) -> Result<Vec<String>, String> {
    let m = marker.ok_or("目印（.archive-read-bench）が無い: この道具が作ったデータではない")?;
    let closed = m.closed.as_ref().ok_or("close の記録が無い")?;
    if closed.failed != 0 {
        return Err(format!("close に失敗が {} 件ある", closed.failed));
    }
    if closed.exported != m.days {
        return Err(format!(
            "書き出した日の数 {} が作った日の数 {} と合わない",
            closed.exported, m.days
        ));
    }
    let mut out = Vec::new();
    for f in &m.files {
        check_file_name(f)?;
        for cand in [f.clone(), format!("{f}-wal"), format!("{f}-shm")] {
            if present.contains(&cand) {
                out.push(cand);
            }
        }
    }
    Ok(out)
}

async fn generate(dir: PathBuf, name: &str) {
    let sc = scenario(name);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "generate は空のフォルダにだけ作る: {}",
        dir.display()
    );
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
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    files.sort();
    let marker = Marker {
        scenario: name.to_string(),
        days: sc.days as u64,
        files,
        closed: None,
    };
    std::fs::write(marker_path(&dir), serde_json::to_string(&marker).unwrap()).unwrap();
    println!(
        "{{\"cmd\":\"generate\",\"scenario\":\"{name}\",\"secs\":{:.1}}}",
        started.elapsed().as_secs_f64()
    );
}

async fn close(dir: PathBuf) {
    // 目印の中身とフォルダの記録ファイルの一致を先に確かめる（締める巡回は書き出し・補正・
    // 古い世代の掃除でフォルダを変えるので、誤りなら何も変えないで止まる）。
    let mut marker = match close_check(read_marker_text(&dir).as_deref(), &list_names(&dir)) {
        Ok(m) => m,
        Err(e) => panic!("close を断る（フォルダは変えない）: {e}"),
    };
    let place = DataPlace::Path(dir.clone());
    // 最後の日の 2 日後の昼（UTC）: 全部の日が「締めてよい」になる。
    let clock = ManualClock::new(BASE_MS + 40 * DAY_MS + 12 * 3_600_000, 0);
    let (_tx, rx) = watch::channel(false);
    let started = Instant::now();
    let report = close_pass(&place, &clock, &[], &rx).await;
    marker.closed = Some(Closed {
        // 書き出し済みの日は、この巡回で新しく書いた分と、前の巡回で書いて有効な印が
        // ある分（`up_to_date`）の合計（締め直し・やり直しでも数が減らない）。
        exported: (report.exported.len() + report.up_to_date) as u64,
        failed: report.failed.len() as u64,
    });
    std::fs::write(marker_path(&dir), serde_json::to_string(&marker).unwrap()).unwrap();
    println!(
        "{{\"cmd\":\"close\",\"secs\":{:.1},\"exported\":{},\"failed\":{:?},\"corrections\":{},\"skipped\":{:?}}}",
        started.elapsed().as_secs_f64(),
        report.exported.len(),
        report.failed,
        report.corrections.len(),
        report.corrections_skipped
    );
}

fn read_marker_text(dir: &Path) -> Option<String> {
    std::fs::read_to_string(marker_path(dir)).ok()
}

/// 型で読めた目印だけを返す（`prune` 用。形が違えば無いのと同じ）。
fn read_marker(dir: &Path) -> Option<Marker> {
    serde_json::from_str(&read_marker_text(dir)?).ok()
}

fn list_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect()
}

fn prune(dir: PathBuf) {
    let present = list_names(&dir);
    let victims = match prune_plan(read_marker(&dir).as_ref(), &present) {
        Ok(v) => v,
        Err(e) => panic!("prune を断る（1 件も消さない）: {e}"),
    };
    for n in &victims {
        std::fs::remove_file(dir.join(n)).unwrap();
    }
    println!("{{\"cmd\":\"prune\",\"removed\":{}}}", victims.len());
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
    let m0 = mem();
    let started = Instant::now();
    // グループごとに 1 回ずつ読む（画面・期間 CSV の読みもグループごと）。時間は合計、詳細は合算。
    let mut outcome: Result<String, String> = Ok(String::new());
    let (mut a_total, mut b_total) = (0usize, 0usize);
    for (group, keys) in &targets {
        let r: Result<(usize, usize), String> = match kind {
            "decimated" => q
                .read_decimated(group, keys, from, to, param.parse().unwrap())
                .await
                .map(|r| (r.bins.len(), r.gaps.len()))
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
    let m1 = mem();
    let mb = |v: Option<u64>| v.map(|b| b as f64 / 1048576.0);
    let (ok, detail) = match &outcome {
        Ok(s) => (true, s.clone()),
        Err(e) => (false, e.clone()),
    };
    println!(
        "{}",
        serde_json::json!({
            "cmd": "read", "case": case, "ok": ok, "detail": detail, "secs": secs,
            "peak_ws_before_mb": mb(m0.map(|m| m.0)),
            "peak_ws_after_mb": mb(m1.map(|m| m.0)),
            "peak_pf_before_mb": mb(m0.map(|m| m.1)),
            "peak_pf_after_mb": mb(m1.map(|m| m.1)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn present() -> Vec<String> {
        [
            "20260712-001.sqlite3",
            "20260712-001.sqlite3-wal",
            "20260712-001.sqlite3-shm",
            "registry.sqlite3",
            "settings.db",
        ]
        .map(String::from)
        .to_vec()
    }

    fn ok_marker() -> serde_json::Value {
        json!({"scenario": "w500x1", "days": 1, "files": ["20260712-001.sqlite3"],
               "closed": {"exported": 1, "failed": 0}})
    }

    fn typed(v: &serde_json::Value) -> Marker {
        serde_json::from_value(v.clone()).unwrap()
    }

    #[test]
    fn refuses_without_marker_or_close_record_or_with_failures_or_day_mismatch() {
        assert!(prune_plan(None, &present()).is_err());
        let mut m = ok_marker();
        m.as_object_mut().unwrap().remove("closed");
        assert!(prune_plan(Some(&typed(&m)), &present()).is_err());
        let mut m = ok_marker();
        m["closed"]["failed"] = json!(1);
        assert!(prune_plan(Some(&typed(&m)), &present()).is_err());
        let mut m = ok_marker();
        m["closed"]["exported"] = json!(0);
        assert!(prune_plan(Some(&typed(&m)), &present()).is_err());
    }

    #[test]
    fn deletes_only_listed_data_files_and_their_wal_shm() {
        let v = prune_plan(Some(&typed(&ok_marker())), &present()).unwrap();
        assert_eq!(
            v,
            [
                "20260712-001.sqlite3",
                "20260712-001.sqlite3-wal",
                "20260712-001.sqlite3-shm"
            ]
        );
    }

    #[test]
    fn refuses_path_like_names_in_marker() {
        let mut m = ok_marker();
        m["files"] = json!(["../x.sqlite3"]);
        assert!(prune_plan(Some(&typed(&m)), &present()).is_err());
    }

    fn data_dir() -> Vec<String> {
        [
            "20260712-001.sqlite3",
            "20260712-001.sqlite3-wal",
            "20260712-001.sqlite3-shm",
            ".archive-read-bench",
        ]
        .map(String::from)
        .to_vec()
    }

    fn fresh_marker() -> serde_json::Value {
        json!({"scenario": "w500x1", "days": 1, "files": ["20260712-001.sqlite3"]})
    }

    #[test]
    fn close_check_accepts_a_matching_marker_and_folder() {
        let m = close_check(Some(&fresh_marker().to_string()), &data_dir()).unwrap();
        assert_eq!(m.files, ["20260712-001.sqlite3"]);
        assert!(m.closed.is_none());
    }

    #[test]
    fn close_check_refuses_missing_or_malformed_markers() {
        assert!(close_check(None, &data_dir()).is_err());
        assert!(close_check(Some("{}"), &data_dir()).is_err());
        assert!(close_check(Some("not json"), &data_dir()).is_err());
        let mut m = fresh_marker();
        m["files"] = json!("20260712-001.sqlite3");
        assert!(close_check(Some(&m.to_string()), &data_dir()).is_err());
        let mut m = fresh_marker();
        m["scenario"] = json!("nope");
        assert!(close_check(Some(&m.to_string()), &data_dir()).is_err());
        let mut m = fresh_marker();
        m["files"] = json!([]);
        assert!(close_check(Some(&m.to_string()), &[]).is_err());
        let mut m = fresh_marker();
        m["files"] = json!(["a/b.sqlite3"]);
        assert!(close_check(Some(&m.to_string()), &data_dir()).is_err());
        let mut m = fresh_marker();
        m["files"] = json!(["x.db"]);
        assert!(close_check(Some(&m.to_string()), &data_dir()).is_err());
    }

    #[test]
    fn close_check_refuses_when_folder_files_differ_from_the_list() {
        let m = fresh_marker().to_string();
        let mut extra = data_dir();
        extra.push("registry.sqlite3".into());
        assert!(close_check(Some(&m), &extra).is_err());
        let missing: Vec<String> = vec![".archive-read-bench".into()];
        assert!(close_check(Some(&m), &missing).is_err());
    }
}
