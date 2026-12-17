//! 履歴の読み出し（D-3a）のテスト。データファイルは `banto-tstore` の
//! `TsWriter` + `ManualClock` で作る（手書きの SQL にしない - 本物の収集が
//! 書くのと同じ形を読むため。`banto-tsquery` の `tests/common` と同じ作法）。

use std::sync::Arc;

use banto_collect::CollectorOptions;
use banto_tags::{
    CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
    TagInput, TagService,
};
use banto_tstore::{GroupConfig, ManualClock, StoreConfig, TagColumn, TsWriter};

use super::*;
use crate::collect::{CollectorState, StartGate};
use crate::db::init_db_memory;
use crate::test_support::TempDir;

/// 2026-07-12T00:00:00Z（`banto-tsquery` のテストと同じ基準日）+ 3 時間。
/// ローカル日付（+09:00）でも同じ日に収まる。
pub(in crate::collect) const BASE_MS: i64 = 20_646 * 86_400_000 + 3 * 3_600_000;
pub(in crate::collect) const OFFSET_MS: i64 = 9 * 3_600_000;

fn field_names(err: BantoError) -> Vec<String> {
    match err {
        BantoError::Validation { field_errors } => {
            field_errors.into_iter().map(|e| e.field).collect()
        }
        other => panic!("Validation を期待したが {other:?}"),
    }
}

// --- 要求の検証（上限） -------------------------------------------------------

/// 31 日（2026-11-19 オーナー決定）ちょうどは通り、31 日 + 1ms は拒否する。
/// 点の予算（bins・本数）は期間に依らず付いたまま。
#[test]
fn the_window_limit_is_31_days() {
    assert_eq!(HISTORY_MAX_WINDOW_MS, 31 * 24 * 3_600_000);
    validate_history_request(&[1], 0, HISTORY_MAX_WINDOW_MS, HISTORY_MAX_BINS as u64)
        .expect("31 日ちょうどは通る");
    assert_eq!(
        field_names(
            validate_history_request(&[1], 0, HISTORY_MAX_WINDOW_MS + 1, HISTORY_MAX_BINS as u64)
                .unwrap_err()
        ),
        vec!["toMs"]
    );
    // 長い期間でも bins の上限は外れたまま通らない（本数 × bins の予算は、16 本 × 2000 で
    // ちょうど 32000 なので、いまの上限では bins の上限が先に効く）。
    assert_eq!(
        field_names(
            validate_history_request(&[1, 2, 3, 4, 5], 0, HISTORY_MAX_WINDOW_MS, 2001).unwrap_err()
        ),
        vec!["bins"]
    );
}

/// 長い読み出しの境界: 幅が 1 時間ちょうどは短い側、1ms 超えで長い側。
///
/// 反証: `is_long` の比較を `>=` にすると、ちょうど 1 時間が長い側になって落ちる。
#[test]
fn the_long_read_boundary_is_strictly_beyond_one_hour() {
    let short = validate_history_request(&[1], 0, HISTORY_LONG_READ_THRESHOLD_MS, 10).unwrap();
    assert!(!short.is_long(), "ちょうど 1 時間は短い側");
    let long = validate_history_request(&[1], 0, HISTORY_LONG_READ_THRESHOLD_MS + 1, 10).unwrap();
    assert!(long.is_long());
    let tiny = validate_history_request(&[1], 10, 11, 10).unwrap();
    assert!(!tiny.is_long());
    assert_eq!(HISTORY_LONG_READ_THRESHOLD_MS, 3_600_000);
    assert_eq!(HISTORY_LONG_READ_PERMITS, 2);
    assert_eq!(HISTORY_LONG_READ_TIMEOUT, Duration::from_secs(30));
}

/// 絞り: 札 2 枚が埋まっている間、3 本目は待たされ、30 秒で打ち切られる
/// （仮想時計。実時間は待たない）。打ち切っても**走っている読み出しは札を持ち
/// 続け**、終わって初めて札が戻る（= 実際に走る数が 2 本を超えない）。
///
/// 反証: 札を呼び出し側の timeout の内側で持つ（spawn しない・打ち切りで札を
/// 返す）形にすると、`available_permits() == 0` の確認か、3 本目の時点で
/// 走っているタスク数の確認が落ちる。
#[tokio::test(start_paused = true)]
async fn long_reads_are_limited_to_two_and_a_timed_out_read_keeps_its_permit() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    let gate = Arc::new(Semaphore::new(HISTORY_LONG_READ_PERMITS));
    let release = Arc::new(Notify::new());
    let running = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(AtomicUsize::new(0));

    let job = |tag: usize| {
        let release = release.clone();
        let running = running.clone();
        let started = started.clone();
        async move {
            started.fetch_add(1, Ordering::SeqCst);
            running.fetch_add(1, Ordering::SeqCst);
            release.notified().await;
            running.fetch_sub(1, Ordering::SeqCst);
            tag
        }
    };

    // 1・2 本目は長い待ち時間で走り出す。
    let first = tokio::spawn({
        let gate = gate.clone();
        let fut = job(1);
        async move { run_long_read(&gate, Duration::from_secs(3600), fut).await }
    });
    let second = tokio::spawn({
        let gate = gate.clone();
        let fut = job(2);
        async move { run_long_read(&gate, Duration::from_secs(3600), fut).await }
    });
    // 2 本が実際に走り出すまで譲る。
    while started.load(Ordering::SeqCst) < 2 {
        tokio::task::yield_now().await;
    }
    assert_eq!(gate.available_permits(), 0);

    // 3 本目は札が無いので走り出せず、30 秒で打ち切られる。
    let third = run_long_read(&gate, HISTORY_LONG_READ_TIMEOUT, job(3)).await;
    assert_eq!(third, Err(LongReadStop::TimedOut));
    assert_eq!(
        started.load(Ordering::SeqCst),
        2,
        "3 本目は走り出していない"
    );
    assert_eq!(running.load(Ordering::SeqCst), 2);

    // 走っている 1 本を、待つ側が打ち切った後でも札は戻らない。
    let timed_out = {
        let gate = gate.clone();
        let release2 = release.clone();
        // 先に 1・2 本目を終わらせて札を空け、4 本目を長く走らせて打ち切る。
        release2.notify_waiters();
        assert_eq!(first.await.unwrap(), Ok(1));
        assert_eq!(second.await.unwrap(), Ok(2));
        while gate.available_permits() < 2 {
            tokio::task::yield_now().await;
        }
        run_long_read(&gate, Duration::from_secs(30), job(4)).await
    };
    assert_eq!(timed_out, Err(LongReadStop::TimedOut));
    assert_eq!(
        running.load(Ordering::SeqCst),
        1,
        "打ち切っても裏で走っている"
    );
    assert_eq!(gate.available_permits(), 1, "走っている間は札を持ち続ける");

    release.notify_waiters();
    while gate.available_permits() < 2 {
        tokio::task::yield_now().await;
    }
    assert_eq!(running.load(Ordering::SeqCst), 0);
}

