//! `crate::tag_integration` の単体テスト（検証・CRUD・楽観ロック・タグの削除との
//! 連動）。REST の経路は `rest::tag_integration` のテスト、Tauri の経路は `src-tauri`。

use super::*;
use crate::display_groups::tests::seed_tags;
use crate::display_groups::DisplayGroupService;
use crate::revision::is_revision_conflict;
use banto_core::BantoError;
use banto_tags::TagService;
use sqlx::SqlitePool;

async fn service_with_tags(n: usize) -> (TagIntegrationService, TagService, Vec<i64>, SqlitePool) {
    let pool = crate::db::init_db_memory().await.expect("init_db_memory");
    let (tags, ids) = seed_tags(&pool, n).await;
    (TagIntegrationService::new(pool.clone()), tags, ids, pool)
}

fn payload(
    kind: Option<&str>,
    ring_size: Option<f64>,
    rate_unit: Option<&str>,
    expected_revision: Option<i64>,
) -> TagIntegrationPayload {
    TagIntegrationPayload {
        kind: kind.map(str::to_string),
        ring_size,
        rate_unit: rate_unit.map(str::to_string),
        expected_revision,
    }
}

fn fields(err: &BantoError) -> Vec<String> {
    match err {
        BantoError::Validation { field_errors } => {
            field_errors.iter().map(|fe| fe.field.clone()).collect()
        }
        other => panic!("検証エラーではない: {other:?}"),
    }
}

/// 検証の総当たり（純関数）。
#[test]
fn validation_table() {
    let ok = [
        ("u16", payload(None, None, None, None)),
        ("u16", payload(Some("none"), None, None, None)),
        ("f32", payload(Some("rate"), None, Some("perHour"), None)),
        ("f32", payload(Some("rate"), None, Some("perMinute"), None)),
        ("f32", payload(Some("rate"), None, Some("perSecond"), None)),
        (
            "u16",
            payload(Some("ringCounter"), Some(1000.0), None, None),
        ),
        // 文字列・bool でも「設定なし」は通る。
        ("string", payload(Some("none"), None, None, None)),
        ("bit", payload(None, None, None, None)),
    ];
    for (data_type, p) in ok {
        assert!(validate_integration_for(data_type, &p).is_ok(), "{p:?}");
    }
    let bad: [(&str, TagIntegrationPayload, Vec<&str>); 13] = [
        (
            "u16",
            payload(Some("ringCounter"), None, None, None),
            vec!["ringSize"],
        ),
        (
            "u16",
            payload(Some("ringCounter"), Some(0.0), None, None),
            vec!["ringSize"],
        ),
        (
            "u16",
            payload(Some("ringCounter"), Some(-5.0), None, None),
            vec!["ringSize"],
        ),
        (
            "u16",
            payload(Some("ringCounter"), Some(f64::NAN), None, None),
            vec!["ringSize"],
        ),
        (
            "u16",
            payload(Some("ringCounter"), Some(f64::INFINITY), None, None),
            vec!["ringSize"],
        ),
        (
            "f32",
            payload(Some("rate"), None, None, None),
            vec!["rateUnit"],
        ),
        (
            "f32",
            payload(Some("rate"), None, Some("perDay"), None),
            vec!["rateUnit"],
        ),
        (
            "f32",
            payload(Some("rate"), Some(10.0), Some("perHour"), None),
            vec!["ringSize"],
        ),
        (
            "u16",
            payload(Some("none"), Some(10.0), Some("perHour"), None),
            vec!["ringSize", "rateUnit"],
        ),
        (
            "u16",
            payload(Some("ringCounter"), Some(10.0), Some("perHour"), None),
            vec!["rateUnit"],
        ),
        ("u16", payload(Some("sum"), None, None, None), vec!["kind"]),
        (
            "string",
            payload(Some("rate"), None, Some("perHour"), None),
            vec!["kind"],
        ),
        (
            "bit",
            payload(Some("ringCounter"), Some(10.0), None, None),
            vec!["kind"],
        ),
    ];
    for (data_type, p, expected) in bad {
        let err = validate_integration_for(data_type, &p).expect_err("通ってしまった");
        assert_eq!(fields(&err), expected, "{p:?} / {data_type}");
    }
    // bool 型の別名も断る。
    let err = validate_integration_for("bool", &payload(Some("rate"), None, Some("perHour"), None))
        .unwrap_err();
    assert_eq!(fields(&err), ["kind"]);
}

