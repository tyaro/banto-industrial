//! 1 日の始まり（#1628 段 2）。日報・月報・年報の行を、書いた生の値から独立に計算した値と比べる。

use super::*;
use crate::reports::test_support::set_day_starts;

const MIN: i64 = 60_000;
/// 8:30。
const OPEN: i64 = 8 * H + HALF;
/// 記録の周期（10 分）。
const STEP: i64 = 10 * MIN;
const RING_SIZE: f64 = 10_000.0;
const ZONE: FixedZone = FixedZone(JST);

/// 書いた値: 時刻と `[numeric, rate, ring, bit]`。
type Samples = Vec<(i64, [f64; 4])>;

fn four_items(e: &Env) -> Vec<Value> {
    let all = |mut item: Value| {
        for mark in ["tailMax", "tailMin", "tailAvg", "tailSum"] {
            item[mark] = json!(true);
        }
        item
    };
    vec![
        all(item(e.f.numeric, "average", None)),
        all(item(e.f.rate, "integral", Some("m3"))),
        all(item(e.f.ring, "integral", Some("回"))),
        all(item(e.f.bit, "on_time", Some("h"))),
    ]
}

/// `days` の各日（JST）に、0 時からの `offsets` の時刻の値を書く。元のファイルは 1 日 1 つ。
async fn fill(e: &Env, days: impl Iterator<Item = LocalDate>, offsets: &[i64]) -> Samples {
    let f = &e.f;
    let mut samples = Samples::new();
    for day in days {
        let midnight = l0_of(day);
        let mut rows = Vec::new();
        for offset in offsets {
            let i = samples.len() as i64;
            let values = [
                ((i * 37) % 101) as f64,
                (i % 5) as f64,
                ((i * 777) % RING_SIZE as i64) as f64,
                ((i / 3) % 2) as f64,
            ];
            rows.push((e.group, midnight + offset, values.map(Some).to_vec()));
            samples.push((midnight + offset, values));
        }
        write(
            &e.data,
            midnight,
            JST,
            vec![gc(
                e.group,
                STEP as u32,
                vec![
                    col(f.numeric, "f32", None),
                    col(f.rate, "f32", None),
                    col(f.ring, "u16", None),
                    col(f.bit, "bit", None),
                ],
            )],
            &rows,
        )
        .await;
    }
    samples
}

/// 10 分ごとと、毎時 29 分 59 秒。
fn dense() -> Vec<i64> {
    let mut offsets: Vec<i64> = (0..DAY_MS / STEP).map(|i| i * STEP).collect();
    offsets.extend((0..24).map(|h| h * H + HALF - SEC));
    offsets.sort_unstable();
    offsets
}

fn dates(from: LocalDate, n: i64) -> impl Iterator<Item = LocalDate> {
    let first = from.to_days_since_epoch();
    (first..first + n).map(|d| LocalDate::from_epoch_ms(d * DAY_MS, 0))
}

