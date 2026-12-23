//! 帳票の日報の計算（#1232 段 2b-2）の試験。データファイルは tstore にじかに書く
//! （`TsWriter` + `ManualClock`。日報・期間 CSV の試験と同じ道具）。締めた後は本物の締める巡回
//! （`banto_historian::archive::close_pass`）で書き出し、SQLite を消して 2 段目だけから読む。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use banto_tstore::{DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
use serde_json::{json, Value};

use super::*;
use crate::reports::test_support::{fixture, report_payload, Fixture};
use crate::tag_integration::{TagIntegrationPayload, TagIntegrationService};
use banto_historian::archive::archive_root;
use banto_tags::CollectionGroupService;
use banto_tags::{CollectionGroupInput, TagInput};
use tempfile::TempDir;

mod day_start;
mod missing_days;

/// 設定が空のとき（00:00）の区切り。
fn midnight() -> DayStarts {
    DayStarts::default()
}

fn day_bounds(zone: &dyn LocalZone, date: LocalDate) -> (i64, i64) {
    midnight().day_bounds(zone, date)
}

fn completion_bounds(
    zone: &dyn LocalZone,
    report: &Report,
    period: &str,
) -> Result<(i64, i64), ReportComputeError> {
    super::completion_bounds(zone, &midnight(), report, period)
}

const H: i64 = HOUR_MS;
const HALF: i64 = 30 * 60_000;
const JST: i64 = 9 * H;
const SEC: i64 = 1_000;

/// 2026-12-01（ローカル）。
fn day_d() -> LocalDate {
    LocalDate::new(2026, 12, 1)
}

/// `date` のローカルの 0 時（JST）。
fn l0_of(date: LocalDate) -> i64 {
    date.to_days_since_epoch() * DAY_MS - JST
}

fn col(tag_id: i64, data_type: &str, unit: Option<&str>) -> TagColumn {
    TagColumn {
        key: format!("tag:{tag_id}"),
        name: format!("tag {tag_id}"),
        data_type: data_type.to_string(),
        unit: unit.map(str::to_string),
        decimals: 0,
    }
}

fn gc(group_id: i64, period_ms: u32, tags: Vec<TagColumn>) -> GroupConfig {
    GroupConfig {
        key: format!("grp:{group_id}"),
        name: format!("group {group_id}"),
        period_ms,
        tags,
    }
}

type Rows<'a> = &'a [(i64, i64, Vec<Option<f64>>)];

/// 時計を `clock_ms`（JST）にして 1 つの元を開き、`(グループ, 時刻, 値)` を書いて閉じる。
async fn write(
    data: &Path,
    clock_ms: i64,
    offset_ms: i64,
    groups: Vec<GroupConfig>,
    rows: Rows<'_>,
) {
    let clock = Arc::new(ManualClock::new(clock_ms, offset_ms));
    let writer = TsWriter::open(data, StoreConfig { groups }, clock)
        .await
        .expect("writer を開ける");
    for (group, t, values) in rows {
        writer
            .append(&format!("grp:{group}"), *t, values)
            .await
            .unwrap();
    }
    writer.close().await.unwrap();
}

fn sqlite_names(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(data)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".sqlite3"))
        .collect();
    names.sort();
    names
}

struct Env {
    f: Fixture,
    group: i64,
    data: PathBuf,
    place: DataPlace,
    _dir: TempDir,
}

async fn env() -> Env {
    let f = fixture().await;
    let group = f.tags.get(f.numeric).await.unwrap().collection_group_id;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    Env {
        f,
        group,
        place: DataPlace::Path(data.clone()),
        data,
        _dir: dir,
    }
}

impl Env {
    fn query(&self) -> TsQuery {
        TsQuery::with_place(self.place.clone()).with_archive(archive_root(&self.place))
    }

    async fn compute(
        &self,
        zone: &dyn LocalZone,
        report_id: i64,
        date: LocalDate,
        now_ms: i64,
    ) -> Result<DailyReportTable, ReportComputeError> {
        daily(&self.f.pool, &self.query(), zone, report_id, date, now_ms).await
    }

    async fn report(&self, items: Vec<Value>) -> i64 {
        ReportService::new(self.f.pool.clone())
            .create(&report_payload("日報", "daily", vec![items]))
            .await
            .expect("帳票を保存できる")
            .id
    }

    async fn new_group(&self, period_ms: i64) -> i64 {
        let (conn,): (i64,) =
            sqlx::query_as("SELECT plc_connection_id FROM collection_groups WHERE id = ?")
                .bind(self.group)
                .fetch_one(&self.f.pool)
                .await
                .unwrap();
        CollectionGroupService::new(self.f.pool.clone())
            .create(CollectionGroupInput {
                name: format!("g{period_ms}"),
                plc_connection_id: conn,
                period_ms,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("収集グループを作れる")
            .id
    }

    /// タグを別の収集グループへ移す（`tags` の TRIGGER が所属の履歴を残す）。
    async fn move_tag(&self, tag_id: i64, group_id: i64) {
        sqlx::query("UPDATE tags SET collection_group_id = ? WHERE id = ?")
            .bind(group_id)
            .bind(tag_id)
            .execute(&self.f.pool)
            .await
            .unwrap();
    }

    /// `at_ms` に締める巡回を 1 回回す。
    async fn close_at(&self, at_ms: i64) {
        let (_tx, stop) = tokio::sync::watch::channel(false);
        let report = banto_historian::archive::close_pass(
            &self.place,
            &ManualClock::new(at_ms, JST),
            &[],
            &stop,
        )
        .await;
        assert!(report.failed.is_empty(), "{:?}", report.failed);
    }

    fn remove_sqlite(&self) {
        for name in sqlite_names(&self.data) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(self.data.join(format!("{name}{suffix}")));
            }
        }
        assert!(sqlite_names(&self.data).is_empty());
    }

    /// 2 段目の、名前が `prefix` で始まる成果物（`.parquet`）を消す。
    fn remove_parquets(&self, prefix: &str) -> usize {
        let mut removed = 0;
        let mut stack = vec![self.data.join(banto_historian::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                if p.is_dir() {
                    stack.push(p);
                } else if name.starts_with(prefix) && name.ends_with(".parquet") {
                    std::fs::remove_file(&p).unwrap();
                    removed += 1;
                }
            }
        }
        removed
    }

    /// 締める前・締めた後・SQLite を消した後で同じ表になることを確かめ、その表を返す。違うのは
    /// 「元は締め済み」の欄だけ。
    async fn three_ways(
        &self,
        report_id: i64,
        date: LocalDate,
        close_at_ms: i64,
    ) -> DailyReportTable {
        let zone = FixedZone(JST);
        let before = self
            .compute(&zone, report_id, date, i64::MAX)
            .await
            .unwrap();
        self.close_at(close_at_ms).await;
        let closed = self
            .compute(&zone, report_id, date, i64::MAX)
            .await
            .unwrap();
        assert!(!before.sources_sealed && closed.sources_sealed);
        let unsealed = |t: DailyReportTable| DailyReportTable {
            sources_sealed: false,
            ..t
        };
        assert_eq!(before, unsealed(closed), "締めた後");
        self.remove_sqlite();
        let removed = self
            .compute(&zone, report_id, date, i64::MAX)
            .await
            .unwrap();
        assert!(removed.sources_sealed);
        assert_eq!(before, unsealed(removed), "SQLite を消した後");
        before
    }
}

