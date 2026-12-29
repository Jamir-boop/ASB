//! Times of a card: the mute and the drawer with their choices, the Working time, the usage limit countdown, and the age. The clock is an
//! argument (`now_ms`); a clock time is in the time zone and the locale of the process.

use std::time::{SystemTime, UNIX_EPOCH};

use asb_core::js::{self, LocalFields};
use serde_json::{Value, json};

use crate::logic::py;
use crate::logic::row::{Row, RowRead};

const MINUTE_MS: f64 = 60_000.0;
const HOUR_MS: f64 = 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;
const DAY_S: i64 = 86_400;

/// `time.time() * 1000`
pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_secs_f64() * 1000.0)
}

/// `time.localtime(ms / 1000)`
pub(in crate::logic) fn local_time(ms: f64) -> LocalFields {
    // The limit is above each time of the engine, which ends at 2^53. Below it, only the C library of Windows has times with no local form: before
    // 1970 and after the year 3000.
    let seconds = (ms / 1000.0).floor().clamp(-1e15, 1e15);
    py::time::localtime(seconds)
        .unwrap_or_else(|_| js::local_fields(ms.clamp(-8.64e15, 8.64e15) as i64).expect("a time in the range"))
}

pub(in crate::logic) fn is_same_day(a: &LocalFields, b: &LocalFields) -> bool {
    (a.year, a.month, a.day) == (b.year, b.month, b.day)
}

/// A choice in the time list of the mute or of the drawer
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeChoice {
    pub name: &'static str,
    pub word: &'static str,
    /// `None` is no end.
    pub duration_ms: Option<u32>,
    pub tip: &'static str,
}

const fn choice(name: &'static str, word: &'static str, duration_ms: Option<u32>, tip: &'static str) -> TimeChoice {
    TimeChoice { name, word, duration_ms, tip }
}

pub const MUTE_CHOICES: [TimeChoice; 5] = [
    choice("30m", "30 min", Some(1_800_000), "Mute for 30 minutes"),
    choice("1h", "1 hour", Some(3_600_000), "Mute for 1 hour"),
    choice("8h", "8 hours", Some(28_800_000), "Mute for 8 hours"),
    choice("1d", "1 day", Some(86_400_000), "Mute for 1 day"),
    choice("always", "Always", None, "Mute until you unmute"),
];

pub const DRAWER_CHOICES: [TimeChoice; 4] = [
    choice("1h", "1 hour", Some(3_600_000), "Put in drawer for 1 hour"),
    choice("8h", "8 hours", Some(28_800_000), "Put in drawer for 8 hours"),
    choice("1d", "1 day", Some(86_400_000), "Put in drawer for 1 day"),
    choice("always", "Always", None, "Put in drawer until you take it out"),
];

/// The choice with this name. Each name comes from the same list; another one is the last choice.
pub fn time_choice<'a>(choices: &'a [TimeChoice], name: &str) -> &'a TimeChoice {
    choices.iter().find(|choice| choice.name == name).unwrap_or(&choices[choices.len() - 1])
}

fn validate_choice(choices: &[TimeChoice], value: &Value, error: &str) -> Result<&'static str, String> {
    let found = choices.iter().find(|choice| value.as_str() == Some(choice.name));
    found.map(|choice| choice.name).ok_or_else(|| error.into())
}

pub fn validate_mute_for(value: &Value) -> Result<&'static str, String> {
    validate_choice(&MUTE_CHOICES, value, "Mute for must be 30 min, 1 hour, 8 hours, 1 day, or Always.")
}

pub fn validate_drawer_for(value: &Value) -> Result<&'static str, String> {
    validate_choice(&DRAWER_CHOICES, value, "Drawer time must be 1 hour, 8 hours, 1 day, or Always.")
}

/// The text after a mute: `Muted for 1 hour`.
pub fn mute_done(name: &str) -> String {
    time_choice(&MUTE_CHOICES, name).tip.replacen("Mute ", "Muted ", 1)
}

/// When a mute for the choice that starts now would end, as the time list rows show it.
pub fn mute_end_text(name: &str, now_ms: f64) -> String {
    let duration = time_choice(&MUTE_CHOICES, name).duration_ms;
    duration.map_or_else(|| "Until you unmute".into(), |duration| local_end_text(now_ms + f64::from(duration), now_ms))
}

/// The body of the mute or the drawer request.
pub fn mute_body(choices: &[TimeChoice], name: &str) -> Value {
    time_choice(choices, name).duration_ms.map_or_else(|| json!({}), |duration| json!({ "durationMs": duration }))
}

/// The choice `step` places after `name`, without going around the ends.
pub fn mute_step(choices: &[TimeChoice], name: &str, step: isize) -> &'static str {
    let index = choices.iter().position(|choice| choice.name == name).unwrap_or(0);
    choices[index.saturating_add_signed(step).min(choices.len() - 1)].name
}

