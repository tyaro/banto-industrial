use super::*;
use crate::reports::finals::storage::FinalKey;
use calamine::{Data, Reader, Xlsx};
use serde_json::json;
use std::io::{Cursor, Read};

fn snapshot() -> FinalSnapshot {
    let mut item = json!({"tagId":8,"tagName":"T-101","heading":"=1+1","aggregation":"average","unit":"℃","decimals":2,
        "cells":[{"state":"partial","value":12.345},{"state":"noRecord","value":null}],
        "tail":{"max":{"value":12.345,"outOfRange":false,"incomplete":true},"min":null,"avg":null,
        "sum":{"value":null,"outOfRange":true,"incomplete":false}}});
    let mut duration = item.clone();
    duration["aggregation"] = json!("on_time");
    duration["heading"] = json!("運転");
    duration["cells"][0] = json!({"state":"ok","value":3600000});
    duration["tail"]["max"] = json!({"value":90000000,"outOfRange":false,"incomplete":false});
    let first = json!({"heading":"A/B","items":[item,duration]});
    item.as_object_mut().unwrap().remove("tagName");
    item["aggregation"] = json!("integral");
    let second = json!({"heading":"a:b","items":[item]});
    FinalSnapshot {
        key: FinalKey {
            report_id: 1,
            kind: "daily".into(),
            period: "2026-11-01".into(),
        },
        revision: 2,
        definition_revision: 1,
        definition: json!({}),
        table: json!({"title":"設備稼働","stampLabels":["担当","承認"],"pages":[first,second],
        "rows":[{"localHour":1},{"localHour":1}],"notes":[{"page":0,"message":"温度の記録の割合 87%"}]}),
        sources: Default::default(),
        from_ms: 0,
        to_ms: 0,
        utc_offset_ms: 0,
        created_at_ms: 0,
        actor: String::new(),
        reason: None,
        automatic: true,
        missing: true,
        xlsx_filename: None,
        xlsx_error: None,
        changed_at_ms: None,
        changes: vec![],
        day_start_version: None,
    }
}

