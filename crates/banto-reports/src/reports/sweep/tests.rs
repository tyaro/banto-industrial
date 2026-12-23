use super::*;
use crate::reports::compute::{local_to_utc_ms, FixedZone, HOUR_MS};
use crate::reports::test_support::{fixture, set_day_starts};

const JST: FixedZone = FixedZone(9 * HOUR_MS);

fn priority_start(kind: &str, fiscal: u32, until: LocalDate) -> LocalDate {
    super::priority_start(&JST, &DayStarts::default(), kind, fiscal, until)
}

async fn starts(rows: &[(&str, i64)]) -> DayStarts {
    let pool = fixture().await.pool;
    set_day_starts(&pool, rows).await;
    DayStarts::load(&pool).await.unwrap()
}

/// ローカルの日時。
fn at(zone: &dyn LocalZone, (year, month, day): (i32, u32, u32), minute: i64) -> i64 {
    let day = LocalDate::new(year, month, day).to_days_since_epoch();
    local_to_utc_ms(zone, day * DAY_MS + minute * 60_000)
}

#[test]
fn priority_covers_eight_daily_periods_or_one_closed_month_or_year() {
    let jan = LocalDate::new(2027, 1, 1);
    assert_eq!(
        priority_start(KIND_DAILY, 4, jan),
        LocalDate::new(2026, 12, 24)
    );
    assert_eq!(
        priority_start(KIND_MONTHLY, 4, jan),
        LocalDate::new(2026, 12, 1)
    );
    assert_eq!(
        priority_start(KIND_YEARLY, 4, jan),
        LocalDate::new(2025, 4, 1)
    );
    assert_eq!(
        priority_start(KIND_YEARLY, 4, LocalDate::new(2027, 4, 1)),
        LocalDate::new(2026, 4, 1)
    );
}

#[test]
fn next_local_one_is_inclusive_for_leap_day_month_and_fiscal_year() {
    let zone = FixedZone(9 * HOUR_MS);
    let day = LocalDate::new(2024, 3, 1);
    let due = day.to_days_since_epoch() * DAY_MS - zone.0 + HOUR_MS;
    let first = LocalDate::new(2024, 2, 28);
    let dates = |kind, now| {
        periods(kind, 3, first, cutoff(&zone, &DayStarts::default(), now)).collect::<Vec<_>>()
    };
    assert_eq!(dates(KIND_DAILY, due - 1), ["2024-02-28"]);
    assert_eq!(dates(KIND_DAILY, due), ["2024-02-29", "2024-02-28"]);
    assert!(dates(KIND_MONTHLY, due - 1).is_empty());
    assert_eq!(dates(KIND_MONTHLY, due), ["2024-02"]);
    assert!(dates(KIND_YEARLY, due - 1).is_empty());
    assert_eq!(dates(KIND_YEARLY, due), ["2023"]);
    assert!(periods(KIND_YEARLY, 3, day, day).next().is_none());
}

#[test]
fn periods_cross_year_and_page_boundaries_without_repeating_or_skipping() {
    let start = LocalDate::new(2023, 12, 31);
    let end = LocalDate::new(2024, 4, 1);
    let days = periods(KIND_DAILY, 1, start, end).collect::<Vec<_>>();
    assert!(days.len() > PAGE);
    assert_eq!(days.len(), 92);
    assert_eq!(days.last().unwrap(), "2023-12-31");
    assert_eq!(
        periods(KIND_MONTHLY, 1, start, end).collect::<Vec<_>>(),
        ["2024-03", "2024-02", "2024-01", "2023-12"]
    );
    assert_eq!(
        periods(KIND_YEARLY, 1, start, end).collect::<Vec<_>>(),
        ["2023"]
    );
}

/// 08:30 始まり: 最後の日の翌日の元を締める D+2 日 1 時から。月報・年報の最後の日も同じ。
#[tokio::test]
async fn half_past_periods_wait_for_the_close_of_the_following_day() {
    let half = starts(&[("2020-01-01", 510)]).await;
    let first = LocalDate::new(2026, 12, 30);
    let list = |kind, fiscal, now| {
        periods(kind, fiscal, first, cutoff(&JST, &half, now)).collect::<Vec<_>>()
    };
    let due = at(&JST, (2027, 1, 2), 60);
    assert_eq!(list(KIND_DAILY, 1, due - 1), ["2026-12-30"]);
    assert_eq!(list(KIND_DAILY, 1, due), ["2026-12-31", "2026-12-30"]);
    assert!(list(KIND_MONTHLY, 1, due - 1).is_empty());
    assert_eq!(list(KIND_MONTHLY, 1, due), ["2026-12"]);
    assert!(list(KIND_YEARLY, 1, due - 1).is_empty());
    assert_eq!(list(KIND_YEARLY, 1, due), ["2026"]);
}