/// 上限ちょうどは通り、1 つでも超えたら該当フィールドの誤りになる。
///
/// 反証: `HISTORY_MAX_WINDOW_MS` の比較を `>=` にすると「ちょうど 31 日」が
/// 落ちる。重複除去を外すと「同じ ID を 9 回」が `tagIds` の誤りになって落ちる。
#[test]
fn request_limits_accept_the_boundary_and_reject_one_beyond() {
    let eight: Vec<i64> = (1..=8).collect();
    let ok = validate_history_request(&eight, 0, HISTORY_MAX_WINDOW_MS, 600)
        .expect("8 本・ちょうど 31 日は通る");
    assert_eq!(ok.tag_ids(), eight.as_slice());

    // 重複は 1 本に数え、最初に現れた順を保つ。
    let dup = validate_history_request(&[3, 1, 3, 3, 1, 3, 1, 3, 3], 0, 1, 1)
        .expect("重複は 1 本に数える");
    assert_eq!(dup.tag_ids(), &[3, 1]);

    validate_history_request(&[1], 0, 1, HISTORY_MAX_BINS as u64)
        .expect("bins = 上限ちょうどは通る");

    let sixteen: Vec<i64> = (1..=16).collect();
    validate_history_request(&sixteen, 0, 1, 1).expect("16 本ちょうどは通る");
    let seventeen: Vec<i64> = (1..=17).collect();
    assert_eq!(
        field_names(validate_history_request(&seventeen, 0, 1, 1).unwrap_err()),
        vec!["tagIds"]
    );
    assert_eq!(
        field_names(validate_history_request(&[], 0, 1, 1).unwrap_err()),
        vec!["tagIds"]
    );
    assert_eq!(
        field_names(validate_history_request(&[1], 0, HISTORY_MAX_WINDOW_MS + 1, 1).unwrap_err()),
        vec!["toMs"],
        "31 日を 1ms でも超えたら拒否する"
    );
    assert_eq!(
        field_names(validate_history_request(&[1], 5, 5, 1).unwrap_err()),
        vec!["toMs"],
        "from == to は拒否する"
    );
    assert_eq!(
        field_names(validate_history_request(&[1], 6, 5, 1).unwrap_err()),
        vec!["toMs"]
    );
    assert_eq!(
        field_names(validate_history_request(&[1], 0, 1, 0).unwrap_err()),
        vec!["bins"]
    );
    assert_eq!(
        field_names(validate_history_request(&[1], 0, 1, HISTORY_MAX_BINS as u64 + 1).unwrap_err()),
        vec!["bins"]
    );
    // 誤りはまとめて返す。
    assert_eq!(
        field_names(validate_history_request(&[], 1, 0, 0).unwrap_err()),
        vec!["tagIds", "toMs", "bins"]
    );
    // 極端な端でも幅の計算が溢れない（i128 で測る）。
    assert_eq!(
        field_names(validate_history_request(&[1], i64::MIN, i64::MAX, 1).unwrap_err()),
        vec!["toMs"]
    );
    assert_eq!(
        field_names(validate_history_request(&[1], i64::MAX, i64::MIN, 1).unwrap_err()),
        vec!["toMs"]
    );
}

/// 応答全体の点の数の予算（タグの本数 × `bins` ≤ `HISTORY_MAX_POINTS`）と、
/// 系列あたりの `bins` の上限（`HISTORY_MAX_BINS`）の境界。PR #536 の
/// オーナーレビュー P1（`MAX_TARGET_BINS` を HTTP の上限にしていた）。
///
/// 反証: 本数の上限を 16 より大きくすると 17 本の誤りの判定が落ちる。
#[test]
fn the_response_budget_accepts_the_boundary_and_rejects_one_beyond() {
    let eight: Vec<i64> = (1..=8).collect();
    let five: Vec<i64> = (1..=5).collect();
    let sixteen: Vec<i64> = (1..=16).collect();
    assert_eq!(HISTORY_MAX_BINS, 2000);
    assert_eq!(HISTORY_MAX_POINTS, 32000);

    // ちょうど予算（16 × 2000 = 32000）と、それ以下は通る。
    validate_history_request(&sixteen, 0, 1, 2000).expect("16 × 2000 は通る");
    validate_history_request(&eight, 0, 1, 2000).expect("8 × 2000 は通る");
    validate_history_request(&five, 0, 1, 2000).expect("5 × 2000 は通る");
    validate_history_request(&[1, 2, 3, 4], 0, 1, 2000).expect("4 × 2000 は通る");
    // 重複は 1 本に数える（16 個並べても 8 本）。
    let doubled: Vec<i64> = eight.iter().chain(eight.iter()).copied().collect();
    validate_history_request(&doubled, 0, 1, 2000).expect("重複は数えない");

    // 1 つでも超えたら bins の誤り（本数 × bins が 32000 を超える組は、
    // bins ≤ 2000 の上限で 16 本までは起きない。予算の判定そのものは
    // 本数が増えたときの保険として残してある）。
    assert_eq!(
        field_names(validate_history_request(&sixteen, 0, 1, 2001).unwrap_err()),
        vec!["bins"]
    );
    // 系列あたりの上限は本数に依らない。
    assert_eq!(
        field_names(validate_history_request(&[1], 0, 1, 2001).unwrap_err()),
        vec!["bins"]
    );
    // 本数の誤りがあるときは予算の誤りを重ねない。
    let seventeen: Vec<i64> = (1..=17).collect();
    assert_eq!(
        field_names(validate_history_request(&seventeen, 0, 1, 2000).unwrap_err()),
        vec!["tagIds"]
    );
}

