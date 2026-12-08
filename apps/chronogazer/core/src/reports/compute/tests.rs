//! 帳票の日報の計算（#1232 段 2b-2）の試験。データファイルは tstore にじかに書く
//! （`TsWriter` + `ManualClock`。日報・期間 CSV の試験と同じ道具）。締めた後は本物の締める巡回
//! （`crate::archive::close_pass`）で書き出し、SQLite を消して 2 段目だけから読む。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use banto_tstore::{DataPlace, GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};
use serde_json::{json, Value};

use super::*;
use crate::archive::archive_root;
use crate::reports::tests::{fixture, report_payload, Fixture};
use crate::rest::{CollectionGroupPayload, TagPayload};
use crate::tag_integration::{TagIntegrationPayload, TagIntegrationService};
use crate::test_support::TempDir;
use banto_tags::CollectionGroupService;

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
    let dir = TempDir::new();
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
            .create(
                CollectionGroupPayload {
                    name: format!("g{period_ms}"),
                    plc_connection_id: conn,
                    period_ms,
                    enabled: true,
                }
                .into(),
            )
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
        let report =
            crate::archive::close_pass(&self.place, &ManualClock::new(at_ms, JST), &[], &stop)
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
        let mut stack = vec![self.data.join(crate::archive::ARCHIVE_DIR)];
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

    /// 締める前・締めた後・SQLite を消した後で同じ表になることを確かめ、その表を返す。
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
        assert_eq!(before, closed, "締めた後");
        self.remove_sqlite();
        let removed = self
            .compute(&zone, report_id, date, i64::MAX)
            .await
            .unwrap();
        assert_eq!(before, removed, "SQLite を消した後");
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
/// 行に入る（前後の日に漏れない）。正時でないずれの地域は断る。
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
        .compute(&FixedZone(5 * H + 30 * 60_000), id, day_d(), i64::MAX)
        .await
        .unwrap_err();
    match err {
        ReportComputeError::Request(BantoError::Validation { field_errors }) => {
            assert_eq!(field_errors[0].field, "date");
            assert_eq!(field_errors[0].message, NON_HOUR_OFFSET_MESSAGE);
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
    let b: TagPayload = serde_json::from_value(json!({
        "name": "b", "collectionGroupId": g2, "address": "40002", "dataType": "u16",
    }))
    .unwrap();
    let b = e.f.tags.create(b.into()).await.unwrap().id;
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
    let got = read_tag_rows(&e.query(), &[read(a, &[e.group]), read(b, &[g2])], &rows)
        .await
        .unwrap();
    assert!(got[&a].unreadable.is_empty(), "{:?}", got[&a].unreadable);
    assert!(!got[&b].unreadable.is_empty());
    // 反証: 一律に合わせると、`a` にも g2 の読めない元が付く。
    let merged = read_tag_rows(&e.query(), &[read(a, &[e.group, g2])], &rows)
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