/// 月初・年度の初めに変える。期間の終わりは次の期間の最初の日の始まりで決まる。
#[tokio::test]
async fn a_change_on_the_first_day_moves_the_close_of_the_previous_period() {
    for (rows, due) in [
        // 0 時 → 8:30: 前の月・年度は 4 月 1 日 8:30 に終わる。
        (vec![("2027-04-01", 510)], (2027, 4, 2)),
        // 8:30 → 0 時: 3 月 31 日のうちに終わる。
        (vec![("2020-01-01", 510), ("2027-04-01", 0)], (2027, 4, 1)),
    ] {
        let starts = starts(&rows).await;
        let due = at(&JST, due, 60);
        let first = LocalDate::new(2027, 3, 31);
        for (kind, name) in [
            (KIND_DAILY, "2027-03-31"),
            (KIND_MONTHLY, "2027-03"),
            (KIND_YEARLY, "2026"),
        ] {
            let list =
                |now| periods(kind, 4, first, cutoff(&JST, &starts, now)).collect::<Vec<_>>();
            assert!(list(due - 1).is_empty(), "{rows:?} {kind}");
            assert_eq!(list(due), [name], "{rows:?} {kind}");
        }
    }
}

/// 8:30 → 0 時の境目では 2 日分が同じ回に締まる。7 日超過の初日を過去分に回さない。
#[tokio::test]
async fn the_recent_days_reach_every_day_whose_notice_is_first_due() {
    let shorter = starts(&[("2020-01-01", 510), ("2026-12-24", 0)]).await;
    let longer = starts(&[("2026-12-24", 510)]).await;
    let d = |day| LocalDate::new(2026, 12, day);
    // 12/22 と 12/23 は 24 日 1 時に締まる。7 日後の回は両方を直近として見る。
    let until = cutoff(&JST, &shorter, at(&JST, (2026, 12, 24), 60));
    assert_eq!(until, d(24));
    let until = cutoff(&JST, &shorter, at(&JST, (2026, 12, 31), 60));
    assert_eq!(until, d(31));
    let first = super::priority_start(&JST, &shorter, KIND_DAILY, 4, until);
    assert_eq!(first, d(22));
    // 0 時 → 8:30: 12/23 は 25 日 1 時。24 日に新しく締まる日は無い。
    assert_eq!(cutoff(&JST, &longer, at(&JST, (2026, 12, 23), 60)), d(23));
    assert_eq!(cutoff(&JST, &longer, at(&JST, (2026, 12, 24), 60)), d(23));
    assert_eq!(cutoff(&JST, &longer, at(&JST, (2026, 12, 25), 60)), d(24));
}

/// 米国東部（2026-03-08 2 時に 1 時間進み、2026-11-01 2 時に 1 時間戻る）。
struct Eastern;
impl LocalZone for Eastern {
    fn offset_at_ms(&self, utc: i64) -> i64 {
        let at = |month, day, hour| {
            LocalDate::new(2026, month, day).to_days_since_epoch() * DAY_MS + hour * HOUR_MS
        };
        let summer = (at(3, 8, 7)..at(11, 1, 6)).contains(&utc);
        if summer {
            -4 * HOUR_MS
        } else {
            -5 * HOUR_MS
        }
    }
}

/// 夏時間の切り替えの前後でも、締めの時刻ちょうどに 1 日ずつ増え、飛びも戻りもしない。
/// 始まりの時刻が無い日（2:30）・2 回ある日（1:30）を含む。
#[tokio::test]
async fn the_last_day_advances_once_a_day_across_daylight_saving() {
    for minute in [0, 90, 150, 510, 1439] {
        let starts = starts(&[("2020-01-01", minute)]).await;
        for (month, day) in [(3, 6), (10, 30)] {
            let base = LocalDate::new(2026, month, day).to_days_since_epoch();
            let late = i64::from(minute > 0);
            for i in 0..5 {
                let until = LocalDate::from_epoch_ms((base + i) * DAY_MS, 0);
                let due = local_to_utc_ms(&Eastern, (base + i + late) * DAY_MS + HOUR_MS);
                let next = local_to_utc_ms(&Eastern, (base + i + late + 1) * DAY_MS + HOUR_MS);
                assert_eq!(cutoff(&Eastern, &starts, due), until, "{minute}");
                assert_eq!(cutoff(&Eastern, &starts, next - 1), until, "{minute}");
            }
        }
    }
}