/// 割り直し（`fit_to_bins`）: `bins` 以下ならそのまま、超えたら幅
/// `ceil(width / bins)` の区間で最小の最小・最大の最大に畳む（null は値の
/// ある点に負ける。区間が全部 null なら null）。
#[test]
fn points_beyond_bins_are_folded_into_envelopes() {
    let p = |t_ms, v: Option<f64>| {
        (
            HistoryPoint {
                t_ms,
                min: v,
                max: v,
            },
            v.map_or_else(Vec::new, |_| vec![0]),
        )
    };
    let few = vec![p(0, Some(1.0)), p(5, None)];
    assert_eq!(fit_to_bins(few.clone(), 0, 9, 2), (few, None));

    // 幅 10ms を 2 区間（5ms ずつ）に。
    let many = vec![
        p(0, None),
        p(1, Some(3.0)),
        p(4, Some(-1.0)),
        p(5, None),
        p(9, None),
    ];
    let (folded, bin_ms) = fit_to_bins(many, 0, 9, 2);
    assert_eq!(bin_ms, Some(5));
    assert_eq!(
        folded,
        vec![
            (
                HistoryPoint {
                    t_ms: 0,
                    min: Some(-1.0),
                    max: Some(3.0)
                },
                vec![0]
            ),
            p(5, None),
        ]
    );

    // 単位の違う値の点が同じ区間に入っても値は落とさず、点は両方の単位を持つ（#1306 読み出し
    // ③c-2 のオーナーの再レビュー: 単位の変更はたいてい表示の付け直し）。
    let mixed = vec![
        p(0, Some(1.0)),
        (p(1, Some(2.0)).0, vec![1]),
        (p(5, Some(3.0)).0, vec![1]),
        p(9, None),
    ];
    let (folded, _) = fit_to_bins(mixed, 0, 9, 2);
    assert_eq!(
        folded,
        vec![
            (
                HistoryPoint {
                    t_ms: 0,
                    min: Some(1.0),
                    max: Some(2.0)
                },
                vec![0, 1]
            ),
            (p(5, Some(3.0)).0, vec![1]),
        ]
    );
    let spans = [
        banto_tsquery::UnitSpan {
            from_ms: 0,
            to_ms: 0,
            unit: Some("MPa".to_string()),
        },
        banto_tsquery::UnitSpan {
            from_ms: 1,
            to_ms: 5,
            unit: Some("kPa".to_string()),
        },
    ];
    assert_eq!(
        unit_spans_of(&folded, &spans),
        vec![
            HistoryUnitSpan {
                from_ms: 0,
                to_ms: 0,
                unit: Some("MPa".to_string()),
            },
            HistoryUnitSpan {
                from_ms: 0,
                to_ms: 5,
                unit: Some("kPa".to_string()),
            },
        ],
        "同じ点が両方の単位の区間に入る"
    );
}

#[test]
fn tag_ids_are_parsed_from_a_comma_separated_list() {
    assert_eq!(parse_tag_ids("1,2, 3").unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_tag_ids("  ").unwrap(), Vec::<i64>::new());
    assert_eq!(
        field_names(parse_tag_ids("1,,2").unwrap_err()),
        vec!["tagIds"]
    );
    assert_eq!(
        field_names(parse_tag_ids("1,a").unwrap_err()),
        vec!["tagIds"]
    );
}

// --- 公開する形への変換 -------------------------------------------------------

/// 欠測（`Gap`）も非有限（NaN・±∞。包絡の片端だけでも）も、点ごと `null`。
///
/// 反証: `point_from_bin` の `is_finite()` の条件を外すと、∞ がそのまま
/// `Some` で残って落ちる（JSON では `null` になり、欠測と見分けが付かない）。
#[test]
fn gaps_and_non_finite_envelopes_become_null() {
    let null = |t_ms| HistoryPoint {
        t_ms,
        min: None,
        max: None,
    };
    assert_eq!(point_from_bin(1, BinValue::Gap), null(1));
    assert_eq!(
        point_from_bin(
            2,
            BinValue::Range {
                min: f64::NAN,
                max: 1.0
            }
        ),
        null(2)
    );
    assert_eq!(
        point_from_bin(
            3,
            BinValue::Range {
                min: 0.0,
                max: f64::INFINITY
            }
        ),
        null(3)
    );
    assert_eq!(
        point_from_bin(
            4,
            BinValue::Range {
                min: f64::NEG_INFINITY,
                max: f64::NEG_INFINITY
            }
        ),
        null(4)
    );
    assert_eq!(
        point_from_bin(5, BinValue::Range { min: 0.0, max: 0.0 }),
        HistoryPoint {
            t_ms: 5,
            min: Some(0.0),
            max: Some(0.0)
        },
        "0 は値として残る（null に潰さない）"
    );
}

/// ワイヤの綴り（`Readout` の判別共用体 + camelCase）。TS の型
/// （`collectAdmin.ts` の `CollectHistory`）と対。
#[test]
fn the_wire_shape_is_camel_case_inside_a_readout() {
    let readout = Readout::Ready {
        data: CollectHistory {
            from_ms: 1,
            to_ms: 2,
            series: vec![HistorySeries {
                tag_id: 7,
                simulation: true,
                bin_ms: 1000,
                points: vec![HistoryPoint {
                    t_ms: 1,
                    min: None,
                    max: None,
                }],
                unreadable: false,
                gaps: vec![HistoryGap {
                    from_ms: 1,
                    to_ms: 2,
                }],
                unit_spans: vec![HistoryUnitSpan {
                    from_ms: 1,
                    to_ms: 1,
                    unit: Some("kPa".to_string()),
                }],
            }],
            unknown_tag_ids: vec![9],
        },
    };
    assert_eq!(
        serde_json::to_value(&readout).unwrap(),
        serde_json::json!({
            "state": "ready",
            "data": {
                "fromMs": 1,
                "toMs": 2,
                "series": [{
                    "tagId": 7,
                    "simulation": true,
                    "binMs": 1000,
                    "points": [{ "tMs": 1, "min": null, "max": null }],
                    "unreadable": false,
                    "gaps": [{ "fromMs": 1, "toMs": 2 }],
                    "unitSpans": [{ "fromMs": 1, "toMs": 1, "unit": "kPa" }]
                }],
                "unknownTagIds": [9]
            }
        })
    );
}

// --- データファイルを読む ---------------------------------------------------

pub(in crate::collect) async fn connection(pool: &SqlitePool, name: &str, simulation: bool) -> i64 {
    PlcConnectionService::new(pool.clone())
        .create(PlcConnectionInput {
            name: name.to_string(),
            protocol: "modbus-tcp".to_string(),
            host: "127.0.0.1".to_string(),
            port: 502,
            unit_id: 1,
            enabled: true,
            simulation,
            word_order: String::new(),
            cpu_type: None,
            database: None,
            username: None,
            secrets: Default::default(),
            settings: None,
        })
        .await
        .expect("PLC 接続を登録できる")
        .id
}

