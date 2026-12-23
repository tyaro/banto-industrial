//! 年報の日ごとの記録なし（`missing_days`）を、全部の日を本来の境で 1 度に読む判定と比べる（#1628）。

use super::*;
use crate::reports::test_support::set_day_starts;

const MIN: i64 = 60_000;
const OPEN: i64 = 8 * H + HALF;
const YEAR: i32 = 2026;

/// 速くする前の判定: 全部の日を本来の境で読む。
async fn all_days_at_their_bounds(
    session: &RowsSession<'_>,
    zone: &dyn LocalZone,
    starts: &DayStarts,
    report: &Report,
    reads: &[TagRead],
    dates: &[LocalDate],
) -> Result<Vec<Vec<String>>, ReportComputeError> {
    let ranges: Vec<_> = dates
        .iter()
        .map(|d| starts.day_bounds(zone, *d))
        .map(|(start_ms, end_ms)| RowRange { start_ms, end_ms })
        .collect();
    let read = checked_rows(session, reads, &ranges).await?;
    let mut fields = Vec::new();
    for item in report.pages.iter().flat_map(|p| &p.items) {
        let rows = read.get(&item.tag_id);
        let mut days = Vec::new();
        for (index, date) in dates.iter().enumerate() {
            if rows
                .and_then(|r| r.rows.get(index))
                .and_then(|r| r.rolled.as_ref())
                .and_then(|b| row_value(item, b))
                .is_none()
            {
                days.push(iso_date(*date));
            }
        }
        fields.push(days);
    }
    Ok(fields)
}

/// 平均・率・リングカウンタ・1 だった時間の年報（2026 年度、4 月始まり）。
async fn yearly_report(e: &Env) -> Report {
    let items = vec![
        item(e.f.numeric, "average", None),
        item(e.f.rate, "integral", Some("m3")),
        item(e.f.ring, "integral", Some("回")),
        item(e.f.bit, "on_time", Some("h")),
    ];
    let id = period_report(e, KIND_YEARLY, Some(4), items).await;
    ReportService::new(e.f.pool.clone()).get(id).await.unwrap()
}

fn year_dates(report: &Report) -> Vec<LocalDate> {
    calendar(report, &YEAR.to_string())
        .unwrap()
        .map(|d| LocalDate::from_epoch_ms(d * DAY_MS, 0))
        .collect()
}

/// 今の判定と前の判定を別々のセッションで計算し、結果も使った元も同じことを確かめて返す。
/// 完成の計算は 2 回しても、確認の番号の材料（表・元・記録なし）が同じ。
async fn missing(
    e: &Env,
    zone: &dyn LocalZone,
    report: &Report,
) -> Result<Vec<Vec<String>>, ReportComputeError> {
    let starts = load_starts(&e.f.pool).await.unwrap();
    let dates = year_dates(report);
    let query = e.query();
    let mut got = Vec::new();
    for fast in [true, false] {
        let session = query.rows_session();
        let (_, reads) =
            yearly_table(&e.f.pool, &session, zone, &starts, report, YEAR, i64::MAX).await?;
        let table_used = session.used_sources();
        let days = if fast {
            missing_days(&session, zone, &starts, report, &reads, &dates).await
        } else {
            all_days_at_their_bounds(&session, zone, &starts, report, &reads, &dates).await
        };
        assert_eq!(session.used_sources(), table_used, "元の記録は増えない");
        got.push((days.map_err(|e| e.to_string()), table_used));
    }
    let old = got.pop().unwrap();
    let new = got.pop().unwrap();
    assert_eq!(new, old);
    let days = match new.0 {
        Ok(days) => days,
        Err(message) => return Err(ReportComputeError::Unavailable(message)),
    };
    let mut ids = Vec::new();
    for _ in 0..2 {
        let c = completion(&e.f.pool, &query, zone, report, "2026", i64::MAX)
            .await
            .unwrap();
        ids.push(serde_json::to_string(&(&c.table, &c.used, &c.missing_fields)).unwrap());
    }
    assert_eq!(ids[0], ids[1]);
    Ok(days)
}