fn xml(bytes: &[u8], path: &str) -> String {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut text = String::new();
    zip.by_name(path)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[test]
fn workbook_preserves_frozen_numbers_stamps_notes_and_print_settings() {
    let bytes = render(&snapshot()).unwrap();
    let mut book = Xlsx::new(Cursor::new(&bytes)).unwrap();
    assert_eq!(book.sheet_names(), ["A_B", "a_b (2)"]);
    let page = book.worksheet_range("A_B").unwrap();
    assert_eq!(page[(0, 0)], Data::String("設備稼働".into()));
    assert!(page[(1, 0)]
        .to_string()
        .contains("2026-11-01（日）　完成版 2　1/2"));
    assert_eq!(page[(2, 5)].to_string(), "担当");
    assert_eq!(page[(2, 6)].to_string(), "承認");
    assert_eq!(page[(4, 1)].to_string(), "T-101");
    assert_eq!(page[(5, 1)], Data::String("=1+1".into()));
    assert_eq!(page[(6, 1)].to_string(), "℃");
    assert_eq!(page[(7, 1)].to_string(), "平均");
    assert_eq!(page[(8, 0)].to_string(), "1 時（1 回目）");
    assert_eq!(page[(9, 0)].to_string(), "1 時（2 回目）");
    assert_eq!(page[(8, 1)], Data::Float(12.345));
    assert_eq!(page[(9, 1)], Data::Empty);
    assert_eq!(page[(10, 1)], Data::Float(12.345));
    assert_eq!(page[(11, 1)].to_string(), "—");
    assert_eq!(page[(13, 1)].to_string(), "計算の範囲外");
    assert_eq!(page[(15, 0)].to_string(), "温度の記録の割合 87%");
    for (row, hours) in [(8, 1.), (10, 25.)] {
        let days = match &page[(row, 4)] {
            Data::DateTime(d) => d.as_f64(),
            Data::Float(n) => *n,
            other => panic!("時間が数値ではありません {other:?}"),
        };
        assert!((days * 24. - hours).abs() < 1e-10);
    }
    let other = book.worksheet_range("a_b (2)").unwrap();
    assert_eq!(other[(4, 1)].to_string(), "ID 8");
    assert_eq!(other[(7, 1)].to_string(), "積算");
    assert_eq!(other.height(), 15);
    let styles = xml(&bytes, "xl/styles.xml");
    assert!(styles.contains("[h]:mm"));
    assert!(styles.contains("0.00&quot;＊&quot;"));
    let sheet = xml(&bytes, "xl/worksheets/sheet1.xml");
    for attr in [
        "paperSize=\"9\"",
        "orientation=\"landscape\"",
        "fitToPage=\"1\"",
    ] {
        assert!(sheet.contains(attr), "{attr}");
    }
    assert!(!sheet.contains("<f>"));
    let workbook = xml(&bytes, "xl/workbook.xml");
    assert!(workbook.contains("_xlnm.Print_Titles"));
    assert!(workbook.contains("$5:$8"));
}

#[test]
fn monthly_and_yearly_headers_use_the_saved_local_calendar() {
    let mut s = snapshot();
    for (kind, period, rows, label, caption) in [
        (
            "monthly",
            "2024-02",
            json!([{"date":"2024-02-28","weekday":3},{"date":"2024-02-29","weekday":4}]),
            "2024-02-29（木）",
            "月報　2024-02",
        ),
        (
            "yearly",
            "2025",
            json!([{"year":2025,"month":12},{"year":2026,"month":1}]),
            "2026年1月",
            "年報　2025年度",
        ),
    ] {
        s.key.kind = kind.into();
        s.key.period = period.into();
        s.table["rows"] = rows;
        let mut book = Xlsx::new(Cursor::new(render(&s).unwrap())).unwrap();
        let page = book.worksheet_range("A_B").unwrap();
        assert!(page[(1, 0)].to_string().contains(caption));
        assert_eq!(page[(9, 0)].to_string(), label);
    }
}

/// 日報の行。`(localHour, localTime, 翌日か)`。
fn daily(rows: &[(u32, &str, bool)]) -> Vec<String> {
    let rows: Vec<_> = rows
        .iter()
        .map(|&(hour, time, next)| {
            let date = if next { "2026-11-02" } else { "2026-11-01" };
            json!({"startMs":0,"endMs":0,"localHour":hour,"localTime":time,"localDate":date})
        })
        .collect();
    labels(json!(rows)).unwrap()
}

fn labels(rows: serde_json::Value) -> Result<Vec<String>, String> {
    row_labels(&Vec::<Head>::deserialize(&rows).unwrap())
}

#[test]
fn daily_headers_on_the_hour_keep_the_old_wording() {
    // 固定 +5:30 の 0 時始まり。
    let times: Vec<String> = (0..24).map(|h| format!("{h:02}:00")).collect();
    let rows: Vec<_> = (0..24)
        .map(|h| (h, times[h as usize].as_str(), false))
        .collect();
    let want: Vec<String> = (0..24).map(|h| format!("{h} 時")).collect();
    assert_eq!(daily(&rows), want);
    assert_eq!(
        daily(&[(23, "23:00", false), (0, "00:00", true)]),
        ["23 時", "翌 0 時"]
    );
    // localTime の無い古い表。
    assert_eq!(
        labels(json!([{"localHour":0},{"localHour":1},{"localHour":1},{"localHour":2}])).unwrap(),
        ["0 時", "1 時（1 回目）", "1 時（2 回目）", "2 時"]
    );
}

#[test]
fn daily_headers_show_minutes_when_any_row_is_off_the_hour() {
    // 30 分の夏時間の開始日と終了日。
    assert_eq!(
        daily(&[
            (0, "00:00", false),
            (1, "01:00", false),
            (2, "02:30", false)
        ]),
        ["00:00", "01:00", "02:30"]
    );
    assert_eq!(
        daily(&[
            (0, "00:00", false),
            (1, "01:00", false),
            (1, "01:30", false)
        ]),
        ["00:00", "01:00", "01:30"]
    );
    // 08:30 始まり。08:30 と翌 08:30 は別の見出し。
    assert_eq!(
        daily(&[(8, "08:30", false), (0, "00:30", true), (8, "08:30", true)]),
        ["08:30", "翌 00:30", "翌 08:30"]
    );
    assert_eq!(
        daily(&[
            (1, "01:30", false),
            (1, "01:30", false),
            (2, "02:30", false)
        ]),
        ["01:30（1 回目）", "01:30（2 回目）", "02:30"]
    );
}

#[test]
fn a_damaged_row_time_is_refused() {
    for time in ["", "8:30", "24:00", "08:60", "+8:30", "08-30"] {
        assert_eq!(
            labels(json!([{"localHour":8,"localTime":time}])).unwrap_err(),
            "時刻が不正です。",
            "{time}"
        );
    }
    assert!(labels(json!([{"localHour":24}])).is_err());
}

#[test]
fn incomplete_or_damaged_tables_are_not_published() {
    let mut s = snapshot();
    s.table["pages"][0]["items"][0]["cells"][0]["state"] = json!("pending");
    assert!(render(&s).is_err());
    s.table["pages"][0]["items"][0]["cells"] = json!([]);
    assert!(render(&s).is_err());
}

#[test]
fn sheet_names_are_bounded_unique_and_safe() {
    let mut names = HashSet::new();
    assert_eq!(sheet_name(None, 1, &mut names), "1");
    assert_eq!(sheet_name(Some("History"), 2, &mut names), "History (2)");
    assert_eq!(sheet_name(Some("'a*'"), 3, &mut names), "_a__");
    for _ in 0..10 {
        let name = sheet_name(Some(&"🌱".repeat(30)), 4, &mut names);
        assert!(name.encode_utf16().count() <= 31);
    }
    assert_eq!(names.len(), 13);
}

/// 1 日の始まりを変える日の長い日報。行が増えても 1 ページに収める設定のまま、最後の行まで刷る。
#[test]
fn a_long_day_fits_on_one_page_and_longer_tables_are_refused() {
    let table = |kind: &str, n: usize| {
        let mut s = snapshot();
        s.key.kind = kind.into();
        if kind == "monthly" {
            s.key.period = "2026-11".into();
        }
        s.table["rows"] = (0..n)
            .map(|i| match kind {
                "monthly" => json!({"date":"2026-11-01","weekday":0}),
                _ => json!({"localHour":i % 24,"localTime":format!("{:02}:30", i % 24),
                    "localDate":format!("2026-11-{:02}", 1 + i / 24)}),
            })
            .collect();
        let cells: Vec<_> = (0..n).map(|_| json!({"state":"ok","value":1.0})).collect();
        for page in s.table["pages"].as_array_mut().unwrap() {
            for item in page["items"].as_array_mut().unwrap() {
                item["cells"] = json!(cells);
            }
        }
        render(&s)
    };
    let bytes = table("daily", MAX_DAILY_ROWS).unwrap();
    let sheet = xml(&bytes, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains("fitToPage=\"1\""));
    assert!(!sheet.contains("fitToHeight"), "高さも 1 ページ（既定値）");
    // 見出し 8 行・本体 50 行・末尾 4 行・注記 2 行。
    assert!(xml(&bytes, "xl/workbook.xml").contains("$A$1:$G$64"));
    let refused = "完成版のページまたは行数が不正です。";
    assert_eq!(table("daily", MAX_DAILY_ROWS + 1).unwrap_err(), refused);
    assert!(table("monthly", 31).is_ok());
    assert_eq!(table("monthly", 32).unwrap_err(), refused);
}

fn with_period(start: &str, end: &str) -> FinalSnapshot {
    let mut s = snapshot();
    s.table["periodStart"] = json!(start);
    s.table["periodEnd"] = json!(end);
    s
}

/// 始まりも終わりも 00:00 の期間は、欄の無い古い完成版と同じ出力（行・セル・書式・印刷の設定）。
#[test]
fn a_midnight_period_leaves_the_workbook_unchanged() {
    let old = render(&snapshot()).unwrap();
    let new = render(&with_period("2026-11-01 00:00", "2026-11-02 00:00")).unwrap();
    for path in [
        "xl/workbook.xml",
        "xl/styles.xml",
        "xl/sharedStrings.xml",
        "xl/worksheets/sheet1.xml",
        "xl/worksheets/sheet2.xml",
    ] {
        assert_eq!(xml(&old, path), xml(&new, path), "{path}");
    }
}

/// 期間は表題のすぐ下の行。下の行は 1 行ずつずれ、繰り返し行と印刷範囲も追う。
#[test]
fn the_period_sits_under_the_title_and_shifts_the_rest_by_one_row() {
    let plain = render(&snapshot()).unwrap();
    let mut plain_book = Xlsx::new(Cursor::new(&plain)).unwrap();
    // 片方だけが 00:00 でも出す。
    for (start, end) in [
        ("2026-11-01 08:30", "2026-11-02 08:30"),
        ("2026-11-01 00:00", "2026-11-02 08:30"),
        ("2026-11-01 08:30", "2026-11-02 00:00"),
    ] {
        let bytes = render(&with_period(start, end)).unwrap();
        let mut book = Xlsx::new(Cursor::new(&bytes)).unwrap();
        for name in ["A_B", "a_b (2)"] {
            let before = plain_book.worksheet_range(name).unwrap();
            let after = book.worksheet_range(name).unwrap();
            assert_eq!(after.height(), before.height() + 1);
            assert_eq!(after.width(), before.width());
            assert_eq!(after[(0, 0)], before[(0, 0)]);
            assert_eq!(after[(1, 0)].to_string(), format!("{start} 〜 {end}"));
            for row in 1..before.height() {
                for col in 0..before.width() {
                    assert_eq!(after[(row + 1, col)], before[(row, col)], "{row},{col}");
                }
            }
        }
        let workbook = xml(&bytes, "xl/workbook.xml");
        assert!(workbook.contains("$6:$9"), "{workbook}");
        assert!(workbook.contains("$A$1:$G$17"), "{workbook}");
        let sheet = xml(&bytes, "xl/worksheets/sheet1.xml");
        // 期間の行は全幅の結合。押印欄の高い行も 1 行下がる。
        assert!(sheet.contains("<mergeCell ref=\"A2:G2\"/>"), "{sheet}");
        let tall = "<row r=\"5\" spans=\"1:7\" ht=\"32.25\"";
        assert!(sheet.contains(tall), "{sheet}");
        assert!(!sheet.contains("<f>"));
    }
}

/// 「1 だった時間」は整数の秒にしてから日数で書く。端数のままだと Excel の [h]:mm が誤る。
#[test]
fn on_time_cells_are_written_as_whole_seconds() {
    // (元の値 ms, 書く秒)
    let cases = [
        (352_799_500.0, 352_800.0),
        (25_199_500.0, 25_200.0),
        (1_379_500.0, 1_380.0),
        (1_379_000.0, 1_379.0),
        // 端数つきの平均。
        (25_199_499.75, 25_199.0),
    ];
    let mut s = snapshot();
    s.table["rows"] = json!(vec![json!({"localHour":1}); cases.len()]);
    for page in s.table["pages"].as_array_mut().unwrap() {
        for item in page["items"].as_array_mut().unwrap() {
            // 1 件おきに「＊」の付く欄。
            item["cells"] = json!(cases
                .iter()
                .enumerate()
                .map(|(i, (ms, _))| {
                    json!({"state":if i % 2 == 0 { "ok" } else { "partial" },"value":ms})
                })
                .collect::<Vec<_>>());
        }
    }
    let tail =
        |ms: f64, incomplete: bool| json!({"value":ms,"outOfRange":false,"incomplete":incomplete});
    s.table["pages"][0]["items"][1]["tail"] = json!({
        "max":tail(352_799_500.0, false),"min":tail(1_379_500.0, true),
        "avg":tail(25_199_499.75, false),"sum":tail(25_199_500.0, true)});

    let bytes = render(&s).unwrap();
    let mut book = Xlsx::new(Cursor::new(&bytes)).unwrap();
    let page = book.worksheet_range("A_B").unwrap();
    let days = |row: usize| match &page[(row, 4)] {
        Data::DateTime(d) => d.as_f64(),
        Data::Float(n) => *n,
        other => panic!("時間が数値ではありません {other:?}"),
    };
    for (i, (ms, seconds)) in cases.iter().enumerate() {
        assert_eq!(days(8 + i), seconds / 86_400.0, "{ms}");
    }
    // 末尾の行（最大・最小・平均・合計）。
    let end = 8 + cases.len();
    for (i, seconds) in [352_800.0, 1_380.0, 25_199.0, 25_200.0].iter().enumerate() {
        assert_eq!(days(end + i), seconds / 86_400.0, "末尾 {i}");
    }
}