/// 4 つの項目の行の値・覆った時間・末尾の行が、生の値から計算したものと同じ。
fn check(items: &[ComputedItem], rows: &[(i64, i64)], samples: &Samples) {
    let first = rows[0].0;
    let mut before = samples
        .iter()
        .rfind(|(t, _)| (first - PREV_LOOKBACK_MS..first).contains(t))
        .map(|(_, v)| v[2]);
    let mut expected: [Vec<Option<f64>>; 4] = Default::default();
    for (r, &(start, end)) in rows.iter().enumerate() {
        let inside: Vec<[f64; 4]> = samples
            .iter()
            .filter(|(t, _)| (start..end).contains(t))
            .map(|(_, v)| *v)
            .collect();
        let n = inside.len() as i64;
        for item in items {
            assert_eq!(item.cells[r].valid_ms, n * STEP, "{} {r}", item.heading);
        }
        if inside.is_empty() {
            expected.iter_mut().for_each(|e| e.push(None));
            continue;
        }
        let sum = |tag: usize| inside.iter().map(|v| v[tag]).sum::<f64>();
        let mut delta = 0.0;
        for v in inside.iter().map(|v| v[2]) {
            if let Some(b) = before {
                delta += if v < b { v - b + RING_SIZE } else { v - b };
            }
            before = Some(v);
        }
        expected[0].push(Some(sum(0) / n as f64));
        // 毎時の率 × 周期。
        expected[1].push(Some(sum(1) * STEP as f64 / H as f64));
        expected[2].push(Some(delta));
        expected[3].push(Some(sum(3) * STEP as f64));
    }
    for (item, expected) in items.iter().zip(&expected) {
        let got = values(item);
        assert_eq!(got.len(), expected.len());
        for (r, (got, want)) in got.iter().zip(expected).enumerate() {
            let same = match (got, want) {
                (Some(a), Some(b)) => approx(*a, *b),
                (a, b) => a == b,
            };
            assert!(same, "{} の {r} 行目: {got:?} {want:?}", item.heading);
        }
        let values: Vec<f64> = expected.iter().flatten().copied().collect();
        let sum: f64 = values.iter().sum();
        let tail = |cell: Option<TailCell>| cell.unwrap().value.unwrap();
        // 末尾の平均は行の値の単純な平均（短い行も 1 行）。
        assert!(approx(tail(item.tail.avg), sum / values.len() as f64));
        assert!((tail(item.tail.sum) - sum).abs() < 1e-6);
        let max = values.iter().copied().fold(f64::MIN, f64::max);
        let min = values.iter().copied().fold(f64::MAX, f64::min);
        assert!(approx(tail(item.tail.max), max));
        assert!(approx(tail(item.tail.min), min));
    }
}

fn hour_bounds(t: &DailyReportTable) -> Vec<(i64, i64)> {
    assert_eq!(t.rows[0].start_ms, t.from_ms);
    assert_eq!(t.rows.last().unwrap().end_ms, t.to_ms);
    assert!(t.rows.windows(2).all(|p| p[0].end_ms == p[1].start_ms));
    t.rows.iter().map(|r| (r.start_ms, r.end_ms)).collect()
}

fn day_rows(t: &MonthlyReportTable) -> Vec<(i64, i64)> {
    assert_eq!(t.rows[0].start_ms, t.from_ms);
    assert_eq!(t.rows.last().unwrap().end_ms, t.to_ms);
    assert!(t.rows.windows(2).all(|p| p[0].end_ms == p[1].start_ms));
    t.rows.iter().map(|r| (r.start_ms, r.end_ms)).collect()
}

fn month_rows(t: &YearlyReportTable) -> Vec<(i64, i64)> {
    assert_eq!(t.rows[0].start_ms, t.from_ms);
    assert_eq!(t.rows.last().unwrap().end_ms, t.to_ms);
    assert!(t.rows.windows(2).all(|p| p[0].end_ms == p[1].start_ms));
    t.rows.iter().map(|r| (r.start_ms, r.end_ms)).collect()
}

/// 設定が空の日報は 0 時からの 24 行で、見出しの文言は今までどおり。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_setting_the_day_and_its_labels_stay_at_midnight() {
    let e = env().await;
    let id = e.report(four_items(&e)).await;
    let samples = fill(&e, dates(day_d(), 2), &dense()).await;
    let t = e.compute(&ZONE, id, day_d(), i64::MAX).await.unwrap();
    assert_eq!(
        (t.from_ms, t.to_ms),
        (l0_of(day_d()), l0_of(day_d()) + 24 * H)
    );
    assert_eq!(
        (t.day_start.as_str(), t.day_start_changes.len()),
        ("00:00", 0)
    );
    check(&t.pages[0].items, &hour_bounds(&t), &samples);
    let labels = hour_labels(day_d(), &t.rows);
    assert_eq!(
        labels,
        (0..24).map(|h| format!("{h} 時")).collect::<Vec<_>>()
    );
    assert_eq!(t.rows[9].local_time, "09:00");
    assert!(t.rows.iter().all(|r| r.local_date == "2026-12-01"));
    e.f.pool.close().await;
}

