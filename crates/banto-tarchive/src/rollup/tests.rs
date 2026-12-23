use super::*;
use crate::aggregate::{HOUR_MS, MINUTE_MS};

const T10: i64 = 1_765_015_200_000; // 2025-12-06 10:00:00 UTC（正時）
const T11: i64 = T10 + HOUR_MS;
const T12: i64 = T11 + HOUR_MS;
const DAY_MS: i64 = 24 * HOUR_MS;
const JST: i64 = -9 * HOUR_MS;

/// 書き手（`aggregate.rs`）と同じ規則で、`(ptime, value)` の昇順の列から 1 行を作る。
fn piece_of(
    bucket_start_ms: i64,
    bucket_ms: i64,
    period_ms: u32,
    data_type: &str,
    samples: &[(i64, f64)],
) -> AggPiece {
    assert!(!samples.is_empty());
    let is_bool = is_bool_data_type(data_type);
    let (mut rise, mut falls, mut fall_sum, mut ones, mut transitions) =
        (0.0, 0u64, 0.0, 0u64, 0u64);
    for pair in samples.windows(2) {
        let (a, b) = (pair[0].1, pair[1].1);
        if b > a {
            rise += b - a;
        } else if b < a {
            falls += 1;
            fall_sum += a - b;
        }
        if (a != 0.0) != (b != 0.0) {
            transitions += 1;
        }
    }
    for s in samples {
        if s.1 != 0.0 {
            ones += 1;
        }
    }
    AggPiece {
        bucket_start_ms,
        bucket_ms,
        period_ms,
        data_type: data_type.to_string(),
        count: samples.len() as u64,
        min: samples.iter().map(|s| s.1).fold(f64::INFINITY, f64::min),
        max: samples
            .iter()
            .map(|s| s.1)
            .fold(f64::NEG_INFINITY, f64::max),
        sum: samples.iter().map(|s| s.1).sum(),
        first_ptime_ms: samples[0].0,
        first_value: samples[0].1,
        last_ptime_ms: samples[samples.len() - 1].0,
        last_value: samples[samples.len() - 1].1,
        ones: is_bool.then_some(ones),
        transitions: is_bool.then_some(transitions),
        rise: (!is_bool).then_some(rise),
        falls: (!is_bool).then_some(falls),
        fall_sum: (!is_bool).then_some(fall_sum),
    }
}

/// 生の値を `bucket_ms` ごとの行に分ける（区間の頭は UTC の epoch）。
fn pieces_of(
    bucket_ms: i64,
    period_ms: u32,
    data_type: &str,
    samples: &[(i64, f64)],
) -> Vec<AggPiece> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < samples.len() {
        let head = crate::bucket_start(samples[i].0, bucket_ms);
        let mut j = i;
        while j < samples.len() && crate::bucket_start(samples[j].0, bucket_ms) == head {
            j += 1;
        }
        out.push(piece_of(
            head,
            bucket_ms,
            period_ms,
            data_type,
            &samples[i..j],
        ));
        i = j;
    }
    out
}

fn spec(
    width_ms: i64,
    offset_ms: i64,
    from_ms: i64,
    to_ms: i64,
    integration: Integration,
) -> RollupSpec {
    RollupSpec {
        width_ms,
        offset_ms,
        from_ms,
        to_ms,
        integration,
    }
}

fn ring(r: f64) -> Integration {
    Integration::RingCounter { ring_size: r }
}

fn prev(ptime_ms: i64, value: f64, data_type: &str) -> PrevValue {
    PrevValue {
        ptime_ms,
        value,
        data_type: data_type.to_string(),
    }
}

