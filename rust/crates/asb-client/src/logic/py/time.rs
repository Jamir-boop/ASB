//! Local times, from the C library as in Python: it reads `TZ`. Node.js, and with it `js::local_fields`, takes the zone of the system for a rule
//! such as `CET-1CEST`.

use asb_core::js::{self, LocalFields};

use crate::logic::row::BadReply;

/// `time.localtime(seconds)` for whole seconds, with the errors of Python on Linux. The C library reads `TZ`, as in the baseline: Node.js, and with
/// it `js::local_fields`, takes the zone of the system for a rule such as `CET-1CEST`.
pub fn localtime(seconds: f64) -> Result<LocalFields, BadReply> {
    if seconds.is_nan() {
        return Err(BadReply("ValueError: Invalid value NaN (not a number)".into()));
    }
    if !(-(2f64.powi(63))..2f64.powi(63)).contains(&seconds) {
        return Err(BadReply("OverflowError: timestamp out of range for platform time_t".into()));
    }
    let seconds = seconds as i64;
    // No used crate has a safe form of this call. A zero is a valid value for each field of `tm`, and both addresses are good for the call.
    #[allow(unsafe_code)]
    let (at, is_good) = unsafe {
        let mut at: libc::tm = std::mem::zeroed();
        #[cfg(windows)]
        let is_good = libc::localtime_s(&mut at, &seconds) == 0;
        #[cfg(not(windows))]
        let is_good = !libc::localtime_r(&seconds, &mut at).is_null();
        (at, is_good)
    };
    if !is_good {
        return Err(BadReply("OSError: [Errno 75] Value too large for defined data type".into()));
    }
    Ok(LocalFields {
        // Python adds 1900 with an overflow.
        year: at.tm_year.wrapping_add(1900).into(),
        month: at.tm_mon.into(),
        day: at.tm_mday.into(),
        weekday: at.tm_wday.into(),
        hours: at.tm_hour.into(),
        minutes: at.tm_min.into(),
        seconds: at.tm_sec.into(),
        ms: 0,
    })
}

/// `localtime` for `datetime`, which has the years 1 to 9999.
fn datetime_of(seconds: f64) -> Result<LocalFields, BadReply> {
    let at = localtime(seconds)?;
    match at.year {
        1..=9999 => Ok(at),
        year => Err(BadReply(format!("ValueError: year {year} is out of range"))),
    }
}

/// `datetime.fromtimestamp(ms / 1000)`: Python rounds to a microsecond.
pub fn datetime_at(ms: f64) -> Result<LocalFields, BadReply> {
    let seconds = ms / 1000.0;
    let micros = if seconds.is_finite() { (seconds.fract() * 1e6).round_ties_even() } else { 0.0 };
    let seconds = seconds.trunc() + (micros / 1e6).floor();
    let at = datetime_of(seconds)?;
    // Python also reads the time one day before, to find a repeated hour. On Windows, the C library has no time before 1970.
    if !cfg!(windows) || seconds > 86_400.0 {
        datetime_of(seconds - 86_400.0)?;
    }
    Ok(at)
}

/// `datetime(year, month, day).timestamp()`, in the steps of Python: the first of two midnights, and for a midnight that the clock skips the time
/// with the offset before the change.
fn midnight_seconds(year: i64, month: i64, day: i64) -> Result<i64, BadReply> {
    let midnight = day_of(year, month, day) * 86_400;
    let clock_at = |seconds: i64| {
        let at = datetime_of(seconds as f64)?;
        Ok(day_of(at.year, at.month, at.day) * 86_400 + at.hours * 3600 + at.minutes * 60 + at.seconds)
    };
    let offset = clock_at(midnight)? - midnight;
    let first = midnight - offset;
    let clock = clock_at(first)?;
    let other_offset = if clock == midnight {
        let day_before = first - 86_400;
        let other_offset = clock_at(day_before)? - day_before;
        if other_offset == offset {
            return Ok(first);
        }
        other_offset
    } else {
        clock - first
    };
    let second = midnight - other_offset;
    Ok(if clock_at(second)? == midnight {
        second
    } else if clock == midnight {
        first
    } else {
        first.max(second)
    })
}

/// The number of a calendar day. `month` is 0 to 11; month 12 is the next January.
pub fn day_of(year: i64, month: i64, day: i64) -> i64 {
    js::utc_ms(year, month, day, 0, 0, 0, 0).div_euclid(86_400_000)
}

/// The number of the local day of a time.
pub fn local_day(ms: f64) -> Result<i64, BadReply> {
    let at = datetime_at(ms)?;
    Ok(day_of(at.year, at.month, at.day))
}

/// `datetime.combine(day + timedelta(days=1), datetime.min.time()).timestamp() * 1000`
pub fn next_midnight_ms(day: &LocalFields) -> Result<f64, BadReply> {
    if (day.year, day.month, day.day) == (9999, 11, 31) {
        return Err(BadReply("OverflowError: date value out of range".into()));
    }
    Ok(midnight_seconds(day.year, day.month, day.day + 1)? as f64 * 1000.0)
}