/// 08:29:59 は前の日の最後の行、08:30:00 はその日の最初の行。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn records_around_the_start_go_to_the_right_day_and_row() {
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    let d = day_d();
    let open = l0_of(d) + OPEN;
    let config = || vec![gc(e.group, 1_000, vec![col(e.f.numeric, "f32", None)])];
    let row = |t: i64, v: f64| (e.group, t, vec![Some(v)]);
    let rows = [
        row(open - SEC, 1.0),
        row(open, 2.0),
        row(open + H - SEC, 4.0),
        row(open + H, 8.0),
    ];
    write(&e.data, l0_of(d), JST, config(), &rows).await;
    let rows = [row(open + DAY_MS - SEC, 16.0), row(open + DAY_MS, 32.0)];
    write(&e.data, l0_of(d) + DAY_MS, JST, config(), &rows).await;

    let day = |date: LocalDate| {
        let e = &e;
        async move { e.compute(&ZONE, id, date, i64::MAX).await.unwrap() }
    };
    let t = day(d).await;
    assert_eq!((t.from_ms, t.to_ms), (open, open + DAY_MS));
    assert_eq!(
        (t.date.as_str(), t.day_start.as_str()),
        ("2026-12-01", "08:30")
    );
    assert_eq!(
        [&t.period_start, &t.period_end],
        ["2026-12-01 08:30", "2026-12-02 08:30"]
    );
    let mut expected = vec![None; 24];
    expected[0] = Some(3.0);
    expected[1] = Some(8.0);
    expected[23] = Some(16.0);
    assert_eq!(values(&t.pages[0].items[0]), expected);
    let next = day(LocalDate::new(2026, 12, 2)).await;
    assert_eq!(values(&next.pages[0].items[0])[0], Some(32.0));
    let prev = day(LocalDate::new(2026, 11, 30)).await;
    assert_eq!(values(&prev.pages[0].items[0])[23], Some(1.0));

    // 行のローカルの時刻と日付、注記の見出し。0 時を過ぎた行は「翌」。
    let heads: Vec<_> = [0, 15, 16, 23]
        .map(|i| {
            let r = &t.rows[i];
            (r.local_hour, r.local_time.as_str(), r.local_date.as_str())
        })
        .into();
    assert_eq!(
        heads,
        [
            (8, "08:30", "2026-12-01"),
            (23, "23:30", "2026-12-01"),
            (0, "00:30", "2026-12-02"),
            (7, "07:30", "2026-12-02"),
        ]
    );
    let messages: Vec<&str> = t.notes.iter().map(|n| n.message.as_str()).collect();
    assert_eq!(messages.len(), 3);
    assert!(messages[0].contains("の08:30は"), "{messages:?}");
    assert!(messages[2].contains("の翌 07:30は"), "{messages:?}");

    // 記録なしの一覧の見出しも同じ書き方。正時の始まりは「8時」「翌0時」。
    let report = ReportService::new(e.f.pool.clone()).get(id).await.unwrap();
    let query = e.query();
    let missing = || async {
        let c = completion(&e.f.pool, &query, &ZONE, &report, "2026-12-01", i64::MAX);
        c.await.unwrap().missing_fields.concat()
    };
    let text = missing().await;
    assert!(text.contains("、翌00:30（17行目）"), "{text}");
    set_day_starts(&e.f.pool, &[("2026-01-01", 480)]).await;
    let text = missing().await;
    assert!(text.contains("：10時（3行目）"), "{text}");
    assert!(text.contains("、翌0時（17行目）"), "{text}");
    set_day_starts(&e.f.pool, &[]).await;
    let text = missing().await;
    assert!(text.contains("：0時（1行目）、1時（2行目）"), "{text}");
    e.f.pool.close().await;
}

