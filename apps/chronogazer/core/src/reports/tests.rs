//! `crate::reports` の単体テスト（検証・CRUD・楽観ロック・写し・タグの削除の拒否）。
//! REST の経路は `rest::reports` のテスト、Tauri の経路は `src-tauri`。

use super::*;
use crate::display_groups::tests::seed_tags;
use crate::display_groups::DisplayGroupService;
use crate::rest::TagPayload;
use crate::revision::is_revision_conflict;
use crate::tag_integration::{TagIntegrationPayload, TagIntegrationService};
use banto_tags::TagService;

/// 試験用のタグ: `numeric`（u16、積算の設定なし）・`rate`（f32、率）・`ring`（u16、
/// リングカウンタ）・`bit`（bit）。
pub(crate) struct Fixture {
    pub(crate) pool: SqlitePool,
    pub(crate) tags: TagService,
    pub(crate) numeric: i64,
    pub(crate) rate: i64,
    pub(crate) ring: i64,
    pub(crate) bit: i64,
}

pub(crate) async fn fixture() -> Fixture {
    let pool = crate::db::init_db_memory().await.expect("init_db_memory");
    fixture_on(pool).await
}

/// 既にある DB（REST の試験のルーターと同じ pool）にタグを作る。
pub(crate) async fn fixture_on(pool: SqlitePool) -> Fixture {
    let (tags, ids) = seed_tags(&pool, 3).await;
    let group = tags.get(ids[0]).await.unwrap().collection_group_id;
    let bit: TagPayload = serde_json::from_value(json!({
        "name": "bit0", "collectionGroupId": group, "address": "00001", "dataType": "bit",
    }))
    .unwrap();
    let bit = tags.create(bit.into()).await.expect("create bit tag");
    let integration = TagIntegrationService::new(pool.clone());
    integration
        .update(
            ids[1],
            &TagIntegrationPayload {
                kind: Some("rate".into()),
                rate_unit: Some("perHour".into()),
                ..Default::default()
            },
        )
        .await
        .expect("rate");
    integration
        .update(
            ids[2],
            &TagIntegrationPayload {
                kind: Some("ringCounter".into()),
                ring_size: Some(10000.0),
                ..Default::default()
            },
        )
        .await
        .expect("ring");
    Fixture {
        pool,
        tags,
        numeric: ids[0],
        rate: ids[1],
        ring: ids[2],
        bit: bit.id,
    }
}

/// 項目の JSON（`tail*` などは省略）。
fn item(tag_id: i64, aggregation: &str, unit: Option<&str>) -> Value {
    json!({ "tagId": tag_id, "aggregation": aggregation, "unit": unit })
}

/// 帳票の本文。`pages` は項目の並びの並び。
pub(crate) fn report_payload(name: &str, kind: &str, pages: Vec<Vec<Value>>) -> ReportPayload {
    serde_json::from_value(json!({
        "name": name,
        "kind": kind,
        "pages": pages.into_iter().map(|items| json!({ "items": items })).collect::<Vec<_>>(),
    }))
    .expect("ReportPayload")
}

/// 履歴と同じタグを帳票の経路でも読む受入試験用。項目は各時の平均。
pub(crate) async fn create_daily_report(pool: &SqlitePool, tag_ids: &[i64]) -> i64 {
    let items = tag_ids
        .iter()
        .map(|&id| item(id, AGG_AVERAGE, None))
        .collect();
    ReportService::new(pool.clone())
        .create(&report_payload("受入日報", KIND_DAILY, vec![items]))
        .await
        .expect("日報を登録できる")
        .id
}

pub(crate) fn valid_payload(f: &Fixture, name: &str) -> ReportPayload {
    report_payload(
        name,
        "daily",
        vec![vec![
            item(f.numeric, "average", None),
            item(f.rate, "integral", Some("m3")),
            item(f.bit, "on_time", Some("h")),
        ]],
    )
}

/// (ページの行数, 項目の行数)。
async fn child_counts(pool: &SqlitePool) -> (i64, i64) {
    let pages = sqlx::query_scalar("SELECT COUNT(*) FROM report_pages")
        .fetch_one(pool)
        .await
        .unwrap();
    let items = sqlx::query_scalar("SELECT COUNT(*) FROM report_items")
        .fetch_one(pool)
        .await
        .unwrap();
    (pages, items)
}

fn fields(err: &BantoError) -> Vec<String> {
    match err {
        BantoError::Validation { field_errors } => {
            field_errors.iter().map(|fe| fe.field.clone()).collect()
        }
        other => panic!("検証エラーではない: {other:?}"),
    }
}