fn item(tag_id: i64, aggregation: &str, unit: Option<&str>) -> Value {
    json!({ "tagId": tag_id, "aggregation": aggregation, "unit": unit })
}

fn values(item: &ComputedItem) -> Vec<Option<f64>> {
    item.cells.iter().map(|c| c.value).collect()
}

fn states(item: &ComputedItem) -> Vec<CellState> {
    item.cells.iter().map(|c| c.state).collect()
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

// --- ローカルの日 -------------------------------------------------------------

/// 1 回だけずれが変わる地域（夏時間の試験用）。
struct OneSwitch {
    at_utc_ms: i64,
    before_ms: i64,
    after_ms: i64,
}

impl LocalZone for OneSwitch {
    fn offset_at_ms(&self, utc_ms: i64) -> i64 {
        if utc_ms < self.at_utc_ms {
            self.before_ms
        } else {
            self.after_ms
        }
    }
}

fn utc_ms(date: LocalDate, hour: i64) -> i64 {
    date.to_days_since_epoch() * DAY_MS + hour * H
}

/// 夏時間の始まり（America/New_York、2026-03-08 2:00 → 3:00 = UTC 7:00）と終わり
/// （2026-11-01 2:00 → 1:00 = UTC 6:00）。
fn spring() -> OneSwitch {
    OneSwitch {
        at_utc_ms: utc_ms(LocalDate::new(2026, 3, 8), 7),
        before_ms: -5 * H,
        after_ms: -4 * H,
    }
}

fn fall() -> OneSwitch {
    OneSwitch {
        at_utc_ms: utc_ms(LocalDate::new(2026, 11, 1), 6),
        before_ms: -4 * H,
        after_ms: -5 * H,
    }
}

#[test]
fn day_bounds_follow_each_local_midnight() {
    let d = day_d();
    assert_eq!(
        day_bounds(&FixedZone(JST), d),
        (l0_of(d), l0_of(d) + 24 * H)
    );

    let s = LocalDate::new(2026, 3, 8);
    let (from, to) = day_bounds(&spring(), s);
    assert_eq!(from, utc_ms(s, 5));
    assert_eq!(to - from, 23 * H);

    let f = LocalDate::new(2026, 11, 1);
    let (from, to) = day_bounds(&fall(), f);
    assert_eq!(from, utc_ms(f, 4));
    assert_eq!(to - from, 25 * H);

    // 0 時が飛ぶ日（0:00 → 1:00）は切り替え前のずれで変換する（= 切り替えの時刻）。0 時が
    // 2 回ある日（1:00 → 0:00）は先の方。
    let g = LocalDate::new(2026, 10, 4);
    let gap = OneSwitch {
        at_utc_ms: utc_ms(g, 3),
        before_ms: -3 * H,
        after_ms: -2 * H,
    };
    assert_eq!(day_bounds(&gap, g).0, utc_ms(g, 3));
    let twice = OneSwitch {
        at_utc_ms: utc_ms(g, 3),
        before_ms: -2 * H,
        after_ms: -3 * H,
    };
    assert_eq!(day_bounds(&twice, g).0, utc_ms(g, 2));
}

/// 夏時間の日は 23・25 行で、行の境はローカルの 0 時のまま。各 UTC の正時の値が 1 つずつの
/// 行に入る（前後の日に漏れない）。ずれに秒の端数がある地域は断る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daylight_saving_days_have_23_and_25_rows() {
    let e = env().await;
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    for (zone, date, n, hours) in [
        (
            spring(),
            LocalDate::new(2026, 3, 8),
            23,
            [&[0, 1][..], &(3..24).collect::<Vec<u32>>()].concat(),
        ),
        (
            fall(),
            LocalDate::new(2026, 11, 1),
            25,
            [&[0, 1, 1][..], &(2..24).collect::<Vec<u32>>()].concat(),
        ),
    ] {
        let (from, to) = day_bounds(&zone, date);
        // 日の前後 1 時間にも値を書く（漏れないこと）。
        let rows: Vec<(i64, i64, Vec<Option<f64>>)> = (-1..=n)
            .map(|i| (e.group, from + i * H, vec![Some(i as f64)]))
            .collect();
        write(
            &e.data,
            from,
            zone.before_ms,
            vec![gc(e.group, 3_600_000, vec![col(e.f.numeric, "f32", None)])],
            &rows,
        )
        .await;
        let table = e.compute(&zone, id, date, i64::MAX).await.unwrap();
        assert_eq!((table.from_ms, table.to_ms), (from, to));
        assert_eq!(table.rows.len(), n as usize);
        assert_eq!(
            table.rows.iter().map(|r| r.local_hour).collect::<Vec<_>>(),
            hours
        );
        let it = &table.pages[0].items[0];
        assert_eq!(
            values(it),
            (0..n).map(|i| Some(i as f64)).collect::<Vec<_>>()
        );
        assert!(states(it).iter().all(|s| *s == CellState::Ok));
        let sum: f64 = (0..n).map(|i| i as f64).sum();
        assert!(approx(it.tail.avg.unwrap().value.unwrap(), sum / n as f64));
    }

    let err = e
        .compute(&FixedZone(5 * H + 30 * SEC), id, day_d(), i64::MAX)
        .await
        .unwrap_err();
    match err {
        ReportComputeError::Request(BantoError::Validation { field_errors }) => {
            assert_eq!(field_errors[0].field, "date");
            assert_eq!(field_errors[0].message, NON_MINUTE_OFFSET_MESSAGE);
        }
        other => panic!("{other:?}"),
    }
    e.f.pool.close().await;
}

// --- 平常の日 -----------------------------------------------------------------