/// 既定は設定なし（`none`・版 0）で一覧に出ない。タグが無ければ `NotFound`。
#[tokio::test]
async fn unset_tags_read_as_none_and_missing_tags_are_not_found() {
    let (svc, _tags, ids, _pool) = service_with_tags(1).await;
    assert_eq!(
        svc.get(ids[0]).await.unwrap(),
        TagIntegration::unset(ids[0])
    );
    assert!(svc.list().await.unwrap().is_empty());
    assert!(matches!(
        svc.get(9999).await,
        Err(BantoError::NotFound { .. })
    ));
    assert!(matches!(
        svc.update(9999, &payload(Some("none"), None, None, None))
            .await,
        Err(BantoError::NotFound { .. })
    ));
}

/// 種類ごとの保存の一巡・全項目置換・楽観ロック・タグの型の検証（DB 経由）。
#[tokio::test]
async fn update_round_trips_each_kind_and_enforces_the_expected_revision() {
    let (svc, _tags, ids, _pool) = service_with_tags(2).await;

    let rate = svc
        .update(
            ids[0],
            &payload(Some("rate"), None, Some("perHour"), Some(0)),
        )
        .await
        .expect("rate");
    assert_eq!(rate.tag_name, "tag0");
    assert_eq!(rate.integration.kind, "rate");
    assert_eq!(rate.integration.rate_unit.as_deref(), Some("perHour"));
    assert_eq!(rate.integration.ring_size, None);
    assert_eq!(rate.integration.revision, 1);
    assert_eq!(svc.get(ids[0]).await.unwrap(), rate.integration);

    // 古い版は断られ、値は変わらない。
    let err = svc
        .update(ids[0], &payload(Some("none"), None, None, Some(0)))
        .await
        .expect_err("古い版で保存できてしまった");
    assert!(is_revision_conflict(&err), "{err:?}");
    assert_eq!(svc.get(ids[0]).await.unwrap(), rate.integration);

    // ringCounter へ置換: rate_unit は消える。
    let ring = svc
        .update(
            ids[0],
            &payload(Some("ringCounter"), Some(1000.0), None, Some(1)),
        )
        .await
        .unwrap();
    assert_eq!(ring.integration.kind, "ringCounter");
    assert_eq!(ring.integration.ring_size, Some(1000.0));
    assert_eq!(ring.integration.rate_unit, None);
    assert_eq!(ring.integration.revision, 2);

    // 検証エラーは保存せず版も進めない。
    let err = svc
        .update(
            ids[0],
            &payload(Some("ringCounter"), Some(0.0), None, Some(2)),
        )
        .await
        .unwrap_err();
    assert_eq!(fields(&err), ["ringSize"]);
    assert_eq!(svc.get(ids[0]).await.unwrap().revision, 2);

    // none で保存: 行は残り、版が進む。
    let none = svc
        .update(ids[0], &payload(None, None, None, Some(2)))
        .await
        .unwrap();
    assert_eq!(none.integration.kind, "none");
    assert_eq!(none.integration.revision, 3);
    assert_eq!(svc.list().await.unwrap(), vec![none.integration.clone()]);

    // 版を省略した保存は確かめない。
    svc.update(
        ids[1],
        &payload(Some("rate"), None, Some("perSecond"), None),
    )
    .await
    .expect("版の省略");
}

/// 文字列・bit のタグには kind を付けられず、存在しないタグは NotFound（DB 経由）。
#[tokio::test]
async fn string_and_bit_tags_reject_integration() {
    let (svc, _tags, ids, pool) = service_with_tags(2).await;
    for (id, data_type) in [(ids[0], "string"), (ids[1], "bit")] {
        sqlx::query("UPDATE tags SET data_type = ? WHERE id = ?")
            .bind(data_type)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        let err = svc
            .update(id, &payload(Some("rate"), None, Some("perHour"), None))
            .await
            .expect_err(data_type);
        assert_eq!(fields(&err), ["kind"], "{data_type}");
        assert_eq!(svc.get(id).await.unwrap().revision, 0);
    }
}

