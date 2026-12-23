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

/// 設定を足す・取り消す（設計書 §3.2・§3.3）。
mod edit {
    use super::super::super::compute::FixedZone;
    use super::super::super::finals::close_ms;
    use super::super::settings::{
        self, DayStartEdit, ReportDayStartPayload, ReportDayStartTimePayload,
    };
    use super::*;
    use crate::revision::is_revision_conflict;

    const ZONE: FixedZone = FixedZone(9 * 60 * MINUTE_MS);
    /// 2026-12-24 03:00 JST。
    fn now() -> i64 {
        d(12, 24).to_days_since_epoch() * DAY_MS - ZONE.0 + 180 * MINUTE_MS
    }

    async fn add(
        pool: &SqlitePool,
        date: &str,
        time: &str,
        revision: i64,
    ) -> Result<DayStartEdit, BantoError> {
        let payload = ReportDayStartPayload {
            apply_from: date.into(),
            time: time.into(),
            expected_revision: Some(revision),
        };
        settings::add(pool, &ZONE, now(), "boss", &payload).await
    }

    async fn replace(
        pool: &SqlitePool,
        date: &str,
        time: &str,
        revision: i64,
    ) -> Result<DayStartEdit, BantoError> {
        let payload = ReportDayStartTimePayload {
            time: time.into(),
            expected_revision: Some(revision),
        };
        settings::replace(pool, &ZONE, now() + 1, "chief", date, &payload).await
    }

    async fn remove(
        pool: &SqlitePool,
        date: &str,
        revision: i64,
    ) -> Result<DayStartEdit, BantoError> {
        settings::remove(pool, &ZONE, now(), date, Some(revision)).await
    }

    /// 検査は期間と保存した定義だけを見るので、中身の無い完成版で足りる。
    async fn put_final(pool: &SqlitePool, report: i64, kind: &str, period: &str, month: i64) {
        sqlx::query(
            "INSERT INTO report_finals
             (report_id,kind,period,revision,definition_revision,from_ms,to_ms,utc_offset_ms,
              created_at_ms,actor,automatic,missing,definition_json,table_json,sources_json)
             VALUES (?,?,?,1,1,0,1,0,0,'system',1,0,json_object('fiscalYearStartMonth',?),'{}','{}')",
        )
        .bind(report)
        .bind(kind)
        .bind(period)
        .bind((month > 0).then_some(month))
        .execute(pool)
        .await
        .unwrap();
    }

    fn fields(error: BantoError) -> Vec<(String, String)> {
        let BantoError::Validation { field_errors } = error else {
            panic!("検証の誤りでない: {error:?}");
        };
        field_errors
            .into_iter()
            .map(|e| (e.field, e.message))
            .collect()
    }

    #[tokio::test]
    async fn adding_and_removing_bump_the_version_and_show_the_time_before_and_after() {
        let pool = fixture().await.pool;
        let empty = settings::read(&pool, &ZONE, now()).await.unwrap();
        assert_eq!((empty.revision, empty.starts.len()), (0, 0));
        assert_eq!(
            (empty.today.as_str(), empty.today_time.as_str()),
            ("2026-12-24", "00:00")
        );
        assert_eq!(empty.earliest_apply_from, None);

        let edit = add(&pool, "2026-12-24", "08:30", 0).await.unwrap();
        assert_eq!(
            (edit.before.as_str(), edit.after.as_str()),
            ("00:00", "08:30")
        );
        assert_eq!(edit.settings.revision, 1);
        let row = &edit.settings.starts[0];
        assert_eq!(
            (row.apply_from.as_str(), row.time.as_str()),
            ("2026-12-24", "08:30")
        );
        assert_eq!(
            (row.changed_by.as_deref(), row.changed_at_ms),
            (Some("boss"), now())
        );
        // 8:30 の前でも、今日の日付の日報の始まりは 8:30。
        assert_eq!(edit.settings.today_time, "08:30");
        assert_eq!(
            settings::read(&pool, &ZONE, now()).await.unwrap(),
            edit.settings
        );

        let edit = add(&pool, "2027-01-01", "23:59", 1).await.unwrap();
        assert_eq!(
            (edit.before.as_str(), edit.after.as_str()),
            ("08:30", "23:59")
        );
        let edit = remove(&pool, "2027-01-01", 2).await.unwrap();
        assert_eq!(
            (edit.before.as_str(), edit.after.as_str()),
            ("23:59", "08:30")
        );
        let edit = remove(&pool, "2026-12-24", 3).await.unwrap();
        assert_eq!(
            (edit.before.as_str(), edit.after.as_str()),
            ("08:30", "00:00")
        );
        assert_eq!((edit.settings.revision, edit.settings.starts.len()), (4, 0));
    }