/// 平常の日（30 分周期の 4 つのタグ）:
///
/// - `numeric`（平均、今の単位 kPa・保存時 MPa）: 0〜20 時に :00 = h・:30 = h+0.5。5 時は
///   記録なし、7 時は :00 だけ（一部欠け 50%）。翌日 0 時ちょうどの 999 は入らない。
/// - `rate`（率・毎時の積算）: 0〜20 時に 2.0 → 各行 2.0。
/// - `ring`（リングカウンタ 10000）: 前の日 23:30 = 9990、**0 時ちょうど** = 9995、0:30 = 9999、
///   1:00 = 3（一周）、1:30 = 5 → 0 時の行 = 5 + 4 = 9、1 時の行 = 4 + 2 = 6。
/// - `bit`（1 だった時間）: :00 = 1・:30 = 0 → 各行 30 分。
///
/// 締める前（SQLite）・締めた後・SQLite を消した後で同じ表。末尾の行・欠測の印・注記・途中経過。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_day_is_the_same_before_and_after_closing() {
    let e = env().await;
    let f = &e.f;
    sqlx::query("UPDATE tags SET unit = 'kPa' WHERE id = ?")
        .bind(f.numeric)
        .execute(&f.pool)
        .await
        .unwrap();
    let id = e
        .report(vec![
            item(f.numeric, "average", None),
            item(f.rate, "integral", Some("m3")),
            item(f.ring, "integral", Some("回")),
            item(f.bit, "on_time", Some("h")),
        ])
        .await;
    let d = day_d();
    let l0 = l0_of(d);
    let cfg = || {
        vec![gc(
            e.group,
            HALF as u32,
            vec![
                col(f.numeric, "f32", Some("MPa")),
                col(f.rate, "f32", None),
                col(f.ring, "f32", None),
                col(f.bit, "bit", None),
            ],
        )]
    };
    write(
        &e.data,
        l0 - H,
        JST,
        cfg(),
        &[(e.group, l0 - HALF, vec![None, None, Some(9990.0), None])],
    )
    .await;
    let mut rows = Vec::new();
    for h in 0..=20_i64 {
        for half in 0..2_i64 {
            let numeric =
                (h != 5 && !(h == 7 && half == 1)).then_some(h as f64 + 0.5 * half as f64);
            let ring = match (h, half) {
                (0, 0) => Some(9995.0),
                (0, 1) => Some(9999.0),
                (1, 0) => Some(3.0),
                (1, 1) => Some(5.0),
                _ => None,
            };
            let bit = Some(if half == 0 { 1.0 } else { 0.0 });
            rows.push((
                e.group,
                l0 + h * H + half * HALF,
                vec![numeric, Some(2.0), ring, bit],
            ));
        }
    }
    write(&e.data, l0, JST, cfg(), &rows).await;
    write(
        &e.data,
        l0 + 24 * H,
        JST,
        cfg(),
        &[(
            e.group,
            l0 + 24 * H,
            vec![Some(999.0), Some(2.0), Some(100.0), Some(1.0)],
        )],
    )
    .await;

    // 途中経過: 20:45 の時点。21 時以後は「まだ」で、末尾の行の印に数えない。
    let partway = e
        .compute(&FixedZone(JST), id, d, l0 + 20 * H + 45 * 60_000)
        .await
        .unwrap();
    let rate = &partway.pages[0].items[1];
    assert_eq!(states(rate)[20], CellState::Ok);
    assert!(states(rate)[21..].iter().all(|s| *s == CellState::Pending));
    assert_eq!(
        rate.tail.sum,
        Some(TailCell {
            value: Some(42.0),
            out_of_range: false,
            incomplete: false
        })
    );

    let table = e.three_ways(id, d, l0 + 49 * H).await;
    assert_eq!(table.title, "日報");
    assert_eq!(table.date, "2026-12-01");
    assert_eq!(
        (table.from_ms, table.to_ms, table.utc_offset_ms),
        (l0, l0 + 24 * H, JST)
    );
    assert_eq!(table.rows.len(), 24);
    assert!(table
        .rows
        .iter()
        .enumerate()
        .all(|(i, r)| r.local_hour == i as u32));

    // 平均。
    let numeric = &table.pages[0].items[0];
    assert_eq!(
        numeric.unit.as_deref(),
        Some("kPa"),
        "省いた単位はタグの今の単位"
    );
    assert_eq!(numeric.cells[0].value, Some(0.25));
    assert_eq!(numeric.cells[0].state, CellState::Ok);
    assert_eq!(numeric.cells[0].valid_ms, H);
    assert_eq!(numeric.cells[5].value, None);
    assert_eq!(numeric.cells[5].state, CellState::NoRecord);
    assert_eq!(numeric.cells[7].value, Some(7.0));
    assert_eq!(numeric.cells[7].state, CellState::Partial);
    assert_eq!(numeric.cells[7].valid_ms, HALF);
    assert_eq!(
        numeric.cells[23].state,
        CellState::NoRecord,
        "翌日 0 時は入らない"
    );
    let tail = numeric.tail;
    assert_eq!(tail.max.unwrap().value, Some(20.25));
    assert_eq!(tail.min.unwrap().value, Some(0.25));
    assert!(approx(tail.avg.unwrap().value.unwrap(), 209.75 / 20.0));
    assert!(tail.avg.unwrap().incomplete);
    assert_eq!(tail.sum, None, "平均の合計は既定で出さない");

    // 率の積算。
    let rate = &table.pages[0].items[1];
    assert!(values(rate)[..=20].iter().all(|v| *v == Some(2.0)));
    assert_eq!(rate.tail.sum.unwrap().value, Some(42.0));
    assert!(rate.tail.sum.unwrap().incomplete, "21 時以後は記録なし");

    // リングカウンタ: 日の境ちょうどの増分は 0 時の行に 1 度だけ、一周は 1 時の行。
    let ring = &table.pages[0].items[2];
    assert_eq!(values(ring)[..3], [Some(9.0), Some(6.0), None]);
    assert_eq!(ring.tail.sum.unwrap().value, Some(15.0));
    assert!(ring.tail.sum.unwrap().incomplete);

    // 1 だった時間（ms）。
    let bit = &table.pages[0].items[3];
    assert_eq!(bit.decimals, None);
    assert!(values(bit)[..=20].iter().all(|v| *v == Some(HALF as f64)));
    assert_eq!(bit.tail.sum.unwrap().value, Some(21.0 * HALF as f64));

    // 注記: 一部欠けの行と保存時の単位。前の値は見つかっている。
    let kinds: Vec<(usize, NoteKind, Option<usize>, Option<u32>)> = table
        .notes
        .iter()
        .map(|n| (n.item, n.kind, n.row, n.percent))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (0, NoteKind::Partial, Some(7), Some(50)),
            (0, NoteKind::UnitDiffers, None, None),
        ]
    );
    assert_eq!(table.notes[1].stored_units, vec!["MPa".to_string()]);
    assert!(
        table.notes[0].message.contains("7 時"),
        "{}",
        table.notes[0].message
    );

    // 保存の後に積算の設定を外すと、その項目だけ空欄にして注記する。
    TagIntegrationService::new(f.pool.clone())
        .update(
            f.rate,
            &TagIntegrationPayload {
                kind: Some("none".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let table = e.compute(&FixedZone(JST), id, d, i64::MAX).await.unwrap();
    let rate = &table.pages[0].items[1];
    assert!(rate
        .cells
        .iter()
        .all(|c| c.value.is_none() && c.state == CellState::NotApplicable));
    assert!(table
        .notes
        .iter()
        .any(|n| n.item == 1 && n.kind == NoteKind::NoIntegration));
    assert_eq!(
        table.pages[0].items[2].cells[0].value,
        Some(9.0),
        "ほかの項目は出す"
    );

    // 日報でない帳票は断る。
    let monthly = ReportService::new(f.pool.clone())
        .create(&report_payload(
            "月報",
            "monthly",
            vec![vec![item(f.numeric, "average", None)]],
        ))
        .await
        .unwrap();
    assert!(matches!(
        e.compute(&FixedZone(JST), monthly.id, d, i64::MAX).await,
        Err(ReportComputeError::Request(BantoError::Validation { .. }))
    ));
    f.pool.close().await;
}

// --- グループを移したタグ ------------------------------------------------------

/// リングカウンタを g1 → g2 へ移した後の日: 前の値（3 日前、g1 にだけある）をさかのぼって
/// 見つける（移る前のグループもさかのぼりの読みに残る）。40 日後の日は 31 日の上限の外なので
/// 前の値が無く、最初の行は行の中の増分だけで注記が付く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_ring_counter_finds_its_previous_value_in_the_old_group() {
    let e = env().await;
    let ring = e.f.ring;
    let g2 = e.new_group(1_000).await;
    let d = day_d();
    let l0 = l0_of(d);
    write(
        &e.data,
        l0 - 3 * DAY_MS,
        JST,
        vec![gc(e.group, 3_600_000, vec![col(ring, "f32", None)])],
        &[(e.group, l0 - 3 * DAY_MS + H, vec![Some(9000.0)])],
    )
    .await;
    e.move_tag(ring, g2).await;
    let cfg = || vec![gc(g2, 3_600_000, vec![col(ring, "f32", None)])];
    write(
        &e.data,
        l0,
        JST,
        cfg(),
        &[
            (g2, l0, vec![Some(9010.0)]),
            (g2, l0 + H, vec![Some(9015.0)]),
        ],
    )
    .await;
    let later = LocalDate::from_epoch_ms(l0 + 40 * DAY_MS, JST);
    write(
        &e.data,
        l0 + 40 * DAY_MS,
        JST,
        cfg(),
        &[(g2, l0 + 40 * DAY_MS, vec![Some(9100.0)])],
    )
    .await;
    let id = e.report(vec![item(ring, "integral", Some("回"))]).await;

    let table = e.compute(&FixedZone(JST), id, d, i64::MAX).await.unwrap();
    let it = &table.pages[0].items[0];
    assert_eq!(values(it)[..3], [Some(10.0), Some(5.0), None]);
    assert!(table.notes.is_empty(), "{:?}", table.notes);

    // 完成版に渡す元は、旧グループにさかのぼった分も含む。締める対象の日は当日だけ。
    let report = ReportService::new(e.f.pool.clone()).get(id).await.unwrap();
    let result = completion(
        &e.f.pool,
        &e.query(),
        &FixedZone(JST),
        &report,
        "2026-12-01",
        i64::MAX,
    )
    .await
    .unwrap();
    assert_eq!(result.table, serde_json::to_value(&table).unwrap());
    assert!(result.missing && !result.unusable);
    assert_eq!(result.days, ["20261201"]);
    assert!(result
        .used
        .windows
        .iter()
        .any(|w| w.end_ms <= l0 && !w.sources.is_empty()));
    assert!(!result.used.all_from_archive());

    let table = e
        .compute(&FixedZone(JST), id, later, i64::MAX)
        .await
        .unwrap();
    let it = &table.pages[0].items[0];
    assert_eq!(it.cells[0].value, Some(0.0));
    assert_eq!(
        table.notes.iter().map(|n| n.kind).collect::<Vec<_>>(),
        vec![NoteKind::PrevNotFound]
    );
    e.f.pool.close().await;
}

/// タグを g1（1 秒周期）→ g2（2 秒周期）へ移した後に時計が戻り、同じ時刻の値が両方にある日:
/// 同じ時刻は後から書いた g2 の値、有効な時間はその元の周期（g1 の 2 件 × 1 秒 + g2 の 5 件 ×
/// 2 秒）。締める前・締めた後・SQLite を消した後で同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_tag_after_the_clock_went_back_uses_the_later_value_and_its_period() {
    let e = env().await;
    let tag = e.f.numeric;
    let g2 = e.new_group(2_000).await;
    let l0 = l0_of(day_d());
    let rows: Vec<_> = (0..5)
        .map(|i| (e.group, l0 + i * SEC, vec![Some(i as f64)]))
        .collect();
    write(
        &e.data,
        l0,
        JST,
        vec![gc(e.group, 1_000, vec![col(tag, "f32", None)])],
        &rows,
    )
    .await;
    e.move_tag(tag, g2).await;
    let rows: Vec<_> = (2..7)
        .map(|i| (g2, l0 + i * SEC, vec![Some(100.0 + i as f64)]))
        .collect();
    write(
        &e.data,
        l0 + 60 * SEC,
        JST,
        vec![gc(g2, 2_000, vec![col(tag, "f32", None)])],
        &rows,
    )
    .await;
    let id = e.report(vec![item(tag, "average", None)]).await;
    let table = e.three_ways(id, day_d(), l0 + 49 * H).await;
    let cell = table.pages[0].items[0].cells[0];
    assert!(approx(cell.value.unwrap(), 521.0 / 7.0), "{cell:?}");
    assert_eq!(cell.valid_ms, 2 * 1_000 + 5 * 2_000);
    assert_eq!(cell.state, CellState::Partial);
    e.f.pool.close().await;
}