pub(in crate::collect) async fn group(
    pool: &SqlitePool,
    name: &str,
    conn_id: i64,
    period_ms: i64,
) -> i64 {
    CollectionGroupService::new(pool.clone())
        .create(CollectionGroupInput {
            name: name.to_string(),
            plc_connection_id: conn_id,
            period_ms,
            enabled: true,
            default_writable: false,
            query_sql: None,
        })
        .await
        .expect("収集グループを登録できる")
        .id
}

pub(in crate::collect) async fn tag(pool: &SqlitePool, name: &str, group_id: i64) -> i64 {
    TagService::new(pool.clone())
        .create(TagInput {
            comment: None,
            name: name.to_string(),
            collection_group_id: group_id,
            address: "40001".to_string(),
            data_type: "u16".to_string(),
            string_length: None,
            string_encoding: "utf8".to_string(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            enabled: true,
            writable: false,
            write_kind: None,
            tag_kind: "plc".to_string(),
            expression: None,
            retain: false,
            expected_revision: None,
        })
        .await
        .expect("タグを登録できる")
        .id
}

pub(in crate::collect) fn column(tag_id: i64) -> TagColumn {
    TagColumn {
        key: format!("tag:{tag_id}"),
        name: format!("tag {tag_id}"),
        data_type: "f32".to_string(),
        unit: None,
        decimals: 0,
    }
}

pub(in crate::collect) fn group_config(
    group_id: i64,
    period_ms: u32,
    tag_ids: &[i64],
) -> GroupConfig {
    GroupConfig {
        key: format!("grp:{group_id}"),
        name: format!("group {group_id}"),
        period_ms,
        tags: tag_ids.iter().map(|id| column(*id)).collect(),
    }
}

fn values_of(series: &HistorySeries) -> Vec<(i64, Option<f64>)> {
    series
        .points
        .iter()
        .map(|p| {
            assert_eq!(p.min, p.max, "1 区間 1 サンプルなので min == max");
            (p.t_ms, p.min)
        })
        .collect()
}

/// 2 つの収集グループにまたがる要求・外したタグ・シミュレーション接続の
/// タグ・レジストリに居ないタグ・非有限の値を、1 つのデータディレクトリで
/// まとめて読む。
///
/// * グループ A（周期 1s）: `a1`（値 k）、`a2`（値 2k。k = 10 だけ +∞）。
///   `a_excluded` はレジストリにだけ居て、データファイルに列が無い
///   （= 開始時に外したタグ、#414 段階2）。
/// * グループ B（周期 2s）: `b1`（値 100 + k）。
/// * グループ S（シミュレーション接続）: `s1`。値は記録されない。
///
/// 反証: グループごとに束ねずに 1 つ目のグループのキーで全部読むと、`b1` が
/// 全部 `null` になって落ちる。要求順に並べ直さないと `series` の順が
/// グループ順（a1, a2, b1）になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tags_across_groups_are_merged_in_request_order_with_nulls_where_nothing_was_recorded() {
    let dir = TempDir::new();
    let data_dir = dir.path().join("data");
    let pool = init_db_memory().await.expect("init_db_memory");

    let real = connection(&pool, "real", false).await;
    let sim = connection(&pool, "sim", true).await;
    let grp_a = group(&pool, "A", real, 1000).await;
    let grp_b = group(&pool, "B", real, 2000).await;
    let grp_s = group(&pool, "S", sim, 1000).await;
    let a1 = tag(&pool, "a1", grp_a).await;
    let a2 = tag(&pool, "a2", grp_a).await;
    let a_excluded = tag(&pool, "a_excluded", grp_a).await;
    let b1 = tag(&pool, "b1", grp_b).await;
    let s1 = tag(&pool, "s1", grp_s).await;

    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    let writer = TsWriter::open(
        &data_dir,
        StoreConfig {
            groups: vec![
                group_config(grp_a, 1000, &[a1, a2]),
                group_config(grp_b, 2000, &[b1]),
            ],
        },
        clock,
    )
    .await
    .expect("writer を開ける");
    for k in 0..60_i64 {
        let t = BASE_MS + k * 1000;
        let a2_value = if k == 10 {
            f64::INFINITY
        } else {
            2.0 * k as f64
        };
        writer
            .append(
                &format!("grp:{grp_a}"),
                t,
                &[Some(k as f64), Some(a2_value)],
            )
            .await
            .expect("A に書ける");
        if k % 2 == 0 {
            writer
                .append(&format!("grp:{grp_b}"), t, &[Some(100.0 + k as f64)])
                .await
                .expect("B に書ける");
        }
    }
    writer.close().await.expect("writer を閉じる");

    let svc = CollectorService::new(pool.clone(), data_dir, crate::test_support::drivers());
    let unknown = 999_999;
    let request = validate_history_request(
        &[b1, a_excluded, a1, unknown, s1, a2],
        BASE_MS,
        BASE_MS + 59_999,
        60,
    )
    .expect("検証を通る");
    let Readout::Ready { data } = svc.history(&request).await else {
        panic!("読めるはず");
    };

    assert_eq!(data.from_ms, BASE_MS);
    assert_eq!(data.to_ms, BASE_MS + 59_999);
    assert_eq!(data.unknown_tag_ids, vec![unknown]);
    let order: Vec<i64> = data.series.iter().map(|s| s.tag_id).collect();
    assert_eq!(order, vec![b1, a_excluded, a1, s1, a2], "要求順に並ぶ");
    let by_id = |id: i64| data.series.iter().find(|s| s.tag_id == id).unwrap();

    // グループ A: 60 サンプル（周期 1s）。
    let a1_series = by_id(a1);
    assert_eq!(a1_series.bin_ms, 1000);
    assert!(!a1_series.simulation);
    let expected_a1: Vec<(i64, Option<f64>)> = (0..60_i64)
        .map(|k| (BASE_MS + k * 1000, Some(k as f64)))
        .collect();
    assert_eq!(values_of(a1_series), expected_a1);

    // +∞ を記録した 1 点だけ null、他は値のまま。
    let a2_values = values_of(by_id(a2));
    assert_eq!(a2_values.len(), 60);
    for (k, (t, v)) in a2_values.iter().enumerate() {
        assert_eq!(*t, BASE_MS + k as i64 * 1000);
        if k == 10 {
            assert_eq!(*v, None, "非有限の値が null に畳まれていない");
        } else {
            assert_eq!(*v, Some(2.0 * k as f64));
        }
    }

    // グループ B: 30 サンプル（周期 2s）、区間の幅も 2s。
    let b1_series = by_id(b1);
    assert_eq!(b1_series.bin_ms, 2000);
    let expected_b1: Vec<(i64, Option<f64>)> = (0..30_i64)
        .map(|i| (BASE_MS + i * 2000, Some(100.0 + 2.0 * i as f64)))
        .collect();
    assert_eq!(values_of(b1_series), expected_b1);

    // 外したタグ: 系列はあり（居ないタグではない）、値は全部 null。
    let excluded = by_id(a_excluded);
    assert!(!excluded.points.is_empty());
    assert!(
        excluded
            .points
            .iter()
            .all(|p| p.min.is_none() && p.max.is_none()),
        "{:?}",
        excluded.points
    );

    // シミュレーション: 印が付き、値は全部 null（記録されない）。
    let s1_series = by_id(s1);
    assert!(s1_series.simulation);
    assert!(!s1_series.points.is_empty());
    assert!(s1_series
        .points
        .iter()
        .all(|p| p.min.is_none() && p.max.is_none()));

    pool.close().await;
}

