//! 帳票（日報・月報・年報）の計算の重さを測る道具（#1232 段 3 の受入、2026-12-08）。
//!
//! 設計書 `docs/chronogazer/report-design.md` 段 3 の受入「100 項目の年報の読みの時間とピークのメモリ」を
//! 測る。#1455 の `archive_read_bench` を手本に、本番と同じ書き手（`banto_tstore::TsWriter`）で行を書き、
//! `chronogazer_core::archive::close_pass` で 2 段目へ書き出し、計算は本番の口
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
//! report_bench generate <dir>                  # <dir> を空から作る（設定 DB・帳票・tstore の SQLite）
//! report_bench close    <dir> full|partial     # 日を締めて 2 段目へ書き出す（SQLite は残す）
//! report_bench copy-archived <src> <dst>       # 設定 DB と 2 段目だけを空の <dst> へ写す（SQLite は写さない）
//! report_bench sizes    <dir>                  # SQLite・Parquet の大きさ
//! report_bench read     <dir> daily|monthly|yearly   # 1 回計算し、1 行の JSON を出す
//! ```
//!
//! `partial` は最後の約 30 日を締めない時計で巡回する（締める前の読みの測定用）。
//! 1 プロセス 1 ケース（ピークが混ざらない）。読む前のピークも出す。
//!
//! 安全: `generate` は空のフォルダにだけ作り、目印 `.report-bench`（日数・作った tstore のデータファイルの
//! 一覧・帳票の id の JSON）を置く。`close` は目印の中身と `<dir>/data` の記録ファイル（`.sqlite3`）の一致を
//! 確かめてから締め（誤りならフォルダを変えずに止まる）、目印へ巡回の結果を追記する。`copy-archived` は
//! `<src>` を一切変えない（削除もしない）。`<src>` に目印が無い・close の記録が無い・失敗がある・書き出した日の
//! 数が作った日の数と合わない・すでに写しのときは断り、`<dst>` は存在しないか空のフォルダだけ。写すのは設定 DB
//! （とその `-wal`・`-shm`）・2 段目のフォルダ（`data/archive` 以下、配置を保つ）・目印だけで、tstore の
//! `.sqlite3`（と `-wal`・`-shm`）は写さない。写した先の目印には「SQLite なしの写し」の印が付き、`close`・
//! `copy-archived` を断る。
//! メモリの計測は Windows だけ（ほかは `null`）。
//!
//! 実行は release で: `cargo build --release -p chronogazer-core --example report_bench`。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
use banto_tsquery::TsQuery;
use banto_tstore::{
    DataPlace, GroupConfig, LocalDate, ManualClock, StoreConfig, TagColumn, TsWriter, WriterOptions,
};
use chronogazer_core::archive::{archive_root, close_pass, ARCHIVE_DIR};
use chronogazer_core::reports::compute::{daily, monthly, yearly, ComputedPage, FixedZone};
use chronogazer_core::reports::{ReportPayload, ReportService};
use chronogazer_core::rest::{CollectionGroupPayload, TagPayload};
use chronogazer_core::tag_integration::{TagIntegrationPayload, TagIntegrationService};
use serde_json::{json, Value};
use tokio::sync::watch;

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const JST: i64 = 9 * HOUR_MS;
const DAYS: i64 = 365;
const PERIOD_MS: i64 = 60_000;
const GROUPS: usize = 5;
const PER_GROUP: usize = 20;
/// 1 グループ 20 タグの内訳: 平均 10・率 4・リング 3・bit 3。
const AVG: usize = 10;
const RATE: usize = 4;
const RING: usize = 3;

const MARKER: &str = ".report-bench";
const DB_NAME: &str = "chronogazer.db";
const DATA_DIR: &str = "data";

/// 2025-01-01 のローカル（JST）の 0 時（UTC の epoch ms）。
fn base_ms() -> i64 {
    LocalDate::new(2025, 1, 1).to_days_since_epoch() * DAY_MS - JST
}

