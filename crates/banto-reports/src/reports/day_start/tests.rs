//! 1 日の始まりの設定の読みと、日ごとに有効な時刻。計算への効きは `compute` の試験で確かめる。

use super::super::test_support::{fixture, set_day_starts};
use super::*;
use sqlx::Executor;

fn d(month: u32, day: u32) -> LocalDate {
    LocalDate::new(2026, month, day)
}

#[tokio::test]
async fn an_empty_setting_is_midnight_at_version_zero() {
    let pool = fixture().await.pool;
    let starts = DayStarts::load(&pool).await.unwrap();
    assert_eq!(starts.version(), 0);
    assert_eq!(starts.label_on(d(12, 24)), "00:00");
    assert!(starts.changes_within(d(1, 1), d(12, 31)).is_empty());
}

#[tokio::test]
async fn each_day_uses_the_latest_start_that_already_applies() {
    let pool = fixture().await.pool;
    // 入れる順によらず適用開始日の順。12-28 は同じ時刻なので変更に数えない。
    set_day_starts(
        &pool,
        &[
            ("2026-12-28", 510),
            ("2026-12-24", 510),
            ("2026-12-30", 1439),
        ],
    )
    .await;
    let starts = DayStarts::load(&pool).await.unwrap();
    assert_eq!(starts.version(), 1);
    for (day, minute, label) in [
        (23, 0, "00:00"),
        (24, 510, "08:30"),
        (29, 510, "08:30"),
        (30, 1439, "23:59"),
    ] {
        assert_eq!(starts.minute_on(d(12, day)), minute, "{day} 日");
        assert_eq!(starts.label_on(d(12, day)), label);
    }
    let change = |date: &str, time: &str| DayStartChange {
        date: date.into(),
        time: time.into(),
    };
    assert_eq!(
        starts.changes_within(d(12, 1), d(12, 31)),
        [change("2026-12-24", "08:30"), change("2026-12-30", "23:59")]
    );
    // 最初の日からの変更は含めない。最後の日からの変更は含める。
    assert_eq!(
        starts.changes_within(d(12, 24), d(12, 30)),
        [change("2026-12-30", "23:59")]
    );
    assert!(starts.changes_within(d(12, 24), d(12, 29)).is_empty());
}

/// 表の制約で書けない値と、制約を外して書かれた壊れた値。壊れた値は 00:00 とみなさない。
#[tokio::test]
async fn broken_values_are_refused_by_the_table_and_by_the_reader() {
    for (date, minute) in [
        ("'2026-02-30'", "0"),
        ("'2026-13-01'", "0"),
        ("'2026-1-05'", "0"),
        ("'20260105'", "0"),
        ("''", "0"),
        ("'2026-01-05'", "-1"),
        ("'2026-01-05'", "1440"),
        ("'2026-01-05'", "8.5"),
        ("'2026-01-05'", "'朝'"),
    ] {
        let pool = fixture().await.pool;
        let insert = format!(
            "INSERT INTO report_day_starts (apply_from, start_minute, changed_by, changed_at_ms)
             VALUES ({date}, {minute}, 'test', 0)"
        );
        let mut conn = pool.acquire().await.unwrap();
        assert!(
            conn.execute(sqlx::AssertSqlSafe(insert.clone()))
                .await
                .is_err(),
            "{date} {minute} を表が受けた"
        );
        conn.execute("PRAGMA ignore_check_constraints = ON")
            .await
            .unwrap();
        conn.execute(sqlx::AssertSqlSafe(insert)).await.unwrap();
        drop(conn);
        let result = DayStarts::load(&pool).await;
        assert!(
            matches!(result, Err(BantoError::Storage(_))),
            "{date} {minute}: {result:?}"
        );
    }

    let pool = fixture().await.pool;
    pool.execute("DELETE FROM report_day_start_version")
        .await
        .unwrap();
    assert!(DayStarts::load(&pool).await.is_err(), "版の行が無い");
}

/// 時刻の属する日。帳票を作った日の判定に使う。
#[tokio::test]
async fn a_moment_belongs_to_the_day_that_has_already_started() {
    use super::super::compute::FixedZone;
    let zone = FixedZone(9 * 60 * MINUTE_MS);
    let pool = fixture().await.pool;
    let at = |day: u32, minute: i64| {
        d(12, day).to_days_since_epoch() * DAY_MS - zone.0 + minute * MINUTE_MS
    };
    let midnight = DayStarts::load(&pool).await.unwrap();
    assert_eq!(midnight.date_at(&zone, at(24, 0)), d(12, 24));
    assert_eq!(midnight.date_at(&zone, at(24, 0) - 1), d(12, 23));
    set_day_starts(&pool, &[("2026-12-20", 510), ("2026-12-24", 0)]).await;
    let starts = DayStarts::load(&pool).await.unwrap();
    for (day, minute, want) in [
        (20, 509, 19), // 8:29 は前の日（32 時間 30 分の日）
        (20, 510, 20),
        (21, 480, 20),
        (23, 510, 23),
        (23, 1439, 23), // 15 時間 30 分の日
        (24, 0, 24),
    ] {
        assert_eq!(starts.date_at(&zone, at(day, minute)), d(12, want));
    }
}