/// 月末・年末をまたぐ日の日報と、その前後の月報。締める前・締めた後・SQLite を消した後で同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn days_and_months_across_the_year_end_match_the_raw_values() {
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let id = e.report(four_items(&e)).await;
    let monthly_id = period_report(&e, "monthly", None, four_items(&e)).await;
    let samples = fill(&e, dates(LocalDate::new(2026, 12, 29), 6), &dense()).await;
    let new_year = l0_of(LocalDate::new(2027, 1, 1));
    let open = |t: &MonthlyReportTable| (t.from_ms, t.to_ms);
    let mut months = Vec::new();
    for (y, m) in [(2026, 12), (2027, 1)] {
        let t = monthly_at(&e, &ZONE, monthly_id, y, m).await.unwrap();
        check(&t.pages[0].items, &day_rows(&t), &samples);
        assert_eq!((t.day_start.as_str(), t.rows.len()), ("08:30", 31));
        assert!(!t.sources_sealed);
        months.push(t);
    }
    assert_eq!(open(&months[0]).1, new_year + OPEN);
    assert_eq!(open(&months[1]).0, new_year + OPEN);
    let periods = |i: usize| [&months[i].period_start, &months[i].period_end];
    assert_eq!(periods(0), ["2026-12-01 08:30", "2027-01-01 08:30"]);
    assert_eq!(periods(1), ["2027-01-01 08:30", "2027-02-01 08:30"]);

    let last = LocalDate::new(2026, 12, 31);
    let t = e.three_ways(id, last, new_year + 10 * DAY_MS).await;
    assert_eq!(
        (t.from_ms, t.to_ms),
        (new_year - DAY_MS + OPEN, new_year + OPEN)
    );
    check(&t.pages[0].items, &hour_bounds(&t), &samples);
    assert_eq!(
        [&t.period_start, &t.period_end],
        ["2026-12-31 08:30", "2027-01-01 08:30"]
    );
    // 積算・1 だった時間は、日報の合計と月報の行が同じ。
    for i in 1..4 {
        let sum = t.pages[0].items[i].tail.sum.unwrap().value.unwrap();
        let row = months[0].pages[0].items[i].cells[30].value.unwrap();
        assert!((sum - row).abs() < 1e-6, "{i}: {sum} {row}");
    }
    for (before, m) in months.iter().zip([(2026, 12), (2027, 1)]) {
        let after = monthly_at(&e, &ZONE, monthly_id, m.0, m.1).await.unwrap();
        assert_eq!(*before, after, "SQLite を消した後");
    }
    e.f.pool.close().await;
}

/// 年報（年度・暦年）の行。月の境の前後だけに記録を書く。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fiscal_and_calendar_years_match_the_raw_values() {
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let mut days = Vec::new();
    for i in 0..=15 {
        let (y, m) = (2026 + i / 12, i % 12 + 1);
        let first = LocalDate::new(y, m as u32, 1).to_days_since_epoch();
        days.extend((first - 1..=first + 1).map(|d| LocalDate::from_epoch_ms(d * DAY_MS, 0)));
    }
    let offsets = [0, 8 * H, OPEN - SEC, OPEN, 9 * H, 23 * H + HALF];
    let samples = fill(&e, days.into_iter(), &offsets).await;
    let open = |y, m| l0_of(LocalDate::new(y, m, 1)) + OPEN;
    for (start, from, to) in [
        (4, open(2026, 4), open(2027, 4)),
        (1, open(2026, 1), open(2027, 1)),
    ] {
        let id = period_report(&e, "yearly", Some(start), four_items(&e)).await;
        let t = yearly_at(&e, &ZONE, id, 2026).await.unwrap();
        assert_eq!((t.from_ms, t.to_ms), (from, to));
        assert_eq!(
            (t.day_start.as_str(), t.day_start_changes.len()),
            ("08:30", 0)
        );
        assert_eq!(
            [t.period_start.clone(), t.period_end.clone()],
            [
                format!("2026-{start:02}-01 08:30"),
                format!("2027-{start:02}-01 08:30")
            ]
        );
        check(&t.pages[0].items, &month_rows(&t), &samples);
    }
    e.f.pool.close().await;
}