/// 計算の「今」: 最後の日の後（全部が過去）。
fn now_ms() -> i64 {
    base_ms() + (DAYS + 1) * DAY_MS + 12 * HOUR_MS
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
    if closed.exported != m.days {
        return Err(format!(
            "書き出した日の数 {} が作った日の数 {} と合わない（full で締めてから）",
            closed.exported, m.days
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
async fn seed(pool: &sqlx::SqlitePool) -> Seeded {
    let conn = PlcConnectionService::new(pool.clone())
        .create(banto_tags::PlcConnectionInput {
            name: "plc".to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "127.0.0.1".to_string(),
            port: 502,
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
                    period_ms: PERIOD_MS,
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

async fn generate(dir: PathBuf) {
    std::fs::create_dir_all(&dir).unwrap();
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "generate は空のフォルダにだけ作る: {}",
        dir.display()
    );
    let started = Instant::now();
    let pool = chronogazer_core::db::init_db(dir.join(DB_NAME))
        .await
        .expect("init_db");
    let seeded = seed(&pool).await;
    pool.close().await;
    eprintln!("seed done ({:.0}s)", started.elapsed().as_secs_f64());

    let data = data_dir(&dir);
    std::fs::create_dir_all(&data).unwrap();
    let config = StoreConfig {
        groups: seeded
            .groups
            .iter()
            .map(|(gid, ids)| GroupConfig {
                key: group_key(*gid),
                name: format!("group {gid}"),
                period_ms: PERIOD_MS as u32,
                tags: ids
                    .iter()
                    .enumerate()
                    .map(|(i, &id)| column(id, kind_of(i)))
                    .collect(),
            })
            .collect(),
    };
    let base = base_ms();
    let clock = Arc::new(ManualClock::new(base, JST));
    let options = WriterOptions {
        max_buffered_rows: 5_000,
        flush_interval_ms: 3_600_000,
    };
    let writer = TsWriter::open_with_options(&data, config, clock.clone(), options)
        .await
        .expect("open");
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    // リングカウンタの現在値（タグごと）。
    let mut ring = vec![[0.0f64; PER_GROUP]; GROUPS];
    for day in 0..DAYS {
        for minute in 0..1_440i64 {
            let t = base + day * DAY_MS + minute * PERIOD_MS;
            clock.set_now_ms(t);
            for (g, (gid, _)) in seeded.groups.iter().enumerate() {
                let values: Vec<Option<f64>> = (0..PER_GROUP)
                    .map(|i| {
                        let secs = t as f64 / 1000.0;
                        let k = (g * PER_GROUP + i) as f64;
                        match kind_of(i) {
                            Kind::Avg => {
                                let phase = secs / (3_600.0 + 97.0 * k);
                                let v = 50.0 + 10.0 * phase.sin() + 0.05 * (rng.next_unit() - 0.5);
                                Some((v * 100.0).round() / 100.0)
                            }
                            Kind::Rate => {
                                let phase = secs / (7_200.0 + 53.0 * k);
                                Some((2.0 + phase.sin() * 1.0).max(0.0))
                            }
                            Kind::Ring => {
                                let inc = 3.0 + (i % 5) as f64;
                                ring[g][i] = (ring[g][i] + inc) % 10_000.0;
                                Some(ring[g][i])
                            }
                            Kind::Bit => {
                                let period = 1_800.0 + 211.0 * (i % 7) as f64;
                                Some(f64::from(u8::from((secs / period).floor() as i64 % 2 == 0)))
                            }
                        }
                    })
                    .collect();
                writer
                    .append(&group_key(*gid), t, &values)
                    .await
                    .expect("append");
            }
        }
        if day % 30 == 0 {
            eprintln!("day {day} done ({:.0}s)", started.elapsed().as_secs_f64());
        }
    }
    writer.close().await.expect("close");
    let mut files: Vec<String> = list_names(&data)
        .into_iter()
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    files.sort();
    let marker = Marker {
        days: DAYS as u64,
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
    let clock_ms = match mode {
        "full" => base_ms() + (DAYS + 2) * DAY_MS + 12 * HOUR_MS,
        "partial" => base_ms() + (DAYS - 30) * DAY_MS + 12 * HOUR_MS,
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
fn walk_files(root: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    for e in rd {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().to_string();
        let r = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        if e.path().is_dir() {
            walk_files(root, &r, out);
        } else {
            out.push(r);
        }
    }
}

/// `<src>` は読むだけ（変えない）。`<dst>` は存在しないか空のフォルダだけ。
fn copy_archived(src: PathBuf, dst: PathBuf) {
    let data = data_dir(&src);
    let mut archive_files = Vec::new();
    walk_files(&data, "", &mut archive_files);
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
    for rel in &plan {
        let to = dst.join(rel);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(src.join(rel), to).unwrap();
    }
    marker.sqlite_free_copy = true;
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(marker_path(&dst), serde_json::to_string(&marker).unwrap()).unwrap();
    println!("{{\"cmd\":\"copy-archived\",\"copied\":{}}}", plan.len());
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

async fn read(dir: PathBuf, case: &str) {
    let marker: Marker =
        serde_json::from_str(&read_marker_text(&dir).expect("目印が無い")).expect("目印の形が違う");
    let pool = chronogazer_core::db::init_db(dir.join(DB_NAME))
        .await
        .expect("init_db");
    let place = DataPlace::Path(data_dir(&dir));
    let q = TsQuery::with_place(place.clone()).with_archive(archive_root(&place));
    let zone = FixedZone(JST);
    let m0 = mem();
    let started = Instant::now();
    let outcome: Result<String, String> = match case {
        "daily" => daily(
            &pool,
            &q,
            &zone,
            marker.daily_id,
            LocalDate::new(2025, 6, 15),
            now_ms(),
        )
        .await
        .map(|t| summarize(&t.pages, t.notes.len()))
        .map_err(|e| format!("{e:?}")),
        "monthly" => monthly(&pool, &q, &zone, marker.monthly_id, 2025, 6, now_ms())
            .await
            .map(|t| summarize(&t.pages, t.notes.len()))
            .map_err(|e| format!("{e:?}")),
        "yearly" => yearly(&pool, &q, &zone, marker.yearly_id, 2025, now_ms())
            .await
            .map(|t| summarize(&t.pages, t.notes.len()))
            .map_err(|e| format!("{e:?}")),
        other => panic!("未知のケース: {other}"),
    };
    let secs = started.elapsed().as_secs_f64();
    let m1 = mem();
    let mb = |v: Option<u64>| v.map(|b| b as f64 / 1_048_576.0);
    let (ok, detail) = match &outcome {
        Ok(s) => (true, s.clone()),
        Err(e) => (false, e.clone()),
    };
    println!(
        "{}",
        json!({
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
        Some("generate") => generate(PathBuf::from(&args[2])).await,
        Some("close") => close(PathBuf::from(&args[2]), &args[3]).await,
        Some("copy-archived") => copy_archived(PathBuf::from(&args[2]), PathBuf::from(&args[3])),
        Some("sizes") => sizes(PathBuf::from(&args[2])),
        Some("read") => read(PathBuf::from(&args[2]), &args[3]).await,
        _ => eprintln!("usage: report_bench generate|close|copy-archived|sizes|read ..."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker_text(closed: Option<(u64, u64)>, copy: bool) -> String {
        serde_json::to_string(&Marker {
            days: 2,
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
    fn close_check_refuses_a_mismatched_folder() {
        let text = marker_text(None, false);
        assert!(close_check(Some(&text), &["a.sqlite3".to_string()]).is_ok());
        assert!(close_check(None, &[]).is_err());
        assert!(close_check(Some("{}"), &[]).is_err());
        assert!(close_check(Some(&text), &["b.sqlite3".to_string()]).is_err());
    }
}