/// データファイルがまだ 1 つも無い（収集したことが無い）のは「読めない」では
/// なく、**読めて値が無い**。収集が走っていなくても `notRunning` にしない。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_data_files_yet_is_ready_with_nulls_not_unavailable() {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let t = tag(&pool, "t", grp).await;
    let svc = CollectorService::new(
        pool.clone(),
        dir.path().join("never-created"),
        crate::test_support::drivers(),
    );
    assert_eq!(svc.state(), CollectorState::Stopped);

    let request = validate_history_request(&[t], BASE_MS, BASE_MS + 9_999, 10).unwrap();
    let Readout::Ready { data } = svc.history(&request).await else {
        panic!("ファイルが無いだけで unavailable にしている");
    };
    assert_eq!(data.series.len(), 1);
    assert!(data.series[0]
        .points
        .iter()
        .all(|p| p.min.is_none() && p.max.is_none()));
    pool.close().await;
}

/// データファイルが壊れている・レジストリが読めないときは `unavailable`。
/// 公開する形には理由（ファイルのパスを含みうる）を載せない。
///
/// 反証: `history` の `Ok(Err(_))` 分岐を `Ready`（空の系列）にすると、
/// 「読めなかった」が「値が無い」に潰れて落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_store_or_registry_is_unavailable_without_a_reason() {
    let dir = TempDir::new();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    // 名前だけ正しい、中身が SQLite ではないデータファイル。
    std::fs::write(
        data_dir.join("20260712-001.sqlite3"),
        b"this is not a sqlite database, just garbage bytes for the test",
    )
    .unwrap();

    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let t = tag(&pool, "t", grp).await;
    let svc = CollectorService::new(pool.clone(), data_dir, crate::test_support::drivers());
    let request = validate_history_request(&[t], BASE_MS, BASE_MS + 9_999, 10).unwrap();

    let readout = svc.history(&request).await;
    assert_eq!(readout, Readout::Unavailable);
    assert_eq!(
        serde_json::to_value(&readout).unwrap(),
        serde_json::json!({ "state": "unavailable" }),
        "理由やパスを公開する形に載せている"
    );

    // レジストリ（設定 DB）が読めない。
    pool.close().await;
    assert_eq!(svc.history(&request).await, Readout::Unavailable);
}

/// **操作キューを通らない**（docs/implementation-checklist.md §5）: 収集の
/// 起動処理が止まったまま（ライフサイクルタスクが応答しない）でも、履歴は
/// すぐ読める。
///
/// 反証: `history` の中で `self.connection_status().await`（読み取りキュー）や
/// `self.state()` 以外のライフサイクルへの依頼を挟むと、ここで上限を過ぎて
/// 落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_does_not_wait_for_a_stuck_lifecycle_task() {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let t = tag(&pool, "t", grp).await;
    let gate = Arc::new(StartGate::default());
    let svc = CollectorService::new_for_test_gated(
        pool.clone(),
        dir.path().join("data"),
        CollectorOptions::default(),
        banto_collect::broker_client_factory(Arc::new(Default::default())),
        gate.clone(),
    );

    let starter = {
        let svc = svc.clone();
        tokio::spawn(async move { svc.start().await })
    };
    gate.entered.notified().await;
    assert_eq!(svc.state(), CollectorState::Starting);

    let request = validate_history_request(&[t], BASE_MS, BASE_MS + 9_999, 10).unwrap();
    let readout = tokio::time::timeout(Duration::from_secs(5), svc.history(&request))
        .await
        .expect("起動処理の後ろで待たされている");
    assert_eq!(readout.as_str(), "ready");

    gate.release.notify_one();
    let _ = starter.await.expect("start task");
    let _ = svc.stop().await;
    pool.close().await;
}

/// **素通しの経路でも点は `bins` 以下**（PR #536 のオーナーレビュー P1）。
/// `banto-tsquery` は区間の幅がグループの周期まで広がり、かつ行数が
/// `bins × 2` 以下なら行をそのまま返す。記録された周期（1s）より密に行が
/// ある（周期を縮めて収集し直した、など）と、`bins` を超える。
///
/// 0.5 秒おきに 120 行、`bins = 60` で読むと、`banto-tsquery` は 120 行を
/// 素通しで返し、ここで 1 秒ずつ 60 区間に畳む（区間 j は 2j と 2j+1）。
///
/// 反証: `read_history` の `fit_to_bins` を外すと 120 点が返って落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_passthrough_is_folded_down_to_bins() {
    let dir = TempDir::new();
    let data_dir = dir.path().join("data");
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let t = tag(&pool, "t", grp).await;

    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    let writer = TsWriter::open(
        &data_dir,
        StoreConfig {
            groups: vec![group_config(grp, 1000, &[t])],
        },
        clock,
    )
    .await
    .expect("writer を開ける");
    for k in 0..120_i64 {
        writer
            .append(&format!("grp:{grp}"), BASE_MS + k * 500, &[Some(k as f64)])
            .await
            .expect("書ける");
    }
    writer.close().await.expect("writer を閉じる");

    // 前提の確認: `banto-tsquery` 自体は 120 行を素通しで返す。
    let raw = TsQuery::new(&data_dir)
        .read_decimated(
            &format!("grp:{grp}"),
            &[format!("tag:{t}")],
            BASE_MS,
            BASE_MS + 59_999,
            60,
        )
        .await
        .expect("読める");
    assert_eq!(raw.bins.len(), 120, "素通しの前提が崩れている");

    let svc = CollectorService::new(pool.clone(), data_dir, crate::test_support::drivers());
    let request = validate_history_request(&[t], BASE_MS, BASE_MS + 59_999, 60).unwrap();
    let Readout::Ready { data } = svc.history(&request).await else {
        panic!("読めるはず");
    };
    let series = &data.series[0];
    assert_eq!(series.points.len(), 60, "bins を超えて返している");
    assert_eq!(series.bin_ms, 1000);
    for (j, point) in series.points.iter().enumerate() {
        let j = j as i64;
        assert_eq!(point.t_ms, BASE_MS + j * 1000);
        assert_eq!(point.min, Some((2 * j) as f64));
        assert_eq!(point.max, Some((2 * j + 1) as f64));
    }
    pool.close().await;
}