/// 1 時間の途中で型が変わったタグ: 項目の集計に当てはまる型の行だけで覆った時間を数える。
/// 数値 → bool の `f.bit` の 1 だった時間は bool の 30 分だけ、bool → 数値の `f.numeric` の平均は
/// 数値の行だけ（bool の行を混ぜない）で、どちらも一部欠けの注記と末尾の行の印が付く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_type_change_within_an_hour_counts_only_rows_of_the_matching_type() {
    let e = env().await;
    let f = &e.f;
    let l0 = l0_of(day_d());
    let id = e
        .report(vec![
            item(f.bit, "on_time", Some("h")),
            item(f.numeric, "average", None),
        ])
        .await;
    // 前の 30 分: bit は数値（5.0）、numeric は bool（1）。
    write(
        &e.data,
        l0,
        JST,
        vec![gc(
            e.group,
            HALF as u32,
            vec![col(f.bit, "f32", None), col(f.numeric, "bit", None)],
        )],
        &[(e.group, l0, vec![Some(5.0), Some(1.0)])],
    )
    .await;
    // 後の 30 分: bit は bool（1）、numeric は数値（7.0）。
    write(
        &e.data,
        l0 + HALF,
        JST,
        vec![gc(
            e.group,
            HALF as u32,
            vec![col(f.bit, "bit", None), col(f.numeric, "f32", None)],
        )],
        &[(e.group, l0 + HALF, vec![Some(1.0), Some(7.0)])],
    )
    .await;
    let table = e.three_ways(id, day_d(), l0 + 49 * H).await;
    let on = &table.pages[0].items[0];
    assert_eq!(on.cells[0].value, Some(HALF as f64));
    assert_eq!(on.cells[0].valid_ms, HALF);
    assert_eq!(on.cells[0].state, CellState::Partial);
    let tails: Vec<_> = [on.tail.max, on.tail.min, on.tail.avg, on.tail.sum]
        .into_iter()
        .flatten()
        .collect();
    assert!(!tails.is_empty() && tails.iter().all(|t| t.incomplete));
    let avg = &table.pages[0].items[1];
    assert_eq!(avg.cells[0].value, Some(7.0), "数値の行だけの平均");
    assert_eq!(avg.cells[0].valid_ms, HALF);
    assert_eq!(avg.cells[0].state, CellState::Partial);
    assert!(avg.tail.avg.unwrap().incomplete);
    let partial = table
        .notes
        .iter()
        .filter(|n| n.kind == NoteKind::Partial && n.row == Some(0))
        .count();
    assert_eq!(partial, 2, "{:?}", table.notes);
    e.f.pool.close().await;
}

// --- 読めない元 ---------------------------------------------------------------