/// 適用開始日の前の日だけ長さが変わり、日報の並びにも月報の行にも漏れ・二重が無い。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_is_absorbed_by_the_day_before_it() {
    let e = env().await;
    let id = e.report(four_items(&e)).await;
    let monthly_id = period_report(&e, "monthly", None, four_items(&e)).await;
    let samples = fill(&e, dates(LocalDate::new(2026, 12, 21), 7), &dense()).await;
    let l23 = l0_of(LocalDate::new(2026, 12, 23));
    // 設定・23 日の範囲・23 日の行数・変更の前と後の時刻。
    type Case = (
        &'static [(&'static str, i64)],
        (i64, i64),
        usize,
        &'static str,
        &'static str,
    );
    let cases: [Case; 2] = [
        (
            &[("2026-12-24", 510)],
            (l23, l23 + DAY_MS + OPEN),
            33,
            "00:00",
            "08:30",
        ),
        (
            &[("2026-01-01", 510), ("2026-12-24", 0)],
            (l23 + OPEN, l23 + DAY_MS),
            16,
            "08:30",
            "00:00",
        ),
    ];
    for (setting, bounds, rows, before, after) in cases {
        set_day_starts(&e.f.pool, setting).await;
        let mut end = None;
        for date in dates(LocalDate::new(2026, 12, 22), 4) {
            let t = e.compute(&ZONE, id, date, i64::MAX).await.unwrap();
            check(&t.pages[0].items, &hour_bounds(&t), &samples);
            assert!(end.is_none_or(|end| end == t.from_ms), "{date:?}");
            end = Some(t.to_ms);
            assert!(t.day_start_changes.is_empty());
            let expected = if date.day < 24 { before } else { after };
            assert_eq!(t.day_start, expected);
            if date.day == 23 {
                assert_eq!(
                    [&t.period_start, &t.period_end],
                    [
                        &format!("2026-12-23 {before}"),
                        &format!("2026-12-24 {after}")
                    ]
                );
            }
            if date.day != 23 {
                assert_eq!(t.to_ms - t.from_ms, DAY_MS, "{date:?}");
                continue;
            }
            assert_eq!((t.from_ms, t.to_ms), bounds);
            assert_eq!(t.rows.len(), rows);
            let last = t.rows.last().unwrap();
            assert_eq!(last.end_ms - last.start_ms, HALF, "最後は短い行");
            let labels = hour_labels(date, &t.rows);
            assert_eq!(
                labels.iter().collect::<BTreeSet<_>>().len(),
                rows,
                "同じ時刻が 2 回あっても見出しで区別できる: {labels:?}"
            );
            if rows == 33 {
                assert_eq!(
                    [&labels[8], &labels[24], &labels[32]],
                    ["8 時", "翌 0 時", "翌 8 時"]
                );
            } else {
                assert_eq!([&labels[0], &labels[15]], ["08:30", "23:30"]);
            }
        }
        let t = monthly_at(&e, &ZONE, monthly_id, 2026, 12).await.unwrap();
        let days = day_rows(&t);
        assert_eq!(days[22], bounds);
        check(&t.pages[0].items, &days, &samples);
        assert_eq!(t.day_start, before);
        assert_eq!(
            t.day_start_changes,
            [DayStartChange {
                date: "2026-12-24".into(),
                time: after.into()
            }]
        );
    }
    e.f.pool.close().await;
}

/// 月の 1 日・年度の始まりの日から変えると、前の期間の最後の日で吸収する。両端も隣とつながる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_on_the_first_day_belongs_to_the_new_period() {
    let e = env().await;
    let items = || vec![item(e.f.numeric, "average", None)];
    let month = period_report(&e, "monthly", None, items()).await;
    let year = period_report(&e, "yearly", Some(4), items()).await;
    set_day_starts(&e.f.pool, &[("2026-04-01", 510)]).await;
    let april = l0_of(LocalDate::new(2026, 4, 1));

    let before = monthly_at(&e, &ZONE, month, 2026, 3).await.unwrap();
    let after = monthly_at(&e, &ZONE, month, 2026, 4).await.unwrap();
    assert_eq!((before.to_ms, after.from_ms), (april + OPEN, april + OPEN));
    assert_eq!(day_rows(&before)[30], (april - DAY_MS, april + OPEN));
    assert_eq!(day_rows(&after)[0], (april + OPEN, april + DAY_MS + OPEN));
    assert_eq!([&before.day_start, &after.day_start], ["00:00", "08:30"]);
    assert!(before.day_start_changes.is_empty() && after.day_start_changes.is_empty());
    // 変更の境目の前の月は、終わりだけが 08:30。
    assert_eq!(
        [&before.period_start, &before.period_end],
        ["2026-03-01 00:00", "2026-04-01 08:30"]
    );
    assert_eq!(
        [&after.period_start, &after.period_end],
        ["2026-04-01 08:30", "2026-05-01 08:30"]
    );

    let before = yearly_at(&e, &ZONE, year, 2025).await.unwrap();
    let after = yearly_at(&e, &ZONE, year, 2026).await.unwrap();
    month_rows(&before);
    month_rows(&after);
    assert_eq!((before.to_ms, after.from_ms), (april + OPEN, april + OPEN));
    assert_eq!([&before.day_start, &after.day_start], ["00:00", "08:30"]);
    assert!(before.day_start_changes.is_empty() && after.day_start_changes.is_empty());
    assert_eq!(
        [&before.period_start, &before.period_end],
        ["2025-04-01 00:00", "2026-04-01 08:30"]
    );
    assert_eq!(
        [&after.period_start, &after.period_end],
        ["2026-04-01 08:30", "2027-04-01 08:30"]
    );
    // 年度の途中の変更は年報に出る。
    set_day_starts(&e.f.pool, &[("2026-04-02", 510)]).await;
    let t = yearly_at(&e, &ZONE, year, 2026).await.unwrap();
    assert_eq!(t.day_start, "00:00");
    assert_eq!(t.day_start_changes[0].date, "2026-04-02");
    e.f.pool.close().await;
}