/// **ファイルが無い（欠測だけの）経路でも点は `bins` 以下**。予算いっぱいの
/// 要求（4 本 × 2000 区間 × 1 時間）で、どの系列も 2000 点以下。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_gap_only_path_never_exceeds_bins_at_the_budget() {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 100).await;
    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(tag(&pool, &format!("t{i}"), grp).await);
    }
    let svc = CollectorService::new(
        pool.clone(),
        dir.path().join("never-created"),
        crate::test_support::drivers(),
    );
    let request = validate_history_request(
        &ids,
        BASE_MS,
        BASE_MS + HISTORY_MAX_WINDOW_MS,
        HISTORY_MAX_BINS as u64,
    )
    .expect("予算ちょうどは通る");
    let Readout::Ready { data } = svc.history(&request).await else {
        panic!("読めるはず");
    };
    assert_eq!(data.series.len(), 4);
    let total: usize = data.series.iter().map(|s| s.points.len()).sum();
    assert!(total <= HISTORY_MAX_POINTS, "{total}");
    for series in &data.series {
        assert!(!series.points.is_empty());
        assert!(
            series.points.len() <= HISTORY_MAX_BINS,
            "{} 点",
            series.points.len()
        );
        assert!(series
            .points
            .iter()
            .all(|p| p.min.is_none() && p.max.is_none()));
    }
    pool.close().await;
}

