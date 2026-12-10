//! Optional PLC clock set (WIT `clock-v1`). The host chooses the local civil
//! time and when to run; the driver owns which device registers carry it,
//! the per-model procedure and how success is recognized. A driver without
//! this contract keeps its read/write behavior unchanged.
//!
//! The optional PLC clock read (WIT `clock-read-v1`, H3) answers the PLC's
//! local civil time as the same [`CivilTime`] ([`ClockReadProgress`]). It
//! writes nothing to the PLC, so unlike the clock set it is offered on a
//! connection that may not write.

use crate::error::ItemError;
use crate::frame::Step;

/// Local civil date and time chosen by the host (WIT `civil-time`). No time
/// zone and no day of the week: the driver derives the weekday from the date
/// and validates the calendar itself.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CivilTime {
    /// Year, e.g. 2026.
    pub year: u16,
    /// Month, 1-12.
    pub month: u8,
    /// Day of the month, 1-31.
    pub day: u8,
    /// Hour, 0-23.
    pub hour: u8,
    /// Minute, 0-59.
    pub minute: u8,
    /// Second, 0-59.
    pub second: u8,
}

impl CivilTime {
    /// A civil time from its six fields. Not validated here: the driver
    /// refuses an impossible date before anything is sent.
    pub const fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Self {
        CivilTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// Day of the week (0 = Sunday ... 6 = Saturday) of the proleptic
    /// Gregorian date, or `None` if the fields are not a real calendar date
    /// and time (month 1-12, day within the month with leap years, hour
    /// 0-23, minute and second 0-59). No year range is enforced here: a
    /// driver applies its own PLC's range.
    pub fn weekday(&self) -> Option<u8> {
        let leap = (self.year % 4 == 0 && self.year % 100 != 0) || self.year % 400 == 0;
        let days = match self.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        if self.day < 1 || self.day > days || self.hour > 23 || self.minute > 59 || self.second > 59
        {
            return None;
        }
        // Sakamoto's method.
        const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let mut y = i32::from(self.year);
        if self.month < 3 {
            y -= 1;
        }
        let w =
            (y + y / 4 - y / 100 + y / 400 + T[usize::from(self.month) - 1] + i32::from(self.day))
                .rem_euclid(7);
        Some(w as u8)
    }
}

/// [`FrameConnection::set_clock_next`](crate::FrameConnection::set_clock_next)'s
/// answer (WIT `clock-progress`).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ClockProgress {
    /// The next request to send through the existing transport.
    Send(Step),
    /// Wait this long, then send the request (a step that must not go out
    /// until the PLC has had time, e.g. between two writes). The wait is
    /// bounded by the engine and is not part of the response timeout.
    SendAfter(std::time::Duration, Step),
    /// The end of this clock set. `Err` is the device's or the driver's
    /// refusal (unsupported model, gate disabled, end code, outcome unknown);
    /// the connection stays usable.
    Done(Result<(), ItemError>),
}

/// [`FrameConnection::read_clock_next`](crate::FrameConnection::read_clock_next)'s
/// answer (WIT `clock-read-progress`). The WIT declares its own
/// `civil-time` record with the same fields; adapters map it to
/// [`CivilTime`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ClockReadProgress {
    /// The next request to send through the existing transport.
    Send(Step),
    /// The end of this clock read: the PLC's local civil time to the second
    /// (no day of the week), or the device's or the driver's refusal
    /// (unsupported model, the PLC's clock data not requested, end code,
    /// a value that is not a clock); the connection stays usable.
    Done(Result<CivilTime, ItemError>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekday_of_known_dates() {
        let t = |y, m, d| CivilTime::new(y, m, d, 12, 0, 0).weekday();
        assert_eq!(t(2026, 11, 7), Some(6));
        assert_eq!(t(2026, 12, 10), Some(4));
        assert_eq!(t(2000, 1, 1), Some(6));
        assert_eq!(t(1970, 1, 1), Some(4));
        assert_eq!(t(2024, 2, 29), Some(4));
        assert_eq!(t(2024, 3, 1), Some(5));
        assert_eq!(t(2000, 2, 29), Some(2));
        assert_eq!(t(2100, 2, 28), Some(0));
        assert_eq!(t(2100, 3, 1), Some(1));
        assert_eq!(t(1980, 1, 6), Some(0));
        assert_eq!(t(2079, 12, 31), Some(0));
    }

    #[test]
    fn weekday_rejects_impossible_dates_and_times() {
        let d = |y, m, d| CivilTime::new(y, m, d, 0, 0, 0).weekday();
        assert_eq!(d(2100, 2, 29), None);
        assert_eq!(d(2023, 2, 29), None);
        assert_eq!(d(2024, 2, 30), None);
        assert_eq!(d(2026, 4, 31), None);
        assert_eq!(d(2026, 0, 1), None);
        assert_eq!(d(2026, 13, 1), None);
        assert_eq!(d(2026, 1, 0), None);
        assert_eq!(d(2026, 1, 32), None);
        let t = |h, m, s| CivilTime::new(2026, 1, 1, h, m, s).weekday();
        assert!(t(23, 59, 59).is_some());
        assert_eq!(t(24, 0, 0), None);
        assert_eq!(t(0, 60, 0), None);
        assert_eq!(t(0, 0, 60), None);
    }
}