/// 夏時間の切り替えの日: 始まりの時刻が無い日（2:30）は切り替え前のずれで、2 回ある日（1:30）は
/// 先の方。隣の日とつながり、境の前後の値は 1 度だけ入る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_is_skipped_or_repeated_by_daylight_saving() {
    for (zone, date, minute, from, hours) in [
        // 2:30 EST は無い = UTC 7:30（3:30 EDT）。
        (
            spring(),
            LocalDate::new(2026, 3, 8),
            150,
            utc_ms(LocalDate::new(2026, 3, 8), 7) + HALF,
            23,
        ),
        // 先の 1:30 は EDT = UTC 5:30。
        (
            fall(),
            LocalDate::new(2026, 11, 1),
            90,
            utc_ms(LocalDate::new(2026, 11, 1), 5) + HALF,
            25,
        ),
    ] {
        let e = env().await;
        set_day_starts(&e.f.pool, &[("2026-01-01", minute)]).await;
        let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
        // 前の日の最後の 1 時間から次の日の最初の 1 時間まで、1 時間に 1 つ。
        let rows: Vec<_> = (-1..=hours)
            .map(|i| (e.group, from + i * H, vec![Some(i as f64)]))
            .collect();
        let config = vec![gc(e.group, 3_600_000, vec![col(e.f.numeric, "f32", None)])];
        write(&e.data, from, zone.before_ms, config, &rows).await;
        let day = date.to_days_since_epoch();
        let mut tables = Vec::new();
        for d in day - 1..=day + 1 {
            let date = LocalDate::from_epoch_ms(d * DAY_MS, 0);
            tables.push(e.compute(&zone, id, date, i64::MAX).await.unwrap());
        }
        let t = &tables[1];
        assert_eq!((t.from_ms, t.to_ms), (from, from + hours * H));
        assert_eq!(tables[0].to_ms, t.from_ms);
        assert_eq!(tables[2].from_ms, t.to_ms);
        assert_eq!(hour_bounds(t).len(), hours as usize);
        let got: Vec<_> = tables
            .iter()
            .flat_map(|t| values(&t.pages[0].items[0]))
            .flatten()
            .collect();
        assert_eq!(got, (-1..=hours).map(|i| i as f64).collect::<Vec<_>>());
        let times: Vec<&str> = t.rows.iter().map(|r| r.local_time.as_str()).collect();
        if hours == 23 {
            assert_eq!(times[..2], ["03:30", "04:30"]);
            // 期間の表記は設定した時刻のまま。実際の始まりは行の時刻。
            assert_eq!(
                [&t.period_start, &t.period_end],
                ["2026-03-08 02:30", "2026-03-09 02:30"]
            );
        } else {
            assert_eq!(times[..3], ["01:30", "01:30", "02:30"]);
            assert_eq!(
                [&t.period_start, &t.period_end],
                ["2026-11-01 01:30", "2026-11-02 01:30"]
            );
        }
        e.f.pool.close().await;
    }
}

