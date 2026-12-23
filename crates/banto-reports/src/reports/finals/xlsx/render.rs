//! 保存した表だけを使う。タグの変更や再集計で旧版の中身を変えない。
use crate::reports::finals::storage::FinalSnapshot;
use crate::reports::{
    compute::parse_report_date, KIND_DAILY, KIND_MONTHLY, KIND_YEARLY, MAX_DECIMALS,
    MAX_ITEMS_PER_PAGE, MAX_ITEMS_PER_REPORT, MAX_STAMP_LABELS,
};
use rust_xlsxwriter::{Format, FormatAlign, FormatBorder, Workbook, Worksheet, XlsxError};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

#[cfg(test)]
mod tests;

// 完成版の保存形式のうち出力する欄だけを読む。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Table {
    title: String,
    // 古い完成版には無い。
    period_start: Option<String>,
    period_end: Option<String>,
    stamp_labels: Vec<String>,
    rows: Vec<Head>,
    pages: Vec<Page>,
    notes: Vec<Note>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Head {
    Hour {
        #[serde(rename = "localHour")]
        hour: u32,
        // 古い完成版には無い。
        #[serde(rename = "localTime")]
        time: Option<String>,
        #[serde(rename = "localDate")]
        date: Option<String>,
    },
    Day {
        date: String,
        weekday: usize,
    },
    Month {
        year: i32,
        month: u32,
    },
}

#[derive(Deserialize)]
struct Page {
    heading: Option<String>,
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    tag_id: i64,
    tag_name: Option<String>,
    heading: String,
    unit: Option<String>,
    aggregation: String,
    decimals: Option<i64>,
    cells: Vec<Cell>,
    tail: Tail,
}

#[derive(Deserialize)]
struct Cell {
    value: Option<f64>,
    state: String,
}

#[derive(Deserialize)]
struct Tail {
    max: Option<Summary>,
    min: Option<Summary>,
    avg: Option<Summary>,
    sum: Option<Summary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    value: Option<f64>,
    incomplete: bool,
    out_of_range: bool,
}

#[derive(Deserialize)]
struct Note {
    page: usize,
    message: String,
}

const DAYS: [&str; 7] = ["日", "月", "火", "水", "木", "金", "土"];
const HEADER: u32 = 4;
const FIRST: u32 = HEADER + 4;
/// 日報の行数の上限。1 日の始まりを変える日は最大で 24 時間 + 23 時間 59 分になり、夏時間の終わりで
/// さらに延びる（今ある最大の幅は 2 時間）。合わせて 49 時間 59 分で、最後の短い行も 1 行。
const MAX_DAILY_ROWS: usize = 24 + 24 + 2;
const TOTALS: [&str; 4] = ["最大", "最小", "平均", "合計"];

fn max_rows(kind: &str) -> usize {
    if kind == KIND_DAILY {
        MAX_DAILY_ROWS
    } else {
        31
    }
}