/// 受け入れの例 A: ファイル 1 の 10 時の区間の最後 9995 → ファイル 2 の 11:00:00.000 ちょうどの 3。
/// 差 8 は 11 時の区間に 1 回だけ載り、10 時には載らない。
#[test]
fn a_counter_wrap_across_files_is_credited_to_the_later_bucket_once() {
    let file1 = piece_of(
        T10,
        HOUR_MS,
        1000,
        "f64",
        &[(T10 + 1000, 9990.0), (T11 - 1000, 9995.0)],
    );
    let file2 = piece_of(T11, HOUR_MS, 1000, "f64", &[(T11, 3.0), (T11 + 1000, 5.0)]);

    // 11 時だけを読む: 前の値 9995 を呼ぶ側が渡す。
    let only11 = roll_up(
        &[file1.clone(), file2.clone()],
        Some(&prev(T11 - 1000, 9995.0, "f64")),
        &spec(HOUR_MS, 0, T11, T12, ring(10_000.0)),
    )
    .unwrap();
    assert_eq!(only11.len(), 1);
    assert_eq!(only11[0].bucket_start_ms, T11);
    // 継ぎ目 8 + 区間の中 2。
    assert_eq!(only11[0].counter_delta, Some(10.0));

    // 10 時から読む: 10 時は区間の中の 5 だけ、11 時に同じ 8 + 2。
    let both = roll_up(
        &[file2, file1],
        None,
        &spec(HOUR_MS, 0, T10, T12, ring(10_000.0)),
    )
    .unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].bucket_start_ms, T10);
    assert_eq!(both[0].counter_delta, Some(5.0));
    assert_eq!(both[1].bucket_start_ms, T11);
    assert_eq!(both[1].counter_delta, Some(10.0));
}

/// 受け入れの例 B: 同じ bool のタグが 1 秒のグループから 5 秒のグループへ移った。1 件ずつ ON。
/// NULL を飛ばした行は時間を足さない（valid_ms は Σ count × period ちょうど）。
#[test]
fn b_bool_moved_between_groups_uses_each_period() {
    let g1 = piece_of(
        T10,
        HOUR_MS,
        1000,
        "bit",
        &[(T10 + 1000, 0.0), (T10 + 2000, 1.0)],
    );
    // 5 秒のグループ: 間に NULL があった（count は NULL でない 2 件だけ）。
    let g5 = piece_of(
        T10,
        HOUR_MS,
        5000,
        "bit",
        &[(T10 + 60_000, 1.0), (T10 + 75_000, 0.0)],
    );
    let out = roll_up(
        &[g5, g1],
        None,
        &spec(HOUR_MS, 0, T10, T11, Integration::None),
    )
    .unwrap();
    assert_eq!(out.len(), 1);
    let b = &out[0];
    assert_eq!(b.on_ms, Some(1000 + 5000));
    assert_eq!(b.valid_ms, 2 * 1000 + 2 * 5000);
    // 中の 0→1、1→0 と、継ぎ目 1→1（数えない）。
    assert_eq!(b.transitions, Some(2));
    assert_eq!(b.count, 4);
    assert_eq!(b.integral, None);
    assert_eq!(b.counter_delta, None);
}

/// 受け入れの例 C: 型に合わない設定は 0 ではなく None。
#[test]
fn c_integration_on_unfit_types_is_none_not_zero() {
    let bools = piece_of(T10, HOUR_MS, 1000, "bool", &[(T10, 1.0), (T10 + 1000, 0.0)]);
    let out = roll_up(&[bools], None, &spec(HOUR_MS, 0, T10, T11, ring(100.0))).unwrap();
    assert_eq!(out[0].counter_delta, None);
    assert_eq!(out[0].transitions, Some(1));

    let mut text = piece_of(T10, HOUR_MS, 1000, "string", &[(T10, 1.0)]);
    text.rise = None;
    text.falls = None;
    text.fall_sum = None;
    let out = roll_up(
        &[text],
        None,
        &spec(HOUR_MS, 0, T10, T11, Integration::Rate { unit_ms: HOUR_MS }),
    )
    .unwrap();
    assert_eq!(out[0].integral, None);
    assert_eq!(out[0].on_ms, None);
}

