//! 帳票（日報・月報・年報）の計算の重さを測る道具（#1232 段 3 の受入、2026-12-08）。
//!
//! 設計書 `docs/chronogazer/report-design.md` 段 3 の受入「100 項目の年報の読みの時間とピークのメモリ」を
//! 測る。#1455 の `archive_read_bench` を手本に、本番と同じ書き手（`banto_tstore::TsWriter`）で行を書き、
//! `banto_historian::archive::close_pass` で 2 段目へ書き出し、計算は本番の口
//! （`chronogazer_core::reports::compute::{daily, monthly, yearly}` と
//! `TsQuery::with_place(..).with_archive(archive_root(..))`）だけを使う。
//! **製品コード（`src/`）はこの example を知らない。**
//!
//! ## データ
//!
//! - 100 タグを 5 つの収集グループ（`grp:<id>`）に 20 ずつ。周期は **60 秒**、**365 日**
//!   （2025-01-01〜2025-12-31 の JST、年度の始まりを 1 月にした年報が丸ごと入る）。
//!   60 秒を選んだ理由: 年報は 2 段目の 1 時間の集計（agg1h）を読むので、効くのは生の値の密度より
//!   **日数（ファイルの数）と項目数**。1 秒周期の 365 日は生成だけで非現実的に長い。1 時間の集計は周期に
//!   依らず 1 タグ 1 時間 1 行なので、読みの量は周期でほとんど変わらない（締める前の読みだけは生の値を
//!   集計するので周期に比例して重い。60 秒はその目安）。
//! - 値は決まった種の正弦＋ノイズ（再現できる）。1 グループ 20 タグの内訳は、数値の平均 10（f32）・率の積算 4
//!   （f32、perHour）・リングカウンタの積算 3（u16、一周 10000）・bit の 1 だった時間 3。
//!   帳票はこの 100 タグを 1 項目ずつ、グループごとに 1 ページ（20 項目）の 5 ページ。日報・月報・年報の
//!   3 つを同じ中身で作る（年報の年度の始まりは 1 月）。
//!
//! ## サブコマンド
//!
//! ```text
//! report_bench generate <dir> [--month] [--overlap <N>m|full] [--overlap-days <N>] [--plc-port <p>]
//!                                              # <dir> を空から作る（設定 DB・帳票・tstore の SQLite）
//! report_bench close    <dir> full|partial|last1   # 日を締めて 2 段目へ書き出す（SQLite は残す）
//! report_bench copy-archived <src> <dst>       # 設定 DB と 2 段目だけを空の <dst> へ写す（SQLite は写さない）
//! report_bench sizes    <dir>                  # SQLite・Parquet の大きさ
//! report_bench read     <dir> daily|monthly|yearly [--dump <path>]   # 1 回計算し、1 行の JSON を出す
//! report_bench service-read <dir> daily|monthly|yearly [--dump <path>] # 製品の口で 1 回計算する
//! report_bench complete <dir> daily|monthly|yearly   # 完成版の判定（completion）を 1 回測り、1 行の JSON を出す
//! report_bench compare  <a.json> <b.json>      # --dump の 2 つを比べる（違えば終了コード 1）
//! ```
//!
//! ## `generate` の指定（#1306。指定なしの中身は変わらない）
//!
//! - `--month`: 365 日・60 秒でなく、2025 年 12 月（31 日、JST）だけを周期 1 秒で作る。収集グループの
//!   周期も 1 秒（この設定 DB で `banto-serve` を起動すると 1 秒周期の収集になる）。`--month` で
//!   なければ（`--overlap` だけでも）、起動した後のライブの収集の周期は 60 秒になる。
//! - `--overlap <N>m|full`: 12 月のうち `--overlap-days` 日（既定 1）を、同じグループの -001・-002 の
//!   2 ファイルに分けて時刻を重ねる（`archive_read_bench` の `Overlap` と同じ分け方）。`<N>m` は -001 が
//!   12:00 を越えて N 分（0〜720）書き、-002 は 12:00 から。`full` はどちらも 1 日の全部。-002 は列を
//!   1 本足した構成（次の連番）で、値に差を付ける（後勝ちが結果に出る）。12 月 15 日（日報の日）は必ず
//!   含み、2 日以上なら 31 日（最後の日）も含み、残りは散らす。
//! - `--plc-port <p>`: 接続（Modbus TCP 127.0.0.1）のポート（既定 502）。`dev_plc` につなぐときに使う。
//!
//! `--month` か `--overlap` で作る設定 DB は、`banto-serve` で起動できるように、保存先（`data.dir`）を
//! この道具が書く `data`（既定の `./data/history` ではない）に、保持期間を無制限にする（既定の 90 日の
//! ままだと、起動時の掃除が 2025 年のデータを対象にする）。データを書く前の空の `data` には、製品の
//! `store_generation` の口で、この設定 DB の保存先の印を置く（無いと `banto-serve` が「この版の印の
//! 無いファイルがあります」で起動を断る）。`copy-archived` の写しには印を写さないので、写しは
//! `banto-serve` で起動できない。
//!
//! `--month` か `--overlap` で作ったデータの `read`・`service-read`・`complete` は、月報が 2025-12、
//! 日報が 2025-12-15（指定なしは今までどおり 2025-06・2025-06-15）。条件は目印に残す。
//!
//! `partial` は最後の約 30 日を締めない時計で巡回する（締める前の読みの測定用）。`last1` は最後の
//! 1 日だけを締めない時計（ふだんの運用に近い形）。
//!
//! `service-read` は `CollectorService::report_{daily,monthly,yearly}`（REST・Tauri の口と同じ外側:
//! `run_long_read` と 30 秒の `HISTORY_LONG_READ_TIMEOUT`、時間切れは 500 の文言の誤り）を、
//! `CollectorService::new`（デスクトップと同じパスの置き場）で呼ぶ。今と時間帯は本物の時計と OS の
//! 時間帯（`SystemZone`）なので、JST でない機械では行の区間が `read` と違う。
//!
//! `--dump` の先に既にファイルがあれば、測る前に断って終了コード 2（上書きも削除もしない）。読みが失敗
//! （`ok:false`）なら JSON の 1 行を出した後に終了コード 2 で終わり、dump は成功したときだけ書く
//! （失敗した再計測の後に前回の表が残って `compare` が古い表を比べるのを防ぐ）。
//! `--dump` は計算した表を丸ごと（全セルの値・状態・有効な時間、末尾の行、注記）JSON で書き出す。
//! 元（SQLite あり）と `copy-archived` の写しで書き出し、`compare` で一致を確かめる。
//! 1 プロセス 1 ケース（ピークが混ざらない）。読む前のピークも出す。
//!
//! 安全: `generate` は空のフォルダにだけ作り、目印 `.report-bench`（日数・作った tstore のデータファイルの
//! 一覧・帳票の id と、`--month`・`--overlap` の条件の JSON）を置く。`close` は目印の中身と `<dir>/data` の記録ファイル（`.sqlite3`）の一致を
//! 確かめてから締め（誤りならフォルダを変えずに止まる）、目印へ巡回の結果を追記する。`copy-archived` は
//! `<src>` を一切変えない（削除もしない）。`<src>` に目印が無い・close の記録が無い・失敗がある・書き出した日の
//! 数が作った日の数（重ねた日は 2 ファイルなので、その分を足した数）と合わない・すでに写しのときは断り、`<dst>` は存在しないか空のフォルダだけ。写すのは設定 DB
//! （とその `-wal`・`-shm`）・2 段目のフォルダ（`data/archive` 以下、配置を保つ）・目印だけで、tstore の
//! `.sqlite3`（と `-wal`・`-shm`）は写さない。写した先の目印には「SQLite なしの写し」の印が付き、`close`・
//! `copy-archived` を断る。
//! メモリの計測は Windows だけ（ほかは `null`）。
//!
//! 実行は release で: `cargo build --release -p chronogazer-core --example report_bench`。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use banto_historian::archive::{archive_root, close_pass, ARCHIVE_DIR};
use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
use banto_tsquery::TsQuery;
use banto_tstore::{
    DataPlace, GroupConfig, LocalDate, ManualClock, StoreConfig, TagColumn, TsWriter, WriterOptions,
};
use chronogazer_core::collect::CollectorService;
use chronogazer_core::db::Db;
use chronogazer_core::reports::compute::{
    completion, daily, monthly, yearly, ComputedPage, FixedZone,
};
use chronogazer_core::reports::{ReportPayload, ReportService};
use chronogazer_core::rest::{CollectionGroupPayload, TagPayload};
use chronogazer_core::settings::{set_store_config, store_config, SettingsService};
use chronogazer_core::store_generation::{claim_dir, db_generation};
use chronogazer_core::tag_integration::{TagIntegrationPayload, TagIntegrationService};
use serde_json::{json, Value};
use tokio::sync::watch;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const JST: i64 = 9 * HOUR_MS;
const DAYS: i64 = 365;
const PERIOD_MS: i64 = 60_000;
/// `--month`: 2025 年 12 月の 31 日を 1 秒周期で。
const MONTH_DAYS: i64 = 31;
const MONTH_PERIOD_MS: i64 = 1_000;
/// 重ねる日と日報に使う、12 月の中の日。
const REPORT_DAY: u32 = 15;
/// -002 の平均・率・リングに足す差。
const SECOND_BIAS: f64 = 100.0;
const DEFAULT_PLC_PORT: u16 = 502;
const GROUPS: usize = 5;
const PER_GROUP: usize = 20;
/// 1 グループ 20 タグの内訳: 平均 10・率 4・リング 3・bit 3。
const AVG: usize = 10;
const RATE: usize = 4;
const RING: usize = 3;

