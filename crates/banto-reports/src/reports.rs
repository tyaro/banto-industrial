//! 帳票（日報・月報・年報）の定義の保存（#1232 段 1a、docs/chronogazer/report-design.md
//! §3・§9 の段 1。2026-12-08 オーナー決定）。
//!
//! 置き場は ChronoGazer の DB（`migrations-sqlite/0112_report_definitions.sql`）の
//! 帳票・ページ・項目の 3 つの表。計算は [`compute`]、完成版の固定と元の見直しは
//! [`finals`]（段 4b）。
//!
//! - **検証はこのモジュールの `validate_report` 1 か所**（REST・Tauri 共通。MCP には
//!   足さない - 設計書 §10 の 13）。誤りはすべて `field_errors` に並べ、`field` は
//!   `pages[0].items[2].aggregation` のように、どの項目か分かるパスにする。
//!   - 名前: 前後の空白を除いて空でない・[`MAX_NAME_CHARS`] 文字まで・一意。
//!   - 種類: `daily`・`monthly`・`yearly`。年度の始まりの月（`fiscalYearStartMonth`）は
//!     **年報だけ** 1〜12（省略は既定 [`DEFAULT_FISCAL_YEAR_START_MONTH`]）。年報以外では
//!     指定できず、応答も `null`。
//!   - 押印の欄の見出し（`stampLabels`）は 0〜[`MAX_STAMP_LABELS`] 個。
//!   - 上限: 1 ページ [`MAX_ITEMS_PER_PAGE`] 項目、帳票全体 [`MAX_ITEMS_PER_REPORT`] 項目。
//!     ページは空にできない（空のページを許すと帳票全体の上限でページ数が縛れない）ので、
//!     ページ数の上限は別に持たない。
//!   - 項目: タグが在ること。集計の種類とタグの型 - `average` は数値（bool・string でない）、
//!     `on_time` は bool（`bit`・`bool`）、`integral` は積算の設定（`recorder_tag_integration`）が
//!     [`crate::tag_integration::effective_for`] を通る（`rate`・`ringCounter`）タグだけ。
//!     単位は `integral`・`on_time` で必須（値の換算はしない見出しの文字）。表示の桁は
//!     0〜[`MAX_DECIMALS`]（タグの `decimals` と同じ範囲）で、`on_time` は hh:mm なので持たない。
//!   - 演算値（§4.2）はこの段に入れない。
//! - **末尾の行の印の既定**（§3.1）は、payload で省いたとき（`null`・省略）に当てる:
//!   `average` は最大・最小・平均を出して合計を出さない、`integral`・`on_time` は 4 つとも出す。
//!   応答は常に確定した真偽値。
//! - **更新は全項目置換**（ページ・項目も丸ごと）。`expectedRevision` が今の版と違えば
//!   `{kind:"validation", field_errors:[{field:"expectedRevision"}]}`（`crate::revision`。
//!   REST は `409`）。**更新では `expectedRevision` が必須**で、省略（欠落・`null`）した更新も
//!   同じ形で断る（保存も版も変わらない。ほかの人の変更を全項目置換で消さないため）。
//!   作成・写しは版を無視する。「版の確認 → 検証 → 書き込み」は
//!   `BEGIN IMMEDIATE` の中で行う（docs/implementation-checklist.md §5）。
//! - **写し**（[`ReportService::duplicate`]）: 名前だけ変えて定義を複製する（版は 1）。
//!   作成と同じ検証（名前・タグの型・積算の設定）を通すので、保存後にタグの型や積算の
//!   設定が変わって通らなくなった元は、写しも検証の誤りで断る（保存した定義はすべて
//!   検証を通っている）。
//! - **タグの削除**: 項目が参照するタグは断る（表示グループ・自由トレンドと同じ。
//!   [`referrers_on`]・[`tag_referenced_field_error`]、参照元の帳票の名前を並べる）。
//!   呼ぶのは `DisplayGroupService::delete_tag_unless_referenced` のトランザクション。
//!
//! ## 点の指し方
//!
//! `report_items.tag_id` はタグ ID（`tags.id`）。FK は張らない（0112 の注記）。