/// 性能の計測（手元用）: 1 秒周期・8 タグ・31 日分の日次ファイルに対する、
/// 31 日窓・bins 1000（8 本 × 1000）の読み出し時間。
/// `cargo test -p chronogazer-core --release history_31d_perf -- --ignored --nocapture`。
/// 日数は環境変数 `HISTORY_PERF_DAYS`（既定 31）で減らせる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "手元の性能計測（データ生成が重い）"]
async fn history_31d_perf() {
    let days: i64 = std::env::var("HISTORY_PERF_DAYS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(31);
    let dir = TempDir::new();
    let data_dir = dir.path().join("data");
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp = group(&pool, "A", conn, 1000).await;
    let mut ids = Vec::new();
    for i in 0..8 {
        ids.push(tag(&pool, &format!("t{i}"), grp).await);
    }
    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    let writer = TsWriter::open(
        &data_dir,
        StoreConfig {
            groups: vec![group_config(grp, 1000, &ids)],
        },
        clock.clone(),
    )
    .await
    .expect("writer を開ける");
    // ローカル日付（+09:00）の 0 時から 1 日分ずつ。
    let day0 = (BASE_MS / 86_400_000) * 86_400_000 - OFFSET_MS;
    let t0 = std::time::Instant::now();
    for d in 0..days {
        let start = day0 + d * 86_400_000;
        clock.set_now_ms(start + 12 * 3_600_000);
        for k in 0..86_400_i64 {
            let v = (k % 1000) as f64;
            let row: Vec<Option<f64>> = (0..8).map(|i| Some(v + i as f64)).collect();
            writer
                .append(&format!("grp:{grp}"), start + k * 1000, &row)
                .await
                .expect("書ける");
        }
    }
    writer.close().await.expect("writer を閉じる");
    eprintln!("生成 {days} 日: {:?}", t0.elapsed());

    let svc = CollectorService::new(pool.clone(), data_dir, crate::test_support::drivers());
    let request = validate_history_request(&ids, day0, day0 + days * 86_400_000 - 1, 1000).unwrap();
    for round in 0..3 {
        let t = std::time::Instant::now();
        let Readout::Ready { data } = svc.history(&request).await else {
            panic!("読めるはず");
        };
        eprintln!(
            "読み出し {round}: {:?}（{} 系列 / {} 点）",
            t.elapsed(),
            data.series.len(),
            data.series.iter().map(|s| s.points.len()).sum::<usize>()
        );
    }
    pool.close().await;
}

// --- 2 段目（#1306 読み出し ③c-2a）-------------------------------------------------

const DAY_MS: i64 = 86_400_000;

/// 2 段目へ書き出した 2 日。グループ A（`a1`、1 日目 MPa・2 日目 kPa）と B（`b1`、単位なし）に
/// 各日 5 行（1s 周期）を書き、2 日目の翌日に締める。`managed` が `Some` ならサービスの置き場。
struct ArchivedHistory {
    pool: SqlitePool,
    svc: CollectorService,
    data: std::path::PathBuf,
    a1: i64,
    b1: i64,
    _keep: (TempDir, Option<banto_safe_root::SafeRoot>),
}

async fn archived_history(managed: Option<banto_safe_root::Mode>) -> ArchivedHistory {
    let dir = TempDir::new();
    let pool = init_db_memory().await.expect("init_db_memory");
    let conn = connection(&pool, "real", false).await;
    let grp_a = group(&pool, "A", conn, 1000).await;
    let grp_b = group(&pool, "B", conn, 1000).await;
    let a1 = tag(&pool, "a1", grp_a).await;
    let b1 = tag(&pool, "b1", grp_b).await;
    let (data, place, root) = match managed {
        None => {
            let data = dir.path().join("data");
            std::fs::create_dir_all(&data).unwrap();
            let place = banto_tstore::DataPlace::Path(data.clone());
            (data, place, None)
        }
        Some(mode) => {
            let (root, held) = banto_historian::test_support::held_data(dir.path(), mode);
            let data = held.final_path().to_path_buf();
            let place = banto_tstore::DataPlace::Managed {
                dir: held,
                expected: None,
            };
            (data, place, Some(root))
        }
    };
    let clock = Arc::new(ManualClock::new(BASE_MS, OFFSET_MS));
    for (day, unit) in [(0_i64, "MPa"), (1, "kPa")] {
        let mut a = group_config(grp_a, 1000, &[a1]);
        a.tags[0].unit = Some(unit.to_string());
        let writer = TsWriter::open(
            &data,
            StoreConfig {
                groups: vec![a, group_config(grp_b, 1000, &[b1])],
            },
            clock.clone(),
        )
        .await
        .expect("writer を開ける");
        for k in 0..5_i64 {
            let t = BASE_MS + day * DAY_MS + k * 1000;
            writer
                .append(&format!("grp:{grp_a}"), t, &[Some(k as f64)])
                .await
                .unwrap();
            writer
                .append(&format!("grp:{grp_b}"), t, &[Some(100.0 + k as f64)])
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
        clock.advance_ms(DAY_MS);
    }

    let (_tx, stop) = tokio::sync::watch::channel(false);
    let report = banto_historian::archive::close_pass(
        &place,
        &ManualClock::new(BASE_MS + 13 * 3_600_000 + DAY_MS, OFFSET_MS),
        &[],
        &stop,
    )
    .await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.exported.len(), 2, "締めた 2 日が 2 段目へ出る");

    let drivers = crate::test_support::drivers();
    let svc = match &place {
        banto_tstore::DataPlace::Path(_) => {
            CollectorService::new(pool.clone(), data.clone(), drivers)
        }
        banto_tstore::DataPlace::Managed { dir, .. } => CollectorService::new_for_service(
            pool.clone(),
            data.clone(),
            drivers,
            dir.clone(),
            None,
        ),
    };
    ArchivedHistory {
        pool,
        svc,
        data,
        a1,
        b1,
        _keep: (dir, root),
    }
}

impl ArchivedHistory {
    async fn ready(&self, from_ms: i64, to_ms: i64, bins: u64) -> CollectHistory {
        let request = validate_history_request(&[self.a1, self.b1], from_ms, to_ms, bins).unwrap();
        match self.svc.history(&request).await {
            Readout::Ready { data } => data,
            other => panic!("読めるはず: {other:?}"),
        }
    }

    /// tstore の日付ファイル（SQLite 本体・`-wal`・`-shm`）を消す。2 段目（`archive/`）は残す。
    fn delete_sqlite(&self) {
        for entry in std::fs::read_dir(&self.data).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    /// 2 段目の Parquet（`archive/` 以下の全部）のパス。
    fn parquets(&self) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![self.data.join(banto_historian::archive::ARCHIVE_DIR)];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "parquet") {
                    found.push(p);
                }
            }
        }
        found.sort();
        found
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// 締めた日の履歴は、SQLite がある間と消した後で同じ点（2 段目から読めている裏づけ）。単位は
/// 日の境で変わる `a1` が 2 つの区間、`b1` が単位なしの 1 つ。拡大しきった素通しと、1 日を
/// 超える間引き（区間 1 分以上なので、格子の始まりを `fromMs` から 1 分へ切り下げる）の両方。
/// パスと握ったフォルダの両方。
///
/// 反証: `history` で置き場を渡さない（`with_archive` を外す）と、SQLite を消した後の点が
/// 全部 `null` になって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_day_reads_the_same_points_from_the_second_tier_with_unit_spans() {
    let mut cases = vec![("Path", None)];
    for mode in banto_historian::test_support::modes() {
        cases.push(("Managed", Some(mode)));
    }
    for (label, managed) in cases {
        let a = archived_history(managed).await;
        let day2 = BASE_MS + DAY_MS;
        // 素通し（1 日目の 5 行がそのまま）、2 日をまたぐ間引き（格子にそろわない始め）。
        let asks = [
            (BASE_MS, BASE_MS + 9_999, 10),
            (BASE_MS + 1_234, day2 + 9_999, 1000),
            // 2 日を 1 区間に: 単位が混ざっても値を落とさず、両方の単位の区間が同じ点に出る。
            (BASE_MS, day2 + 9_999, 1),
        ];
        let mut before = Vec::new();
        for (from_ms, to_ms, bins) in asks {
            before.push(a.ready(from_ms, to_ms, bins).await);
        }

        let passthrough = &before[0].series[0];
        assert!(!passthrough.unreadable, "{label}");
        assert!(passthrough.gaps.is_empty(), "{label}");
        let values: Vec<_> = passthrough.points.iter().map(|p| (p.t_ms, p.min)).collect();
        let want: Vec<_> = (0..5_i64)
            .map(|k| (BASE_MS + k * 1000, Some(k as f64)))
            .collect();
        assert_eq!(values, want, "{label}");
        assert_eq!(
            passthrough.unit_spans,
            vec![HistoryUnitSpan {
                from_ms: BASE_MS,
                to_ms: BASE_MS + 4_000,
                unit: Some("MPa".to_string()),
            }],
            "{label}"
        );

        let long = &before[1];
        let a1 = &long.series[0];
        assert_eq!(a1.bin_ms % 60_000, 0, "{label}: 1 分の倍数に切り上げ");
        assert_eq!(
            a1.points[0].t_ms, BASE_MS,
            "{label}: 始まりを 1 分の格子へ切り下げる"
        );
        let units: Vec<Option<String>> = a1.unit_spans.iter().map(|s| s.unit.clone()).collect();
        assert_eq!(
            units,
            vec![Some("MPa".to_string()), Some("kPa".to_string())],
            "{label}: 日の境で単位が変わる"
        );
        assert_eq!(a1.unit_spans[0].from_ms, BASE_MS, "{label}");
        assert!(a1.unit_spans[1].from_ms >= day2 - a1.bin_ms, "{label}");
        let b1 = &long.series[1];
        assert_eq!(b1.unit_spans.len(), 1, "{label}");
        assert_eq!(b1.unit_spans[0].unit, None, "{label}");

        let one = &before[2].series[0];
        assert_eq!(one.points.len(), 1, "{label}");
        assert!(
            one.points[0].min.is_some(),
            "{label}: 単位が混ざっても値は残る"
        );
        let t = one.points[0].t_ms;
        assert_eq!(
            one.unit_spans,
            vec![
                HistoryUnitSpan {
                    from_ms: t,
                    to_ms: t,
                    unit: Some("MPa".to_string()),
                },
                HistoryUnitSpan {
                    from_ms: t,
                    to_ms: t,
                    unit: Some("kPa".to_string()),
                },
            ],
            "{label}: 同じ区間に両方の単位"
        );

        a.delete_sqlite();
        for ((from_ms, to_ms, bins), before) in asks.into_iter().zip(&before) {
            assert_eq!(
                &a.ready(from_ms, to_ms, bins).await,
                before,
                "{label}: SQLite が無くても 2 段目から同じ点"
            );
        }
        a.pool.close().await;
    }
}