const MARKER: &str = ".report-bench";
const DB_NAME: &str = "chronogazer.db";
const DATA_DIR: &str = "data";

/// データの最初の日（2025-01-01。`--month` は 2025-12-01）のローカル（JST）の 0 時（UTC の epoch ms）。
fn base_ms(month: bool) -> i64 {
    let first = if month { 12 } else { 1 };
    LocalDate::new(2025, first, 1).to_days_since_epoch() * DAY_MS - JST
}

/// 計算の「今」: 最後の日の後（全部が過去）。
fn now_ms(m: &Marker) -> i64 {
    base_ms(m.month) + (m.days as i64 + 1) * DAY_MS + 12 * HOUR_MS
}

/// 月報の月と日報の日。指定なしのデータは今までどおり 6 月、`--month`・`--overlap` は 12 月。
fn read_dates(m: &Marker) -> (u32, LocalDate) {
    let month = if m.month || m.overlap.is_some() {
        12
    } else {
        6
    };
    (month, LocalDate::new(2025, month, REPORT_DAY))
}

/// `generate` の指定。
#[derive(Debug, Clone, PartialEq)]
struct GenOptions {
    month: bool,
    /// `Some` は重ね方（`<N>m` か `full`）と日数。
    overlap: Option<(OverlapMode, u32)>,
    plc_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum OverlapMode {
    /// -001 が 12:00 を越えて書く分。
    Minutes(i64),
    /// どちらも 1 日の全部。
    Full,
}

impl OverlapMode {
    fn parse(s: &str) -> Option<Self> {
        if s == "full" {
            return Some(Self::Full);
        }
        let m: i64 = s.strip_suffix('m')?.parse().ok()?;
        (0..=720).contains(&m).then_some(Self::Minutes(m))
    }

    fn name(self) -> String {
        match self {
            Self::Minutes(m) => format!("{m}m"),
            Self::Full => "full".into(),
        }
    }

    /// -001・-002 が書く、日の頭からの `[from_ms, to_ms)`。
    fn ranges(self) -> [(i64, i64); 2] {
        match self {
            Self::Full => [(0, DAY_MS), (0, DAY_MS)],
            Self::Minutes(m) => [(0, DAY_MS / 2 + m * 60_000), (DAY_MS / 2, DAY_MS)],
        }
    }
}

fn gen_options(rest: &[String]) -> Result<GenOptions, String> {
    let (mut month, mut mode, mut days, mut plc_port) = (false, None, None, None);
    let mut it = rest.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} の値が無い"));
        match flag.as_str() {
            "--month" => month = true,
            "--overlap" => {
                let v = value()?;
                mode = Some(
                    OverlapMode::parse(v).ok_or(format!("--overlap は <0〜720>m か full: {v}"))?,
                );
            }
            "--overlap-days" => {
                let v = value()?;
                let n: u32 = v
                    .parse()
                    .ok()
                    .filter(|n| (1..=31).contains(n))
                    .ok_or(format!("--overlap-days は 1〜31: {v}"))?;
                days = Some(n);
            }
            "--plc-port" => {
                let v = value()?;
                let p: u16 = v
                    .parse()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or(format!("--plc-port は 1〜65535: {v}"))?;
                plc_port = Some(p);
            }
            other => return Err(format!("未知の引数: {other}")),
        }
    }
    if mode.is_none() && days.is_some() {
        return Err("--overlap-days は --overlap と一緒に指定する".into());
    }
    Ok(GenOptions {
        month,
        overlap: mode.map(|m| (m, days.unwrap_or(1))),
        plc_port: plc_port.unwrap_or(DEFAULT_PLC_PORT),
    })
}

/// 重ねる 12 月の日（昇順）。15 日、次に 31 日、あとは選んだ日から最も遠い日（同じなら早い日）。
fn overlap_days(n: u32) -> Vec<u32> {
    let mut chosen: Vec<u32> = [REPORT_DAY, 31].into_iter().take(n as usize).collect();
    while chosen.len() < (n as usize).min(31) {
        let next = (1..=31u32)
            .filter(|d| !chosen.contains(d))
            .max_by_key(|&d| {
                let near = chosen.iter().map(|&c| c.abs_diff(d)).min();
                (near, std::cmp::Reverse(d))
            })
            .expect("残りの日がある");
        chosen.push(next);
    }
    chosen.sort_unstable();
    chosen
}

/// `banto-serve` が作ったデータを読み、古い日付を掃除しないように、保存先を `data`・保持を無制限にし、
/// 空の保存先にこの DB の印を置く（データを書く前に呼ぶ）。
async fn prepare_for_serve(pool: &sqlx::SqlitePool, dir: &Path) {
    let settings = SettingsService::new(Db::Sqlite(pool.clone()));
    let mut config = store_config(&settings).await.expect("store_config");
    config.data_dir = DATA_DIR.to_string();
    config.retention_days = None;
    set_store_config(&settings, &config)
        .await
        .expect("set_store_config");
    let generation = db_generation(&settings).await.expect("db_generation");
    claim_dir(&data_dir(dir), &generation).expect("claim_dir");
}