pub mod compute;
pub mod day_start;
pub mod finals;
pub mod print;
pub mod sweep;

use banto_core::{BantoError, FieldError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{SqliteConnection, SqlitePool};

use crate::revision::revision_conflict_error;
use crate::tag_integration::{effective_for, row_on as integration_on, TagIntegration};

/// 監査の `resource`（REST・Tauri 共通）。
pub const AUDIT_RESOURCE: &str = "reports";

/// 版の食い違いの案内（画面にそのまま出る）。
pub const REVISION_CONFLICT_MESSAGE: &str = "他の人（または別の画面）がこの帳票を先に更新しました。再読み込みしてから、もう一度編集して保存してください。";
/// 更新で版（`expectedRevision`）が無かったときの文言。
pub const REVISION_REQUIRED_MESSAGE: &str = "更新には版（expectedRevision）を指定してください。帳票を読み直し、その revision を付けて保存してください。";

/// タグの削除を断るときの `field`。
pub const TAG_REFERENCED_FIELD: &str = "reports";

pub const KIND_DAILY: &str = "daily";
pub const KIND_MONTHLY: &str = "monthly";
pub const KIND_YEARLY: &str = "yearly";

/// 平均値（区間の `Σsum / Σcount`）。
pub const AGG_AVERAGE: &str = "average";
/// 積算値（率・リングカウンタ）。
pub const AGG_INTEGRAL: &str = "integral";
/// 1 だった時間（運転時間）。
pub const AGG_ON_TIME: &str = "on_time";

/// 1 ページの項目の上限。
pub const MAX_ITEMS_PER_PAGE: usize = 20;
/// 帳票全体の項目の上限。
pub const MAX_ITEMS_PER_REPORT: usize = 100;
/// 押印の欄の見出しの個数の上限。
pub const MAX_STAMP_LABELS: usize = 6;
/// 年報の年度の始まりの月の既定。
pub const DEFAULT_FISCAL_YEAR_START_MONTH: i64 = 4;
/// 表示の桁の上限（タグの `decimals` と同じ 0〜6）。
pub const MAX_DECIMALS: i64 = 6;
/// 名前・表題・見出しの長さの上限（文字数）。
pub const MAX_NAME_CHARS: usize = 100;
/// 押印の欄の見出しの長さの上限（文字数）。
pub const MAX_STAMP_LABEL_CHARS: usize = 20;
/// 単位の長さの上限（文字数）。
pub const MAX_UNIT_CHARS: usize = 20;

/// 帳票の定義（読み取りの応答）。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub id: i64,
    pub name: String,
    /// `daily` | `monthly` | `yearly`。
    pub kind: String,
    pub enabled: bool,
    /// 表題。`null` は名前を表題にする。
    pub title: Option<String>,
    /// 押印の欄の見出し（0〜6 個）。
    pub stamp_labels: Vec<String>,
    /// 年度の始まりの月（1〜12）。年報だけ。
    pub fiscal_year_start_month: Option<i64>,
    pub pages: Vec<ReportPage>,
    pub revision: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// ページ（順序は配列の並び）。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportPage {
    pub heading: Option<String>,
    pub items: Vec<ReportItem>,
}

/// 項目（順序は配列の並び）。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportItem {
    pub tag_id: i64,
    /// 項目名。`null` はタグの名前。
    pub heading: Option<String>,
    /// `average` | `integral` | `on_time`。
    pub aggregation: String,
    /// 見出しに出す単位の文字（値の換算はしない）。`null` はタグの今の単位（平均だけ）。
    pub unit: Option<String>,
    /// 小数点以下の桁。`null` はタグの `decimals`。
    pub decimals: Option<i64>,
    pub tail_max: bool,
    pub tail_min: bool,
    pub tail_avg: bool,
    pub tail_sum: bool,
}

/// 一覧の 1 行。
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportSummary {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub enabled: bool,
    pub title: Option<String>,
    pub revision: i64,
    pub page_count: i64,
    pub item_count: i64,
    pub updated_at: String,
}