/// `at`（UTC）に 4 つのタグの値を書く。元のファイルはローカルの日ごと。
async fn write_at(e: &Env, zone: &dyn LocalZone, at: &[i64], types: [&str; 4]) {
    let f = &e.f;
    let mut by_day: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for &t in at {
        let day = (t + zone.offset_at_ms(t)).div_euclid(DAY_MS);
        by_day.entry(day).or_default().push(t);
    }
    for mut times in by_day.into_values() {
        times.sort_unstable();
        let rows: Vec<_> = times
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                // リングカウンタは毎回一周する。
                let ring = if i % 2 == 0 { 9_990.0 } else { 5.0 };
                let v = [i as f64, 2.0, ring, (i % 2) as f64];
                (e.group, t, v.map(Some).to_vec())
            })
            .collect();
        let config = gc(
            e.group,
            MIN as u32,
            vec![
                col(f.numeric, types[0], None),
                col(f.rate, types[1], None),
                col(f.ring, types[2], None),
                col(f.bit, types[3], None),
            ],
        );
        write(
            &e.data,
            times[0],
            zone.offset_at_ms(times[0]),
            vec![config],
            &rows,
        )
        .await;
    }
}

const TYPES: [&str; 4] = ["f32", "f32", "u16", "bit"];

/// 書いた時刻から、記録の無い日。
async fn days_without(e: &Env, zone: &dyn LocalZone, report: &Report, at: &[i64]) -> Vec<String> {
    let starts = load_starts(&e.f.pool).await.unwrap();
    year_dates(report)
        .into_iter()
        .filter(|d| {
            let (from, to) = starts.day_bounds(zone, *d);
            !at.iter().any(|t| (from..to).contains(t))
        })
        .map(iso_date)
        .collect()
}

fn at(month: u32, day: u32, offset: i64) -> i64 {
    let year = if month < 4 { YEAR + 1 } else { YEAR };
    l0_of(LocalDate::new(year, month, day)) + offset
}

/// 境の 1 時間だけに記録がある日をいろいろ混ぜる。設定の変更の境目（短い日・長い日・正時の行が
/// 1 つも入らない 1 分の日）も。締める前・締めた後・SQLite を消した後で同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_days_match_a_read_at_the_real_bounds() {
    let zone = FixedZone(JST);
    let e = env().await;
    let report = yearly_report(&e).await;
    let last = OPEN - 1_000;
    let times = [
        // 年度の始まりの直前（外）と直後。
        at(4, 1, 8 * H),
        at(4, 1, OPEN),
        // 日の中ほど。
        at(4, 10, 12 * H),
        // 始まりの直後だけ。
        at(4, 20, OPEN),
        at(4, 20, 9 * H - 1_000),
        // 終わりの直前だけ（4 月 25 日のもの）。
        at(4, 26, 8 * H),
        at(4, 26, last),
        // 両端だけ。
        at(5, 5, OPEN + MIN),
        at(5, 6, last),
        // 同じ 1 時間に両方の日の値。
        at(5, 11, last),
        at(5, 11, OPEN),
        // 正時ちょうど。
        at(5, 20, 9 * H),
        at(5, 25, 8 * H),
        // 設定を変える日の前後（下の 3 つ目の設定では 6 月 30 日が 1 分だけの日）。
        at(6, 30, 23 * H + 59 * MIN),
        at(7, 1, 0),
        at(7, 10, 20 * MIN),
        at(9, 30, 23 * H),
        at(10, 1, 8 * H + MIN),
        at(10, 1, OPEN),
        // 年度の終わりの直前と直後（外）。
        at(4, 1, 0) + 365 * DAY_MS + last,
        at(4, 1, 0) + 365 * DAY_MS + OPEN,
    ];
    write_at(&e, &zone, &times, TYPES).await;
    let settings: [&[(&str, i64)]; 5] = [
        &[],
        &[("2026-01-01", 510)],
        // 23:59 → 00:00（1 分の日）→ 08:30（32 時間 30 分の日）→ 00:00（15 時間 30 分の日）。
        &[
            ("2026-01-01", 1439),
            ("2026-07-01", 0),
            ("2026-10-01", 510),
            ("2026-12-01", 0),
        ],
        &[("2026-01-01", 510), ("2026-10-01", 0)],
        &[("2026-01-01", 480), ("2026-05-06", 510)],
    ];
    let mut before = Vec::new();
    for pass in ["締める前", "締めた後", "SQLite を消した後"] {
        for (i, setting) in settings.iter().enumerate() {
            set_day_starts(&e.f.pool, setting).await;
            let days = missing(&e, &zone, &report).await.unwrap();
            let expected = days_without(&e, &zone, &report, &times).await;
            assert!(!expected.is_empty() && expected.len() < 365);
            for days in &days {
                assert_eq!(*days, expected, "{pass} {setting:?}");
            }
            match before.get(i) {
                Some(before) => assert_eq!(*before, days, "{pass} {setting:?}"),
                None => before.push(days),
            }
        }
        match pass {
            "締める前" => e.close_at(at(4, 1, 0) + 370 * DAY_MS).await,
            "締めた後" => e.remove_sqlite(),
            _ => {}
        }
    }
    e.f.pool.close().await;
}