/// 作った後の確かめ: どの日も 1 ファイル、重ねた日は -001・-002 の 2 ファイル。
fn check_generated(
    files: &[String],
    month: bool,
    days: i64,
    overlap: &[u32],
) -> Result<(), String> {
    let first = base_ms(month) + JST;
    let overlap_dates: Vec<i64> = overlap
        .iter()
        .map(|&d| LocalDate::new(2025, 12, d).to_days_since_epoch())
        .collect();
    let mut expected = Vec::new();
    for day in first / DAY_MS..first / DAY_MS + days {
        let date = LocalDate::from_epoch_ms(day * DAY_MS, 0);
        let seqs = if overlap_dates.contains(&day) { 2 } else { 1 };
        for seq in 1..=seqs {
            expected.push(format!(
                "{:04}{:02}{:02}-{seq:03}.sqlite3",
                date.year, date.month, date.day
            ));
        }
    }
    let mut found = files.to_vec();
    found.sort();
    if found != expected {
        return Err(format!(
            "データファイルが期待と違う（期待 {} 件・実際 {} 件）",
            expected.len(),
            found.len()
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Avg,
    Rate,
    Ring,
    Bit,
}

fn kind_of(index_in_group: usize) -> Kind {
    if index_in_group < AVG {
        Kind::Avg
    } else if index_in_group < AVG + RATE {
        Kind::Rate
    } else if index_in_group < AVG + RATE + RING {
        Kind::Ring
    } else {
        Kind::Bit
    }
}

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

// --- 目印 --------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct Marker {
    days: u64,
    /// `--month` で作った（12 月の 31 日）。古い目印には無い。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    month: bool,
    /// `--overlap` の条件。古い目印には無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overlap: Option<OverlapMarker>,
    /// `<dir>/data` の tstore のデータファイル（`.sqlite3`）。
    files: Vec<String>,
    daily_id: i64,
    monthly_id: i64,
    yearly_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed: Option<Closed>,
    /// `copy-archived` で作った「SQLite なしの写し」の印（写しの先では `close`・`copy-archived` を断る）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sqlite_free_copy: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct OverlapMarker {
    mode: String,
    /// 重ねた 12 月の日。
    days: Vec<u32>,
}

impl Marker {
    /// 作ったデータファイルの数（締める巡回の「書き出した数」はファイルごと）。
    fn expected_files(&self) -> u64 {
        self.days + self.overlap.as_ref().map_or(0, |o| o.days.len() as u64)
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
struct Closed {
    exported: u64,
    failed: u64,
}

fn marker_path(dir: &Path) -> PathBuf {
    dir.join(MARKER)
}

fn data_dir(dir: &Path) -> PathBuf {
    dir.join(DATA_DIR)
}

fn read_marker_text(dir: &Path) -> Option<String> {
    std::fs::read_to_string(marker_path(dir)).ok()
}

fn list_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.map(|e| e.unwrap().file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn check_file_name(f: &str) -> Result<(), String> {
    if f.contains(['/', '\\']) || !f.ends_with(".sqlite3") {
        return Err(format!("目印のファイル名が不正: {f}"));
    }
    Ok(())
}

/// `close` が締める前の確かめ。目印が無い・形が違う・一覧が空・ファイル名が不正・`data` の記録ファイルの
/// 集合が一覧と一致しない、は誤り（何も変えずに止まる）。
fn close_check(marker: Option<&str>, present: &[String]) -> Result<Marker, String> {
    let text = marker.ok_or("目印（.report-bench）が無い: この道具が作ったデータではない")?;
    let m: Marker = serde_json::from_str(text).map_err(|e| format!("目印の形が違う: {e}"))?;
    if m.files.is_empty() {
        return Err("目印のファイルの一覧が空".into());
    }
    if m.sqlite_free_copy {
        return Err("SQLite なしの写しは締められない".into());
    }
    for f in &m.files {
        check_file_name(f)?;
    }
    let mut listed: Vec<&str> = m.files.iter().map(String::as_str).collect();
    listed.sort_unstable();
    listed.dedup();
    if m.overlap.is_some() && listed.len() as u64 != m.expected_files() {
        return Err(format!(
            "目印の一覧の数 {} が作ったファイルの数 {} と合わない",
            listed.len(),
            m.expected_files()
        ));
    }
    let mut found: Vec<&str> = present
        .iter()
        .map(String::as_str)
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    found.sort_unstable();
    if listed != found {
        return Err(format!(
            "data の記録ファイルが目印の一覧と一致しない（目印 {} 件・実際 {} 件）",
            listed.len(),
            found.len()
        ));
    }
    Ok(m)
}

/// `copy-archived` の写す一覧（`<src>` からの相対パス、`/` 区切り。目印は別に書く）。
/// 断る: 目印が無い・形が違う・写し・close の記録が無い・失敗がある・日数の不一致・`dst_entries` が空でない。
/// `src_top` は `<src>` 直下の名前、`archive_files` は `data/` 以下の 2 段目のファイル（`data/` からの相対）。
/// 返すのは設定 DB（と `-wal`・`-shm`）と `data/<ARCHIVE_DIR>/…` だけ。`.sqlite3` は入れない。
fn copy_plan(
    marker: Option<&str>,
    src_top: &[String],
    archive_files: &[String],
    dst_entries: &[String],
) -> Result<Vec<String>, String> {
    let text = marker.ok_or("目印（.report-bench）が無い: この道具が作ったデータではない")?;
    let m: Marker = serde_json::from_str(text).map_err(|e| format!("目印の形が違う: {e}"))?;
    if m.sqlite_free_copy {
        return Err("<src> がすでに SQLite なしの写し".into());
    }
    let closed = m.closed.as_ref().ok_or("close の記録が無い")?;
    if closed.failed != 0 {
        return Err(format!("close に失敗が {} 件ある", closed.failed));
    }
    if closed.exported != m.expected_files() {
        return Err(format!(
            "書き出した数 {} が作った日ファイルの数 {} と合わない（full で締めてから）",
            closed.exported,
            m.expected_files()
        ));
    }
    if !dst_entries.is_empty() {
        return Err("<dst> が空でない".into());
    }
    if !src_top.iter().any(|n| n == DB_NAME) {
        return Err(format!("<src> に設定 DB（{DB_NAME}）が無い"));
    }
    let mut out = vec![DB_NAME.to_string()];
    for suffix in ["-wal", "-shm"] {
        let n = format!("{DB_NAME}{suffix}");
        if src_top.contains(&n) {
            out.push(n);
        }
    }
    let prefix = format!("{ARCHIVE_DIR}/");
    for f in archive_files {
        if f.starts_with(&prefix) && !f.contains(".sqlite3") {
            out.push(format!("{DATA_DIR}/{f}"));
        }
    }
    Ok(out)
}

// --- 生成 --------------------------------------------------------------------

fn tag_payload(name: &str, group: i64, address: &str, data_type: &str) -> TagPayload {
    serde_json::from_value(json!({
        "name": name, "collectionGroupId": group, "address": address, "dataType": data_type,
    }))
    .expect("TagPayload")
}

struct Seeded {
    /// `[グループ][グループ内の番号]` = (収集グループ id, タグ id)。
    groups: Vec<(i64, Vec<i64>)>,
    daily_id: i64,
    monthly_id: i64,
    yearly_id: i64,
}

/// 設定 DB に接続・収集グループ 5・タグ 100・積算の設定・帳票 3 つを作る。
async fn seed(pool: &sqlx::SqlitePool, period_ms: i64, plc_port: u16) -> Seeded {
    let conn = PlcConnectionService::new(pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "plc".to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "127.0.0.1".to_string(),
            port: i64::from(plc_port),
            unit_id: 1,
            enabled: true,
            word_order: String::new(),
            simulation: false,
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .expect("create connection");
    let tags = TagService::new(pool.clone());
    let integration = TagIntegrationService::new(pool.clone());
    let mut groups = Vec::new();
    let mut n = 0usize;
    for g in 0..GROUPS {
        let group = CollectionGroupService::new(pool.clone())
            .create(
                CollectionGroupPayload {
                    name: format!("cg{g}"),
                    plc_connection_id: conn.id,
                    period_ms,
                    enabled: true,
                }
                .into(),
            )
            .await
            .expect("create collection group");
        let mut ids = Vec::new();
        for i in 0..PER_GROUP {
            let kind = kind_of(i);
            let (dt, addr) = match kind {
                Kind::Avg | Kind::Rate => ("f32", format!("{}", 40001 + 2 * n)),
                Kind::Ring => ("u16", format!("{}", 40001 + 2 * n)),
                Kind::Bit => ("bit", format!("{:05}", 1 + n)),
            };
            let tag = tags
                .create(tag_payload(&format!("t{g}_{i}"), group.id, &addr, dt).into())
                .await
                .expect("create tag");
            match kind {
                Kind::Rate => {
                    integration
                        .update(
                            tag.id,
                            &TagIntegrationPayload {
                                kind: Some("rate".into()),
                                rate_unit: Some("perHour".into()),
                                ..Default::default()
                            },
                        )
                        .await
                        .expect("rate");
                }
                Kind::Ring => {
                    integration
                        .update(
                            tag.id,
                            &TagIntegrationPayload {
                                kind: Some("ringCounter".into()),
                                ring_size: Some(10000.0),
                                ..Default::default()
                            },
                        )
                        .await
                        .expect("ring");
                }
                _ => {}
            }
            ids.push(tag.id);
            n += 1;
        }
        groups.push((group.id, ids));
    }
    let pages: Vec<Vec<Value>> = groups
        .iter()
        .map(|(_, ids)| {
            ids.iter()
                .enumerate()
                .map(|(i, &id)| match kind_of(i) {
                    Kind::Avg => json!({"tagId": id, "aggregation": "average", "unit": null}),
                    Kind::Rate => json!({"tagId": id, "aggregation": "integral", "unit": "m3"}),
                    Kind::Ring => json!({"tagId": id, "aggregation": "integral", "unit": "回"}),
                    Kind::Bit => json!({"tagId": id, "aggregation": "on_time", "unit": "h"}),
                })
                .collect()
        })
        .collect();
    let svc = ReportService::new(pool.clone());
    let mut ids = Vec::new();
    for kind in ["daily", "monthly", "yearly"] {
        let mut payload: ReportPayload = serde_json::from_value(json!({
            "name": format!("bench-{kind}"),
            "kind": kind,
            "pages": pages.iter().map(|items| json!({"items": items})).collect::<Vec<_>>(),
        }))
        .expect("ReportPayload");
        if kind == "yearly" {
            payload.fiscal_year_start_month = Some(1);
        }
        ids.push(svc.create(&payload).await.expect("create report").id);
    }
    Seeded {
        groups,
        daily_id: ids[0],
        monthly_id: ids[1],
        yearly_id: ids[2],
    }
}

fn group_key(group_id: i64) -> String {
    format!("grp:{group_id}")
}

fn column(tag_id: i64, kind: Kind) -> TagColumn {
    TagColumn {
        key: format!("tag:{tag_id}"),
        name: format!("tag {tag_id}"),
        data_type: if kind == Kind::Bit { "bit" } else { "f32" }.into(),
        unit: None,
        decimals: 2,
    }
}

/// 1 つの書き手（= 1 日に 1 ファイル）が行を足すときの状態。
struct Appender<'a> {
    writer: TsWriter,
    clock: Arc<ManualClock>,
    groups: &'a [(i64, Vec<i64>)],
    base: i64,
    period_ms: i64,
}

impl Appender<'_> {
    /// `day` 日目の `[from_ms, to_ms)`（日の頭から）の行を足す。`second` は -002（列 `x` を足し、値に
    /// 差を付ける）。
    async fn day(&self, rng: &mut Rng, day: i64, (from_ms, to_ms): (i64, i64), second: bool) {
        let bias = if second { SECOND_BIAS } else { 0.0 };
        for n in from_ms / self.period_ms..to_ms / self.period_ms {
            let t = self.base + day * DAY_MS + n * self.period_ms;
            self.clock.set_now_ms(t);
            // データの最初からの行の番号（リングカウンタの現在値はここから決まる）。
            let index = (t - self.base) / self.period_ms;
            for (g, (gid, _)) in self.groups.iter().enumerate() {
                let mut values: Vec<Option<f64>> = (0..PER_GROUP)
                    .map(|i| {
                        let secs = t as f64 / 1000.0;
                        let k = (g * PER_GROUP + i) as f64;
                        match kind_of(i) {
                            Kind::Avg => {
                                let phase = secs / (3_600.0 + 97.0 * k);
                                let v = 50.0 + 10.0 * phase.sin() + 0.05 * (rng.next_unit() - 0.5);
                                Some((v * 100.0).round() / 100.0 + bias)
                            }
                            Kind::Rate => {
                                let phase = secs / (7_200.0 + 53.0 * k);
                                Some((2.0 + phase.sin() * 1.0).max(0.0) + bias)
                            }
                            Kind::Ring => Some((ring_value(index, i) + bias) % 10_000.0),
                            Kind::Bit => {
                                let period = 1_800.0 + 211.0 * (i % 7) as f64;
                                let on = (secs / period).floor() as i64 % 2 == 0;
                                Some(f64::from(u8::from(on != second)))
                            }
                        }
                    })
                    .collect();
                if second {
                    values.push(None);
                }
                self.writer
                    .append(&group_key(*gid), t, &values)
                    .await
                    .expect("append");
            }
        }
    }
}

/// `index` 行目（0 始まり）のリングカウンタの値（グループ内 `i` 番のタグは毎行 `3 + i % 5` 進む）。
fn ring_value(index: i64, i: usize) -> f64 {
    (((index + 1) * (3 + (i % 5) as i64)) % 10_000) as f64
}

fn writer_config(groups: &[(i64, Vec<i64>)], period_ms: i64, extra_column: bool) -> StoreConfig {
    StoreConfig {
        groups: groups
            .iter()
            .map(|(gid, ids)| {
                let mut tags: Vec<TagColumn> = ids
                    .iter()
                    .enumerate()
                    .map(|(i, &id)| column(id, kind_of(i)))
                    .collect();
                if extra_column {
                    tags.push(TagColumn {
                        key: "x".into(),
                        name: "x".into(),
                        data_type: "f32".into(),
                        unit: None,
                        decimals: 2,
                    });
                }
                GroupConfig {
                    key: group_key(*gid),
                    name: format!("group {gid}"),
                    period_ms: period_ms as u32,
                    tags,
                }
            })
            .collect(),
    }
}

async fn open_appender<'a>(
    data: &Path,
    groups: &'a [(i64, Vec<i64>)],
    month: bool,
    period_ms: i64,
    open_ms: i64,
    second: bool,
) -> Appender<'a> {
    let clock = Arc::new(ManualClock::new(open_ms, JST));
    let options = WriterOptions {
        max_buffered_rows: 5_000,
        flush_interval_ms: 3_600_000,
    };
    let config = writer_config(groups, period_ms, second);
    let writer = TsWriter::open_with_options(data, config, clock.clone(), options)
        .await
        .expect("open");
    Appender {
        writer,
        clock,
        groups,
        base: base_ms(month),
        period_ms,
    }
}

async fn generate(dir: PathBuf, options: GenOptions) {
    std::fs::create_dir_all(&dir).unwrap();
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "generate は空のフォルダにだけ作る: {}",
        dir.display()
    );
    let month = options.month;
    let (days, period_ms) = if month {
        (MONTH_DAYS, MONTH_PERIOD_MS)
    } else {
        (DAYS, PERIOD_MS)
    };
    let overlap: Option<(OverlapMode, Vec<u32>)> =
        options.overlap.map(|(mode, n)| (mode, overlap_days(n)));
    let overlapped = overlap.as_ref().map_or(&[][..], |(_, d)| d.as_slice());
    let started = Instant::now();
    let pool = chronogazer_core::db::init_db(dir.join(DB_NAME))
        .await
        .expect("init_db");
    let seeded = seed(&pool, period_ms, options.plc_port).await;
    if month || options.overlap.is_some() {
        prepare_for_serve(&pool, &dir).await;
    }
    pool.close().await;
    eprintln!("seed done ({:.0}s)", started.elapsed().as_secs_f64());
    let data = data_dir(&dir);
    std::fs::create_dir_all(&data).unwrap();
    let base = base_ms(month);
    // 12 月 d 日が、データの何日目（0 始まり）か。
    let index_of =
        |d: u32| LocalDate::new(2025, 12, d).to_days_since_epoch() - (base + JST) / DAY_MS;
    let overlap_indexes: Vec<i64> = overlapped.iter().map(|&d| index_of(d)).collect();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let first = open_appender(&data, &seeded.groups, month, period_ms, base, false).await;
    for day in 0..days {
        let range = match &overlap {
            Some((mode, _)) if overlap_indexes.contains(&day) => mode.ranges()[0],
            _ => (0, DAY_MS),
        };
        first.day(&mut rng, day, range, false).await;
        if day % 30 == 0 {
            eprintln!("day {day} done ({:.0}s)", started.elapsed().as_secs_f64());
        }
    }
    first.writer.close().await.expect("close");
    if let Some((mode, _)) = &overlap {
        let range = mode.ranges()[1];
        let open_ms = base + overlap_indexes[0] * DAY_MS + range.0;
        let second = open_appender(&data, &seeded.groups, month, period_ms, open_ms, true).await;
        for &day in &overlap_indexes {
            second.day(&mut rng, day, range, true).await;
            eprintln!(
                "overlap day {day} done ({:.0}s)",
                started.elapsed().as_secs_f64()
            );
        }
        second.writer.close().await.expect("close");
    }
    let mut files: Vec<String> = list_names(&data)
        .into_iter()
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    files.sort();
    if let Err(e) = check_generated(&files, month, days, overlapped) {
        panic!("{e}（目印は書かない）: {files:?}");
    }
    let marker = Marker {
        days: days as u64,
        month,
        overlap: overlap.map(|(mode, days)| OverlapMarker {
            mode: mode.name(),
            days,
        }),
        files,
        daily_id: seeded.daily_id,
        monthly_id: seeded.monthly_id,
        yearly_id: seeded.yearly_id,
        closed: None,
        sqlite_free_copy: false,
    };
    std::fs::write(marker_path(&dir), serde_json::to_string(&marker).unwrap()).unwrap();
    println!(
        "{{\"cmd\":\"generate\",\"secs\":{:.1},\"files\":{}}}",
        started.elapsed().as_secs_f64(),
        marker.files.len()
    );
}

// --- 締める・消す・大きさ -----------------------------------------------------------

async fn close(dir: PathBuf, mode: &str) {
    let data = data_dir(&dir);
    let mut marker = match close_check(read_marker_text(&dir).as_deref(), &list_names(&data)) {
        Ok(m) => m,
        Err(e) => panic!("close を断る（フォルダは変えない）: {e}"),
    };
    // full: 最後の日の 2 日後の昼 → 全部の日が締めてよい。partial: 最後の約 30 日を締めない時計。
    // last1: 最後の日の 23 時（その日の途中）→ 最後の 1 日だけ締めない（ふだんの運用で「今日」が
    // 締める前なのと同じ。翌日の昼では最後の日も締まる）。締めた日数は出力の exported で確かめる。
    let (base, days) = (base_ms(marker.month), marker.days as i64);
    let clock_ms = match mode {
        "full" => base + (days + 2) * DAY_MS + 12 * HOUR_MS,
        "partial" => base + (days - 30) * DAY_MS + 12 * HOUR_MS,
        "last1" => base + days * DAY_MS - HOUR_MS,
        other => panic!("未知の close のモード: {other}"),
    };
    let place = DataPlace::Path(data);
    let clock = ManualClock::new(clock_ms, JST);
    let (_tx, rx) = watch::channel(false);
    let started = Instant::now();
    let report = close_pass(&place, &clock, &[], &rx).await;
    marker.closed = Some(Closed {
        exported: (report.exported.len() + report.up_to_date) as u64,
        failed: report.failed.len() as u64,
    });
    std::fs::write(marker_path(&dir), serde_json::to_string(&marker).unwrap()).unwrap();
    println!(
        "{{\"cmd\":\"close\",\"mode\":\"{mode}\",\"secs\":{:.1},\"exported\":{},\"up_to_date\":{},\"failed\":{:?},\"corrections\":{}}}",
        started.elapsed().as_secs_f64(),
        report.exported.len(),
        report.up_to_date,
        report.failed,
        report.corrections.len()
    );
}

/// フォルダ以下のファイルの相対パス（`/` 区切り）。
/// 列挙の失敗（`read_dir`・項目・種類の読み）は誤り（空・一部だけの一覧を写しの計画にしない）。
fn walk_files(root: &Path, rel: &str, out: &mut Vec<String>) -> Result<(), String> {
    let at = root.join(rel);
    let rd = std::fs::read_dir(&at).map_err(|e| format!("{} を列挙できない: {e}", at.display()))?;
    for e in rd {
        let e = e.map_err(|e| format!("{} の項目を読めない: {e}", at.display()))?;
        let name = e.file_name().to_string_lossy().to_string();
        let r = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        let kind = e
            .file_type()
            .map_err(|err| format!("{} の種類を読めない: {err}", e.path().display()))?;
        if kind.is_dir() {
            walk_files(root, &r, out)?;
        } else {
            out.push(r);
        }
    }
    Ok(())
}

/// 相対パスごとの大きさ（バイト）。読めなければ誤り。
fn sizes_of(root: &Path, rels: &[String]) -> Result<Vec<(String, u64)>, String> {
    rels.iter()
        .map(|r| {
            std::fs::metadata(root.join(r))
                .map(|m| (r.clone(), m.len()))
                .map_err(|e| format!("{r} の大きさを読めない: {e}"))
        })
        .collect()
}

/// 写した後の確かめ: 写しの先の 2 段目のファイルの集合・数・大きさの合計が計画と一致すること。
fn verify_copy(planned: &[(String, u64)], copied: &[(String, u64)]) -> Result<(), String> {
    let mut a = planned.to_vec();
    let mut b = copied.to_vec();
    a.sort();
    b.sort();
    let total = |v: &[(String, u64)]| v.iter().map(|(_, n)| n).sum::<u64>();
    if a.len() != b.len() || total(&a) != total(&b) {
        return Err(format!(
            "写しの 2 段目が計画と合わない（計画 {} 件 {} バイト・写し {} 件 {} バイト）",
            a.len(),
            total(&a),
            b.len(),
            total(&b)
        ));
    }
    if let Some((x, y)) = a.iter().zip(&b).find(|(x, y)| x != y) {
        return Err(format!("写しの 2 段目が計画と合わない: {x:?} と {y:?}"));
    }
    Ok(())
}

/// `<src>` は読むだけ（変えない）。`<dst>` は存在しないか空のフォルダだけ。
fn copy_archived(src: PathBuf, dst: PathBuf) {
    let data = data_dir(&src);
    let mut archive_files = Vec::new();
    if let Err(e) = walk_files(&data, "", &mut archive_files) {
        panic!("copy-archived を断る（何も写さない）: {e}");
    }
    let dst_entries = list_names(&dst);
    let plan = match copy_plan(
        read_marker_text(&src).as_deref(),
        &list_names(&src),
        &archive_files,
        &dst_entries,
    ) {
        Ok(p) => p,
        Err(e) => panic!("copy-archived を断る（何も写さない）: {e}"),
    };
    let mut marker: Marker = serde_json::from_str(&read_marker_text(&src).unwrap()).unwrap();
    let planned_archive: Vec<String> = plan
        .iter()
        .filter_map(|r| r.strip_prefix(&format!("{DATA_DIR}/")).map(str::to_string))
        .filter(|r| r.starts_with(&format!("{ARCHIVE_DIR}/")))
        .collect();
    let planned = sizes_of(&data, &planned_archive)
        .unwrap_or_else(|e| panic!("copy-archived を断る（何も写さない）: {e}"));
    if planned.is_empty() {
        panic!("copy-archived を断る（何も写さない）: 写す 2 段目のファイルが無い");
    }
    for rel in &plan {
        let to = dst.join(rel);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(src.join(rel), to).unwrap();
    }
    let mut copied_archive = Vec::new();
    walk_files(&data_dir(&dst), ARCHIVE_DIR, &mut copied_archive)
        .unwrap_or_else(|e| panic!("写しを確かめられない（目印は書かない）: {e}"));
    let copied = sizes_of(&data_dir(&dst), &copied_archive)
        .unwrap_or_else(|e| panic!("写しを確かめられない（目印は書かない）: {e}"));
    if let Err(e) = verify_copy(&planned, &copied) {
        panic!("写しが計画と合わない（目印は書かない）: {e}");
    }
    marker.sqlite_free_copy = true;
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(marker_path(&dst), serde_json::to_string(&marker).unwrap()).unwrap();
    println!(
        "{{\"cmd\":\"copy-archived\",\"copied\":{},\"archive_files\":{},\"archive_bytes\":{}}}",
        plan.len(),
        planned.len(),
        planned.iter().map(|(_, n)| n).sum::<u64>()
    );
}

/// フォルダ以下のファイルの数と大きさ（バイト）。
fn tree_size(path: &Path, filter: &dyn Fn(&str) -> bool) -> (u64, u64) {
    let (mut count, mut bytes) = (0, 0);
    let Ok(rd) = std::fs::read_dir(path) else {
        return (0, 0);
    };
    for e in rd {
        let e = e.unwrap();
        let p = e.path();
        if p.is_dir() {
            let (c, b) = tree_size(&p, filter);
            count += c;
            bytes += b;
        } else if filter(&e.file_name().to_string_lossy()) {
            count += 1;
            bytes += e.metadata().unwrap().len();
        }
    }
    (count, bytes)
}

fn sizes(dir: PathBuf) {
    let data = data_dir(&dir);
    let (sc, sb) = tree_size(&data, &|n| n.contains(".sqlite3"));
    let (pc, pb) = tree_size(&data.join(ARCHIVE_DIR), &|_| true);
    let mb = |b: u64| b as f64 / 1_048_576.0;
    println!(
        "{{\"cmd\":\"sizes\",\"sqlite_files\":{sc},\"sqlite_mb\":{:.1},\"archive_files\":{pc},\"archive_mb\":{:.1}}}",
        mb(sb),
        mb(pb)
    );
}

// --- 読み --------------------------------------------------------------------

fn summarize(pages: &[ComputedPage], notes: usize) -> String {
    let items: usize = pages.iter().map(|p| p.items.len()).sum();
    let cells: usize = pages
        .iter()
        .flat_map(|p| &p.items)
        .map(|i| i.cells.len())
        .sum();
    let valued: usize = pages
        .iter()
        .flat_map(|p| &p.items)
        .flat_map(|i| &i.cells)
        .filter(|c| c.value.is_some())
        .count();
    format!(
        "pages={} items={items} cells={cells} valued={valued} notes={notes}",
        pages.len()
    )
}

/// 表の要約と、丸ごとの JSON（`--dump`）。
fn table_out<T: serde::Serialize>(
    pages: &[ComputedPage],
    notes: usize,
    table: &T,
) -> (String, Value) {
    (
        summarize(pages, notes),
        serde_json::to_value(table).expect("表を JSON にできない"),
    )
}

/// `--dump` の先に何かが既にあれば断る（上書きも消しもしない。前回の成功の表が残って、失敗した再計測の
/// 後の `compare` が古い表を比べるのを防ぐ）。壊れたリンクも「ある」と数える。
fn check_dump_target(dump: Option<&Path>) -> Result<(), String> {
    match dump {
        Some(path) if std::fs::symlink_metadata(path).is_ok() => Err(format!(
            "--dump の先 {} が既にある（上書きも削除もしない。消してから測り直す）",
            path.display()
        )),
        _ => Ok(()),
    }
}

/// 読みの前に呼ぶ。断るときは何も測らず非ゼロで止まる。
fn require_free_dump_target(dump: Option<&Path>) {
    if let Err(e) = check_dump_target(dump) {
        eprintln!("{e}");
        std::process::exit(2);
    }
}

/// 読みの終わり。成功なら `--dump` を書く。失敗なら（JSON の 1 行は出した後）dump を書かず終了コード 2。
fn finish_read(dump: Option<&Path>, outcome: &Result<(String, Value), String>) {
    match outcome {
        Ok((_, value)) => {
            if let Some(path) = dump {
                // 確かめた後に別の計測が同じ先を作っても上書きしない（create_new）。
                use std::io::Write as _;
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .and_then(|mut f| {
                        f.write_all(serde_json::to_string_pretty(value).unwrap().as_bytes())
                    })
                    .unwrap_or_else(|e| panic!("{} に書けない: {e}", path.display()));
            }
        }
        Err(_) => std::process::exit(2),
    }
}

fn print_read(
    cmd: &str,
    case: &str,
    outcome: &Result<(String, Value), String>,
    secs: f64,
    m0: Option<(u64, u64)>,
) {
    let m1 = mem();
    let mb = |v: Option<u64>| v.map(|b| b as f64 / 1_048_576.0);
    let (ok, detail) = match outcome {
        Ok((s, _)) => (true, s.clone()),
        Err(e) => (false, e.clone()),
    };
    println!(
        "{}",
        json!({
            "cmd": cmd, "case": case, "ok": ok, "detail": detail, "secs": secs,
            "peak_ws_before_mb": mb(m0.map(|m| m.0)),
            "peak_ws_after_mb": mb(m1.map(|m| m.0)),
            "peak_pf_before_mb": mb(m0.map(|m| m.1)),
            "peak_pf_after_mb": mb(m1.map(|m| m.1)),
        })
    );
}

/// `read`・`complete` が読む目印・設定 DB・問い合わせの口（時刻を測る前に用意する）。
async fn open_for_read(dir: &Path) -> (Marker, sqlx::SqlitePool, TsQuery) {
    let marker: Marker =
        serde_json::from_str(&read_marker_text(dir).expect("目印が無い")).expect("目印の形が違う");
    let pool = chronogazer_core::db::init_db(dir.join(DB_NAME))
        .await
        .expect("init_db");
    let place = DataPlace::Path(data_dir(dir));
    let q = TsQuery::with_place(place.clone()).with_archive(archive_root(&place));
    (marker, pool, q)
}

async fn read(dir: PathBuf, case: &str, dump: Option<&Path>) {
    require_free_dump_target(dump);
    let (marker, pool, q) = open_for_read(&dir).await;
    let zone = FixedZone(JST);
    let (month, date) = read_dates(&marker);
    let now = now_ms(&marker);
    let m0 = mem();
    let started = Instant::now();
    let outcome: Result<(String, Value), String> = match case {
        "daily" => daily(&pool, &q, &zone, marker.daily_id, date, now)
            .await
            .map(|t| table_out(&t.pages, t.notes.len(), &t))
            .map_err(|e| format!("{e:?}")),
        "monthly" => monthly(&pool, &q, &zone, marker.monthly_id, 2025, month, now)
            .await
            .map(|t| table_out(&t.pages, t.notes.len(), &t))
            .map_err(|e| format!("{e:?}")),
        "yearly" => yearly(&pool, &q, &zone, marker.yearly_id, 2025, now)
            .await
            .map(|t| table_out(&t.pages, t.notes.len(), &t))
            .map_err(|e| format!("{e:?}")),
        other => panic!("未知のケース: {other}"),
    };
    let secs = started.elapsed().as_secs_f64();
    print_read("read", case, &outcome, secs, m0);
    finish_read(dump, &outcome);
}

/// 完成版の判定（`completion`。年報は日ごとの行も調べる）を 1 回計算する。帳票の定義の読みは測らない。
async fn complete(dir: PathBuf, case: &str) {
    let (marker, pool, q) = open_for_read(&dir).await;
    let (month, date) = read_dates(&marker);
    let (id, period) = match case {
        "daily" => (marker.daily_id, format!("2025-{month:02}-{:02}", date.day)),
        "monthly" => (marker.monthly_id, format!("2025-{month:02}")),
        "yearly" => (marker.yearly_id, "2025".to_string()),
        other => panic!("未知のケース: {other}"),
    };
    let report = ReportService::new(pool.clone())
        .get(id)
        .await
        .expect("帳票が無い");
    let zone = FixedZone(JST);
    let m0 = mem();
    let started = Instant::now();
    let outcome: Result<(String, Value), String> =
        completion(&pool, &q, &zone, &report, &period, now_ms(&marker))
            .await
            .map(|c| {
                let rows = c.table["rows"].as_array().map_or(0, Vec::len);
                let detail = format!(
                    "rows={rows} days={} missing={} unusable={}",
                    c.days.len(),
                    c.missing,
                    c.unusable
                );
                (detail, Value::Null)
            })
            .map_err(|e| format!("{e:?}"));
    let secs = started.elapsed().as_secs_f64();
    print_read("complete", case, &outcome, secs, m0);
    finish_read(None, &outcome);
}

/// 製品の口（`CollectorService::report_*`。`run_long_read` と 30 秒の時間切れを通す）で 1 回計算する。
/// 時計と時間帯は本物（モジュール doc）。
async fn service_read(dir: PathBuf, case: &str, dump: Option<&Path>) {
    require_free_dump_target(dump);
    let marker: Marker =
        serde_json::from_str(&read_marker_text(&dir).expect("目印が無い")).expect("目印の形が違う");
    let pool = chronogazer_core::db::init_db(dir.join(DB_NAME))
        .await
        .expect("init_db");
    let service = CollectorService::new(
        pool,
        data_dir(&dir),
        Arc::new(banto_drivers::builtin().registry),
    );
    let (month, date) = read_dates(&marker);
    let m0 = mem();
    let started = Instant::now();
    let outcome: Result<(String, Value), String> = match case {
        "daily" => service
            .report_daily(marker.daily_id, date)
            .await
            .map(|t| table_out(&t.pages, t.notes.len(), &t))
            .map_err(|e| format!("{e:?}")),
        "monthly" => service
            .report_monthly(marker.monthly_id, 2025, month)
            .await
            .map(|t| table_out(&t.pages, t.notes.len(), &t))
            .map_err(|e| format!("{e:?}")),
        "yearly" => service
            .report_yearly(marker.yearly_id, 2025)
            .await
            .map(|t| table_out(&t.pages, t.notes.len(), &t))
            .map_err(|e| format!("{e:?}")),
        other => panic!("未知のケース: {other}"),
    };
    let secs = started.elapsed().as_secs_f64();
    print_read("service-read", case, &outcome, secs, m0);
    finish_read(dump, &outcome);
}

/// 2 つの JSON の違う葉（パスと両方の値）を、最大 `limit` 件まで集める。返すのは違いの総数。
fn diff_json(a: &Value, b: &Value, path: &str, out: &mut Vec<String>, limit: usize) -> usize {
    let note = |out: &mut Vec<String>| {
        if out.len() < limit {
            out.push(format!("{path}: {a} ≠ {b}"));
        }
        1
    };
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort();
            keys.dedup();
            keys.into_iter()
                .map(|k| {
                    let (va, vb) = (
                        x.get(k).unwrap_or(&Value::Null),
                        y.get(k).unwrap_or(&Value::Null),
                    );
                    if x.contains_key(k) != y.contains_key(k) {
                        if out.len() < limit {
                            out.push(format!("{path}/{k}: 片方にだけある"));
                        }
                        return 1;
                    }
                    diff_json(va, vb, &format!("{path}/{k}"), out, limit)
                })
                .sum()
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .enumerate()
            .map(|(i, (va, vb))| diff_json(va, vb, &format!("{path}/{i}"), out, limit))
            .sum(),
        _ if a == b => 0,
        _ => note(out),
    }
}