/// 作成・更新の本文（全項目置換）。読み取りの応答（[`Report`]）をそのまま送り返せる
/// （`id`・`revision`・時刻は無視し、版は `expectedRevision` で渡す）。
#[derive(Debug, Clone, Default, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportPayload {
    pub name: String,
    /// `daily` | `monthly` | `yearly`。
    pub kind: String,
    /// 省略は有効。
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub stamp_labels: Vec<String>,
    /// 年報だけ 1〜12（省略は 4）。年報以外では指定できない。
    #[serde(default)]
    pub fiscal_year_start_month: Option<i64>,
    #[serde(default)]
    pub pages: Vec<ReportPagePayload>,
    /// 楽観ロック（更新のとき）: 編集を始めたときの `revision`。更新では必須（省略は断る）。作成では無視する。
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportPagePayload {
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub items: Vec<ReportItemPayload>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportItemPayload {
    pub tag_id: i64,
    #[serde(default)]
    pub heading: Option<String>,
    /// `average` | `integral` | `on_time`。
    pub aggregation: String,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub decimals: Option<i64>,
    /// 末尾の行に最大を出すか。省略は集計の種類の既定（モジュール doc）。
    #[serde(default)]
    pub tail_max: Option<bool>,
    #[serde(default)]
    pub tail_min: Option<bool>,
    #[serde(default)]
    pub tail_avg: Option<bool>,
    #[serde(default)]
    pub tail_sum: Option<bool>,
}

/// 写しの本文。
#[derive(Debug, Clone, Default, PartialEq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportDuplicatePayload {
    /// 写しの名前（元と違う、ほかの帳票とも重ならない名前）。
    pub name: String,
}

/// 帳票への参照（タグの削除を断るときの参照元の並び）。
#[derive(Debug, Clone, PartialEq)]
pub struct ReportRef {
    pub id: i64,
    pub name: String,
}

/// 検証を通った定義（既定を当てた後）。
struct ValidReport {
    name: String,
    kind: String,
    enabled: bool,
    title: Option<String>,
    stamp_labels: Vec<String>,
    fiscal_year_start_month: Option<i64>,
    pages: Vec<ReportPage>,
}

/// 監査の `detail`（REST・Tauri 共通。値そのものではなく要約）。
pub fn audit_detail(report: &Report) -> Value {
    json!({
        "name": report.name,
        "kind": report.kind,
        "enabled": report.enabled,
        "pages": report.pages.len(),
        "items": report.pages.iter().map(|page| page.items.len()).sum::<usize>(),
    })
}

fn storage(err: sqlx::Error) -> BantoError {
    banto_storage::storage_error(err)
}

fn not_found(id: i64) -> BantoError {
    BantoError::NotFound {
        resource: AUDIT_RESOURCE.to_string(),
        id: id.to_string(),
    }
}

fn field_error(field: impl Into<String>, message: impl Into<String>) -> FieldError {
    FieldError {
        field: field.into(),
        message: message.into(),
    }
}

/// 一意制約違反（名前）を、検証と同じ形のエラーにする（最後の砦）。
fn map_write_error(err: sqlx::Error) -> BantoError {
    if let sqlx::Error::Database(db) = &err {
        if db.is_unique_violation() {
            return BantoError::Validation {
                field_errors: vec![field_error("name", "既に使用されています")],
            };
        }
    }
    storage(err)
}

fn is_bool_data_type(data_type: &str) -> bool {
    matches!(data_type, "bit" | "bool")
}

/// 末尾の行の印の既定（§3.1）: (最大, 最小, 平均, 合計)。
fn tail_defaults(aggregation: &str) -> (bool, bool, bool, bool) {
    if aggregation == AGG_AVERAGE {
        (true, true, true, false)
    } else {
        (true, true, true, true)
    }
}

/// 前後の空白を除き、空なら `None`。
fn trimmed_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// 名前（空・長さ）の形の検証。通れば整えた名前。一意の確認は DB 側。
fn check_name(field: &str, raw: &str, errors: &mut Vec<FieldError>) -> String {
    let name = raw.trim().to_string();
    if name.is_empty() {
        errors.push(field_error(field, "名前を入力してください"));
    } else if name.chars().count() > MAX_NAME_CHARS {
        errors.push(field_error(
            field,
            format!("{MAX_NAME_CHARS} 文字以内にしてください"),
        ));
    }
    name
}