/// 受け入れの例 D: 型の履歴。10 時は数値、11 時は bool。数値 → bool の継ぎ目は数えない。
#[test]
fn d_type_history_is_decided_per_piece() {
    let num = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0), (T10 + 1000, 4.0)]);
    let bit = piece_of(T11, HOUR_MS, 1000, "bit", &[(T11, 1.0), (T11 + 1000, 1.0)]);
    let out = roll_up(&[num, bit], None, &spec(HOUR_MS, 0, T10, T12, ring(10.0))).unwrap();
    assert_eq!(out[0].counter_delta, Some(3.0));
    assert_eq!(out[0].on_ms, None);
    assert_eq!(out[1].counter_delta, None);
    // 数値 4 → bool 1 の継ぎ目は bool の切り替わりにも数えない。
    assert_eq!(out[1].transitions, Some(0));
    assert_eq!(out[1].on_ms, Some(2000));

    // bool → 数値に戻った継ぎ目も、数値の側の差に数えない。
    let back = piece_of(T12, HOUR_MS, 1000, "f64", &[(T12, 7.0), (T12 + 1000, 8.0)]);
    let num = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0), (T10 + 1000, 4.0)]);
    let bit = piece_of(T11, HOUR_MS, 1000, "bit", &[(T11, 1.0)]);
    let out = roll_up(
        &[num, bit, back],
        None,
        &spec(HOUR_MS, 0, T10, T12 + HOUR_MS, ring(10.0)),
    )
    .unwrap();
    assert_eq!(out[2].counter_delta, Some(1.0));
}

/// 受け入れの例 E: 1 分の 60 行を 1 時間に合わせると、1 時間の行を合わせたものと同じ。
#[test]
fn e_sixty_minutes_equal_the_hour() {
    // 数値のカウンタ（途中で一周と欠測を挟む）と bool。
    let mut counter = Vec::new();
    let mut bits = Vec::new();
    let mut v = 9_900.0;
    for s in 0..3600i64 {
        if (1200..1500).contains(&s) {
            continue; // 欠測（行なし）
        }
        v = (v + (s % 7) as f64) % 10_000.0;
        counter.push((T10 + s * 1000, v));
        bits.push((T10 + s * 1000, if (s / 97) % 2 == 0 { 1.0 } else { 0.0 }));
    }
    for (data_type, samples, integration) in [
        ("f64", &counter, ring(10_000.0)),
        ("f64", &counter, Integration::Rate { unit_ms: HOUR_MS }),
        ("bit", &bits, Integration::None),
    ] {
        let minutes = pieces_of(MINUTE_MS, 1000, data_type, samples);
        assert_eq!(minutes.len(), 55);
        let hours = pieces_of(HOUR_MS, 1000, data_type, samples);
        assert_eq!(hours.len(), 1);
        let s = spec(HOUR_MS, 0, T10, T11, integration);
        let from_minutes = roll_up(&minutes, None, &s).unwrap();
        let from_hour = roll_up(&hours, None, &s).unwrap();
        assert_eq!(from_minutes.len(), 1);
        let (a, b) = (&from_minutes[0], &from_hour[0]);
        assert_eq!((a.count, a.min, a.max), (b.count, b.min, b.max));
        assert!((a.mean - b.mean).abs() < 1e-6);
        assert_eq!(
            (a.first_ptime_ms, a.first_value),
            (b.first_ptime_ms, b.first_value)
        );
        assert_eq!(
            (a.last_ptime_ms, a.last_value),
            (b.last_ptime_ms, b.last_value)
        );
        assert_eq!(
            (a.valid_ms, a.on_ms, a.transitions),
            (b.valid_ms, b.on_ms, b.transitions)
        );
        match (a.counter_delta, b.counter_delta) {
            (Some(x), Some(y)) => assert!((x - y).abs() < 1e-6, "{x} != {y}"),
            (x, y) => assert_eq!(x, y),
        }
        match (a.integral, b.integral) {
            (Some(x), Some(y)) => assert!((x - y).abs() < 1e-6, "{x} != {y}"),
            (x, y) => assert_eq!(x, y),
        }
    }
}

