use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use regex::Regex;

const DAY_MS: i64 = 86_400_000;
/// The largest time value of a JavaScript Date.
const MAX_TIME_MS: i64 = 8_640_000_000_000_000;

/// `Date.now()`
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

/// Days from 1970-01-01 of a proleptic Gregorian date; `month` is 0 to 11.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // A year that starts in March, so that the leap day is its last day.
    let year = if month < 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 10) % 12) + 2) / 5;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468 + day - 1
}

/// Year, month (0 to 11), and day of a number of days from 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12;
    (year_of_era + era * 400 + i64::from(month < 2), month, day)
}

/// `Date.UTC(year, month, day, hours, minutes, seconds, ms)` with the overflow rules of JavaScript (month 12 is the next
/// January), but with no rule for the years 0 to 99.
pub fn utc_ms(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> i64 {
    let days = days_from_civil(year + month.div_euclid(12), month.rem_euclid(12), 1) + day - 1;
    days * DAY_MS + hours * 3_600_000 + minutes * 60_000 + seconds * 1000 + ms
}

/// A Date in local time, as its `get...()` methods give it. `month` is 0 to 11, and `weekday` 0 is Sunday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalFields {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub weekday: i64,
    pub hours: i64,
    pub minutes: i64,
    pub seconds: i64,
    pub ms: i64,
}

fn fields(wall_ms: i64) -> LocalFields {
    let days = wall_ms.div_euclid(DAY_MS);
    let time = wall_ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    LocalFields {
        year,
        month,
        day,
        weekday: (days + 4).rem_euclid(7),
        hours: time / 3_600_000,
        minutes: time / 60_000 % 60,
        seconds: time / 1000 % 60,
        ms: time % 1000,
    }
}

/// The local fields of a time value in the time zone of the system (or `TZ`). `None` for a time outside the range of a Date, for which each
/// `get...()` method gives NaN.
pub fn local_fields(time_ms: i64) -> Option<LocalFields> {
    local_fields_in(&TimeZone::system(), time_ms)
}

pub fn local_fields_in(zone: &TimeZone, time_ms: i64) -> Option<LocalFields> {
    if !(-MAX_TIME_MS..=MAX_TIME_MS).contains(&time_ms) {
        return None;
    }
    // jiff has the years to 9999. A later time is UTC.
    let offset = Timestamp::from_millisecond(time_ms).map_or(0, |time| i64::from(zone.to_offset(time).seconds()));
    Some(fields(time_ms + offset * 1000))
}

/// `new Date(year, month, day, hours, minutes, seconds, ms).getTime()` with the overflow rules of JavaScript, but with no rule
/// for the years 0 to 99. A time that a clock change skips moves forward, and a repeated time is its first one.
pub fn local_ms(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> i64 {
    local_ms_in(&TimeZone::system(), year, month, day, hours, minutes, seconds, ms)
}

#[allow(clippy::too_many_arguments)]
pub fn local_ms_in(
    zone: &TimeZone,
    year: i64,
    month: i64,
    day: i64,
    hours: i64,
    minutes: i64,
    seconds: i64,
    ms: i64,
) -> i64 {
    let wall_ms = utc_ms(year, month, day, hours, minutes, seconds, ms);
    Timestamp::from_millisecond(wall_ms)
        .and_then(|wall| zone.to_ambiguous_timestamp(TimeZone::UTC.to_datetime(wall)).compatible())
        .map_or(wall_ms, |time| time.as_millisecond())
}

/// `new Date(ms).toISOString()`; `None` where JavaScript throws a `RangeError`.
pub fn to_iso_string(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > MAX_TIME_MS as f64 {
        return None;
    }
    let date = fields(ms.trunc() as i64);
    let year = match date.year {
        0..=9999 => format!("{:04}", date.year),
        year => format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs()),
    };
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        date.month + 1,
        date.day,
        date.hours,
        date.minutes,
        date.seconds,
        date.ms
    ))
}

/// The time of an ISO text: a date alone is midnight UTC, and a date and time with no zone is local time, as in JavaScript. `None` for any other text.
pub fn date_parse(text: &str) -> Option<i64> {
    // jiff also takes other forms.
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = r"(?-u)^\d{4}-\d\d-\d\d(T\d\d:\d\d(?::[0-5]\d(?:\.\d{1,9})?)?(Z|[+-]\d\d:?\d\d)?)?$";
        Regex::new(pattern).expect("a valid pattern")
    });
    let parts = ISO.captures(text)?;
    let time: Timestamp = if parts.get(2).is_some() {
        text.parse().ok()?
    } else {
        let zone = if parts.get(1).is_some() { TimeZone::system() } else { TimeZone::UTC };
        zone.to_ambiguous_timestamp(text.parse::<DateTime>().ok()?).compatible().ok()?
    };
    Some(time.as_millisecond())
}