fn check_optional_text(
    field: &str,
    raw: Option<&str>,
    max: usize,
    errors: &mut Vec<FieldError>,
) -> Option<String> {
    let value = trimmed_opt(raw);
    if let Some(v) = &value {
        if v.chars().count() > max {
            errors.push(field_error(field, format!("{max} 文字以内にしてください")));
        }
    }
    value
}

/// 帳票の定義の検証（モジュール doc）。DB を見る部分 - タグの存在と型・積算の設定・
/// 名前の一意 - は `conn` で読む。`self_id` は更新の対象（名前の一意から外す）。
/// 誤りはすべて `field_errors` に並べる。
async fn validate_report(
    conn: &mut SqliteConnection,
    payload: &ReportPayload,
    self_id: Option<i64>,
) -> Result<ValidReport, BantoError> {
    let mut errors = Vec::new();

    let name = check_name("name", &payload.name, &mut errors);
    if !name.is_empty() && name.chars().count() <= MAX_NAME_CHARS {
        let taken: Option<i64> =
            sqlx::query_scalar("SELECT id FROM reports WHERE name = ? AND id IS NOT ?")
                .bind(&name)
                .bind(self_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(storage)?;
        if taken.is_some() {
            errors.push(field_error("name", "既に使用されています"));
        }
    }
    let kind = payload.kind.as_str();
    if !matches!(kind, KIND_DAILY | KIND_MONTHLY | KIND_YEARLY) {
        errors.push(field_error(
            "kind",
            "daily・monthly・yearly のどれかにしてください",
        ));
    }
    let fiscal_year_start_month = match (kind, payload.fiscal_year_start_month) {
        (KIND_YEARLY, None) => Some(DEFAULT_FISCAL_YEAR_START_MONTH),
        (KIND_YEARLY, Some(m)) if (1..=12).contains(&m) => Some(m),
        (KIND_YEARLY, Some(_)) => {
            errors.push(field_error(
                "fiscalYearStartMonth",
                "年度の始まりの月は 1〜12 にしてください",
            ));
            None
        }
        (_, Some(_)) => {
            errors.push(field_error(
                "fiscalYearStartMonth",
                "年度の始まりの月は年報（yearly）だけに指定できます",
            ));
            None
        }
        (_, None) => None,
    };
    let title = check_optional_text(
        "title",
        payload.title.as_deref(),
        MAX_NAME_CHARS,
        &mut errors,
    );

    if payload.stamp_labels.len() > MAX_STAMP_LABELS {
        errors.push(field_error(
            "stampLabels",
            format!("押印の欄は {MAX_STAMP_LABELS} 個までです"),
        ));
    }
    let mut stamp_labels = Vec::new();
    for (index, label) in payload.stamp_labels.iter().enumerate() {
        let label = label.trim();
        let field = format!("stampLabels[{index}]");
        if label.is_empty() {
            errors.push(field_error(field, "見出しを入力してください"));
        } else if label.chars().count() > MAX_STAMP_LABEL_CHARS {
            errors.push(field_error(
                field,
                format!("{MAX_STAMP_LABEL_CHARS} 文字以内にしてください"),
            ));
        } else {
            stamp_labels.push(label.to_string());
        }
    }

    let total: usize = payload.pages.iter().map(|page| page.items.len()).sum();
    if total > MAX_ITEMS_PER_REPORT {
        errors.push(field_error(
            "pages",
            format!("項目は帳票全体で {MAX_ITEMS_PER_REPORT} 個までです（{total} 個あります）"),
        ));
    }
    let mut pages = Vec::new();
    for (p, page) in payload.pages.iter().enumerate() {
        let heading = check_optional_text(
            &format!("pages[{p}].heading"),
            page.heading.as_deref(),
            MAX_NAME_CHARS,
            &mut errors,
        );
        if page.items.is_empty() {
            errors.push(field_error(
                format!("pages[{p}].items"),
                "ページには項目が 1 つ以上必要です",
            ));
        } else if page.items.len() > MAX_ITEMS_PER_PAGE {
            errors.push(field_error(
                format!("pages[{p}].items"),
                format!(
                    "項目は 1 ページに {MAX_ITEMS_PER_PAGE} 個までです（{} 個あります）",
                    page.items.len()
                ),
            ));
        }
        let mut items = Vec::new();
        for (i, item) in page.items.iter().enumerate() {
            if let Some(valid) = validate_item(conn, p, i, item, &mut errors).await? {
                items.push(valid);
            }
        }
        pages.push(ReportPage { heading, items });
    }

    if errors.is_empty() {
        Ok(ValidReport {
            name,
            kind: payload.kind.clone(),
            enabled: payload.enabled.unwrap_or(true),
            title,
            stamp_labels,
            fiscal_year_start_month,
            pages,
        })
    } else {
        Err(BantoError::Validation {
            field_errors: errors,
        })
    }
}

/// 項目 1 つの検証。誤りは `errors` に足し、通れば既定を当てた項目を返す。
async fn validate_item(
    conn: &mut SqliteConnection,
    p: usize,
    i: usize,
    item: &ReportItemPayload,
    errors: &mut Vec<FieldError>,
) -> Result<Option<ReportItem>, BantoError> {
    let path = |leaf: &str| format!("pages[{p}].items[{i}].{leaf}");
    let before = errors.len();

    let heading = check_optional_text(
        &path("heading"),
        item.heading.as_deref(),
        MAX_NAME_CHARS,
        errors,
    );
    let unit = check_optional_text(&path("unit"), item.unit.as_deref(), MAX_UNIT_CHARS, errors);
    if let Some(d) = item.decimals {
        if !(0..=MAX_DECIMALS).contains(&d) {
            errors.push(field_error(
                path("decimals"),
                format!("表示の桁は 0〜{MAX_DECIMALS} にしてください"),
            ));
        }
    }

    let aggregation = item.aggregation.as_str();
    if !matches!(aggregation, AGG_AVERAGE | AGG_INTEGRAL | AGG_ON_TIME) {
        errors.push(field_error(
            path("aggregation"),
            "average・integral・on_time のどれかにしてください",
        ));
    } else {
        if matches!(aggregation, AGG_INTEGRAL | AGG_ON_TIME) && unit.is_none() {
            errors.push(field_error(
                path("unit"),
                "積算と 1 だった時間は単位が必要です",
            ));
        }
        if aggregation == AGG_ON_TIME && item.decimals.is_some() {
            errors.push(field_error(
                path("decimals"),
                "1 だった時間は hh:mm で出すので桁を指定できません",
            ));
        }
    }

    let tag: Option<(String,)> = sqlx::query_as("SELECT data_type FROM tags WHERE id = ?")
        .bind(item.tag_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(storage)?;
    match tag {
        None => errors.push(field_error(
            path("tagId"),
            format!("タグ（ID {}）が見つかりません", item.tag_id),
        )),
        Some((data_type,)) => match aggregation {
            AGG_AVERAGE => {
                if data_type == banto_tags::STRING_DATA_TYPE || is_bool_data_type(&data_type) {
                    errors.push(field_error(
                        path("aggregation"),
                        "平均は数値のタグだけに使えます（bool・文字列のタグは選べません）",
                    ));
                }
            }
            AGG_ON_TIME => {
                if !is_bool_data_type(&data_type) {
                    errors.push(field_error(
                        path("aggregation"),
                        "1 だった時間は bool（bit）のタグだけに使えます",
                    ));
                }
            }
            AGG_INTEGRAL => {
                let integration = integration_on(conn, item.tag_id)
                    .await?
                    .unwrap_or_else(|| TagIntegration::unset(item.tag_id));
                if effective_for(&data_type, &integration).is_none() {
                    errors.push(field_error(
                        path("aggregation"),
                        "積算は、積算の設定（率かリングカウンタ）があるタグだけに使えます。先にタグの積算の設定を行ってください",
                    ));
                }
            }
            _ => {}
        },
    }

    if errors.len() > before {
        return Ok(None);
    }
    let (max, min, avg, sum) = tail_defaults(aggregation);
    Ok(Some(ReportItem {
        tag_id: item.tag_id,
        heading,
        aggregation: item.aggregation.clone(),
        unit,
        decimals: item.decimals,
        tail_max: item.tail_max.unwrap_or(max),
        tail_min: item.tail_min.unwrap_or(min),
        tail_avg: item.tail_avg.unwrap_or(avg),
        tail_sum: item.tail_sum.unwrap_or(sum),
    }))
}

#[derive(sqlx::FromRow)]
struct ReportRow {
    id: i64,
    name: String,
    kind: String,
    enabled: bool,
    title: Option<String>,
    stamp_labels: String,
    fiscal_year_start_month: Option<i64>,
    revision: i64,
    created_at: String,
    updated_at: String,
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    page_id: i64,
    tag_id: i64,
    heading: Option<String>,
    aggregation: String,
    unit: Option<String>,
    decimals: Option<i64>,
    tail_max: bool,
    tail_min: bool,
    tail_avg: bool,
    tail_sum: bool,
}

/// 帳票 1 件（ページ・項目つき）を読む。呼び出し側が 1 つのトランザクション（読み取り
/// の一貫性）で呼ぶ。
async fn read_report_on(conn: &mut SqliteConnection, id: i64) -> Result<Report, BantoError> {
    let row = sqlx::query_as::<_, ReportRow>(
        "SELECT id, name, kind, enabled, title, stamp_labels, fiscal_year_start_month, \
         revision, created_at, updated_at FROM reports WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(storage)?
    .ok_or_else(|| not_found(id))?;
    let stamp_labels: Vec<String> = serde_json::from_str(&row.stamp_labels).map_err(|err| {
        BantoError::Storage(format!(
            "reports.stamp_labels が読めません（ID {id}）: {err}"
        ))
    })?;
    let page_rows: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT id, heading FROM report_pages WHERE report_id = ? ORDER BY position",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .map_err(storage)?;
    let item_rows = sqlx::query_as::<_, ItemRow>(
        "SELECT i.page_id, i.tag_id, i.heading, i.aggregation, i.unit, i.decimals, \
         i.tail_max, i.tail_min, i.tail_avg, i.tail_sum \
         FROM report_items i JOIN report_pages p ON p.id = i.page_id \
         WHERE p.report_id = ? ORDER BY p.position, i.position",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .map_err(storage)?;
    let mut pages: Vec<(i64, ReportPage)> = page_rows
        .into_iter()
        .map(|(page_id, heading)| {
            (
                page_id,
                ReportPage {
                    heading,
                    items: Vec::new(),
                },
            )
        })
        .collect();
    for item in item_rows {
        if let Some((_, page)) = pages
            .iter_mut()
            .find(|(page_id, _)| *page_id == item.page_id)
        {
            page.items.push(ReportItem {
                tag_id: item.tag_id,
                heading: item.heading,
                aggregation: item.aggregation,
                unit: item.unit,
                decimals: item.decimals,
                tail_max: item.tail_max,
                tail_min: item.tail_min,
                tail_avg: item.tail_avg,
                tail_sum: item.tail_sum,
            });
        }
    }
    Ok(Report {
        id: row.id,
        name: row.name,
        kind: row.kind,
        enabled: row.enabled,
        title: row.title,
        stamp_labels,
        fiscal_year_start_month: row.fiscal_year_start_month,
        pages: pages.into_iter().map(|(_, page)| page).collect(),
        revision: row.revision,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn stamp_labels_json(labels: &[String]) -> Result<String, BantoError> {
    serde_json::to_string(labels).map_err(|err| BantoError::Other(err.to_string()))
}

/// ページ・項目を書く（呼び出し側のトランザクションの中）。
async fn insert_pages_on(
    conn: &mut SqliteConnection,
    report_id: i64,
    pages: &[ReportPage],
) -> Result<(), BantoError> {
    for (position, page) in pages.iter().enumerate() {
        let page_id: i64 = sqlx::query_scalar(
            "INSERT INTO report_pages (report_id, position, heading) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(report_id)
        .bind(position as i64)
        .bind(&page.heading)
        .fetch_one(&mut *conn)
        .await
        .map_err(storage)?;
        for (index, item) in page.items.iter().enumerate() {
            sqlx::query(
                "INSERT INTO report_items (page_id, position, tag_id, heading, aggregation, \
                 unit, decimals, tail_max, tail_min, tail_avg, tail_sum) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(page_id)
            .bind(index as i64)
            .bind(item.tag_id)
            .bind(&item.heading)
            .bind(&item.aggregation)
            .bind(&item.unit)
            .bind(item.decimals)
            .bind(item.tail_max)
            .bind(item.tail_min)
            .bind(item.tail_avg)
            .bind(item.tail_sum)
            .execute(&mut *conn)
            .await
            .map_err(storage)?;
        }
    }
    Ok(())
}

/// 帳票とページ・項目を新しく書く。返りは帳票の id。
async fn insert_report_on(
    conn: &mut SqliteConnection,
    valid: &ValidReport,
) -> Result<i64, BantoError> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO reports (name, kind, enabled, title, stamp_labels, fiscal_year_start_month) \
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&valid.name)
    .bind(&valid.kind)
    .bind(valid.enabled)
    .bind(&valid.title)
    .bind(stamp_labels_json(&valid.stamp_labels)?)
    .bind(valid.fiscal_year_start_month)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_write_error)?;
    insert_pages_on(conn, id, &valid.pages).await?;
    Ok(id)
}

/// ページ・項目を消す（FK の CASCADE に頼らず、明示的に）。
async fn delete_pages_on(conn: &mut SqliteConnection, report_id: i64) -> Result<(), BantoError> {
    sqlx::query(
        "DELETE FROM report_items WHERE page_id IN \
         (SELECT id FROM report_pages WHERE report_id = ?)",
    )
    .bind(report_id)
    .execute(&mut *conn)
    .await
    .map_err(storage)?;
    sqlx::query("DELETE FROM report_pages WHERE report_id = ?")
        .bind(report_id)
        .execute(&mut *conn)
        .await
        .map_err(storage)?;
    Ok(())
}

/// `tag_id` を項目が参照している帳票（名前順）。呼び出し側のトランザクションの中で読む
/// （`DisplayGroupService::delete_tag_unless_referenced`）。
pub async fn referrers_on(
    conn: &mut SqliteConnection,
    tag_id: i64,
) -> Result<Vec<ReportRef>, BantoError> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT r.id, r.name FROM reports r WHERE r.id IN \
         (SELECT p.report_id FROM report_pages p JOIN report_items i ON i.page_id = p.id \
          WHERE i.tag_id = ?) ORDER BY r.name, r.id",
    )
    .bind(tag_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(storage)?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| ReportRef { id, name })
        .collect())
}

/// タグの削除を断る誤り（参照元の帳票の名前を並べる）。
pub fn tag_referenced_field_error(referrers: &[ReportRef]) -> FieldError {
    let names = referrers
        .iter()
        .map(|report| format!("「{}」", report.name))
        .collect::<Vec<_>>()
        .join("");
    field_error(
        TAG_REFERENCED_FIELD,
        format!("このタグは帳票{names}の項目に使われているため削除できません。先に帳票の編集で項目から外してください"),
    )
}

/// 帳票の定義のサービス（REST・Tauri 共通）。`Clone` で同じ pool を共有する。
#[derive(Clone)]
pub struct ReportService {
    pool: SqlitePool,
}

impl ReportService {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// 帳票の一覧（名前順）。
    pub async fn list(&self) -> Result<Vec<ReportSummary>, BantoError> {
        sqlx::query_as::<_, ReportSummary>(
            "SELECT r.id, r.name, r.kind, r.enabled, r.title, r.revision, \
             (SELECT COUNT(*) FROM report_pages p WHERE p.report_id = r.id) AS page_count, \
             (SELECT COUNT(*) FROM report_items i JOIN report_pages p ON p.id = i.page_id \
              WHERE p.report_id = r.id) AS item_count, \
             r.updated_at \
             FROM reports r ORDER BY r.name, r.id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(storage)
    }

    /// 帳票 1 件。無ければ `NotFound`。
    pub async fn get(&self, id: i64) -> Result<Report, BantoError> {
        let mut tx = self.pool.begin().await.map_err(storage)?;
        let report = read_report_on(&mut tx, id).await?;
        tx.commit().await.map_err(storage)?;
        Ok(report)
    }

    /// 作成（`expectedRevision` は無視する）。
    pub async fn create(&self, payload: &ReportPayload) -> Result<Report, BantoError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage)?;
        let valid = validate_report(&mut tx, payload, None).await?;
        let id = insert_report_on(&mut tx, &valid).await?;
        let report = read_report_on(&mut tx, id).await?;
        tx.commit().await.map_err(storage)?;
        Ok(report)
    }

    /// 全項目の置き換え（モジュール doc）。「版の確認 → 検証 → 書き込み」を 1 つの
    /// `BEGIN IMMEDIATE` の中で行う。
    pub async fn update(&self, id: i64, payload: &ReportPayload) -> Result<Report, BantoError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage)?;
        let current: Option<i64> = sqlx::query_scalar("SELECT revision FROM reports WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?;
        let Some(revision) = current else {
            return Err(not_found(id));
        };
        // 版の無い更新は全項目置換でほかの人の変更を消せるので断る（保存は変わらない）。
        let Some(expected) = payload.expected_revision else {
            return Err(revision_conflict_error(REVISION_REQUIRED_MESSAGE));
        };
        if expected != revision {
            return Err(revision_conflict_error(REVISION_CONFLICT_MESSAGE));
        }
        let valid = validate_report(&mut tx, payload, Some(id)).await?;
        sqlx::query(
            "UPDATE reports SET name = ?, kind = ?, enabled = ?, title = ?, stamp_labels = ?, \
             fiscal_year_start_month = ?, revision = revision + 1, updated_at = datetime('now') \
             WHERE id = ?",
        )
        .bind(&valid.name)
        .bind(&valid.kind)
        .bind(valid.enabled)
        .bind(&valid.title)
        .bind(stamp_labels_json(&valid.stamp_labels)?)
        .bind(valid.fiscal_year_start_month)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_write_error)?;
        delete_pages_on(&mut tx, id).await?;
        insert_pages_on(&mut tx, id, &valid.pages).await?;
        let report = read_report_on(&mut tx, id).await?;
        tx.commit().await.map_err(storage)?;
        Ok(report)
    }

    /// 削除（ページ・項目も消える）。返りは消した帳票の名前（監査の `detail` 用）。
    pub async fn delete(&self, id: i64) -> Result<String, BantoError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage)?;
        let name: Option<String> = sqlx::query_scalar("SELECT name FROM reports WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage)?;
        let Some(name) = name else {
            return Err(not_found(id));
        };
        delete_pages_on(&mut tx, id).await?;
        print::disable(&mut tx, id).await?;
        sqlx::query("DELETE FROM reports WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(name)
    }

    /// 定義の写し（名前だけ変えて複製し、作成と同じ検証を通す。モジュール doc）。
    pub async fn duplicate(&self, id: i64, new_name: &str) -> Result<Report, BantoError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(storage)?;
        let source = read_report_on(&mut tx, id).await?;
        let payload = ReportPayload {
            name: new_name.to_string(),
            kind: source.kind.clone(),
            enabled: Some(source.enabled),
            title: source.title.clone(),
            stamp_labels: source.stamp_labels.clone(),
            fiscal_year_start_month: source.fiscal_year_start_month,
            pages: source
                .pages
                .iter()
                .map(|page| ReportPagePayload {
                    heading: page.heading.clone(),
                    items: page
                        .items
                        .iter()
                        .map(|item| ReportItemPayload {
                            tag_id: item.tag_id,
                            heading: item.heading.clone(),
                            aggregation: item.aggregation.clone(),
                            unit: item.unit.clone(),
                            decimals: item.decimals,
                            tail_max: Some(item.tail_max),
                            tail_min: Some(item.tail_min),
                            tail_avg: Some(item.tail_avg),
                            tail_sum: Some(item.tail_sum),
                        })
                        .collect(),
                })
                .collect(),
            expected_revision: None,
        };
        let valid = validate_report(&mut tx, &payload, None).await?;
        let new_id = insert_report_on(&mut tx, &valid).await?;
        let report = read_report_on(&mut tx, new_id).await?;
        tx.commit().await.map_err(storage)?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