/// `a`（g1 だけ）と `b`（g2 だけ）。g2 の元の成果物が欠けた日: グループの候補はタグごとなので、
/// `a` の読みには g2 の読めない元が付かない（一律に合わせると付く）。帳票は 1 つでも読めない元が
/// あれば全体を誤りにする仕様（§6.4）なので、`b` を含む帳票は誤り、`a` だけの帳票は読める。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_source_of_another_items_group_does_not_spread_to_other_tags() {
    let e = env().await;
    let a = e.f.numeric;
    let g2 = e.new_group(1_000).await;
    let b: TagInput = serde_json::from_value(json!({
        "name": "b", "collection_group_id": g2, "address": "40002", "data_type": "u16",
    }))
    .unwrap();
    let b = e.f.tags.create(b).await.unwrap().id;
    let l0 = l0_of(day_d());
    write(
        &e.data,
        l0,
        JST,
        vec![gc(e.group, 1_000, vec![col(a, "f32", None)])],
        &[(e.group, l0 + H, vec![Some(1.0)])],
    )
    .await;
    let first = sqlite_names(&e.data);
    write(
        &e.data,
        l0 + 2 * H,
        JST,
        vec![gc(g2, 1_000, vec![col(b, "f32", None)])],
        &[(g2, l0 + 3 * H, vec![Some(2.0)])],
    )
    .await;
    let second = sqlite_names(&e.data)
        .into_iter()
        .find(|n| !first.contains(n))
        .unwrap();
    e.close_at(l0 + 49 * H).await;
    e.remove_sqlite();
    let stem = second.trim_end_matches(".sqlite3");
    assert!(e.remove_parquets(&format!("{stem}.")) > 0);

    let rows: Vec<RowRange> = (0..24)
        .map(|i| RowRange {
            start_ms: l0 + i * H,
            end_ms: l0 + (i + 1) * H,
        })
        .collect();
    let read = |tag_id: i64, groups: &[i64]| TagRead {
        tag_id,
        groups: groups.iter().copied().collect(),
        integration: Integration::None,
    };
    let query = e.query();
    let session = query.rows_session();
    let got = read_tag_rows(&session, &[read(a, &[e.group]), read(b, &[g2])], &rows)
        .await
        .unwrap();
    // グループの候補が違う 2 回の `read_rows` でも、同じ窓の元の一覧は 1 回だけ集める。
    assert_eq!(session.loads(), 1);
    assert!(got[&a].unreadable.is_empty(), "{:?}", got[&a].unreadable);
    assert!(!got[&b].unreadable.is_empty());
    // 反証: 一律に合わせると、`a` にも g2 の読めない元が付く。
    let merged = read_tag_rows(&query.rows_session(), &[read(a, &[e.group, g2])], &rows)
        .await
        .unwrap();
    assert!(!merged[&a].unreadable.is_empty());

    let only_a = e.report(vec![item(a, "average", None)]).await;
    let table = e
        .compute(&FixedZone(JST), only_a, day_d(), i64::MAX)
        .await
        .unwrap();
    assert_eq!(table.pages[0].items[0].cells[1].value, Some(1.0));

    let both = ReportService::new(e.f.pool.clone())
        .create(&report_payload(
            "両方",
            "daily",
            vec![vec![item(a, "average", None), item(b, "average", None)]],
        ))
        .await
        .unwrap();
    assert!(matches!(
        e.compute(&FixedZone(JST), both.id, day_d(), i64::MAX).await,
        Err(ReportComputeError::Unreadable(_))
    ));
    match ReportComputeError::unreadable_error() {
        BantoError::Validation { field_errors } => {
            assert_eq!(field_errors[0].field, "date");
            assert_eq!(field_errors[0].message, REPORT_UNREADABLE_MESSAGE);
        }
        other => panic!("{other:?}"),
    }
    e.f.pool.close().await;
}

// --- 末尾の行のあふれ -----------------------------------------------------------

fn tail_item() -> ReportItem {
    ReportItem {
        tag_id: 1,
        heading: None,
        aggregation: "average".to_owned(),
        unit: None,
        decimals: None,
        tail_max: true,
        tail_min: true,
        tail_avg: true,
        tail_sum: true,
    }
}

fn tail_of_values(values: &[f64]) -> ReportTail {
    let cells: Vec<ReportCell> = values
        .iter()
        .map(|&value| ReportCell {
            value: Some(value),
            state: CellState::Ok,
            valid_ms: 3_600_000,
        })
        .collect();
    tail_of(&tail_item(), &cells)
}

#[test]
fn a_tail_sum_that_truly_overflows_is_out_of_range_but_the_average_is_not() {
    let tail = tail_of_values(&[f64::MAX, f64::MAX]);
    let sum = tail.sum.unwrap();
    assert_eq!(sum.value, None);
    assert!(sum.out_of_range, "表せない和は範囲外（値なしと区別）");
    let avg = tail.avg.unwrap();
    assert_eq!(avg.value, Some(f64::MAX));
    assert!(!avg.out_of_range);
    assert_eq!(tail.max.and_then(|c| c.value), Some(f64::MAX));
    assert_eq!(tail.min.and_then(|c| c.value), Some(f64::MAX));
}

#[test]
fn a_tail_sum_does_not_overflow_in_the_middle() {
    let tail = tail_of_values(&[1e308, 1e308, -1e308]);
    let sum = tail.sum.unwrap();
    assert!(!sum.out_of_range);
    let value = sum.value.unwrap();
    assert!((value - 1e308).abs() <= 1e308 * 1e-12, "{value}");
}

#[test]
fn a_tail_average_of_max_values_stays_max() {
    let tail = tail_of_values(&[f64::MAX, f64::MAX, f64::MAX]);
    assert_eq!(tail.avg.unwrap().value, Some(f64::MAX));
    assert!(tail.sum.unwrap().out_of_range);
}

#[test]
fn an_empty_tail_is_null_not_out_of_range() {
    let tail = tail_of_values(&[]);
    let sum = tail.sum.unwrap();
    assert_eq!(sum.value, None);
    assert!(!sum.out_of_range);
}

#[test]
fn a_normal_tail_sum_keeps_plain_addition() {
    let tail = tail_of_values(&[0.1, 0.2]);
    assert_eq!(tail.sum.unwrap().value, Some(0.1 + 0.2));
}

// --- 月報・年報（#1232 段 3a） ----------------------------------------------------

