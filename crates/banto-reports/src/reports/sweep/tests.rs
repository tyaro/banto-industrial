use super::*;
use crate::reports::compute::FixedZone;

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
    let dates = |kind, now| periods(kind, 3, first, cutoff(&zone, now)).collect::<Vec<_>>();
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