    /// 変えるのは指した行の時刻・変えた人・変えた時刻だけ。同じ時刻でも保存し、版を進める。
    #[tokio::test]
    async fn replacing_changes_only_the_time_of_that_row_and_bumps_the_version() {
        let pool = fixture().await.pool;
        add(&pool, "2026-12-24", "08:30", 0).await.unwrap();
        let old = add(&pool, "2027-01-01", "09:00", 1).await.unwrap().settings;
        for (time, before, revision) in [("07:30", "08:30", 3), ("07:30", "07:30", 4)] {
            let edit = replace(&pool, "2026-12-24", time, revision - 1)
                .await
                .unwrap();
            assert_eq!((edit.before.as_str(), edit.after.as_str()), (before, time));
            assert_eq!(edit.settings.revision, revision);
            assert_eq!(edit.settings.today_time, time);
            let row = &edit.settings.starts[0];
            assert_eq!(
                (row.apply_from.as_str(), row.time.as_str()),
                ("2026-12-24", time)
            );
            assert_eq!(
                (row.changed_by.as_deref(), row.changed_at_ms),
                (Some("chief"), now() + 1)
            );
            assert_eq!(edit.settings.starts[1..], old.starts[1..]);
            assert_eq!(
                settings::read(&pool, &ZONE, now()).await.unwrap(),
                edit.settings
            );
        }
    }

