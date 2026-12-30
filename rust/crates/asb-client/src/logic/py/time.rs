//! Local times

use asb_core::js::{self, LocalFields};

/// The local time of `ms`. A time that a Date cannot hold is its first or last one.
pub fn local_time(ms: f64) -> LocalFields {
    js::local_fields(ms.clamp(-8.64e15, 8.64e15) as i64).expect("a time in the range")
}

/// The number of a calendar day. `month` is 0 to 11; month 12 is the next January.
pub fn day_of(year: i64, month: i64, day: i64) -> i64 {
    js::utc_ms(year, month, day, 0, 0, 0, 0).div_euclid(86_400_000)
}

/// The number of the local day of a time.
pub fn local_day(ms: f64) -> i64 {
    let at = local_time(ms);
    day_of(at.year, at.month, at.day)
}

/// The next local midnight after a time
pub fn next_midnight_ms(ms: f64) -> f64 {
    let day = local_time(ms);
    js::local_ms(day.year, day.month, day.day + 1, 0, 0, 0, 0) as f64
}