/// +5:30 の地域は 0 時始まりでも行の境が UTC の 30 分になる。行の見出しはローカルの正時。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_half_hour_offset_is_computed_from_minute_aggregates() {
    let e = env().await;
    let zone = FixedZone(5 * H + HALF);
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    let monthly_id = period_report(
        &e,
        "monthly",
        None,
        vec![item(e.f.numeric, "average", None)],
    )
    .await;
    let from = day_d().to_days_since_epoch() * DAY_MS - zone.0;
    // 各時の頭と、次の行の頭の 1 秒前。前後の日にも 1 つずつ。
    let mut rows = vec![(e.group, from - SEC, vec![Some(-1.0)])];
    for h in 0..24 {
        rows.push((e.group, from + h * H, vec![Some(h as f64)]));
        rows.push((e.group, from + (h + 1) * H - SEC, vec![Some(h as f64)]));
    }
    rows.push((e.group, from + DAY_MS, vec![Some(-2.0)]));
    let config = vec![gc(e.group, 1_800_000, vec![col(e.f.numeric, "f32", None)])];
    write(&e.data, from, zone.0, config, &rows).await;
    let t = e.compute(&zone, id, day_d(), i64::MAX).await.unwrap();
    assert_eq!((t.from_ms, t.to_ms), (from, from + DAY_MS));
    let hours: Vec<_> = (0..24).map(|h| Some(h as f64)).collect();
    assert_eq!(values(&t.pages[0].items[0]), hours);
    assert_eq!(t.utc_offset_ms, zone.0);
    let labels = hour_labels(day_d(), &t.rows);
    assert_eq!([&labels[0], &labels[23]], ["0 時", "23 時"]);
    let t = monthly_at(&e, &zone, monthly_id, 2026, 12).await.unwrap();
    assert_eq!(values(&t.pages[0].items[0])[..2], [Some(11.5), Some(-2.0)]);
    e.f.pool.close().await;
}

/// ずれが 30 分だけ変わる地域（+10:30 ⇔ +11:00、ローカル 2:00 で切り替え）の 0 時始まり。
/// 切り替えより後の行は端数の時刻になり、注記の見出しは全部の行が `HH:MM`。
#[tokio::test]
async fn a_half_hour_daylight_saving_shows_minutes_in_every_row() {
    let e = env().await;
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    let d = day_d();
    let midnight = d.to_days_since_epoch() * DAY_MS;
    let (standard, summer) = (10 * H + HALF, 11 * H);
    // (切り替えの瞬間, 前後のずれ, 行数, 日の長さ, 最初の 4 行)。
    for (at, before_ms, after_ms, count, length, head) in [
        (
            midnight - DAY_MS + 15 * H + HALF,
            standard,
            summer,
            24,
            23 * H + HALF,
            ["00:00", "01:00", "02:30", "03:30"],
        ),
        (
            midnight - DAY_MS + 15 * H,
            summer,
            standard,
            25,
            24 * H + HALF,
            ["00:00", "01:00", "01:30", "02:30"],
        ),
    ] {
        let zone = OneSwitch {
            at_utc_ms: at,
            before_ms,
            after_ms,
        };
        let t = e.compute(&zone, id, d, i64::MAX).await.unwrap();
        assert_eq!(
            (t.from_ms, t.to_ms - t.from_ms),
            (midnight - before_ms, length)
        );
        let rows = hour_bounds(&t);
        assert_eq!(rows.len(), count);
        for (i, &(start, end)) in rows.iter().enumerate() {
            assert_eq!(start, t.from_ms + i as i64 * H);
            assert_eq!(end - start, if i + 1 == count { HALF } else { H });
        }
        let times: Vec<&str> = t.rows.iter().map(|r| r.local_time.as_str()).collect();
        assert_eq!(times[..4], head);
        assert_eq!(times[count - 1], "23:30");
        assert_eq!(hour_labels(d, &t.rows), times);
    }
    e.f.pool.close().await;
}

