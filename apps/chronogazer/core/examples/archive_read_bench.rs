//! 2 段目（Parquet）の読み出しの重さを測る道具（#1306 読み出し ③c の前、2026-12-07）。
//!
//! 画面へつなぐ前に、本番に近い量のデータで **読みの時間とプロセスのピークのメモリ**を測る。
//! 本番と同じ書き手（`banto_tstore::TsWriter`）で行を書き、`banto_historian::archive` の締める巡回で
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
//! 時刻の重なるシナリオ（時計の巻き戻り＋構成変更で -001 と -002 ができた形）:
//! `ov<タグ数>-<重なりの分|full>[-<周期ms>]`（周期の省略は 1000。86,400,000 を割り切る正の値だけ）。
//! 1 日・1 グループ `g1`。-001 は 0:00 から 12:00＋重なり分の手前まで、-002 は 12:00 から 24:00 の手前まで
//! （重なり分 `0` は重なりの無い 2 ファイルの比較用）。`full` はどちらも 1 日の全部。-002 は値のない
//! タグ列 `x` を足した構成で開いて次の連番にし、値を +100 する（後勝ちが結果に出る）。
//! 例: `ov20-10-100` は 20 タグ・重なり 10 分・100 ms 周期。
//!
//! ケース: `<scenario>:<kind>:<span>:<param>[:noarchive][:tags=N | :sel=...]`（`tags=N` は先頭 N タグだけ読む。
//! 複数グループのシナリオは `sel=g0.16`＝g0 の先頭 16、`sel=spread.16`＝全グループへ均等に計 16、`sel=all`＝全タグ。
//! グループごとに読みを呼び、時間は合計、ピークはプロセス全体）。`kind` は `decimated`（param =
//! 目標の本数）・`stats`（和あり。param = 幅 `1h`/`1m`/`1s`）・`minmax`（同）・`range`（param は
//! `cap`＝期間 CSV の 10 万行の上限、`nocap`＝上限なし）・`rows`（帳票の読み `read_rows`。param = 行の幅
//! `1h`/`1m`。積算なし・さかのぼり 0）。`span` は `1d`・`7d`・`31d`・`1h`・`6h`。
//! 1 プロセス 1 ケース（ピークが混ざらない）。読む前のピークも出す（`close` も同じ項目を出す）。
//! `digest` は結果の値（時刻・件数・欠測・単位の区間を含み、f64 はビット列）のハッシュで、締める前・
//! 締めた後・SQLite を消した後の一致を比べる（失敗なら `null`）。時間とピークのメモリには入れない。
//!
//! 安全: `generate` は空のフォルダにだけ作り、目印 `.archive-read-bench`（シナリオ・日数・作ったデータファイルの
//! 一覧の JSON）を置く。`close` は目印の中身（型・既知のシナリオ・一覧）とフォルダの記録ファイル（`.sqlite3`）の一致を確かめてから締め（誤りなら
//! フォルダを一切変えずに止まる）、目印へ巡回の結果（書き出した日の数・失敗の数）を追記する。`prune` は目印が無い・
//! close の記録が無い・失敗がある・書き出したファイルの数が作ったファイルの数（日数 × 1 日のファイル数。
//! 重なりのシナリオは 1 日 2 ファイル）と合わないときは 1 件も消さずに止まり、
//! 消すのは目印に載ったデータファイルとその `-wal`・`-shm` だけ（レジストリ・設定の DB などは消さない）。
//! 各ファイルの 2 段目の印が読めることまでは確かめない（公開の口が無いので、close の記録で足りるとする）。
//! メモリの計測は Windows だけ（ほかは `null`）。
//!
//! 実行は release で: `cargo build --release -p chronogazer-core --example archive_read_bench`。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use banto_historian::archive::{archive_root, close_pass};
use banto_tsquery::{
    BinValue, BinnedStats, DecimatedRange, Integration, RawGap, RawRange, RolledBucket, RowRange,
    RowTag, TagRows, TsQuery, UnitSpan,
};
use banto_tstore::{
    DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter, WriterOptions,
};
use tokio::sync::watch;