/// 月報・年報の帳票を作る（年報は `start_month` が始まりの月、省略は既定の 4）。
async fn period_report(e: &Env, kind: &str, start_month: Option<i64>, items: Vec<Value>) -> i64 {
    let mut payload = report_payload(&format!("{kind}-{start_month:?}"), kind, vec![items]);
    payload.fiscal_year_start_month = start_month;
    ReportService::new(e.f.pool.clone())
        .create(&payload)
        .await
        .expect("帳票を保存できる")
        .id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_uses_the_supplied_definition_local_calendar_and_unrounded_rows() {
    let e = env().await;
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    let mut report = ReportService::new(e.f.pool.clone()).get(id).await.unwrap();
    report.title = Some("保存する定義の表題".into());
    let zone = spring();
    let (from, to) = day_bounds(&zone, LocalDate::new(2026, 3, 8));
    assert_eq!(
        completion_bounds(&zone, &report, "2026-03-08").unwrap(),
        (from, to)
    );
    assert!(completion_bounds(&zone, &report, "2026-02-29").is_err());
    assert!(completion_bounds(&zone, &report, "2026-3-08").is_err());
    let rows: Vec<_> = (0..23)
        .map(|i| (e.group, from + i * H, vec![Some(1.125)]))
        .collect();
    write(
        &e.data,
        from,
        zone.before_ms,
        vec![gc(e.group, 1000, vec![col(e.f.numeric, "f32", None)])],
        &rows,
    )
    .await;
    let query = e.query();
    let compute = |now| completion(&e.f.pool, &query, &zone, &report, "2026-03-08", now);
    let result = compute(to).await.unwrap();
    assert_eq!(result.days, ["20260308"]);
    assert_eq!(result.to_ms - result.from_ms, 23 * H);
    assert_eq!(result.utc_offset_ms, zone.before_ms);
    assert_eq!(result.table["title"], "保存する定義の表題");
    assert_eq!(
        result.table["pages"][0]["items"][0]["cells"][0]["value"],
        1.125
    );
    assert!(!result.missing && !result.unusable, "一部欠けは完成可能");
    assert!(compute(to - H).await.unwrap().unusable);
    report.pages[0].items[0].tag_id = i64::MAX;
    let result = completion(&e.f.pool, &query, &zone, &report, "2026-03-08", to)
        .await
        .unwrap();
    assert!(
        result.unusable,
        "削除済みのタグを記録なしとして完成させない"
    );
    e.f.pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_detects_a_missing_day_even_with_values_in_every_fiscal_month() {
    let e = env().await;
    let id = period_report(
        &e,
        KIND_YEARLY,
        Some(4),
        vec![item(e.f.numeric, "average", None)],
    )
    .await;
    let report = ReportService::new(e.f.pool.clone()).get(id).await.unwrap();
    let zone = FixedZone(JST);
    let first = l0_of(LocalDate::new(2023, 4, 1));
    let end = l0_of(LocalDate::new(2024, 4, 1));
    assert_eq!(
        completion_bounds(&zone, &report, "2023").unwrap(),
        (first, end)
    );
    assert!(completion_bounds(&zone, &report, "2023-04").is_err());
    // 年度内の各月に記録があるが、うるう日の分だけない。
    let skipped = l0_of(LocalDate::new(2024, 2, 29));
    let config = || vec![gc(e.group, 1000, vec![col(e.f.numeric, "f32", None)])];
    // tstore はその日のファイルにだけ書き込める。1 日ごとに時計と書き手を切り替える。
    for t in (first..end)
        .step_by(DAY_MS as usize)
        .filter(|&t| t != skipped)
    {
        write(&e.data, t, JST, config(), &[(e.group, t, vec![Some(1.0)])]).await;
    }
    let preview = yearly_at(&e, &zone, id, 2023).await.unwrap();
    assert!(states(&preview.pages[0].items[0])
        .iter()
        .all(|s| *s == CellState::Partial));
    let result = completion(&e.f.pool, &e.query(), &zone, &report, "2023", end)
        .await
        .unwrap();
    assert_eq!(result.table, serde_json::to_value(preview).unwrap());
    assert_eq!(result.days.len(), 366);
    assert_eq!(result.days[0], "20230401");
    assert_eq!(result.days[365], "20240331");
    assert!(result.missing && !result.unusable);
    write(
        &e.data,
        skipped,
        JST,
        config(),
        &[(e.group, skipped, vec![Some(1.0)])],
    )
    .await;
    let filled = completion(&e.f.pool, &e.query(), &zone, &report, "2023", end)
        .await
        .unwrap();
    assert!(!filled.missing && !filled.unusable);
    e.f.pool.close().await;
}

async fn monthly_at(
    e: &Env,
    zone: &dyn LocalZone,
    id: i64,
    year: i32,
    month: u32,
) -> Result<MonthlyReportTable, ReportComputeError> {
    monthly(&e.f.pool, &e.query(), zone, id, year, month, i64::MAX).await
}

async fn yearly_at(
    e: &Env,
    zone: &dyn LocalZone,
    id: i64,
    year: i32,
) -> Result<YearlyReportTable, ReportComputeError> {
    yearly(&e.f.pool, &e.query(), zone, id, year, i64::MAX).await
}

fn error_field(err: ReportComputeError) -> String {
    match err {
        ReportComputeError::Request(BantoError::Validation { field_errors }) => {
            field_errors[0].field.clone()
        }
        other => panic!("{other:?}"),
    }
}

/// 月の日数（うるう年・平年・31 日・30 日）と曜日。行は隙間なく続き、頭・終わりが月の区間と
/// 一致する。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_month_has_one_row_per_calendar_day_with_weekdays() {
    let e = env().await;
    let id = period_report(
        &e,
        "monthly",
        None,
        vec![item(e.f.numeric, "average", None)],
    )
    .await;
    // (年, 月, 日数, 1 日の曜日, 末日の曜日)。曜日は 0 = 日曜。
    for (y, m, days, first, last) in [
        (2028, 2, 29, 2, 2),
        (2026, 2, 28, 0, 6),
        (2026, 12, 31, 2, 4),
        (2026, 4, 30, 3, 4),
    ] {
        let t = monthly_at(&e, &FixedZone(JST), id, y, m).await.unwrap();
        assert_eq!(t.month, format!("{y:04}-{m:02}"));
        assert_eq!(t.rows.len(), days, "{y}-{m}");
        assert_eq!(t.rows[0].date, format!("{y:04}-{m:02}-01"));
        assert_eq!(t.rows[0].weekday, first, "{y}-{m} の 1 日");
        assert_eq!(t.rows[days - 1].date, format!("{y:04}-{m:02}-{days:02}"));
        assert_eq!(t.rows[days - 1].weekday, last, "{y}-{m} の末日");
        assert_eq!(t.rows[0].start_ms, t.from_ms);
        assert_eq!(t.rows[days - 1].end_ms, t.to_ms);
        for pair in t.rows.windows(2) {
            assert_eq!(pair[0].end_ms, pair[1].start_ms);
        }
        assert!(t.rows.iter().all(|r| r.end_ms - r.start_ms == DAY_MS));
        assert_eq!(t.utc_offset_ms, JST);
        let it = &t.pages[0].items[0];
        assert_eq!(it.cells.len(), days);
        assert!(states(it).iter().all(|s| *s == CellState::NoRecord));
    }
    e.f.pool.close().await;
}

/// 年度の行: 始まりの月 4 の 2026 年度 = 2026-04〜2027-03、始まりの月 1 は暦年。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fiscal_year_has_twelve_months_from_its_start_month() {
    let e = env().await;
    let item = || vec![item(e.f.numeric, "average", None)];
    for (start, expected) in [
        (
            None,
            (4..=12)
                .map(|m| (2026, m))
                .chain((1..=3).map(|m| (2027, m)))
                .collect::<Vec<_>>(),
        ),
        (Some(1), (1..=12).map(|m| (2026, m)).collect()),
        (
            Some(12),
            vec![(2026, 12)]
                .into_iter()
                .chain((1..=11).map(|m| (2027, m)))
                .collect(),
        ),
    ] {
        let id = period_report(&e, "yearly", start, item()).await;
        let t = yearly_at(&e, &FixedZone(JST), id, 2026).await.unwrap();
        assert_eq!(t.fiscal_year, 2026);
        assert_eq!(t.start_month, start.unwrap_or(4) as u32);
        let got: Vec<(i32, u32)> = t.rows.iter().map(|r| (r.year, r.month)).collect();
        assert_eq!(got, expected, "始まりの月 {start:?}");
        let (y0, m0) = expected[0];
        assert_eq!(
            t.from_ms,
            l0_of(LocalDate::new(y0, m0, 1)),
            "年度の頭は月の 1 日のローカルの 0 時"
        );
        assert_eq!(t.rows[0].start_ms, t.from_ms);
        assert_eq!(t.rows[11].end_ms, t.to_ms);
        for pair in t.rows.windows(2) {
            assert_eq!(pair[0].end_ms, pair[1].start_ms);
        }
        // 月の長さは暦のとおり（2027 年 2 月 = 28 日、2026 年 4 月 = 30 日）。
        for r in &t.rows {
            let len = (r.end_ms - r.start_ms) / DAY_MS;
            let want = match r.month {
                2 => 28,
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            assert_eq!(len, want, "{}-{}", r.year, r.month);
        }
        assert_eq!(t.pages[0].items[0].cells.len(), 12);
    }
    e.f.pool.close().await;
}

/// 月の頭を `at_ms` で締めた後まで書く道具: リングカウンタ（10000）が 2 つの日の境
/// （`boundary` の 0 時ちょうど）をまたぐ。前の日の最初 = 9980、23:30 = 9990、境ちょうど = 9995、
/// 0:30 = 9999。前の日の行 = 10、境の後の行 = 5 + 4 = 9（境の増分 5 は後ろの行に 1 度だけ）。
async fn write_ring_across(e: &Env, boundary: LocalDate) {
    let f = &e.f;
    let l1 = l0_of(boundary);
    let l0 = l1 - DAY_MS;
    let cfg = || vec![gc(e.group, HALF as u32, vec![col(f.ring, "f32", None)])];
    write(
        &e.data,
        l0,
        JST,
        cfg(),
        &[
            (e.group, l0, vec![Some(9980.0)]),
            (e.group, l0 + 24 * H - HALF, vec![Some(9990.0)]),
        ],
    )
    .await;
    write(
        &e.data,
        l1,
        JST,
        cfg(),
        &[
            (e.group, l1, vec![Some(9995.0)]),
            (e.group, l1 + HALF, vec![Some(9999.0)]),
        ],
    )
    .await;
}

/// 月報: 日の境ちょうどの増分は翌日の行に 1 度だけ。締める前・締めた後・SQLite を消した後で
/// 同じ表。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_monthly_day_boundary_increment_lands_once_in_the_next_day() {
    let e = env().await;
    let id = period_report(
        &e,
        "monthly",
        None,
        vec![item(e.f.ring, "integral", Some("回"))],
    )
    .await;
    write_ring_across(&e, LocalDate::new(2026, 12, 2)).await;
    let zone = FixedZone(JST);
    let before = monthly_at(&e, &zone, id, 2026, 12).await.unwrap();
    e.close_at(l0_of(LocalDate::new(2026, 12, 2)) + 49 * H)
        .await;
    assert_eq!(before, monthly_at(&e, &zone, id, 2026, 12).await.unwrap());
    e.remove_sqlite();
    assert_eq!(before, monthly_at(&e, &zone, id, 2026, 12).await.unwrap());

    let it = &before.pages[0].items[0];
    assert_eq!(values(it)[..3], [Some(10.0), Some(9.0), None]);
    assert_eq!(it.tail.sum.unwrap().value, Some(19.0));
    assert!(it.tail.sum.unwrap().incomplete);
    e.f.pool.close().await;
}