/// リングカウンタの前の値（31 日前ちょうど・それより前・無し）は、記録のあるなしを変えない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_previous_ring_value_does_not_change_the_missing_days() {
    let zone = FixedZone(JST);
    let from = at(4, 1, OPEN);
    let year = [from + 5 * MIN, from + DAY_MS - MIN, at(6, 1, 8 * H)];
    for prev in [
        Some(from - PREV_LOOKBACK_MS),
        Some(from - PREV_LOOKBACK_MS - 1_000),
        Some(from - MIN),
        None,
    ] {
        let e = env().await;
        set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
        let report = yearly_report(&e).await;
        let times: Vec<i64> = prev.into_iter().chain(year).collect();
        write_at(&e, &zone, &times, TYPES).await;
        let days = missing(&e, &zone, &report).await.unwrap();
        let expected = days_without(&e, &zone, &report, &times).await;
        assert_eq!(expected.len(), 363);
        assert_eq!(days, vec![expected; 4], "{prev:?}");
        e.f.pool.close().await;
    }
}

/// 夏時間の切り替え、+5:30 の地域（境が UTC の 30 分）、1 日の両端が同じ UTC の 1 時間に入る日。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_days_follow_the_zone() {
    let india = FixedZone(5 * H + HALF);
    // 2027-03-14 の始まりと 2026-11-01 の終わり。年度の中の両方の切り替え。
    let spring = OneSwitch {
        at_utc_ms: utc_ms(LocalDate::new(2027, 3, 14), 7),
        ..spring()
    };
    type Case<'a> = (&'a dyn LocalZone, &'a [(&'a str, i64)], LocalDate);
    let cases: [Case<'_>; 6] = [
        (&spring, &[("2026-01-01", 150)], LocalDate::new(2027, 3, 14)),
        (&fall(), &[("2026-01-01", 90)], LocalDate::new(2026, 11, 1)),
        (&fall(), &[("2026-01-01", 510)], LocalDate::new(2026, 11, 1)),
        (&india, &[], LocalDate::new(2026, 8, 1)),
        (&india, &[("2026-01-01", 510)], LocalDate::new(2026, 8, 1)),
        // 23:45 → 00:15。前の日は 30 分だけで、始まりも終わりも UTC 18 時台。
        (
            &india,
            &[("2026-01-01", 1425), ("2026-08-02", 15)],
            LocalDate::new(2026, 8, 1),
        ),
    ];
    for (i, (zone, setting, date)) in cases.into_iter().enumerate() {
        for points in 0..4 {
            let e = env().await;
            set_day_starts(&e.f.pool, setting).await;
            let report = yearly_report(&e).await;
            let starts = load_starts(&e.f.pool).await.unwrap();
            let (from, to) = starts.day_bounds(zone, date);
            let times = match points {
                0 => vec![from, to - 1_000],
                1 => vec![from - 1_000, to],
                2 => vec![to - 1_000],
                _ => vec![from - 1_000, from + MIN],
            };
            write_at(&e, zone, &times, TYPES).await;
            let days = missing(&e, zone, &report).await.unwrap();
            let expected = days_without(&e, zone, &report, &times).await;
            assert_eq!(expected.contains(&iso_date(date)), points == 1);
            assert_eq!(days, vec![expected; 4], "{i} {points}");
            e.f.pool.close().await;
        }
    }
}

/// 端数の時間に型の合わない値しか無い日は、記録があっても値は求まらない。日の中の値も同じ。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_of_another_type_do_not_fill_a_day() {
    let zone = FixedZone(JST);
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let report = yearly_report(&e).await;
    let swapped = ["bit", "bit", "bit", "u16"];
    write_at(&e, &zone, &[at(5, 1, OPEN), at(5, 3, 12 * H)], swapped).await;
    write_at(&e, &zone, &[at(5, 1, 8 * H), at(5, 5, OPEN)], TYPES).await;
    let days = missing(&e, &zone, &report).await.unwrap();
    for days in &days {
        let has = |d: &str| !days.contains(&d.to_string());
        assert!(has("2026-04-30") && has("2026-05-05"));
        assert!(!has("2026-05-01") && !has("2026-05-03"));
        assert_eq!(days.len(), 363);
    }
    e.f.pool.close().await;
}

