use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use jiff::civil::{DateTime, date};
use jiff::tz::TimeZone;
use regex::Regex;

const DAY_MS: i64 = 86_400_000;

/// `Date.now()`
pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

/// A UTC date as a time value. A part above its range counts on: month 12 is the next January, and day 32 is in the next month. A year that jiff does
/// not have is its first or last one.
pub fn utc_ms(year: i64, month: i64, day: i64, hours: i64, minutes: i64, seconds: i64, ms: i64) -> i64 {
    let year = (year + month.div_euclid(12)).clamp(-9999, 9999) as i16;
    let month_start = date(year, month.rem_euclid(12) as i8 + 1, 1).duration_since(date(1970, 1, 1));
    month_start.as_secs() * 1000 + (day - 1) * DAY_MS + hours * 3_600_000 + minutes * 60_000 + seconds * 1000 + ms
}

/// A time in local time. `month` is 0 to 11, and `weekday` 0 is Sunday.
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

/// The local fields of a time value in the time zone of the system (or `TZ`). `None` for a time outside the years -9999 to 9999.
pub fn local_fields(time_ms: i64) -> Option<LocalFields> {
    local_fields_in(&TimeZone::system(), time_ms)
}

pub fn local_fields_in(zone: &TimeZone, time_ms: i64) -> Option<LocalFields> {
    let at = zone.to_datetime(Timestamp::from_millisecond(time_ms).ok()?);
    Some(LocalFields {
        year: at.year().into(),
        month: i64::from(at.month()) - 1,
        day: at.day().into(),
        weekday: at.weekday().to_sunday_zero_offset().into(),
        hours: at.hour().into(),
        minutes: at.minute().into(),
        seconds: at.second().into(),
        ms: at.millisecond().into(),
    })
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

/// `2026-07-01T12:00:00.000Z`; `None` for NaN and for a time that jiff does not have.
pub fn to_iso_string(ms: f64) -> Option<String> {
    let time = Timestamp::from_millisecond(ms as i64).ok().filter(|_| !ms.is_nan())?;
    Some(format!("{time:.3}"))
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