/// 受け入れの例 E の 2: 日本の日（offset −9 h、UTC の 15:00 が頭）で 1 時間の行を日に合わせる。
#[test]
fn e_jst_days_start_at_fifteen_utc() {
    // T10 の日の 15:00 UTC = 日本の翌日 0 時。
    let day_head = crate::bucket_start(T10, DAY_MS) + 15 * HOUR_MS;
    assert_eq!(rollup_bucket_start(day_head, DAY_MS, JST), day_head);
    assert_eq!(
        rollup_bucket_start(day_head - 1, DAY_MS, JST),
        day_head - DAY_MS
    );
    let before = piece_of(
        day_head - HOUR_MS,
        HOUR_MS,
        1000,
        "f64",
        &[(day_head - 1000, 2.0)],
    );
    let after = piece_of(day_head, HOUR_MS, 1000, "f64", &[(day_head, 4.0)]);
    let late = piece_of(
        day_head + 23 * HOUR_MS,
        HOUR_MS,
        1000,
        "f64",
        &[(day_head + DAY_MS - 1, 6.0)],
    );
    let out = roll_up(
        &[before, after, late],
        None,
        &spec(
            DAY_MS,
            JST,
            day_head - DAY_MS,
            day_head + DAY_MS,
            Integration::None,
        ),
    )
    .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(
        (out[0].bucket_start_ms, out[0].count, out[0].mean),
        (day_head - DAY_MS, 1, 2.0)
    );
    assert_eq!(
        (out[1].bucket_start_ms, out[1].count, out[1].mean),
        (day_head, 2, 5.0)
    );
}

/// 受け入れの例 F: 誤りの入力。
#[test]
fn f_overlap_is_an_error() {
    let a = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0), (T10 + 5000, 2.0)]);
    let b = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10 + 5000, 3.0)]);
    assert_eq!(
        roll_up(
            &[a, b],
            None,
            &spec(HOUR_MS, 0, T10, T11, Integration::None)
        ),
        Err(RollupError::Overlap {
            earlier_last_ptime_ms: T10 + 5000,
            later_first_ptime_ms: T10 + 5000
        })
    );
}

#[test]
fn f_misaligned_width_offset_and_range_are_errors() {
    let hour = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0)]);
    let pieces = std::slice::from_ref(&hour);
    let misaligned =
        |s: RollupSpec| matches!(roll_up(pieces, None, &s), Err(RollupError::Misaligned(_)));
    // 幅が行の幅の倍数でない・正でない。
    assert!(misaligned(spec(MINUTE_MS, 0, T10, T11, Integration::None)));
    assert!(misaligned(spec(
        90 * MINUTE_MS,
        0,
        T10,
        T10 + 90 * MINUTE_MS,
        Integration::None
    )));
    assert!(misaligned(spec(0, 0, T10, T11, Integration::None)));
    // 24 時間の区間の境（10:30）を行がまたぐ。頭だけが範囲に入る・終わりだけが範囲に入る、の両方。
    let half = T10 + 30 * MINUTE_MS;
    let day = |from: i64| spec(DAY_MS, half, from, from + DAY_MS, Integration::None);
    assert!(misaligned(day(half - DAY_MS)));
    assert!(misaligned(day(half)));
    assert!(misaligned(spec(
        DAY_MS,
        half,
        half - DAY_MS,
        half + DAY_MS,
        Integration::None
    )));
    // from・to がそろわない、from > to。
    assert!(misaligned(spec(
        HOUR_MS,
        0,
        T10 + 1,
        T11,
        Integration::None
    )));
    assert!(misaligned(spec(
        HOUR_MS,
        0,
        T10,
        T11 + 1,
        Integration::None
    )));
    assert!(misaligned(spec(HOUR_MS, 0, T11, T10, Integration::None)));
}