pub(super) fn render(s: &FinalSnapshot) -> Result<Vec<u8>, String> {
    let table = Table::deserialize(&s.table).map_err(|e| e.to_string())?;
    if table.pages.is_empty()
        || table.pages.iter().map(|p| p.items.len()).sum::<usize>() > MAX_ITEMS_PER_REPORT
        || table
            .pages
            .iter()
            .any(|p| p.items.is_empty() || p.items.len() > MAX_ITEMS_PER_PAGE)
        || table.rows.is_empty()
        || table.rows.len() > max_rows(&s.key.kind)
        || table.stamp_labels.len() > MAX_STAMP_LABELS
        || table.notes.iter().any(|n| n.page >= table.pages.len())
    {
        return Err("完成版のページまたは行数が不正です。".into());
    }
    let period = &s.key.period;
    let caption = match s.key.kind.as_str() {
        KIND_DAILY => {
            let date = parse_report_date(period).map_err(|_| "日報の日付が不正です。")?;
            let day = DAYS[(date.to_days_since_epoch() + 4).rem_euclid(7) as usize];
            format!("日報　{period}（{day}）")
        }
        KIND_MONTHLY => format!("月報　{period}"),
        KIND_YEARLY => format!("年報　{period}年度"),
        _ => return Err("帳票の種類が不正です。".into()),
    };
    let labels = row_labels(&table.rows)?;
    let mut book = Workbook::new();
    let mut names = HashSet::new();
    for (index, page) in table.pages.iter().enumerate() {
        let sheet = book.add_worksheet();
        let name = sheet_name(page.heading.as_deref(), index + 1, &mut names);
        sheet.set_name(name).map_err(|e| e.to_string())?;
        let info = format!(
            "{caption}　完成版 {}　{}/{}　{}",
            s.revision,
            index + 1,
            table.pages.len(),
            page.heading.as_deref().unwrap_or_default()
        );
        fill_sheet(sheet, &table, index, &info, &labels).map_err(|e| e.to_string())?;
    }
    book.save_to_buffer().map_err(|e| e.to_string())
}

/// 日報の見出しは画面と同じ規則（注記の見出し `compute::hour_labels` にそろえる）。
fn row_labels(rows: &[Head]) -> Result<Vec<String>, String> {
    // 1 行でも正時でない行があれば、全部の行を `HH:MM` にする。
    let by_time = rows
        .iter()
        .any(|r| matches!(r, Head::Hour { time: Some(t), .. } if !t.ends_with(":00")));
    let first_date = match rows.first() {
        Some(Head::Hour { date, .. }) => date.as_deref(),
        _ => None,
    };
    let mut labels = Vec::new();
    for row in rows {
        labels.push(match row {
            Head::Hour { hour, time, date } => {
                if *hour >= 24 || time.as_deref().is_some_and(|t| !is_hhmm(t)) {
                    return Err("時刻が不正です。".into());
                }
                let label = match time {
                    Some(time) if by_time => time.clone(),
                    _ => format!("{hour} 時"),
                };
                match (date.as_deref(), first_date) {
                    (Some(date), Some(first)) if date > first => format!("翌 {label}"),
                    _ => label,
                }
            }
            Head::Day { date, weekday } => format!(
                "{date}（{}）",
                DAYS.get(*weekday).ok_or("曜日が不正です。")?
            ),
            Head::Month { year, month } => format!("{year}年{month}月"),
        })
    }
    // 夏時間の終わりの日のように同じ見出しが 2 回出るときは、回を付ける。
    let mut counts = HashMap::new();
    for label in &labels {
        *counts.entry(label.clone()).or_insert(0) += 1;
    }
    let mut seen = HashMap::new();
    for (label, row) in labels.iter_mut().zip(rows) {
        if matches!(row, Head::Hour { .. }) && counts[label.as_str()] > 1 {
            let n = seen.entry(label.clone()).or_insert(0);
            *n += 1;
            *label = format!("{label}（{n} 回目）");
        }
    }
    Ok(labels)
}

fn is_hhmm(text: &str) -> bool {
    let two = |part: &str, limit: u32| {
        part.len() == 2
            && part.bytes().all(|b| b.is_ascii_digit())
            && part.parse::<u32>().is_ok_and(|n| n < limit)
    };
    text.split_once(':')
        .is_some_and(|(h, m)| two(h, 24) && two(m, 60))
}