/// 23 時台が飛ぶ日に 23:59 → 00:00 へ変えると、次の始まりの方が早くなる。負の長さの行を作らない。
#[tokio::test]
async fn a_day_without_length_is_refused() {
    let e = env().await;
    let d = day_d();
    let zone = OneSwitch {
        at_utc_ms: utc_ms(d, 23),
        before_ms: 0,
        after_ms: H,
    };
    set_day_starts(&e.f.pool, &[("2026-12-01", 1439), ("2026-12-02", 0)]).await;
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    match e.compute(&zone, id, d, i64::MAX).await.unwrap_err() {
        ReportComputeError::Request(BantoError::Validation { field_errors }) => {
            assert_eq!(field_errors[0].message, EMPTY_DAY_MESSAGE);
        }
        other => panic!("{other:?}"),
    }
    e.f.pool.close().await;
}

/// 壊れた設定は 00:00 の表にせず誤りにする。
#[tokio::test]
async fn a_broken_setting_fails_the_report() {
    let e = env().await;
    let id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    sqlx::query("DELETE FROM report_day_start_version")
        .execute(&e.f.pool)
        .await
        .unwrap();
    let err = e.compute(&ZONE, id, day_d(), i64::MAX).await.unwrap_err();
    assert!(matches!(err, ReportComputeError::Unavailable(_)), "{err:?}");
    e.f.pool.close().await;
}

/// 元の確認は、期間に掛かる元の日付の全部。08:30 始まりでは翌日の元も締めてから「締め済み」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sources_are_sealed_only_after_the_following_day_is_closed() {
    let e = env().await;
    let d = day_d();
    let l0 = l0_of(d);
    fill(&e, dates(d, 2), &dense()).await;
    let id = e.report(four_items(&e)).await;
    let report = ReportService::new(e.f.pool.clone()).get(id).await.unwrap();
    let query = e.query();
    let days = || async {
        let c = completion(&e.f.pool, &query, &ZONE, &report, "2026-12-01", i64::MAX);
        c.await.unwrap().days
    };
    let sealed = |now| {
        let e = &e;
        async move { e.compute(&ZONE, id, d, now).await.unwrap().sources_sealed }
    };
    assert_eq!(days().await, ["20261201"]);
    assert!(!sealed(i64::MAX).await, "締める前");
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    assert_eq!(days().await, ["20261201", "20261202"]);

    // 翌日 1 時: D の元だけを締める。
    e.close_at(l0 + 25 * H).await;
    assert!(!sealed(i64::MAX).await, "翌日の元が締まっていない");
    set_day_starts(&e.f.pool, &[]).await;
    assert!(sealed(i64::MAX).await, "0 時始まりは D の元だけ");
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    e.close_at(l0 + 49 * H).await;
    let to = l0 + DAY_MS + OPEN;
    assert!(sealed(to).await);
    assert!(!sealed(to - 1).await, "期間が終わっていない");
    // D+1 日の日報は D+2 日の元が無い。
    let t = e
        .compute(&ZONE, id, LocalDate::new(2026, 12, 2), i64::MAX)
        .await
        .unwrap();
    assert!(!t.sources_sealed);
    e.f.pool.close().await;
}

/// 年報の完成の判定も、日の区切りは同じ 1 日の始まり。8:00 だけに記録がある日は記録なしで、
/// その値は前の日のもの。元の日付は年度の翌日まで見る。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_days_of_a_year_use_the_same_day_start() {
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let items = vec![item(e.f.numeric, "average", None)];
    let id = period_report(&e, "yearly", Some(4), items).await;
    let report = ReportService::new(e.f.pool.clone()).get(id).await.unwrap();
    fill(&e, dates(day_d(), 1), &[8 * H]).await;
    let c = completion(&e.f.pool, &e.query(), &ZONE, &report, "2026", i64::MAX)
        .await
        .unwrap();
    assert!(!c.unusable);
    let text = c.missing_fields.concat();
    assert!(!text.contains("2026-11-30"), "{text}");
    assert!(text.contains("2026-12-01"), "{text}");
    assert_eq!(c.days.len(), 366);
    assert_eq!([&c.days[0], &c.days[365]], ["20260401", "20270401"]);
    e.f.pool.close().await;
}