    #[tokio::test]
    async fn stale_versions_bad_input_duplicates_and_missing_rows_change_nothing() {
        let pool = fixture().await.pool;
        let before = add(&pool, "2026-12-24", "08:30", 0).await.unwrap().settings;
        assert!(is_revision_conflict(
            &add(&pool, "2026-12-25", "09:00", 0).await.unwrap_err()
        ));
        assert!(is_revision_conflict(
            &remove(&pool, "2026-12-24", 0).await.unwrap_err()
        ));
        let none = settings::remove(&pool, &ZONE, now(), "2026-12-24", None).await;
        assert!(is_revision_conflict(&none.unwrap_err()), "版が無い");
        assert!(is_revision_conflict(
            &replace(&pool, "2026-12-24", "09:00", 0).await.unwrap_err()
        ));
        let payload = ReportDayStartTimePayload {
            time: "09:00".into(),
            expected_revision: None,
        };
        let none = settings::replace(&pool, &ZONE, now(), "boss", "2026-12-24", &payload).await;
        assert!(is_revision_conflict(&none.unwrap_err()), "版が無い");
        for date in [
            "",
            "2026-02-30",
            "2026-1-05",
            "20260105",
            "2026/01/05",
            " 2026-01-05",
        ] {
            let errors = fields(add(&pool, date, "08:30", 1).await.unwrap_err());
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].0, "applyFrom", "{date}");
            let errors = fields(remove(&pool, date, 1).await.unwrap_err());
            assert_eq!(errors[0].0, "applyFrom", "{date}");
            let errors = fields(replace(&pool, date, "08:30", 1).await.unwrap_err());
            assert_eq!(errors[0].0, "applyFrom", "{date}");
        }
        for time in [
            "", "8:30", "24:00", "23:60", "08:30:00", "0830", "+8:30", "08:+3", "８:30",
        ] {
            let errors = fields(add(&pool, "2026-12-25", time, 1).await.unwrap_err());
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].0, "time", "{time}");
            let errors = fields(replace(&pool, "2026-12-24", time, 1).await.unwrap_err());
            assert_eq!(errors[0].0, "time", "{time}");
        }
        assert_eq!(fields(add(&pool, "x", "x", 1).await.unwrap_err()).len(), 2);
        let errors = fields(add(&pool, "2026-12-24", "09:00", 1).await.unwrap_err());
        assert!(errors[0].0 == "applyFrom" && errors[0].1.contains("時刻の変更を使"));
        assert!(matches!(
            replace(&pool, "2026-12-25", "09:00", 1).await,
            Err(BantoError::NotFound { .. })
        ));
        assert!(matches!(
            remove(&pool, "2026-12-25", 1).await,
            Err(BantoError::NotFound { .. })
        ));
        assert_eq!(settings::read(&pool, &ZONE, now()).await.unwrap(), before);
    }

    /// 前の日から後に掛かる完成版があれば足せず、示した日なら足せる。時刻の変更と取り消しも同じ境目。
    #[tokio::test]
    async fn finals_that_reach_the_previous_day_block_every_change() {
        // (種類, 期間, 年度の始まりの月, 期間の最後の日, 選べる最も早い日)
        for (kind, period, month, last, earliest) in [
            ("daily", "2026-12-23", 0, "2026-12-23", "2026-12-25"),
            ("daily", "2026-12-31", 0, "2026-12-31", "2027-01-02"),
            ("monthly", "2026-11", 0, "2026-11-30", "2026-12-02"),
            ("monthly", "2026-12", 0, "2026-12-31", "2027-01-02"),
            ("monthly", "2028-02", 0, "2028-02-29", "2028-03-02"),
            ("yearly", "2025", 4, "2026-03-31", "2026-04-02"),
            ("yearly", "2025", 1, "2025-12-31", "2026-01-02"),
            ("yearly", "2025", 12, "2026-11-30", "2026-12-02"),
            ("yearly", "2025", 0, "2026-03-31", "2026-04-02"),
        ] {
            let pool = fixture().await.pool;
            // 帳票の定義は無い（消された帳票の完成版）。古い期間の完成版は境目に効かない。
            put_final(&pool, 901, kind, period, month).await;
            put_final(&pool, 902, "daily", "2020-01-01", 0).await;
            put_final(&pool, 902, "yearly", "2020", 4).await;
            let first = parse_date(earliest).unwrap();
            let blocked = LocalDate::from_epoch_ms((first.to_days_since_epoch() - 1) * DAY_MS, 0);
            let read = settings::read(&pool, &ZONE, now()).await.unwrap();
            assert_eq!(
                read.earliest_apply_from.as_deref(),
                Some(earliest),
                "{kind} {period}"
            );

            for date in [iso_date(blocked), "2019-06-01".into()] {
                let errors = fields(add(&pool, &date, "08:30", 0).await.unwrap_err());
                assert_eq!(errors[0].0, "applyFrom");
                assert!(
                    errors[0].1.contains(last) && errors[0].1.contains(earliest),
                    "{kind} {period}: {}",
                    errors[0].1
                );
            }
            let read = add(&pool, earliest, "08:30", 0).await.unwrap().settings;
            // 行のある日は、もう追加では選べない。
            assert!(read.earliest_apply_from.unwrap().as_str() > earliest);
            replace(&pool, earliest, "07:30", 1).await.unwrap();
            remove(&pool, earliest, 2).await.unwrap();

            set_day_starts(&pool, &[(&iso_date(blocked), 510)]).await;
            for result in [
                replace(&pool, &iso_date(blocked), "07:30", 4).await,
                remove(&pool, &iso_date(blocked), 4).await,
            ] {
                let errors = fields(result.unwrap_err());
                assert_eq!(errors[0].0, "applyFrom");
                assert!(errors[0].1.contains(last) && errors[0].1.contains(earliest));
            }
            let kept = DayStarts::load(&pool).await.unwrap();
            assert_eq!(
                (kept.version(), kept.label_on(blocked)),
                (4, "08:30".into())
            );
        }
    }

    /// 同じ年度でも、年度の始まりの月は版ごとに保存した定義から読む。読めない期間は誤りにする。
    #[tokio::test]
    async fn every_saved_year_counts_and_a_broken_period_is_not_ignored() {
        let pool = fixture().await.pool;
        put_final(&pool, 901, "yearly", "2025", 10).await;
        put_final(&pool, 902, "yearly", "2026", 1).await;
        put_final(&pool, 903, "yearly", "2025", 4).await;
        let read = || settings::read(&pool, &ZONE, now());
        let earliest = read().await.unwrap().earliest_apply_from;
        assert_eq!(earliest.as_deref(), Some("2027-01-02"));
        put_final(&pool, 904, "monthly", "2026-13", 0).await;
        assert!(matches!(read().await, Err(BantoError::Storage(_))));
        assert!(matches!(
            add(&pool, "2030-01-01", "08:30", 0).await,
            Err(BantoError::Storage(_))
        ));
    }

    /// 適用開始日の前の日を含む期間は、新しい時刻より後にしか完成できない。だから、まだ始まって
    /// いない行は完成版の検査で断られない。
    #[tokio::test]
    async fn the_day_before_a_row_can_only_be_completed_after_the_row_has_started() {
        let pool = fixture().await.pool;
        for (old, new) in [(0, 510), (510, 0), (0, 1439), (1439, 0), (1439, 1439)] {
            set_day_starts(&pool, &[("2026-01-01", old), ("2026-12-24", new)]).await;
            let starts = DayStarts::load(&pool).await.unwrap();
            let started = starts.start_ms(&ZONE, d(12, 24));
            assert!(close_ms(&ZONE, starts.day_bounds(&ZONE, d(12, 23)).1) > started);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn only_one_of_two_simultaneous_additions_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let pool = SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(dir.path().join("joined.sqlite3"))
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::migrate!("../../apps/chronogazer/core/migrations-joiner-sqlite")
            .run(&pool)
            .await
            .unwrap();
        for revision in 0..10 {
            let (a, b) = (
                format!("2027-01-{:02}", revision + 1),
                format!("2027-02-{:02}", revision + 1),
            );
            let (a, b) = tokio::join!(
                add(&pool, &a, "08:30", revision),
                add(&pool, &b, "09:00", revision)
            );
            let (won, lost) = if a.is_ok() { (a, b) } else { (b, a) };
            assert_eq!(won.unwrap().settings.revision, revision + 1);
            assert!(is_revision_conflict(&lost.unwrap_err()));
        }
        let starts = DayStarts::load(&pool).await.unwrap();
        assert_eq!((starts.version(), starts.starts.len()), (10, 10));
        pool.close().await;
    }
}