fn sheet_name(heading: Option<&str>, page: usize, names: &mut HashSet<String>) -> String {
    let mut base: String = heading
        .unwrap_or_default()
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || "[]:*?/\\".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    if base.is_empty() {
        base = page.to_string();
    }
    for n in 1.. {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!(" ({n})")
        };
        let mut length = suffix.len();
        let mut candidate: String = base
            .chars()
            .take_while(|c| {
                length += c.len_utf16();
                length <= 31
            })
            .collect();
        candidate.push_str(&suffix);
        if candidate.starts_with('\'') {
            candidate.replace_range(..1, "_");
        }
        if candidate.ends_with('\'') {
            candidate.pop();
            candidate.push('_');
        }
        if !candidate.eq_ignore_ascii_case("History") && names.insert(candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

/// 表題の下に出す期間。始まりも終わりも 00:00 のときと、欄の無い古い完成版では出さない
/// （画面の `periodRangeLabel` と同じ規則）。
fn period_range(table: &Table) -> Option<String> {
    let (start, end) = (table.period_start.as_ref()?, table.period_end.as_ref()?);
    let midnight = |at: &str| at.ends_with(" 00:00");
    (!(midnight(start) && midnight(end))).then(|| format!("{start} 〜 {end}"))
}

// 押印欄の方が多い帳票でも、項目の幅を表全体に均等に割り振る。
#[derive(Clone, Copy)]
struct Span(u16, u16);
impl Span {
    fn text(
        self,
        sheet: &mut Worksheet,
        row: u32,
        text: &str,
        format: &Format,
    ) -> Result<(), XlsxError> {
        if self.0 != self.1 {
            sheet.merge_range(row, self.0, row, self.1, text, format)?;
        } else if text.is_empty() {
            sheet.write_blank(row, self.0, format)?;
        } else {
            sheet.write_string_with_format(row, self.0, text, format)?;
        }
        Ok(())
    }
}

fn fill_sheet(
    sheet: &mut Worksheet,
    table: &Table,
    index: usize,
    info: &str,
    labels: &[String],
) -> Result<(), XlsxError> {
    let page = &table.pages[index];
    // 期間の行は表題のすぐ下。出すときは、下の行をすべて 1 行ずらす。
    let range = period_range(table);
    let shift = u32::from(range.is_some());
    let header = HEADER + shift;
    let first = FIRST + shift;
    let count = page.items.len() as u16;
    let last = count.max(table.stamp_labels.len() as u16).max(6);
    let full = Span(0, last);
    let base = Format::new()
        .set_align(FormatAlign::VerticalCenter)
        .set_shrink();
    let center = base.clone().set_align(FormatAlign::Center);
    let grid = center.clone().set_border(FormatBorder::Thin);
    let head = grid.clone().set_bold().set_background_color(0xE0EFF4);
    sheet
        .set_landscape()
        .set_paper_size(9)
        .set_print_fit_to_pages(1, 1)
        .set_print_center_horizontally(true)
        .set_repeat_rows(header, first - 1)?;
    sheet.set_column_width(0, 21)?;
    for col in 1..=last {
        sheet.set_column_width(col, 16)?;
    }
    sheet.set_row_height(0, 28)?;
    full.text(
        sheet,
        0,
        &table.title,
        &center.clone().set_bold().set_font_size(17),
    )?;
    if let Some(range) = &range {
        full.text(sheet, 1, range, &center)?;
    }
    full.text(sheet, 1 + shift, info, &center)?;
    if !table.stamp_labels.is_empty() {
        sheet.set_row_height(3 + shift, 32)?;
        for (i, label) in table.stamp_labels.iter().rev().enumerate() {
            let col = last - i as u16;
            Span(col, col).text(sheet, 2 + shift, label, &head)?;
            Span(col, col).text(sheet, 3 + shift, "", &grid)?;
        }
    }
    for (i, label) in ["タグ", "項目", "単位", "集計"].iter().enumerate() {
        Span(0, 0).text(sheet, header + i as u32, label, &head)?;
    }
    for (i, label) in labels.iter().enumerate() {
        Span(0, 0).text(sheet, first + i as u32, label, &grid)?;
    }
    let end = first + labels.len() as u32;
    for (i, label) in TOTALS.iter().enumerate() {
        Span(0, 0).text(sheet, end + i as u32, label, &head)?;
    }
    for (i, item) in page.items.iter().enumerate() {
        let i = i as u16;
        let span = Span(i * last / count + 1, (i + 1) * last / count);
        write_item(sheet, span, item, header..end, &head, &grid)?;
    }
    let mut row = end + 4;
    full.text(
        sheet,
        row,
        "注記　空欄は記録なし、＊は一部欠け、— は集計対象外です。",
        &base.clone().set_bold(),
    )?;
    for note in table.notes.iter().filter(|n| n.page == index) {
        row += 1;
        full.text(sheet, row, &note.message, &base)?;
    }
    sheet.set_print_area(0, 0, row, last)?;
    Ok(())
}

fn write_item(
    sheet: &mut Worksheet,
    span: Span,
    item: &Item,
    // 見出しの最初の行から、末尾の集計の最初の行の手前まで。
    rows: Range<u32>,
    head: &Format,
    grid: &Format,
) -> Result<(), XlsxError> {
    let invalid = || XlsxError::CustomError("完成版の項目・値が不正です。".to_string());
    let (header, end) = (rows.start, rows.end);
    let first = header + (FIRST - HEADER);
    if item.cells.len() != (end - first) as usize {
        return Err(invalid());
    }
    let (kind, code) = match item.aggregation.as_str() {
        "on_time" => ("1 だった時間", "[h]:mm".into()),
        "average" | "integral" => {
            let d = item.decimals.ok_or_else(invalid)?;
            if !(0..=MAX_DECIMALS).contains(&d) {
                return Err(invalid());
            }
            let code = if d == 0 {
                "0".into()
            } else {
                format!("0.{}", "0".repeat(d as usize))
            };
            (
                if item.aggregation == "average" {
                    "平均"
                } else {
                    "積算"
                },
                code,
            )
        }
        _ => return Err(invalid()),
    };
    let tag = item
        .tag_name
        .clone()
        .unwrap_or_else(|| format!("ID {}", item.tag_id));
    for (i, label) in [
        tag.as_str(),
        &item.heading,
        item.unit.as_deref().unwrap_or_default(),
        kind,
    ]
    .iter()
    .enumerate()
    {
        span.text(sheet, header + i as u32, label, head)?;
    }
    let plain = grid.clone().set_num_format(code.as_str());
    let marked = grid.clone().set_num_format(format!("{code}\"＊\""));
    let value = |sheet: &mut Worksheet,
                 row: u32,
                 val: Option<f64>,
                 partial: bool|
     -> Result<(), XlsxError> {
        let style = if partial { &marked } else { &plain };
        span.text(sheet, row, "", style)?;
        if let Some(n) = val {
            let n = if item.aggregation == "on_time" {
                // 端数の秒がちょうど 0.5 のとき、Excel の [h]:mm は一部の値で表示を誤る
                // （6:59:59.5 が 6:59）。整数の秒にしてから日数にする。
                (n / 1000.0 + 0.5).floor() / 86_400.0
            } else {
                n
            };
            if !n.is_finite() {
                return Err(invalid());
            }
            sheet.write_number_with_format(row, span.0, n, style)?;
        }
        Ok(())
    };
    for (i, cell) in item.cells.iter().enumerate() {
        let row = first + i as u32;
        match (cell.state.as_str(), cell.value) {
            ("ok" | "partial", Some(n)) => value(sheet, row, Some(n), cell.state == "partial")?,
            ("noRecord", None) => value(sheet, row, None, false)?,
            _ => return Err(invalid()),
        }
    }
    let t = &item.tail;
    for (i, total) in [&t.max, &t.min, &t.avg, &t.sum].into_iter().enumerate() {
        let row = end + i as u32;
        match total {
            None => span.text(sheet, row, "—", grid)?,
            Some(v) if v.out_of_range => span.text(sheet, row, "計算の範囲外", grid)?,
            Some(v) => value(sheet, row, v.value, v.incomplete)?,
        }
    }
    Ok(())
}