/// タグを消すと、そのタグの積算の設定の行も同じトランザクションで消える。参照
/// されて削除を断られたタグの行は残る。
#[tokio::test]
async fn deleting_a_tag_deletes_its_integration_in_the_same_transaction() {
    let (svc, tags, ids, pool) = service_with_tags(2).await;
    for &id in &ids {
        svc.update(id, &payload(Some("rate"), None, Some("perHour"), None))
            .await
            .unwrap();
    }
    let groups = DisplayGroupService::new(pool.clone());
    groups
        .create(&crate::display_groups::tests::payload(
            "ライン",
            "digital",
            &ids[1..],
        ))
        .await
        .unwrap();

    groups
        .delete_tag_unless_referenced(&tags, ids[0])
        .await
        .expect("参照されていないタグは消せる");
    groups
        .delete_tag_unless_referenced(&tags, ids[1])
        .await
        .expect_err("参照されているタグが消せてしまった");

    let remaining: Vec<i64> = sqlx::query_scalar("SELECT tag_id FROM recorder_tag_integration")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, vec![ids[1]], "消したタグの行だけが消える");
}

/// 型の変更の前の確認（best-effort のガード）: 設定（`none` 以外）のあるタグを
/// string・bool へ変える更新は `dataType` で断る。設定なし・`none`・数値への変更は通る。
#[tokio::test]
async fn type_change_to_string_or_bool_is_refused_only_while_an_integration_is_set() {
    let (svc, _tags, ids, pool) = service_with_tags(2).await;
    // 行なし・数値への変更・数値のままは通る。
    for dt in ["bit", "bool", "string", "i16", "u16"] {
        ensure_type_change_allowed(&pool, ids[0], dt)
            .await
            .expect(dt);
    }
    svc.update(
        ids[0],
        &payload(Some("ringCounter"), Some(1000.0), None, Some(0)),
    )
    .await
    .unwrap();
    for dt in ["bit", "bool", "string"] {
        let err = ensure_type_change_allowed(&pool, ids[0], dt)
            .await
            .expect_err(dt);
        assert_eq!(fields(&err), ["dataType"], "{dt}");
    }
    ensure_type_change_allowed(&pool, ids[0], "i16")
        .await
        .unwrap();
    // 別のタグは巻き込まない。
    ensure_type_change_allowed(&pool, ids[1], "bit")
        .await
        .unwrap();
    // kind = none に戻せば通る。
    svc.update(ids[0], &payload(Some("none"), None, None, Some(1)))
        .await
        .unwrap();
    ensure_type_change_allowed(&pool, ids[0], "bit")
        .await
        .unwrap();
}

/// 読み手の規則: string・bool の型や、値が kind に合わない行には当てない。
#[test]
fn effective_for_applies_only_settings_that_fit_the_type() {
    let row = |kind: &str, ring: Option<f64>, unit: Option<&str>| TagIntegration {
        tag_id: 1,
        kind: kind.to_string(),
        ring_size: ring,
        rate_unit: unit.map(str::to_string),
        revision: 1,
    };
    let ring = row("ringCounter", Some(1000.0), None);
    let rate = row("rate", None, Some("perHour"));
    assert_eq!(
        effective_for("u16", &ring),
        Some(EffectiveIntegration::RingCounter { ring_size: 1000.0 })
    );
    assert_eq!(
        effective_for("f32", &rate),
        Some(EffectiveIntegration::Rate {
            unit: "perHour".to_string()
        })
    );
    for dt in ["bit", "bool", "string"] {
        assert_eq!(effective_for(dt, &ring), None, "{dt}");
        assert_eq!(effective_for(dt, &rate), None, "{dt}");
    }
    assert_eq!(effective_for("u16", &row("none", None, None)), None);
    // 値が kind に合わない（手編集・旧い行）。
    assert_eq!(effective_for("u16", &row("ringCounter", None, None)), None);
    assert_eq!(
        effective_for("u16", &row("ringCounter", Some(0.0), None)),
        None
    );
    assert_eq!(effective_for("u16", &row("rate", None, None)), None);
    assert_eq!(
        effective_for("u16", &row("rate", None, Some("perDay"))),
        None
    );
    assert_eq!(effective_for("u16", &row("bogus", None, None)), None);
}