#[test]
fn f_overflow_across_pieces_is_non_finite() {
    let a = piece_of(T10, MINUTE_MS, 1000, "f64", &[(T10, 1e308)]);
    let b = piece_of(
        T10 + MINUTE_MS,
        MINUTE_MS,
        1000,
        "f64",
        &[(T10 + MINUTE_MS, 1e308)],
    );
    assert_eq!(
        roll_up(
            &[a, b],
            None,
            &spec(HOUR_MS, 0, T10, T11, Integration::None)
        ),
        Err(RollupError::NonFinite {
            bucket_start_ms: T10
        })
    );
    // 率の積算だけがあふれても断る。
    let c = piece_of(T10, HOUR_MS, u32::MAX, "f64", &[(T10, 1e308)]);
    assert_eq!(
        roll_up(
            &[c],
            None,
            &spec(HOUR_MS, 0, T10, T11, Integration::Rate { unit_ms: 1 })
        ),
        Err(RollupError::NonFinite {
            bucket_start_ms: T10
        })
    );
}

#[test]
fn ring_counter_reconstruction_does_not_overflow_in_the_middle() {
    // falls × R = 2e308 は途中で inf になるが、真の差 1.2e308 は有限。
    let mut p = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 0.0)]);
    p.min = 0.0;
    p.max = 8e307;
    p.sum = 1.6e308;
    p.count = 4;
    p.first_value = 8e307;
    p.last_value = 0.0;
    p.rise = Some(8e307);
    p.falls = Some(2);
    p.fall_sum = Some(1.6e308);
    let out = roll_up(&[p], None, &spec(HOUR_MS, 0, T10, T11, ring(1e308))).unwrap();
    let got = out[0].counter_delta.unwrap();
    assert!((got - 1.2e308).abs() <= 1.2e308 * 1e-12, "{got}");
}

#[test]
fn rate_conversion_does_not_overflow_in_the_middle() {
    // 和 1e308 × 周期 1000 は途中で inf になるが、周期 ÷ 単位 = 1 なので結果は有限。
    let p = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1e308)]);
    let out = roll_up(
        &[p],
        None,
        &spec(HOUR_MS, 0, T10, T11, Integration::Rate { unit_ms: 1000 }),
    )
    .unwrap();
    assert_eq!(out[0].integral, Some(1e308));
}

#[test]
fn rate_result_that_really_overflows_is_rejected() {
    // 周期 ÷ 単位 = 3600 なので、結果そのものが有限でなくなる。
    let p = piece_of(T10, HOUR_MS, 3_600_000, "f64", &[(T10, 1e308)]);
    assert_eq!(
        roll_up(
            &[p],
            None,
            &spec(HOUR_MS, 0, T10, T11, Integration::Rate { unit_ms: 1000 })
        ),
        Err(RollupError::NonFinite {
            bucket_start_ms: T10
        })
    );
}

#[test]
fn f_invalid_integration_is_an_error() {
    for integration in [
        Integration::Rate { unit_ms: 0 },
        Integration::Rate { unit_ms: -1 },
        ring(0.0),
        ring(-1.0),
        ring(f64::NAN),
        ring(f64::INFINITY),
    ] {
        assert!(matches!(
            roll_up(&[], None, &spec(HOUR_MS, 0, T10, T11, integration)),
            Err(RollupError::InvalidIntegration(_))
        ));
    }
}

/// 範囲の外の行は使わず確かめもしない（幅の合わない行・壊れた行があっても断らない）。
#[test]
fn out_of_range_rows_are_not_validated() {
    let hourly = piece_of(0, HOUR_MS, 1000, "f64", &[(0, 1.0)]);
    let minute = piece_of(3_600_000, MINUTE_MS, 1000, "f64", &[(3_600_000, 2.0)]);
    let mut broken = piece_of(7_200_000, MINUTE_MS, 1000, "f64", &[(7_200_000, 3.0)]);
    broken.count = 0;
    let out = roll_up(
        &[hourly, minute, broken],
        None,
        &spec(MINUTE_MS, 0, 3_600_000, 3_660_000, Integration::None),
    )
    .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].bucket_start_ms, 3_600_000);
}