/// 移したタグと、時計が戻って時刻の重なる元（境の 1 時間の中で重なる）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_moved_tag_and_overlapping_sources_give_the_same_missing_days() {
    let zone = FixedZone(JST);
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let report = yearly_report(&e).await;
    let tag = e.f.numeric;
    let g2 = e.new_group(60_000).await;
    let early = at(5, 1, 8 * H + 20 * MIN);
    let late = at(5, 1, 8 * H + 40 * MIN);
    let point = |g: i64, t: i64, v: Option<f64>| (g, t, vec![v]);
    let config = |g: i64| vec![gc(g, MIN as u32, vec![col(tag, "f32", None)])];
    let l0 = at(5, 1, 0);
    let rows = [
        point(e.group, early, Some(1.0)),
        point(e.group, late, Some(2.0)),
    ];
    write(&e.data, l0, JST, config(e.group), &rows).await;
    // 同じグループの後の元が NULL で上書きする（5 月 1 日の値が消える）。
    let rows = [
        point(e.group, early + MIN, Some(3.0)),
        point(e.group, late, None),
    ];
    write(&e.data, l0 + H, JST, config(e.group), &rows).await;
    let days = missing(&e, &zone, &report).await.unwrap();
    assert!(days[0].contains(&"2026-05-01".to_string()));
    assert!(!days[0].contains(&"2026-04-30".to_string()));
    // 移した先のグループの、同じ時刻の値。
    e.move_tag(tag, g2).await;
    let rows = [point(g2, late, Some(4.0))];
    write(&e.data, l0 + 2 * H, JST, config(g2), &rows).await;
    let open = missing(&e, &zone, &report).await.unwrap();
    assert!(!open[0].contains(&"2026-05-01".to_string()));
    e.close_at(l0 + 400 * DAY_MS).await;
    e.remove_sqlite();
    assert_eq!(missing(&e, &zone, &report).await.unwrap(), open);
    e.f.pool.close().await;
}

/// 日の区間で和があふれる値は、前と同じく誤り（境の 1 時間を除いた値だけで「ある」としない）。
/// 打ち消し合って日の和があふれない日は、前と同じく値がある。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_that_overflow_only_in_a_whole_day_fail_as_before() {
    let zone = FixedZone(JST);
    for (values, fails) in [
        // 5 月 1 日・5 月 2 日の中・5 月 2 日の終わりの直前。月の和は途中であふれない。
        ([-1e308, 1.5e308, 1e308], true),
        ([-1e308, 1e308, 1e307], false),
    ] {
        let e = env().await;
        set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
        let report = yearly_report(&e).await;
        let times = [at(5, 1, 12 * H), at(5, 2, 12 * H), at(5, 3, 8 * H)];
        for (t, v) in times.into_iter().zip(values) {
            let config = vec![gc(e.group, MIN as u32, vec![col(e.f.numeric, "f64", None)])];
            write(&e.data, t, JST, config, &[(e.group, t, vec![Some(v)])]).await;
        }
        let got = missing(&e, &zone, &report).await;
        assert_eq!(got.is_err(), fails, "{got:?}");
        if let Ok(days) = got {
            assert_eq!(days[0].len(), 363);
        }
        e.f.pool.close().await;
    }
}

#[test]
fn rows_are_cut_at_the_hours_around_each_bound() {
    let days = |bounds: &[i64]| -> Vec<RowRange> {
        bounds
            .windows(2)
            .map(|w| RowRange {
                start_ms: w[0],
                end_ms: w[1],
            })
            .collect()
    };
    let whole = days(&[0, 24 * H, 47 * H]);
    assert_eq!(hour_rows(&whole), whole);
    assert_eq!(
        hour_rows(&days(&[OPEN, 24 * H + OPEN, 48 * H + OPEN])),
        days(&[OPEN, 9 * H, 32 * H, 33 * H, 56 * H, 48 * H + OPEN])
    );
    // 始まりも終わりも同じ 1 時間に入る日。
    assert_eq!(
        hour_rows(&days(&[0, 5 * H + 15 * MIN, 5 * H + 45 * MIN, 9 * H])),
        days(&[0, 5 * H, 6 * H, 9 * H])
    );
    assert!(hour_rows(&[]).is_empty());
}

