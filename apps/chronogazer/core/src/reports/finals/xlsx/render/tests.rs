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