const DAY_MS: i64 = 86_400_000;
/// 2026-07-12T00:00:00Z（UTC オフセット 0 で書くので現地日付もこの日）。
const BASE_MS: i64 = 20_646 * DAY_MS;

/// 重なりのシナリオの -001 と -002 の時刻の重なり。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Overlap {
    /// -001 が 12:00 を越えて書く分（0 は重なりなし）。
    Minutes(i64),
    /// どちらも 1 日の全部。
    Full,
}

struct Scenario {
    tags: usize,
    /// 1 グループあたりのタグ数（`tags` を割り切る）。グループのキーは 1 つなら `g1`、複数なら `g0`〜。
    group_size: usize,
    days: i64,
    period_ms: i64,
    max_buffered_rows: usize,
    /// `Some` は 1 日を -001・-002 の 2 ファイルに書く。
    overlap: Option<Overlap>,
}

/// 1 つの書き手（= 1 日に 1 ファイル）が書く範囲。
struct Part {
    /// 日の頭からの `[from_ms, to_ms)`。
    from_ms: i64,
    to_ms: i64,
    /// 開くときの時刻（`BASE_MS` からの差）。ファイルの `created_at_ms` になる。
    open_ms: i64,
    bias: f64,
    /// 値のない列 `x` を足して構成を変える（次の連番にする）。
    extra_column: bool,
}

/// `ov<タグ数>-<重なりの分|full>[-<周期ms>]`。
fn parse_overlap(name: &str) -> Option<Scenario> {
    let mut it = name.strip_prefix("ov")?.split('-');
    let tags: usize = it.next()?.parse().ok()?;
    let overlap = match it.next()? {
        "full" => Overlap::Full,
        m => Overlap::Minutes(m.parse().ok().filter(|m| (0..=720).contains(m))?),
    };
    let period_ms: i64 = match it.next() {
        Some(p) => p.parse().ok()?,
        None => 1_000,
    };
    if it.next().is_some() || tags == 0 || period_ms <= 0 || DAY_MS % period_ms != 0 {
        return None;
    }
    Some(Scenario {
        tags,
        group_size: tags,
        days: 1,
        period_ms,
        max_buffered_rows: (100_000 / tags).clamp(200, 5_000),
        overlap: Some(overlap),
    })
}

fn parse_scenario(name: &str) -> Option<Scenario> {
    let (tags, group_size, days, max_buffered_rows) = match name {
        "s16x31" => (16, 16, 31, 5_000),
        "w500x1" => (500, 500, 1, 200),
        "w500s100" => (500, 100, 1, 200),
        other => return parse_overlap(other),
    };
    Some(Scenario {
        tags,
        group_size,
        days,
        period_ms: 1_000,
        max_buffered_rows,
        overlap: None,
    })
}