fn compare(a: PathBuf, b: PathBuf) {
    let load = |p: &Path| -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(p)
                .unwrap_or_else(|e| panic!("{} を読めない: {e}", p.display())),
        )
        .unwrap_or_else(|e| panic!("{} が JSON でない: {e}", p.display()))
    };
    let (va, vb) = (load(&a), load(&b));
    let mut shown = Vec::new();
    let count = diff_json(&va, &vb, "", &mut shown, 20);
    let cells = |v: &Value| {
        v["pages"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .flat_map(|p| p["items"].as_array().cloned().unwrap_or_default())
                    .map(|i| i["cells"].as_array().map_or(0, Vec::len))
                    .sum::<usize>()
            })
            .unwrap_or(0)
    };
    println!(
        "{}",
        json!({"cmd": "compare", "equal": count == 0, "differences": count,
               "cells_a": cells(&va), "cells_b": cells(&vb),
               "notes_a": va["notes"].as_array().map_or(0, Vec::len),
               "notes_b": vb["notes"].as_array().map_or(0, Vec::len),
               "first": shown})
    );
    if count != 0 {
        std::process::exit(1);
    }
}

/// `read`・`service-read` の後ろの `--dump <path>`。
fn dump_arg(rest: &[String]) -> Option<PathBuf> {
    match rest {
        [] => None,
        [flag, path] if flag == "--dump" => Some(PathBuf::from(path)),
        other => panic!("未知の引数: {other:?}（--dump <path> だけ）"),
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("generate") => match gen_options(&args[3..]) {
            Ok(options) => generate(PathBuf::from(&args[2]), options).await,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        },
        Some("close") => close(PathBuf::from(&args[2]), &args[3]).await,
        Some("copy-archived") => copy_archived(PathBuf::from(&args[2]), PathBuf::from(&args[3])),
        Some("sizes") => sizes(PathBuf::from(&args[2])),
        Some("read") => {
            let dump = dump_arg(&args[4..]);
            read(PathBuf::from(&args[2]), &args[3], dump.as_deref()).await
        }
        Some("service-read") => {
            let dump = dump_arg(&args[4..]);
            service_read(PathBuf::from(&args[2]), &args[3], dump.as_deref()).await
        }
        Some("complete") => complete(PathBuf::from(&args[2]), &args[3]).await,
        Some("compare") => compare(PathBuf::from(&args[2]), PathBuf::from(&args[3])),
        _ => eprintln!(
            "usage: report_bench generate|close|copy-archived|sizes|read|service-read|complete|compare ..."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker_text(closed: Option<(u64, u64)>, copy: bool) -> String {
        serde_json::to_string(&Marker {
            days: 2,
            month: false,
            overlap: None,
            files: vec!["a.sqlite3".into()],
            daily_id: 1,
            monthly_id: 2,
            yearly_id: 3,
            closed: closed.map(|(exported, failed)| Closed { exported, failed }),
            sqlite_free_copy: copy,
        })
        .unwrap()
    }

    fn top() -> Vec<String> {
        [DB_NAME, "chronogazer.db-wal", ".report-bench", "data"]
            .map(String::from)
            .to_vec()
    }

    fn arch() -> Vec<String> {
        [
            "a.sqlite3",
            "a.sqlite3-wal",
            "archive/g1/2025-01-01.parquet",
            "archive/g1/2025-01-01.done",
        ]
        .map(String::from)
        .to_vec()
    }

    fn ok_marker() -> String {
        marker_text(Some((2, 0)), false)
    }

    #[test]
    fn copy_refuses_without_a_full_clean_close() {
        let plan = |m: Option<&str>| copy_plan(m, &top(), &arch(), &[]);
        assert!(plan(None).is_err());
        assert!(plan(Some("{}")).is_err());
        assert!(plan(Some(&marker_text(None, false))).is_err());
        assert!(plan(Some(&marker_text(Some((2, 1)), false))).is_err());
        assert!(plan(Some(&marker_text(Some((1, 0)), false))).is_err());
        assert!(plan(Some(&marker_text(Some((2, 0)), true))).is_err());
        assert!(plan(Some(&ok_marker())).is_ok());
    }

    #[test]
    fn copy_refuses_a_non_empty_destination() {
        let m = ok_marker();
        assert!(copy_plan(Some(&m), &top(), &arch(), &["x".to_string()]).is_err());
    }

    #[test]
    fn copy_lists_db_and_archive_but_never_sqlite() {
        let v = copy_plan(Some(&ok_marker()), &top(), &arch(), &[]).unwrap();
        assert_eq!(
            v,
            [
                "chronogazer.db",
                "chronogazer.db-wal",
                "data/archive/g1/2025-01-01.parquet",
                "data/archive/g1/2025-01-01.done"
            ]
        );
        assert!(v.iter().all(|n| !n.contains(".sqlite3")));
    }

    #[test]
    fn a_copy_cannot_be_closed() {
        let text = marker_text(Some((2, 0)), true);
        assert!(close_check(Some(&text), &["a.sqlite3".to_string()]).is_err());
    }

    #[test]
    fn walking_a_folder_that_cannot_be_listed_is_an_error() {
        let missing = std::env::temp_dir().join("report-bench-no-such-folder-1232");
        let mut out = Vec::new();
        assert!(walk_files(&missing, "", &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn a_copy_must_match_the_plan_in_set_count_and_bytes() {
        let f = |v: &[(&str, u64)]| {
            v.iter()
                .map(|(n, b)| (n.to_string(), *b))
                .collect::<Vec<_>>()
        };
        let plan = f(&[("archive/a", 10), ("archive/b", 20)]);
        assert!(verify_copy(&plan, &f(&[("archive/b", 20), ("archive/a", 10)])).is_ok());
        assert!(verify_copy(&plan, &f(&[("archive/a", 10)])).is_err());
        assert!(verify_copy(&plan, &f(&[("archive/a", 10), ("archive/b", 19)])).is_err());
        assert!(verify_copy(&plan, &f(&[("archive/a", 20), ("archive/c", 10)])).is_err());
        assert!(verify_copy(&plan, &[]).is_err());
    }

    #[test]
    fn diff_json_counts_every_differing_leaf() {
        let a = json!({"pages": [{"items": [{"cells": [{"value": 1.0, "state": "ok"}]}]}], "notes": []});
        let mut out = Vec::new();
        assert_eq!(diff_json(&a, &a.clone(), "", &mut out, 5), 0);
        let b = json!({"pages": [{"items": [{"cells": [{"value": 2.0, "state": "partial"}]}]}], "notes": [1]});
        assert_eq!(diff_json(&a, &b, "", &mut out, 5), 3);
        assert_eq!(out.len(), 3);
        let c = json!({"pages": [], "extra": 1});
        assert!(diff_json(&a, &c, "", &mut Vec::new(), 5) >= 2);
    }

    #[test]
    fn dump_target_is_refused_when_it_already_exists() {
        assert!(check_dump_target(None).is_ok());
        let dir = std::env::temp_dir().join(format!("report_bench_dump_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.json");
        assert!(check_dump_target(Some(&path)).is_ok());
        std::fs::write(&path, "old").unwrap();
        assert!(check_dump_target(Some(&path)).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dump_arg_accepts_only_the_dump_flag() {
        assert_eq!(dump_arg(&[]), None);
        assert_eq!(
            dump_arg(&["--dump".to_string(), "x.json".to_string()]),
            Some(PathBuf::from("x.json"))
        );
        assert!(std::panic::catch_unwind(|| dump_arg(&["--x".to_string()])).is_err());
    }

    #[test]
    fn close_check_refuses_a_mismatched_folder() {
        let text = marker_text(None, false);
        assert!(close_check(Some(&text), &["a.sqlite3".to_string()]).is_ok());
        assert!(close_check(None, &[]).is_err());
        assert!(close_check(Some("{}"), &[]).is_err());
        assert!(close_check(Some(&text), &["b.sqlite3".to_string()]).is_err());
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn generate_options_are_parsed_and_checked() {
        let plain = gen_options(&[]).unwrap();
        assert_eq!(
            plain,
            GenOptions {
                month: false,
                overlap: None,
                plc_port: 502
            }
        );
        let all = gen_options(&strings(&[
            "--month",
            "--overlap",
            "10m",
            "--overlap-days",
            "3",
            "--plc-port",
            "15020",
        ]))
        .unwrap();
        assert_eq!(
            all,
            GenOptions {
                month: true,
                overlap: Some((OverlapMode::Minutes(10), 3)),
                plc_port: 15020
            }
        );
        assert_eq!(
            gen_options(&strings(&["--overlap", "full"]))
                .unwrap()
                .overlap,
            Some((OverlapMode::Full, 1))
        );
        for bad in [
            &["--overlap"][..],
            &["--overlap", "10"],
            &["--overlap", "721m"],
            &["--overlap-days", "3"],
            &["--overlap", "full", "--overlap-days", "0"],
            &["--overlap", "full", "--overlap-days", "32"],
            &["--plc-port", "0"],
            &["--plc-port", "70000"],
            &["--x"],
        ] {
            assert!(gen_options(&strings(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn overlap_days_are_spread_and_keep_the_report_and_last_days() {
        assert_eq!(overlap_days(1), [15]);
        assert_eq!(overlap_days(2), [15, 31]);
        assert_eq!(overlap_days(3), [1, 15, 31]);
        assert_eq!(overlap_days(4), [1, 15, 23, 31]);
        assert_eq!(overlap_days(31), (1..=31).collect::<Vec<_>>());
    }

    #[test]
    fn generated_files_are_one_a_day_and_two_on_overlapped_days() {
        let files = |extra: &[u32]| {
            let mut v: Vec<String> = (1..=31)
                .map(|d| format!("202512{d:02}-001.sqlite3"))
                .collect();
            v.extend(extra.iter().map(|d| format!("202512{d:02}-002.sqlite3")));
            v
        };
        assert!(check_generated(&files(&[]), true, 31, &[]).is_ok());
        assert!(check_generated(&files(&[15, 31]), true, 31, &[15, 31]).is_ok());
        assert!(check_generated(&files(&[15]), true, 31, &[15, 31]).is_err());
        assert!(check_generated(&files(&[1]), true, 31, &[15]).is_err());
        assert!(check_generated(&files(&[15]), true, 31, &[]).is_err());
    }

    #[test]
    fn overlapped_days_count_as_two_files_for_close_and_copy() {
        let mut m: Marker = serde_json::from_str(&marker_text(Some((3, 0)), false)).unwrap();
        // 古い目印（指定なし）は日数のまま。
        assert_eq!(m.expected_files(), 2);
        assert!(!m.month && m.overlap.is_none());
        m.overlap = Some(OverlapMarker {
            mode: "full".into(),
            days: vec![15],
        });
        m.files = strings(&["a.sqlite3", "b.sqlite3", "c.sqlite3"]);
        let text = serde_json::to_string(&m).unwrap();
        assert!(close_check(Some(&text), &m.files).is_ok());
        assert!(copy_plan(Some(&text), &top(), &arch(), &[]).is_ok());
        for exported in [2, 4] {
            m.closed = Some(Closed {
                exported,
                failed: 0,
            });
            let text = serde_json::to_string(&m).unwrap();
            assert!(copy_plan(Some(&text), &top(), &arch(), &[]).is_err());
        }
        m.files.pop();
        let text = serde_json::to_string(&m).unwrap();
        assert!(close_check(Some(&text), &m.files).is_err());
    }

    #[test]
    fn read_dates_move_to_december_only_for_the_new_data() {
        let mut m: Marker = serde_json::from_str(&marker_text(None, false)).unwrap();
        assert_eq!(read_dates(&m), (6, LocalDate::new(2025, 6, 15)));
        m.month = true;
        assert_eq!(read_dates(&m), (12, LocalDate::new(2025, 12, 15)));
    }

    #[test]
    fn ring_values_match_adding_the_step_row_by_row() {
        for i in [14, 15, 16] {
            let mut v = 0.0;
            for index in 0..5_000 {
                v = (v + 3.0 + (i % 5) as f64) % 10_000.0;
                assert_eq!(ring_value(index, i), v);
            }
        }
    }

    #[tokio::test]
    async fn the_database_for_serving_points_at_the_data_and_keeps_it() {
        let dir = std::env::temp_dir().join(format!("report_bench_serve_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = chronogazer_core::db::init_db(dir.join(DB_NAME))
            .await
            .expect("init_db");
        prepare_for_serve(&pool, &dir).await;
        let settings = SettingsService::new(Db::Sqlite(pool.clone()));
        let config = store_config(&settings).await.unwrap();
        // データを書いた後も、この DB の保存先として通る（起動が断らない）。
        std::fs::write(data_dir(&dir).join("20251201-001.sqlite3"), b"rows").unwrap();
        claim_dir(&data_dir(&dir), &db_generation(&settings).await.unwrap()).unwrap();
        assert_eq!(config.data_dir, DATA_DIR);
        assert_eq!(config.retention_days, None);
        pool.close().await;
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