/// 年報: 月の境ちょうどの増分は翌月の行に 1 度だけ（4 月 → 5 月）。年度の境（3 月 → 4 月）は
/// 前の年度の最後の行に入らない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_yearly_month_boundary_increment_lands_once_in_the_next_month() {
    let e = env().await;
    let id = period_report(
        &e,
        "yearly",
        None,
        vec![item(e.f.ring, "integral", Some("回"))],
    )
    .await;
    write_ring_across(&e, LocalDate::new(2026, 5, 1)).await;
    let zone = FixedZone(JST);
    let before = yearly_at(&e, &zone, id, 2026).await.unwrap();
    e.close_at(l0_of(LocalDate::new(2026, 5, 1)) + 49 * H).await;
    assert_eq!(before, yearly_at(&e, &zone, id, 2026).await.unwrap());
    e.remove_sqlite();
    assert_eq!(before, yearly_at(&e, &zone, id, 2026).await.unwrap());

    let it = &before.pages[0].items[0];
    // 4 月 = 10、5 月 = 5 + 4 = 9、残りの月は記録なし。
    assert_eq!(values(it)[..3], [Some(10.0), Some(9.0), None]);
    assert_eq!(it.tail.sum.unwrap().value, Some(19.0));
    // 前の年度（2025 年度）の最後の行（2026-03）には何も入らない。
    let prev = yearly_at(&e, &zone, id, 2025).await.unwrap();
    assert!(states(&prev.pages[0].items[0])
        .iter()
        .all(|s| *s == CellState::NoRecord));
    e.f.pool.close().await;
}

/// 夏時間の切り替えの日を含む月報: 行の数は暦の日数のまま、行の境はローカルの 0 時、切り替えの日は
/// 23・25 時間。値は前後の日に漏れない（各日の行の最初と最後の UTC の正時の値を平均で確かめる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_monthly_report_with_a_daylight_saving_day_keeps_local_midnights() {
    let e = env().await;
    let id = period_report(
        &e,
        "monthly",
        None,
        vec![item(e.f.numeric, "average", None)],
    )
    .await;
    for (zone, switch, year, month, days, len) in [
        (spring(), LocalDate::new(2026, 3, 8), 2026, 3, 31, 23),
        (fall(), LocalDate::new(2026, 11, 1), 2026, 11, 30, 25),
    ] {
        let t_prev = LocalDate::from_epoch_ms((switch.to_days_since_epoch() - 1) * DAY_MS, 0);
        let t_next = LocalDate::from_epoch_ms((switch.to_days_since_epoch() + 1) * DAY_MS, 0);
        let (from, to) = day_bounds(&zone, switch);
        let (prev_from, _) = day_bounds(&zone, t_prev);
        let (_, next_to) = day_bounds(&zone, t_next);
        // 3 日（前日・切り替えの日・翌日）の、各日の最初の時と最後の時に 1〜6 を書く（周期 1 時間）。
        let marks = [
            (prev_from, 1.0),
            (from - H, 2.0),
            (from, 3.0),
            (to - H, 4.0),
            (to, 5.0),
            (next_to - H, 6.0),
        ];
        // データファイルは 1 つがローカルの 1 日なので、値ごとにその時刻の時計で書く。
        for &(t, v) in &marks {
            write(
                &e.data,
                t,
                zone.offset_at_ms(t),
                vec![gc(e.group, 3_600_000, vec![col(e.f.numeric, "f32", None)])],
                &[(e.group, t, vec![Some(v)])],
            )
            .await;
        }
        let t = monthly_at(&e, &zone, id, year, month).await.unwrap();
        assert_eq!(t.rows.len(), days, "行の数は暦の日数");
        for r in &t.rows {
            assert_eq!(
                (r.start_ms + zone.offset_at_ms(r.start_ms)).rem_euclid(DAY_MS),
                0,
                "行の頭はローカルの 0 時: {}",
                r.date
            );
            let want = if r.date == format!("{year:04}-{month:02}-{:02}", switch.day) {
                len
            } else {
                24
            };
            assert_eq!((r.end_ms - r.start_ms) / H, want, "{}", r.date);
        }
        let idx = switch.day as usize - 1;
        assert_eq!((t.rows[idx].start_ms, t.rows[idx].end_ms), (from, to));
        let it = &t.pages[0].items[0];
        let v = values(it);
        if idx > 0 {
            assert_eq!(v[idx - 1], Some(1.5), "前の日 {v:?}");
        }
        assert_eq!(v[idx], Some(3.5), "切り替えの日（{} 時間）", len);
        assert_eq!(v[idx + 1], Some(5.5), "翌日");
        // 日の先頭・末尾の 1 時間だけの記録なので、どの日も一部欠け。
        assert_eq!(states(it)[idx], CellState::Partial);
        assert_eq!(it.cells[idx].valid_ms, 2 * H);
        std::fs::remove_dir_all(&e.data).unwrap();
        std::fs::create_dir_all(&e.data).unwrap();
    }
    e.f.pool.close().await;
}