/// The number of a key that must be an integer above 0.
fn positive_integer(row: &Row, key: &str) -> Option<f64> {
    row.get(key).filter(|value| py::is_int(value)).and_then(py::float_of).filter(|value| *value > 0.0)
}

/// The end of the mute, or `None` for a mute with no end.
pub fn mute_until_ms(row: &Row) -> Option<f64> {
    positive_integer(row, "mutedUntilMs")
}

pub fn mute_active(row: &Row, now_ms: f64) -> bool {
    row.truthy("muted") && mute_until_ms(row).is_none_or(|until| now_ms < until)
}

pub fn drawer_until_ms(row: &Row) -> Option<f64> {
    positive_integer(row, "drawerUntilMs").filter(|_| row.truthy("drawer"))
}

/// The time left of a mute, or with `show_minutes` of a drawer time.
pub fn mute_left_text(until_ms: f64, now_ms: f64, show_minutes: bool) -> String {
    let minutes = (((until_ms - now_ms) / MINUTE_MS).ceil() as i64).max(1);
    let (hours, minutes) = (minutes / 60, minutes % 60);
    if hours >= 24 {
        "1d".into()
    } else if show_minutes && hours > 0 && minutes > 0 {
        format!("{hours}h{minutes}m")
    } else if hours > 0 {
        // Minutes show only in the last hour: 23h50m reads as 23h.
        format!("{hours}h")
    } else {
        format!("{minutes}m")
    }
}

pub fn local_clock_text(ms: f64) -> String {
    let at = local_time(ms);
    // A locale with no AM/PM marker needs the 24-hour form, or 20:28 reads as 8:28.
    if py::strftime("%p", &local_time(now_ms())).is_empty() {
        py::strftime("%H:%M", &at)
    } else {
        py::strftime("%I:%M %p", &at).trim_start_matches('0').into()
    }
}

/// The local end time: the clock, with the weekday name before it when the end is not today.
pub fn local_end_text(until_ms: f64, now_ms: f64) -> String {
    let at = local_time(until_ms);
    let day = if is_same_day(&at, &local_time(now_ms)) { String::new() } else { py::strftime("%A ", &at) };
    day + &local_clock_text(until_ms)
}

pub fn mute_flag_text(row: &Row, now_ms: f64) -> String {
    if !mute_active(row, now_ms) {
        return String::new();
    }
    let until = mute_until_ms(row).map(|until| local_end_text(until, now_ms));
    until.map_or_else(|| "Muted".into(), |until| format!("Muted until {until}"))
}

pub fn mute_button_tip(row: &Row, name: &str, now_ms: f64) -> String {
    if !mute_active(row, now_ms) {
        return time_choice(&MUTE_CHOICES, name).tip.into();
    }
    let until = mute_until_ms(row).map(|until| local_end_text(until, now_ms));
    until.map_or_else(|| "Unmute".into(), |until| format!("Unmute (until {until})"))
}

pub fn drawer_caption_text(row: &Row, now_ms: f64) -> String {
    let Some(until) = drawer_until_ms(row) else { return "Until you take it out".into() };
    let is_today = is_same_day(&local_time(until), &local_time(now_ms));
    format!("Back {}{}", if is_today { "at " } else { "" }, local_end_text(until, now_ms))
}

/// The start of the task of a Working row
fn working_since(row: &Row, now_ms: f64) -> Option<f64> {
    let start = row.millis("workingSinceMs").filter(|start| 0.0 < *start && *start <= now_ms);
    start.filter(|_| row.text("state") == "working")
}

pub fn working_duration(row: &Row, now_ms: f64) -> String {
    let start = working_since(row, now_ms);
    start.map_or_else(String::new, |start| duration_text(((now_ms - start) / 1000.0) as i64, false))
}

/// Whole minutes of a time: no time shows seconds. A Working time rounds down, a countdown rounds up.
fn whole_minutes(seconds: i64, round_up: bool) -> i64 {
    (if round_up { seconds + 59 } else { seconds }).div_euclid(60).max(0)
}

/// The Working time (round_up false) or a reset countdown (round_up true) in hours and minutes. A Working time shows <1m
/// in its first minute.
pub fn duration_text(seconds: i64, round_up: bool) -> String {
    let minutes = whole_minutes(seconds, round_up);
    match (minutes / 60, minutes % 60) {
        (0, 0) => if round_up { "0m" } else { "<1m" }.into(),
        (0, minutes) => format!("{minutes}m"),
        (hours, minutes) => format!("{hours}h{minutes:02}m"),
    }
}

/// `1 hour`, `2 hours`
pub fn counted(count: i64, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}