/// 2 段目の元が読めない（成果物を同じ大きさのまま壊す）グループは、その系列だけ
/// `unreadable`（点は空）で、ほかのグループの系列はふつうに返る。応答全体は `Ready`。
///
/// 反証: `TsQueryError::Archive` を今までどおり `Store` にすると、応答全体が `Unavailable` に
/// なって落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_second_tier_marks_only_that_groups_series() {
    let a = archived_history(None).await;
    a.delete_sqlite();
    // グループ A の成果物だけを壊す（名前の末尾の `.sN.parquet` は日付ファイルの中の表
    // `samples_N` の番号。書き手に渡した順で A が先）。
    let parquets = a.parquets();
    let mut groups: Vec<String> = parquets
        .iter()
        .filter_map(|p| {
            let name = file_name(p);
            name.rsplit('.').nth(1).map(str::to_string)
        })
        .collect();
    groups.sort();
    groups.dedup();
    assert_eq!(groups.len(), 2, "{parquets:?}");
    let mut damaged = 0;
    for path in &parquets {
        if file_name(path).ends_with(&format!(".{}.parquet", groups[0])) {
            let mut bytes = std::fs::read(path).unwrap();
            let mid = bytes.len() / 2;
            for b in &mut bytes[mid..mid + 16] {
                *b ^= 0xFF;
            }
            std::fs::write(path, bytes).unwrap();
            damaged += 1;
        }
    }
    assert!(damaged >= 1);

    let data = a.ready(BASE_MS, BASE_MS + 9_999, 10).await;
    let a1 = &data.series[0];
    assert_eq!(a1.tag_id, a.a1);
    assert!(a1.unreadable, "壊したグループは読めない印");
    assert!(a1.points.is_empty() && a1.gaps.is_empty() && a1.unit_spans.is_empty());
    assert_eq!(a1.bin_ms, 0);
    let b1 = &data.series[1];
    assert_eq!(b1.tag_id, a.b1);
    assert!(!b1.unreadable, "ほかのグループはふつうに返る");
    let values: Vec<_> = b1.points.iter().map(|p| p.min).collect();
    assert_eq!(
        values,
        (0..5).map(|k| Some(100.0 + k as f64)).collect::<Vec<_>>()
    );
    a.pool.close().await;
}

/// 印が残っているのに 2 段目の成果物が欠け、SQLite も無い日（古い値を隠さない欠測）は、
/// 系列の `gaps` に出て、その日の点は `null`。読める日の点はふつうに返る。
///
/// 反証: `DecimatedRange::gaps` を系列に載せないと `gaps` が空で落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_second_tier_day_is_a_gap_of_the_series() {
    let a = archived_history(None).await;
    a.delete_sqlite();
    // 2 日目の日付ファイルの成果物（名前の頭が 2 日目の日付ファイル）を全部消す。
    let parquets = a.parquets();
    let mut stems: Vec<String> = parquets
        .iter()
        .map(|p| file_name(p).split('.').next().unwrap().to_string())
        .collect();
    stems.sort();
    stems.dedup();
    assert_eq!(stems.len(), 2, "{parquets:?}");
    for path in &parquets {
        if file_name(path).starts_with(&format!("{}.", stems[1])) {
            std::fs::remove_file(path).unwrap();
        }
    }

    let day2 = BASE_MS + DAY_MS;
    let data = a.ready(BASE_MS, day2 + 9_999, 2000).await;
    for series in &data.series {
        assert!(!series.unreadable);
        assert!(!series.gaps.is_empty(), "{series:?}");
        // 欠測は読んだ範囲の中で、2 日目の点を覆う。
        for gap in &series.gaps {
            assert!(gap.from_ms <= gap.to_ms);
            assert!(gap.to_ms <= day2 + 9_999);
        }
        assert!(series
            .gaps
            .iter()
            .any(|g| g.from_ms <= day2 && day2 + 4_000 <= g.to_ms));
        for p in &series.points {
            if p.t_ms >= day2 {
                assert_eq!(p.min, None, "欠けた日の点は null");
            }
        }
        assert!(
            series.points.iter().any(|p| p.min.is_some()),
            "1 日目は読める"
        );
    }
    a.pool.close().await;
}

/// 欠測が区間（bin）の境にそろわないとき（#1306 読み出し ③c-2b、オーナーのレビュー 2026-12-07）:
/// 2 日を `bins=1` で読み、初日が欠測（印はあるのに成果物が欠け、SQLite も無い）・翌日は読める。
/// 区間は読めた元（翌日）の値で包絡を返し（点は欠測の時間を表さない）、欠測の範囲は `gaps` が
/// 正（初日を覆う）。画面は `gaps` の範囲で線をつながない（`historyLogic.ts` の
/// `shapeHistorySeries`）。
///
/// 反証: 部分欠測の区間を `null` にする形に変えると、点の値の確かめで落ちる。`gaps` を系列に
/// 載せないと `gaps` の確かめで落ちる。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gap_not_aligned_to_the_bin_keeps_the_readable_envelope_and_reports_the_gap() {
    let a = archived_history(None).await;
    a.delete_sqlite();
    let parquets = a.parquets();
    let mut stems: Vec<String> = parquets
        .iter()
        .map(|p| file_name(p).split('.').next().unwrap().to_string())
        .collect();
    stems.sort();
    stems.dedup();
    assert_eq!(stems.len(), 2, "{parquets:?}");
    for path in &parquets {
        if file_name(path).starts_with(&format!("{}.", stems[0])) {
            std::fs::remove_file(path).unwrap();
        }
    }

    let day2 = BASE_MS + DAY_MS;
    let data = a.ready(BASE_MS, day2 + 9_999, 1).await;
    for (series, base) in data.series.iter().zip([0.0, 100.0]) {
        assert!(!series.unreadable, "{series:?}");
        // 欠測は初日を覆う（両端を含む）。
        assert!(
            series
                .gaps
                .iter()
                .any(|g| g.from_ms <= BASE_MS + 4_000 && BASE_MS + 4_000 <= g.to_ms),
            "{series:?}"
        );
        assert!(
            series.gaps.iter().all(|g| g.to_ms < day2),
            "翌日は欠測でない: {series:?}"
        );
        // 値のある点は 1 つで、その時刻は欠測の中（初日の側）だが、値は翌日の包絡。
        let valued: Vec<_> = series.points.iter().filter(|p| p.min.is_some()).collect();
        assert_eq!(valued.len(), 1, "{series:?}");
        let p = valued[0];
        assert!(p.t_ms < day2, "{series:?}");
        assert_eq!((p.min, p.max), (Some(base), Some(base + 4.0)), "{series:?}");
    }
    a.pool.close().await;
}