/// 種類の違う帳票・存在しない月・年・秒の端数のあるずれは検証の誤り。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn period_reports_reject_wrong_kinds_and_invalid_periods() {
    let e = env().await;
    let it = || vec![item(e.f.numeric, "average", None)];
    let daily_id = e.report(it()).await;
    let monthly_id = period_report(&e, "monthly", None, it()).await;
    let yearly_id = period_report(&e, "yearly", None, it()).await;
    let z = FixedZone(JST);

    assert_eq!(
        error_field(monthly_at(&e, &z, daily_id, 2026, 12).await.unwrap_err()),
        "reportId"
    );
    assert_eq!(
        error_field(monthly_at(&e, &z, yearly_id, 2026, 12).await.unwrap_err()),
        "reportId"
    );
    assert_eq!(
        error_field(yearly_at(&e, &z, monthly_id, 2026).await.unwrap_err()),
        "reportId"
    );
    for (y, m) in [(2026, 0), (2026, 13), (1969, 12), (9001, 1)] {
        assert_eq!(
            error_field(monthly_at(&e, &z, monthly_id, y, m).await.unwrap_err()),
            "month",
            "{y}-{m}"
        );
    }
    for y in [0, 1969, 9001] {
        assert_eq!(
            error_field(yearly_at(&e, &z, yearly_id, y).await.unwrap_err()),
            "year",
            "{y}"
        );
    }
    let odd = FixedZone(5 * H + 30 * SEC);
    assert_eq!(
        error_field(
            monthly_at(&e, &odd, monthly_id, 2026, 12)
                .await
                .unwrap_err()
        ),
        "month"
    );
    assert_eq!(
        error_field(yearly_at(&e, &odd, yearly_id, 2026).await.unwrap_err()),
        "year"
    );
    // 日報の計算は今までどおり日報だけ。
    assert_eq!(
        error_field(
            e.compute(&z, monthly_id, day_d(), i64::MAX)
                .await
                .unwrap_err()
        ),
        "reportId"
    );
    e.f.pool.close().await;
}

/// 2 段目の元が読めなければ、月報・年報も帳票全体を誤りにする（誤りの文言は期間に依らない）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_source_fails_the_whole_period_report() {
    let e = env().await;
    let a = e.f.numeric;
    let monthly_id = period_report(&e, "monthly", None, vec![item(a, "average", None)]).await;
    let yearly_id = period_report(&e, "yearly", None, vec![item(a, "average", None)]).await;
    let l0 = l0_of(day_d());
    write(
        &e.data,
        l0,
        JST,
        vec![gc(e.group, 1_000, vec![col(a, "f32", None)])],
        &[(e.group, l0 + H, vec![Some(1.0)])],
    )
    .await;
    let stem = sqlite_names(&e.data)[0]
        .trim_end_matches(".sqlite3")
        .to_string();
    let z = FixedZone(JST);
    assert!(monthly_at(&e, &z, monthly_id, 2026, 12).await.is_ok());
    e.close_at(l0 + 49 * H).await;
    e.remove_sqlite();
    assert!(monthly_at(&e, &z, monthly_id, 2026, 12).await.is_ok());
    assert!(e.remove_parquets(&format!("{stem}.")) > 0);

    assert!(matches!(
        monthly_at(&e, &z, monthly_id, 2026, 12).await,
        Err(ReportComputeError::Unreadable(_))
    ));
    assert!(matches!(
        yearly_at(&e, &z, yearly_id, 2026).await,
        Err(ReportComputeError::Unreadable(_))
    ));
    // 別の月・年度は影響を受けない。
    assert!(monthly_at(&e, &z, monthly_id, 2027, 6).await.is_ok());
    for (kind, field) in [("monthly", "month"), ("yearly", "year")] {
        match ReportComputeError::unreadable_period_error(kind) {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, field);
                assert_eq!(field_errors[0].message, REPORT_UNREADABLE_PERIOD_MESSAGE);
            }
            other => panic!("{other:?}"),
        }
    }
    e.f.pool.close().await;
}

/// 今の日（途中）の行と、まだ来ていない日の行: 頭が `now_ms` 以後の行は「まだ」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_from_now_on_are_pending_in_a_monthly_report() {
    let e = env().await;
    let id = period_report(
        &e,
        "monthly",
        None,
        vec![item(e.f.numeric, "average", None)],
    )
    .await;
    let now = l0_of(LocalDate::new(2026, 12, 10)) + 5 * H;
    let t = monthly(&e.f.pool, &e.query(), &FixedZone(JST), id, 2026, 12, now)
        .await
        .unwrap();
    let s = states(&t.pages[0].items[0]);
    assert!(s[..10].iter().all(|x| *x == CellState::NoRecord));
    assert!(s[10..].iter().all(|x| *x == CellState::Pending));
    e.f.pool.close().await;
}

/// 口の年月・年度の文字列の解釈（#1232 段 3b）。形と月の範囲だけを見て、年の範囲は計算の側。
#[test]
fn month_and_year_strings_are_parsed_strictly() {
    assert_eq!(parse_report_month("2026-12").unwrap(), (2026, 12));
    assert_eq!(parse_report_month("2026-01").unwrap(), (2026, 1));
    for bad in [
        "2026-13",
        "2026-00",
        "2026-1",
        "202612",
        "2026-1a",
        "abc",
        "",
        "2026-12-01",
        "+026-12",
        " 2026-1",
    ] {
        match parse_report_month(bad) {
            Err(BantoError::Validation { field_errors }) => {
                assert_eq!(field_errors[0].field, "month", "{bad}")
            }
            other => panic!("{bad}: {other:?}"),
        }
    }
    assert_eq!(parse_report_year("2026").unwrap(), 2026);
    for bad in ["26", "20266", "abcd", "", "-202", "+202", "2026-04"] {
        match parse_report_year(bad) {
            Err(BantoError::Validation { field_errors }) => {
                assert_eq!(field_errors[0].field, "year", "{bad}")
            }
            other => panic!("{bad}: {other:?}"),
        }
    }
}