pub fn spoken_duration(seconds: i64, round_up: bool) -> String {
    let minutes = whole_minutes(seconds, round_up);
    match (minutes / 60, minutes % 60) {
        (0, 0) => if round_up { "0 minutes" } else { "less than a minute" }.into(),
        (0, minutes) => counted(minutes, "minute"),
        (hours, 0) => counted(hours, "hour"),
        (hours, minutes) => format!("{} {}", counted(hours, "hour"), counted(minutes, "minute")),
    }
}

/// Under one day a countdown rounds up to at most 23h59m, so 24h00m never shows before 1d00h.
const MAX_HOURS_S: i64 = 86_340;

/// The reset countdown: days and hours from 24 hours on (weekly limits), else hours and minutes, rounded up.
pub fn limit_text(seconds: i64) -> String {
    let (days, remainder) = (seconds.div_euclid(DAY_S), seconds.rem_euclid(DAY_S));
    if days != 0 { format!("{days}d{:02}h", remainder / 3600) } else { duration_text(seconds.min(MAX_HOURS_S), true) }
}

pub fn spoken_limit(seconds: i64) -> String {
    match (seconds.div_euclid(DAY_S), seconds.rem_euclid(DAY_S) / 3600) {
        (0, _) => spoken_duration(seconds.min(MAX_HOURS_S), true),
        (days, 0) => counted(days, "day"),
        (days, hours) => format!("{} {}", counted(days, "day"), counted(hours, "hour")),
    }
}

/// Whole seconds, rounded up, until the usage limit that stopped the row resets; 0 when no limit holds the row.
pub fn limit_left(row: &Row, now_ms: f64) -> i64 {
    let reset = row.millis("limitResetsAtMs").filter(|reset| *reset > now_ms && *reset <= 8.64e15);
    reset.map_or(0, |reset| ((reset - now_ms) / 1000.0).ceil() as i64)
}

/// The part of a minute that is left, in ms: a full minute at its start.
fn left_of_minute(left_ms: f64) -> f64 {
    let left = left_ms % MINUTE_MS;
    if left == 0.0 { MINUTE_MS } else { left }
}

/// Seconds to the next local clock tick. Times show whole minutes, so the clock wakes when a Working time or a reset countdown
/// reaches its next whole minute, when a mute or drawer timer ends or its caption changes, else after 60 seconds.
pub fn clock_wait<'a>(rows: impl IntoIterator<Item = &'a Row>, now_ms: f64) -> f64 {
    let mut wait: f64 = 60.0;
    for row in rows {
        if limit_left(row, now_ms) != 0 {
            wait = wait.min(left_of_minute(row.millis("limitResetsAtMs").unwrap_or(now_ms) - now_ms) / 1000.0);
        }
        if let Some(start) = working_since(row, now_ms).filter(|_| !row.truthy("archived")) {
            wait = wait.min((MINUTE_MS - (now_ms - start) % MINUTE_MS) / 1000.0);
        }
        let mute_end = mute_until_ms(row).filter(|_| row.truthy("muted"));
        for until in [mute_end, drawer_until_ms(row)].into_iter().flatten().filter(|until| *until > now_ms) {
            let left = until - now_ms;
            // At 24 rounded hours the caption stays 1d until it becomes 23h59m.
            let last_day = 1439.0 * MINUTE_MS;
            let change = if left > last_day { left - last_day } else { left_of_minute(left) };
            wait = wait.min(left / 1000.0).min(change / 1000.0);
        }
    }
    wait
}

pub fn short_age(updated_ms: f64, now_ms: f64) -> String {
    let age = now_ms - updated_ms;
    if age < MINUTE_MS {
        "now".into()
    } else if age < HOUR_MS {
        format!("{}m", (age / MINUTE_MS) as i64)
    } else if age < DAY_MS {
        format!("{}h", (age / HOUR_MS) as i64)
    } else {
        // A group member can send each finite number, so the days can be above the range of an integer.
        format!("{:.0}d", (age / DAY_MS).trunc())
    }
}

/// The age of a time, as in `row_meta`: `Just now`, `5m ago`, or `No date` for no time.
pub fn age_text(updated_ms: Option<f64>, now_ms: f64) -> String {
    let Some(updated_ms) = updated_ms.filter(|updated| *updated != 0.0) else { return "No date".into() };
    let age = short_age(updated_ms, now_ms);
    if age == "now" { "Just now".into() } else { age + " ago" }
}

pub fn row_meta(row: &Row, now_ms: f64) -> String {
    let state = row.get("state").map_or("unknown".into(), py::str_of);
    let mut parts = vec![py::capitalize(&state), age_text(row.millis("updatedAtMs"), now_ms)];
    for (key, word) in [("pinned", "Pinned"), ("archived", "Archived")] {
        if row.truthy(key) {
            parts.push(word.into());
        }
    }
    parts.join(" · ")
}