async fn create_err(svc: &ReportService, payload: &ReportPayload) -> Vec<String> {
    fields(&svc.create(payload).await.expect_err("保存できてしまった"))
}

/// 末尾の行の印の既定・年度の始まりの月の既定・応答がそのまま送り返せる形。
#[tokio::test]
async fn defaults_are_filled_and_the_response_round_trips() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let created = svc.create(&valid_payload(&f, "日報1")).await.unwrap();
    assert_eq!(created.revision, 1);
    assert!(created.enabled);
    assert_eq!(created.title, None);
    assert_eq!(created.fiscal_year_start_month, None);
    let items = &created.pages[0].items;
    let tails = |i: &ReportItem| (i.tail_max, i.tail_min, i.tail_avg, i.tail_sum);
    assert_eq!(tails(&items[0]), (true, true, true, false), "平均");
    assert_eq!(tails(&items[1]), (true, true, true, true), "積算");
    assert_eq!(tails(&items[2]), (true, true, true, true), "1 だった時間");
    assert_eq!(items[1].unit.as_deref(), Some("m3"));

    // 明示した印は既定より優先する。
    let mut p = valid_payload(&f, "日報2");
    p.pages[0].items[0].tail_sum = Some(true);
    p.pages[0].items[1].tail_max = Some(false);
    let c2 = svc.create(&p).await.unwrap();
    assert_eq!(tails(&c2.pages[0].items[0]), (true, true, true, true));
    assert_eq!(tails(&c2.pages[0].items[1]), (false, true, true, true));

    // 年報は年度の始まりの月の既定が 4。
    let yearly = svc
        .create(&report_payload(
            "年報",
            "yearly",
            vec![vec![item(f.numeric, "average", None)]],
        ))
        .await
        .unwrap();
    assert_eq!(yearly.fiscal_year_start_month, Some(4));

    // 応答を JSON にして本文として送り返せる（`id`・`revision`・時刻は無視）。
    let mut echo: ReportPayload =
        serde_json::from_value(serde_json::to_value(&created).unwrap()).unwrap();
    echo.expected_revision = Some(created.revision);
    echo.title = Some("表題".into());
    echo.stamp_labels = vec!["担当".into(), "承認".into()];
    let updated = svc.update(created.id, &echo).await.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.title.as_deref(), Some("表題"));
    assert_eq!(updated.stamp_labels, ["担当", "承認"]);
    assert_eq!(updated.pages, created.pages);
    assert_eq!(svc.get(created.id).await.unwrap(), updated);
}

/// 名前・種類・年度の始まりの月・押印の欄の検証。
#[tokio::test]
async fn name_kind_fiscal_month_and_stamp_labels_are_validated() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let ok_pages = || vec![vec![item(f.numeric, "average", None)]];

    assert_eq!(
        create_err(&svc, &report_payload("  ", "daily", ok_pages())).await,
        ["name"]
    );
    assert_eq!(
        create_err(&svc, &report_payload("a", "weekly", ok_pages())).await,
        ["kind"]
    );
    let long = "あ".repeat(MAX_NAME_CHARS + 1);
    assert_eq!(
        create_err(&svc, &report_payload(&long, "daily", ok_pages())).await,
        ["name"]
    );

    // 重複（前後の空白は無視）。
    svc.create(&report_payload("日報", "daily", ok_pages()))
        .await
        .unwrap();
    assert_eq!(
        create_err(&svc, &report_payload(" 日報 ", "monthly", ok_pages())).await,
        ["name"]
    );

    // 年度の始まりの月は年報だけ、1〜12。
    for kind in ["daily", "monthly"] {
        let mut p = report_payload(kind, kind, ok_pages());
        p.fiscal_year_start_month = Some(4);
        assert_eq!(
            create_err(&svc, &p).await,
            ["fiscalYearStartMonth"],
            "{kind}"
        );
    }
    for month in [0, 13, -1] {
        let mut p = report_payload("y", "yearly", ok_pages());
        p.fiscal_year_start_month = Some(month);
        assert_eq!(
            create_err(&svc, &p).await,
            ["fiscalYearStartMonth"],
            "{month}"
        );
    }
    for month in [1, 12] {
        let mut p = report_payload(&format!("y{month}"), "yearly", ok_pages());
        p.fiscal_year_start_month = Some(month);
        let r = svc.create(&p).await.unwrap();
        assert_eq!(r.fiscal_year_start_month, Some(month));
    }

    // 押印の欄は 0〜6 個、空の見出しは不可。
    let mut p = report_payload("s6", "daily", ok_pages());
    p.stamp_labels = (0..MAX_STAMP_LABELS).map(|i| format!("印{i}")).collect();
    assert_eq!(svc.create(&p).await.unwrap().stamp_labels.len(), 6);
    p.name = "s7".into();
    p.stamp_labels.push("印7".into());
    assert_eq!(create_err(&svc, &p).await, ["stampLabels"]);
    p.stamp_labels = vec!["担当".into(), " ".into()];
    assert_eq!(create_err(&svc, &p).await, ["stampLabels[1]"]);
}