#[test]
fn f_empty_buckets_produce_no_row_and_out_of_range_pieces_are_ignored() {
    let a = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0)]);
    let c = piece_of(T12, HOUR_MS, 1000, "f64", &[(T12, 5.0)]);
    let out = roll_up(
        &[c.clone(), a.clone()],
        None,
        &spec(HOUR_MS, 0, T10, T12 + HOUR_MS, ring(10.0)),
    )
    .unwrap();
    assert_eq!(
        out.iter().map(|b| b.bucket_start_ms).collect::<Vec<_>>(),
        vec![T10, T12]
    );
    // 欠測の 11 時をまたぐ差 4 は戻った 12 時に載る。
    assert_eq!(out[1].counter_delta, Some(4.0));
    // 範囲の外の行は使わない（前の値が無ければ継ぎ目も無い）。
    let only12 = roll_up(
        &[a, c],
        None,
        &spec(HOUR_MS, 0, T11, T12 + HOUR_MS, ring(10.0)),
    )
    .unwrap();
    assert_eq!(only12.len(), 1);
    assert_eq!(only12[0].counter_delta, Some(0.0));
    assert!(roll_up(&[], None, &spec(HOUR_MS, 0, T10, T11, ring(10.0)))
        .unwrap()
        .is_empty());
}

#[test]
fn f_prev_at_or_after_the_first_piece_is_an_error() {
    let a = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0)]);
    for t in [T10, T10 + 1] {
        assert_eq!(
            roll_up(
                std::slice::from_ref(&a),
                Some(&prev(t, 0.0, "f64")),
                &spec(HOUR_MS, 0, T10, T11, Integration::None)
            ),
            Err(RollupError::PrevNotBefore {
                prev_ptime_ms: t,
                first_ptime_ms: T10
            })
        );
    }
}

/// 受け入れの例 G: 率（m³/h）を 1 秒ごとに 3600 件、和 3600 → 毎時の単位で 1.0。
#[test]
fn g_rate_integral() {
    let mut p = piece_of(T10, HOUR_MS, 1000, "f64", &[(T10, 1.0)]);
    p.sum = 3600.0;
    let out = roll_up(
        &[p],
        None,
        &spec(HOUR_MS, 0, T10, T11, Integration::Rate { unit_ms: HOUR_MS }),
    )
    .unwrap();
    assert_eq!(out[0].integral, Some(1.0));
    assert_eq!(out[0].counter_delta, None);
}

/// 前の値が bool なら、数値の最初の行との継ぎ目は数えない（型が替わった）。
#[test]
fn prev_of_other_type_is_skipped() {
    let a = piece_of(T11, HOUR_MS, 1000, "f64", &[(T11, 3.0)]);
    let out = roll_up(
        &[a],
        Some(&prev(T11 - 1, 1.0, "bit")),
        &spec(HOUR_MS, 0, T11, T12, ring(10.0)),
    )
    .unwrap();
    assert_eq!(out[0].counter_delta, Some(0.0));
}

/// 1 時間の途中で数値から bool へ変わったタグ: 型ごとの有効な時間と数値だけの平均を持つ
/// （`valid_ms` は両方の合計のまま）。
#[test]
fn a_type_change_keeps_valid_time_and_mean_per_type() {
    let numeric = piece_of(
        T10,
        HOUR_MS,
        1000,
        "f32",
        &[(T10 + 1000, 4.0), (T10 + 2000, 8.0)],
    );
    let boolean = piece_of(
        T10,
        HOUR_MS,
        5000,
        "bit",
        &[(T10 + 60_000, 1.0), (T10 + 75_000, 0.0)],
    );
    let out = roll_up(
        &[boolean, numeric],
        None,
        &spec(HOUR_MS, 0, T10, T11, Integration::None),
    )
    .unwrap();
    let b = &out[0];
    assert_eq!(b.valid_ms, 2 * 1000 + 2 * 5000);
    assert_eq!(b.numeric_valid_ms, 2 * 1000);
    assert_eq!(b.bool_valid_ms, 2 * 5000);
    assert_eq!(b.numeric_mean, Some(6.0));
    assert_eq!(b.on_ms, Some(5000));
}