fn scenario(name: &str) -> Scenario {
    parse_scenario(name).unwrap_or_else(|| panic!("未知のシナリオ: {name}"))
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
    fn files_per_day(&self) -> u64 {
        if self.overlap.is_some() {
            2
        } else {
            1
        }
    }
    fn parts(&self) -> Vec<Part> {
        let part = |from_ms, to_ms, second: bool| Part {
            from_ms,
            to_ms,
            open_ms: if second { DAY_MS / 2 } else { 0 },
            bias: if second { 100.0 } else { 0.0 },
            extra_column: second,
        };
        match self.overlap {
            None => vec![part(0, DAY_MS, false)],
            Some(Overlap::Full) => vec![part(0, DAY_MS, false), part(0, DAY_MS, true)],
            Some(Overlap::Minutes(m)) => vec![
                part(0, DAY_MS / 2 + m * 60_000, false),
                part(DAY_MS / 2, DAY_MS, true),
            ],
        }
    }
    fn config(&self, extra_column: bool) -> StoreConfig {
        let column = |k: &str| TagColumn {
            name: format!("Tag {k}"),
            key: k.to_string(),
            data_type: "f32".into(),
            unit: Some("MPa".into()),
            decimals: 2,
        };
        StoreConfig {
            groups: (0..self.group_count())
                .map(|g| {
                    let keys = tag_keys(self.tags);
                    let mut tags: Vec<TagColumn> = keys
                        [g * self.group_size..(g + 1) * self.group_size]
                        .iter()
                        .map(|k| column(k))
                        .collect();
                    if extra_column {
                        tags.push(column("x"));
                    }
                    GroupConfig {
                        key: self.group_key(g),
                        name: format!("G{g}"),
                        period_ms: self.period_ms as u32,
                        tags,
                    }
                })
                .collect(),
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
    parse_scenario(name).is_some()
}

/// 目印の日数とシナリオから決まる、作ったはずのデータファイルの数。一覧の数が違えば誤り。
fn expected_files(m: &Marker) -> Result<u64, String> {
    let sc = parse_scenario(&m.scenario)
        .ok_or_else(|| format!("目印のシナリオが未知: {}", m.scenario))?;
    let expected = m.days.saturating_mul(sc.files_per_day());
    let mut listed: Vec<&str> = m.files.iter().map(String::as_str).collect();
    listed.sort_unstable();
    listed.dedup();
    if listed.len() as u64 != expected {
        return Err(format!(
            "目印のファイルの数 {} が作るはずの数 {expected} と合わない",
            listed.len()
        ));
    }
    Ok(expected)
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
    expected_files(&m)?;
    Ok(m)
}

/// 目印と今ある名前から、`prune` が消してよいファイル名を決める（純関数）。
/// 目印が無い・`close` の記録が無い・失敗がある・書き出したファイルの数が作ったファイルの数と合わない、は誤り。
/// 消すのは目印に載ったデータファイルとその `-wal`・`-shm` だけ。
fn prune_plan(marker: Option<&Marker>, present: &[String]) -> Result<Vec<String>, String> {
    let m = marker.ok_or("目印（.archive-read-bench）が無い: この道具が作ったデータではない")?;
    let closed = m.closed.as_ref().ok_or("close の記録が無い")?;
    if closed.failed != 0 {
        return Err(format!("close に失敗が {} 件ある", closed.failed));
    }
    for f in &m.files {
        check_file_name(f)?;
    }
    let expected = expected_files(m)?;
    if closed.exported != expected {
        return Err(format!(
            "書き出したファイルの数 {} が作ったファイルの数 {expected} と合わない",
            closed.exported
        ));
    }
    let mut out = Vec::new();
    for f in &m.files {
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
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let started = Instant::now();
    for part in sc.parts() {
        let clock = Arc::new(ManualClock::new(BASE_MS + part.open_ms, 0));
        let options = WriterOptions {
            max_buffered_rows: sc.max_buffered_rows,
            flush_interval_ms: 3_600_000,
        };
        let config = sc.config(part.extra_column);
        let writer = TsWriter::open_with_options(&dir, config, clock.clone(), options)
            .await
            .expect("open");
        for day in 0..sc.days {
            let first = (part.from_ms + sc.period_ms - 1) / sc.period_ms;
            let end = (part.to_ms + sc.period_ms - 1) / sc.period_ms;
            for s in first..end {
                let t = BASE_MS + day * DAY_MS + s * sc.period_ms;
                clock.set_now_ms(t);
                let mut values: Vec<Option<f64>> = (0..sc.tags)
                    .map(|k| {
                        let phase = (t as f64 / 1000.0) / (600.0 + 37.0 * k as f64);
                        let v = 50.0 + 10.0 * phase.sin() + 0.05 * (rng.next_unit() - 0.5);
                        Some(((v + part.bias) * 100.0).round() / 100.0)
                    })
                    .collect();
                if part.extra_column {
                    // 列 `x` は 1 グループのシナリオだけ（末尾の 1 本）。
                    values.push(None);
                }
                for g in 0..sc.group_count() {
                    let start = g * sc.group_size;
                    let vs = &values[start..start + sc.group_size + usize::from(part.extra_column)];
                    writer
                        .append(&sc.group_key(g), t, vs)
                        .await
                        .expect("append");
                }
            }
            eprintln!("day {day} done ({:.0}s)", started.elapsed().as_secs_f64());
        }
        writer.close().await.expect("close");
    }
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    files.sort();
    assert_eq!(
        files.len() as u64,
        sc.days as u64 * sc.files_per_day(),
        "データファイルの数が違う: {files:?}"
    );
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
    let m0 = mem();
    let started = Instant::now();
    let report = close_pass(&place, &clock, &[], &rx).await;
    let secs = started.elapsed().as_secs_f64();
    let m1 = mem();
    marker.closed = Some(Closed {
        // 書き出し済みの日は、この巡回で新しく書いた分と、前の巡回で書いて有効な印が
        // ある分（`up_to_date`）の合計（締め直し・やり直しでも数が減らない）。
        exported: (report.exported.len() + report.up_to_date) as u64,
        failed: report.failed.len() as u64,
    });
    std::fs::write(marker_path(&dir), serde_json::to_string(&marker).unwrap()).unwrap();
    println!(
        "{{\"cmd\":\"close\",\"secs\":{secs:.1},\"exported\":{},\"failed\":{:?},\"corrections\":{},\"skipped\":{:?},\"peak_ws_before_mb\":{},\"peak_ws_after_mb\":{},\"peak_pf_before_mb\":{},\"peak_pf_after_mb\":{}}}",
        report.exported.len(),
        report.failed,
        report.corrections.len(),
        report.corrections_skipped,
        serde_json::json!(mb(m0.map(|m| m.0))),
        serde_json::json!(mb(m1.map(|m| m.0))),
        serde_json::json!(mb(m0.map(|m| m.1))),
        serde_json::json!(mb(m1.map(|m| m.1))),
    );
}

fn mb(v: Option<u64>) -> Option<f64> {
    v.map(|b| b as f64 / 1048576.0)
}

/// 読みの結果の値のハッシュ（FNV-1a 64。実行や版で変わらない）。足していくだけで確保しない。
struct Digest(u64);

impl Digest {
    fn new() -> Self {
        Digest(0xcbf2_9ce4_8422_2325)
    }
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 = (self.0 ^ u64::from(x)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.u64(v as u64);
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
    fn len(&mut self, v: usize) {
        self.u64(v as u64);
    }
    fn str(&mut self, v: &str) {
        self.len(v.len());
        self.bytes(v.as_bytes());
    }
    fn opt<T>(&mut self, v: Option<T>, f: impl FnOnce(&mut Self, T)) {
        self.u64(u64::from(v.is_some()));
        if let Some(v) = v {
            f(self, v);
        }
    }
    /// 欠測は時刻だけ（元の名前は締める前後で変わりうる）。
    fn gaps(&mut self, gaps: &[RawGap]) {
        self.len(gaps.len());
        for g in gaps {
            self.i64(g.start_ms);
            self.i64(g.end_ms);
        }
    }
    fn spans(&mut self, spans: &[UnitSpan]) {
        self.len(spans.len());
        for s in spans {
            self.i64(s.from_ms);
            self.i64(s.to_ms);
            self.opt(s.unit.as_deref(), Self::str);
        }
    }
    fn tag_keys(&mut self, keys: &[String]) {
        self.len(keys.len());
        for k in keys {
            self.str(k);
        }
    }
    fn decimated(&mut self, r: &DecimatedRange) {
        self.tag_keys(&r.tag_keys);
        self.i64(r.bin_ms);
        self.i64(r.from_ms);
        self.i64(r.to_ms);
        self.len(r.bins.len());
        for b in &r.bins {
            self.i64(b.ptime_ms);
            for v in &b.tags {
                match *v {
                    BinValue::Range { min, max } => {
                        self.u64(1);
                        self.f64(min);
                        self.f64(max);
                    }
                    BinValue::Gap => self.u64(0),
                }
            }
        }
        self.gaps(&r.gaps);
        for s in &r.unit_spans {
            self.spans(s);
        }
    }
    fn stats(&mut self, r: &BinnedStats) {
        self.tag_keys(&r.tag_keys);
        self.i64(r.bin_ms);
        self.len(r.bins.len());
        for b in &r.bins {
            self.i64(b.ptime_ms);
            for v in &b.tags {
                self.opt(v.as_ref(), |d, s| {
                    d.f64(s.min);
                    d.f64(s.max);
                    d.f64(s.avg);
                    d.f64(s.sum);
                    d.i64(s.count);
                });
            }
        }
        self.gaps(&r.gaps);
        for s in &r.unit_spans {
            self.spans(s);
        }
    }
    fn range(&mut self, r: &RawRange) {
        self.tag_keys(&r.tag_keys);
        self.len(r.rows.len());
        for row in &r.rows {
            self.i64(row.ptime_ms);
            for v in &row.values {
                self.opt(*v, Self::f64);
            }
        }
        self.gaps(&r.gaps);
        for s in &r.unit_spans {
            self.spans(s);
        }
    }
    fn rolled(&mut self, r: &RolledBucket) {
        self.i64(r.bucket_start_ms);
        self.u64(r.count);
        self.f64(r.min);
        self.f64(r.max);
        self.f64(r.mean);
        self.i64(r.first_ptime_ms);
        self.f64(r.first_value);
        self.i64(r.last_ptime_ms);
        self.f64(r.last_value);
        self.i64(r.valid_ms);
        self.i64(r.bool_valid_ms);
        self.i64(r.numeric_valid_ms);
        self.opt(r.numeric_mean, Self::f64);
        self.opt(r.on_ms, Self::i64);
        self.opt(r.transitions, Self::u64);
        self.opt(r.integral, Self::f64);
        self.opt(r.counter_delta, Self::f64);
    }
    fn tag_rows(&mut self, tags: &[TagRows]) {
        self.len(tags.len());
        for t in tags {
            self.str(&t.tag_key);
            self.len(t.rows.len());
            for row in &t.rows {
                self.i64(row.start_ms);
                self.i64(row.end_ms);
                self.opt(row.rolled.as_ref(), Self::rolled);
            }
            self.opt(t.prev.as_ref(), |d, p| {
                d.i64(p.ptime_ms);
                d.f64(p.value);
                d.str(&p.data_type);
            });
            self.u64(u64::from(t.prev_not_found));
            self.gaps(&t.unreadable);
            self.spans(&t.unit_spans);
        }
    }
}

/// 1 グループ分の読みの結果。
enum Read {
    Decimated(DecimatedRange),
    Stats(BinnedStats),
    Range(RawRange),
    Rows(Vec<TagRows>),
}

impl Read {
    /// （本数か行数, 欠測の数）。
    fn counts(&self) -> (usize, usize) {
        match self {
            Read::Decimated(r) => (r.bins.len(), r.gaps.len()),
            Read::Stats(r) => (r.bins.len(), r.gaps.len()),
            Read::Range(r) => (r.rows.len(), r.gaps.len()),
            Read::Rows(t) => t
                .first()
                .map_or((0, 0), |t| (t.rows.len(), t.unreadable.len())),
        }
    }
    fn digest(&self, d: &mut Digest) {
        match self {
            Read::Decimated(r) => d.decimated(r),
            Read::Stats(r) => d.stats(r),
            Read::Range(r) => d.range(r),
            Read::Rows(r) => d.tag_rows(r),
        }
    }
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
    let mut m1 = m0;
    let mut secs = 0.0;
    let mut digest = Digest::new();
    // グループごとに 1 回ずつ読む（画面・期間 CSV の読みもグループごと）。時間は合計、詳細は合算。
    // ハッシュは時間とピークのメモリを取った後に足し、結果はグループごとに捨てる。
    let mut outcome: Result<String, String> = Ok(String::new());
    let (mut a_total, mut b_total) = (0usize, 0usize);
    for (group, keys) in &targets {
        let started = Instant::now();
        let r: Result<Read, String> = match kind {
            "decimated" => q
                .read_decimated(group, keys, from, to, param.parse().unwrap())
                .await
                .map(Read::Decimated)
                .map_err(|e| e.to_string()),
            "stats" | "minmax" => {
                let bin = parse_bin(param);
                let r = if kind == "stats" {
                    q.read_binned_stats(group, keys, from, to, bin).await
                } else {
                    q.read_binned_min_max(group, keys, from, to, bin).await
                };
                r.map(Read::Stats).map_err(|e| e.to_string())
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
                    .map(Read::Range)
                    .map_err(|e| e.to_string())
            }
            "rows" => {
                let width = parse_bin(param);
                assert!(width >= 60_000, "rows の行の幅は 1m か 1h");
                let rows: Vec<RowRange> = (0..span / width)
                    .map(|i| RowRange {
                        start_ms: from + i * width,
                        end_ms: from + (i + 1) * width,
                    })
                    .collect();
                let tags: Vec<RowTag> = keys
                    .iter()
                    .map(|k| RowTag {
                        tag_key: k.clone(),
                        integration: Integration::None,
                    })
                    .collect();
                q.read_rows(std::slice::from_ref(group), &tags, &rows, 0)
                    .await
                    .map(Read::Rows)
                    .map_err(|e| e.to_string())
            }
            other => panic!("未知の kind: {other}"),
        };
        secs += started.elapsed().as_secs_f64();
        m1 = mem();
        match r {
            Ok(r) => {
                let (x, y) = r.counts();
                a_total += x;
                b_total += y;
                r.digest(&mut digest);
                // 結果を捨てる時間は読みの時間に含める。
                let dropping = Instant::now();
                drop(r);
                secs += dropping.elapsed().as_secs_f64();
            }
            Err(e) => {
                outcome = Err(format!("{group}: {e}"));
                break;
            }
        }
    }
    if outcome.is_ok() {
        let label = if kind == "range" || kind == "rows" {
            "rows"
        } else {
            "bins"
        };
        outcome = Ok(format!(
            "groups={} {label}={a_total} gaps={b_total}",
            targets.len()
        ));
    }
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
            "digest": ok.then(|| format!("{:016x}", digest.0)),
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

    #[test]
    fn parses_overlap_scenario_names() {
        let sc = parse_scenario("ov16-10").unwrap();
        assert_eq!((sc.tags, sc.group_size, sc.days), (16, 16, 1));
        assert_eq!(sc.period_ms, 1_000);
        assert_eq!(sc.overlap, Some(Overlap::Minutes(10)));
        let sc = parse_scenario("ov20-10-100").unwrap();
        assert_eq!((sc.tags, sc.period_ms), (20, 100));
        assert_eq!(sc.overlap, Some(Overlap::Minutes(10)));
        let sc = parse_scenario("ov500-full").unwrap();
        assert_eq!(sc.overlap, Some(Overlap::Full));
        assert_eq!(parse_scenario("ov1-0").unwrap().files_per_day(), 2);
        for bad in [
            "ov",
            "ov16",
            "ov0-10",
            "ov16-721",
            "ov16--1",
            "ov16-x",
            "ov16-10-0",
            "ov16-10-7",
            "ov16-10-100-1",
            "ov16-10-",
            "nope",
        ] {
            assert!(parse_scenario(bad).is_none(), "{bad}");
        }
        assert_eq!(parse_scenario("s16x31").unwrap().files_per_day(), 1);
    }

    #[test]
    fn two_files_a_day_need_both_listed_and_exported() {
        let names = ["20260712-001.sqlite3", "20260712-002.sqlite3"];
        let dir: Vec<String> = names.map(String::from).to_vec();
        let m = json!({"scenario": "ov16-10", "days": 1, "files": names});
        assert!(close_check(Some(&m.to_string()), &dir).is_ok());

        // 一覧が 1 件だけなら、フォルダと一致していても断る。
        let mut one = m.clone();
        one["files"] = json!([names[0]]);
        assert!(close_check(Some(&one.to_string()), &dir[..1]).is_err());
        one["closed"] = json!({"exported": 1, "failed": 0});
        assert!(prune_plan(Some(&typed(&one)), &dir).is_err());

        let mut done = m.clone();
        done["closed"] = json!({"exported": 1, "failed": 0});
        assert!(prune_plan(Some(&typed(&done)), &dir).is_err());
        done["closed"]["exported"] = json!(2);
        assert_eq!(prune_plan(Some(&typed(&done)), &dir).unwrap(), dir);
    }
}