/// §9 段 1 の受入: 集計の種類とタグの型・積算の設定、単位、桁。
#[tokio::test]
async fn aggregation_must_match_the_tag_type_and_integration() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let one = |value: Value| report_payload("r", "daily", vec![vec![value]]);

    // 積算の設定が none のタグを積算に選べない。
    assert_eq!(
        create_err(&svc, &one(item(f.numeric, "integral", Some("m3")))).await,
        ["pages[0].items[0].aggregation"]
    );
    // bool のタグを平均に選べない。
    assert_eq!(
        create_err(&svc, &one(item(f.bit, "average", None))).await,
        ["pages[0].items[0].aggregation"]
    );
    // 数値のタグを 1 だった時間に選べない。bit のタグを積算にも選べない。
    assert_eq!(
        create_err(&svc, &one(item(f.numeric, "on_time", Some("h")))).await,
        ["pages[0].items[0].aggregation"]
    );
    assert_eq!(
        create_err(&svc, &one(item(f.bit, "integral", Some("m3")))).await,
        ["pages[0].items[0].aggregation"]
    );
    // 積算と 1 だった時間は単位が要る（空白だけも不可）。
    assert_eq!(
        create_err(&svc, &one(item(f.rate, "integral", None))).await,
        ["pages[0].items[0].unit"]
    );
    assert_eq!(
        create_err(&svc, &one(item(f.bit, "on_time", Some("  ")))).await,
        ["pages[0].items[0].unit"]
    );
    // 率・リングカウンタは積算に選べる。平均は単位を省ける。
    for tag in [f.rate, f.ring] {
        svc.create(&report_payload(
            &format!("ok{tag}"),
            "daily",
            vec![vec![item(tag, "integral", Some("m3"))]],
        ))
        .await
        .unwrap();
    }
    // 存在しないタグ・未知の集計の種類。
    assert_eq!(
        create_err(&svc, &one(item(99999, "average", None))).await,
        ["pages[0].items[0].tagId"]
    );
    assert_eq!(
        create_err(&svc, &one(item(f.numeric, "median", None))).await,
        ["pages[0].items[0].aggregation"]
    );
    // 表示の桁は 0〜6、1 だった時間は桁を持たない。
    for (d, ok) in [(0, true), (6, true), (7, false), (-1, false)] {
        let mut v = item(f.numeric, "average", None);
        v["decimals"] = json!(d);
        let mut p = one(v);
        p.name = format!("d{d}");
        assert_eq!(svc.create(&p).await.is_ok(), ok, "decimals {d}");
    }
    let mut v = item(f.bit, "on_time", Some("h"));
    v["decimals"] = json!(1);
    assert_eq!(
        create_err(&svc, &one(v)).await,
        ["pages[0].items[0].decimals"]
    );
    // 誤りはどの項目か分かるパスで、まとめて返る。
    let p = report_payload(
        "multi",
        "daily",
        vec![
            vec![item(f.numeric, "average", None)],
            vec![
                item(f.numeric, "average", None),
                item(f.numeric, "integral", None),
            ],
        ],
    );
    assert_eq!(
        create_err(&svc, &p).await,
        ["pages[1].items[1].unit", "pages[1].items[1].aggregation"]
    );
}

/// §9 段 1 の受入: 1 ページ 20・全体 100 の上限。
#[tokio::test]
async fn item_limits_per_page_and_per_report() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let items = |n: usize| (0..n).map(|_| item(f.numeric, "average", None)).collect();

    let edge = report_payload("20", "daily", vec![items(MAX_ITEMS_PER_PAGE)]);
    svc.create(&edge).await.expect("1 ページ 20 は通る");
    let over = report_payload("21", "daily", vec![items(MAX_ITEMS_PER_PAGE + 1)]);
    assert_eq!(create_err(&svc, &over).await, ["pages[0].items"]);

    // 20 × 5 = 100 は通り、101 は全体の上限で断られる。
    let hundred = report_payload("100", "monthly", (0..5).map(|_| items(20)).collect());
    svc.create(&hundred).await.expect("全体 100 は通る");
    let mut pages: Vec<Vec<Value>> = (0..5).map(|_| items(20)).collect();
    pages.push(items(1));
    assert_eq!(
        create_err(&svc, &report_payload("101", "monthly", pages)).await,
        ["pages"]
    );
    // 空のページは断る（ページ数を全体の上限で縛るため）。
    assert_eq!(
        create_err(&svc, &report_payload("empty", "daily", vec![vec![]])).await,
        ["pages[0].items"]
    );
}