/// #1628: 桶が区間にまるごと入れば、30 分ずれた 24 時間の区間でも通る（幅の違う桶を混ぜてよい）。
#[test]
fn pieces_inside_a_day_starting_at_half_past_are_rolled_up() {
    let half = T10 + 30 * MINUTE_MS;
    // 境の時間は 1 分の行、ほかは 1 時間の行。境の直前と境ちょうど。
    let before = piece_of(
        half - MINUTE_MS,
        MINUTE_MS,
        1000,
        "f64",
        &[(half - 1000, 1.0)],
    );
    let at = piece_of(half, MINUTE_MS, 1000, "f64", &[(half, 3.0)]);
    let hour = piece_of(T11, HOUR_MS, 1000, "f64", &[(T11, 5.0), (T12 - 1000, 9.0)]);
    let out = roll_up(
        &[hour, at, before],
        None,
        &spec(DAY_MS, half, half - DAY_MS, half + DAY_MS, ring(10.0)),
    )
    .unwrap();
    assert_eq!(
        out.iter()
            .map(|b| (b.bucket_start_ms, b.count, b.min, b.max))
            .collect::<Vec<_>>(),
        vec![(half - DAY_MS, 1, 1.0, 1.0), (half, 3, 3.0, 9.0)]
    );
    // 継ぎ目 1 → 3 の 2 と 3 → 5 の 2 と行の中の 4 は、どれも後ろの区間。
    assert_eq!(out[1].counter_delta, Some(8.0));
    // 24 時間でない・1 時間の倍数でない長さ（32 時間 30 分）の区間。
    let hour = piece_of(T11, HOUR_MS, 1000, "f64", &[(T11, 5.0)]);
    let width = DAY_MS + 8 * HOUR_MS + 30 * MINUTE_MS;
    let out = roll_up(
        &[hour],
        None,
        &spec(width, half, half, half + width, Integration::None),
    )
    .unwrap();
    assert_eq!(out[0].count, 1);
}

/// 幅・ずらしの検査を緩めても、壊れた桶は通さない: 幅が正でない・格子にそろわない・i64 の上限を
/// 越える。
#[test]
fn f_broken_buckets_are_still_misaligned() {
    let half = T10 + 30 * MINUTE_MS;
    let broken = |bucket_start_ms: i64, bucket_ms: i64, s: RollupSpec| {
        let mut piece = piece_of(T10, HOUR_MS, 1000, "f64", &[(half, 1.0)]);
        piece.bucket_start_ms = bucket_start_ms;
        piece.bucket_ms = bucket_ms;
        matches!(roll_up(&[piece], None, &s), Err(RollupError::Misaligned(_)))
    };
    let day = spec(DAY_MS, half, half, half + DAY_MS, Integration::None);
    assert!(broken(T11, 0, day));
    assert!(broken(T11, -HOUR_MS, day));
    // 区間の中に入っていても、1 時間の桶の頭が正時でない。
    assert!(broken(half, HOUR_MS, day));
    assert!(!broken(T11, HOUR_MS, day));
    // 上限の近くで終わりが i64 に収まらない桶。
    let start = (i64::MAX / HOUR_MS) * HOUR_MS;
    let near = spec(
        MINUTE_MS,
        start,
        start,
        start + MINUTE_MS,
        Integration::None,
    );
    assert!(broken(start, HOUR_MS, near));
}