/// 2 段目の、元の日付が `date`（`YYYYMMDD`）で名前が `suffix` を含むファイル。1 つだけ。
fn archived(e: &Env, date: &str, suffix: &str) -> PathBuf {
    let mut found = Vec::new();
    let mut stack = vec![e.data.join(banto_historian::archive::ARCHIVE_DIR)];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(&path).unwrap() {
            let p = entry.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if p.is_dir() {
                stack.push(p);
            } else if name.starts_with(date) && name.contains(suffix) {
                found.push(p);
            }
        }
    }
    assert_eq!(found.len(), 1, "{date} {suffix}: {found:?}");
    found.pop().unwrap()
}

/// 1 分の集計の中ほどの 1 バイトを反転する（大きさは同じ）。
fn flipped(original: &[u8]) -> Vec<u8> {
    let mut bytes = original.to_vec();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    bytes
}

/// 年報の完成の結果（確認の番号の材料）。毎回新しい `TsQuery` で読む。
async fn completed(
    e: &Env,
    zone: &dyn LocalZone,
    report: &Report,
) -> Result<String, ReportComputeError> {
    let c = completion(&e.f.pool, &e.query(), zone, report, "2026", i64::MAX).await?;
    Ok(serde_json::to_string(&(&c.table, &c.used, &c.missing_fields)).unwrap())
}

/// 判定に要らない日の 1 分の集計が壊れていても完成は止まらず、要る所（境の 1 時間の読み直し、
/// 月の境）の 1 分の集計や印が壊れていれば誤り。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_damage_where_the_judgment_reads_stops_completion() {
    let zone = FixedZone(JST);
    let e = env().await;
    set_day_starts(&e.f.pool, &[("2026-01-01", 510)]).await;
    let report = yearly_report(&e).await;
    let daily_id = e.report(vec![item(e.f.numeric, "average", None)]).await;
    let times = [
        // 月の境の 1 時間（月の行の端）。
        at(5, 1, 8 * H + 45 * MIN),
        // 日の中ほどだけ。
        at(5, 10, 12 * H),
        // 境の 1 時間だけ。
        at(6, 10, 8 * H + 45 * MIN),
    ];
    write_at(&e, &zone, &times, TYPES).await;
    e.close_at(at(4, 1, 0) + 370 * DAY_MS).await;
    e.remove_sqlite();
    let before = completed(&e, &zone, &report).await.unwrap();
    let date = LocalDate::new(YEAR, 5, 10);
    e.compute(&zone, daily_id, date, i64::MAX).await.unwrap();

    let yearly_only = || async {
        let query = e.query();
        yearly(&e.f.pool, &query, &zone, report.id, YEAR, i64::MAX).await
    };
    // (元の日付, ファイル, 表だけの計算も誤るか, 完成が誤るか)
    let cases = [
        ("20260510", ".agg1m.", false, false),
        ("20260610", ".agg1m.", false, true),
        ("20260501", ".agg1m.", true, true),
        ("20260510", ".manifest.json", true, true),
    ];
    for (day, suffix, table_fails, fails) in cases {
        let path = archived(&e, day, suffix);
        let original = std::fs::read(&path).unwrap();
        let broken = if suffix == ".agg1m." {
            flipped(&original)
        } else {
            b"{ broken".to_vec()
        };
        std::fs::write(&path, broken).unwrap();

        let table = yearly_only().await;
        assert_eq!(table.is_err(), table_fails, "{day} {suffix}: {table:?}");
        match completed(&e, &zone, &report).await {
            Ok(after) => {
                assert!(!fails, "{day} {suffix}: 完成が成り立った");
                assert_eq!(after, before, "{day} {suffix}");
                // 同じ元を 1 分の集計で読む日報は誤り。
                let err = e
                    .compute(&zone, daily_id, date, i64::MAX)
                    .await
                    .unwrap_err();
                assert!(matches!(err, ReportComputeError::Unreadable(_)), "{err:?}");
            }
            Err(err) => {
                assert!(fails, "{day} {suffix}: {err:?}");
                assert!(
                    matches!(err, ReportComputeError::Unreadable(_)),
                    "{day} {suffix}: {err:?}"
                );
            }
        }

        std::fs::write(&path, original).unwrap();
        assert_eq!(completed(&e, &zone, &report).await.unwrap(), before);
    }
    e.f.pool.close().await;
}