/// 更新は全項目置換（ページ・項目も入れ替わる）で、版の確かめがある。
#[tokio::test]
async fn update_replaces_everything_and_a_stale_revision_is_refused() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let created = svc.create(&valid_payload(&f, "日報")).await.unwrap();

    let mut edit = report_payload(
        "日報改",
        "monthly",
        vec![
            vec![item(f.ring, "integral", Some("m3"))],
            vec![item(f.numeric, "average", None)],
        ],
    );
    edit.expected_revision = Some(created.revision);
    edit.enabled = Some(false);
    let updated = svc.update(created.id, &edit).await.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.kind, "monthly");
    assert!(!updated.enabled);
    assert_eq!(updated.pages.len(), 2);
    assert_eq!(updated.pages[0].items[0].tag_id, f.ring);
    let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM report_items")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(items, 2, "古い項目は残らない");

    // 古い版は拒否（REST の 409 の判定に乗る）。保存は変わらない。
    edit.name = "古い版".into();
    let err = svc.update(created.id, &edit).await.expect_err("古い版");
    assert!(is_revision_conflict(&err), "{err:?}");
    assert_eq!(fields(&err), ["expectedRevision"]);
    assert_eq!(svc.get(created.id).await.unwrap(), updated);

    // 版を省いた更新は断る（欠落でも同じ）。保存は変わらず、版も進まない。
    let mut again = edit.clone();
    again.name = "日報改".into();
    again.expected_revision = None;
    let err = svc.update(created.id, &again).await.expect_err("版なし");
    assert_eq!(fields(&err), ["expectedRevision"]);
    assert_eq!(svc.get(created.id).await.unwrap(), updated);
    // 今の版なら通り、自分の名前での更新は重複にならない。
    again.expected_revision = Some(updated.revision);
    assert_eq!(svc.update(created.id, &again).await.unwrap().revision, 3);
    // 存在しない帳票。
    assert!(matches!(
        svc.update(9999, &again).await,
        Err(BantoError::NotFound { .. })
    ));
    assert!(matches!(
        svc.get(9999).await,
        Err(BantoError::NotFound { .. })
    ));
}

/// 削除はページ・項目も消す。一覧は名前順で件数つき。
#[tokio::test]
async fn delete_removes_pages_and_items_and_list_counts_them() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let b = svc.create(&valid_payload(&f, "b帳票")).await.unwrap();
    let a = svc.create(&valid_payload(&f, "a帳票")).await.unwrap();
    let list = svc.list().await.unwrap();
    assert_eq!(
        list.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["a帳票", "b帳票"]
    );
    assert_eq!((list[0].page_count, list[0].item_count), (1, 3));

    assert_eq!(svc.delete(a.id).await.unwrap(), "a帳票");
    assert!(matches!(
        svc.delete(a.id).await,
        Err(BantoError::NotFound { .. })
    ));
    let (pages, items) = child_counts(&f.pool).await;
    assert!(pages > 0 && items > 0, "b の分が残る");
    svc.delete(b.id).await.unwrap();
    assert_eq!(child_counts(&f.pool).await, (0, 0));
}

/// FK の CASCADE（アプリの明示の削除に頼らず、帳票の行を直接消しても子が消える）。
#[tokio::test]
async fn deleting_the_report_row_cascades_in_the_schema() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let r = svc.create(&valid_payload(&f, "日報")).await.unwrap();
    sqlx::query("DELETE FROM reports WHERE id = ?")
        .bind(r.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM report_items")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

/// 写し: 名前だけ変えて丸ごと複製し、版は 1。名前の空・重複は断る。元は変わらない。
#[tokio::test]
async fn duplicate_copies_the_definition_under_a_new_name() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let mut p = valid_payload(&f, "日報");
    p.title = Some("表題".into());
    p.stamp_labels = vec!["担当".into(), "確認".into(), "承認".into()];
    p.pages[0].heading = Some("1 ページ".into());
    p.pages[0].items[0].heading = Some("水温".into());
    p.pages[0].items[0].decimals = Some(2);
    p.pages[0].items[0].tail_sum = Some(true);
    let src = svc.create(&p).await.unwrap();
    let src = svc
        .update(src.id, &{
            let mut e = p.clone();
            e.expected_revision = Some(1);
            e
        })
        .await
        .unwrap();
    assert_eq!(src.revision, 2);

    let copy = svc.duplicate(src.id, " 日報の写し ").await.unwrap();
    assert_ne!(copy.id, src.id);
    assert_eq!(copy.name, "日報の写し");
    assert_eq!(copy.revision, 1);
    assert_eq!(
        (
            &copy.kind,
            copy.enabled,
            &copy.title,
            &copy.stamp_labels,
            &copy.pages
        ),
        (
            &src.kind,
            src.enabled,
            &src.title,
            &src.stamp_labels,
            &src.pages
        )
    );
    assert_eq!(svc.get(src.id).await.unwrap(), src);

    assert_eq!(
        fields(&svc.duplicate(src.id, "日報").await.expect_err("同名")),
        ["name"]
    );
    assert_eq!(
        fields(&svc.duplicate(src.id, "  ").await.expect_err("空")),
        ["name"]
    );
    assert!(matches!(
        svc.duplicate(9999, "x").await,
        Err(BantoError::NotFound { .. })
    ));
    // 写しは元と独立（片方を消してももう片方は残る）。
    svc.delete(src.id).await.unwrap();
    assert_eq!(svc.get(copy.id).await.unwrap().pages, src.pages);
}

/// 写しも作成と同じ検証を通す: 保存後にタグの積算の設定が `none` になると、写しは
/// 検証の誤りで断られ、帳票は増えない。
#[tokio::test]
async fn duplicate_is_validated_like_create() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let src = svc
        .create(&report_payload(
            "積算",
            "daily",
            vec![vec![item(f.rate, "integral", Some("m3"))]],
        ))
        .await
        .unwrap();
    TagIntegrationService::new(f.pool.clone())
        .update(
            f.rate,
            &TagIntegrationPayload {
                kind: Some("none".into()),
                ..Default::default()
            },
        )
        .await
        .expect("integration none");
    let err = svc.duplicate(src.id, "積算の写し").await.expect_err("検証");
    assert_eq!(fields(&err), ["pages[0].items[0].aggregation"]);
    assert_eq!(svc.list().await.unwrap().len(), 1);
}

/// §9 段 1 の受入: 項目が参照するタグの削除は、表示グループと同じく断る（参照元の帳票の
/// 名前を並べる）。外せば消せる。
#[tokio::test]
async fn deleting_a_tag_used_by_a_report_is_refused_with_the_report_names() {
    let f = fixture().await;
    let svc = ReportService::new(f.pool.clone());
    let groups = DisplayGroupService::new(f.pool.clone());
    let a = svc.create(&valid_payload(&f, "日報A")).await.unwrap();
    svc.create(&report_payload(
        "月報B",
        "monthly",
        vec![vec![item(f.numeric, "average", None)]],
    ))
    .await
    .unwrap();

    let err = groups
        .delete_tag_unless_referenced(&f.tags, f.numeric)
        .await
        .expect_err("帳票が使うタグが消せてしまった");
    let BantoError::Validation { field_errors } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(field_errors.len(), 1);
    assert_eq!(field_errors[0].field, TAG_REFERENCED_FIELD);
    assert!(
        field_errors[0].message.contains("「日報A」「月報B」"),
        "{}",
        field_errors[0].message
    );
    assert!(f.tags.get(f.numeric).await.is_ok(), "タグは残っている");
    // 積算の設定の行も残る（削除は全体が断られる）。
    assert!(f.tags.get(f.rate).await.is_ok());

    // 外せば消せる（帳票を更新して項目から外す）。
    let mut edit = report_payload(
        "日報A",
        "daily",
        vec![vec![item(f.rate, "integral", Some("m3"))]],
    );
    edit.expected_revision = Some(a.revision);
    svc.update(a.id, &edit).await.unwrap();
    let b_id = svc.list().await.unwrap()[1].id;
    svc.delete(b_id).await.unwrap();
    groups
        .delete_tag_unless_referenced(&f.tags, f.numeric)
        .await
        .expect("外せば消せる");
    // 使われているタグ（rate）はまだ断られる。
    assert!(groups
        .delete_tag_unless_referenced(&f.tags, f.rate)
        .await
        .is_err());
}
