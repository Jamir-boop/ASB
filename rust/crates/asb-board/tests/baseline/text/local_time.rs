//! The texts that depend on the time zone. On Windows the zone is the one of the system, so these tests are not there.

use std::ffi::OsStr;

use asb_board::logic::activity_text::{
    self, AxisLayout, Buckets, bucket_label, machine_hue, machine_last_report, machine_state_text, usage_axis_labels,
    usage_bucket_progress, usage_partial_first,
};
use asb_board::logic::backup::{BackupStatus, backup_next_text, backup_refresh_delay, usage_export_name};
use asb_board::logic::cards::times::{local_clock_text, local_end_text};
use asb_board::logic::messages::buckets::{Bucket, message_bucket_end, message_bucket_name, message_bucket_tip};
use asb_board::logic::messages::threads::{Thread, message_thread};
use asb_board::logic::messages::{MessagesReply, message_reply_key};
use asb_board::logic::py;
use asb_core::js;
use serde_json::json;

use super::row;

/// Runs `check` in a process of its own with this time zone: the zone of a process never changes. `test` is the name of the test that calls
/// this, below the module of this file. On Windows the zone is the one of the system, so these tests are not there.
pub fn in_zone(zone: &str, test: &str, check: impl FnOnce()) {
    in_process(&[("TZ", zone.as_ref())], test, check);
}

/// Runs `check` in a process of its own with these variables, on its main thread.
pub fn in_process(variables: &[(&str, &OsStr)], test: &str, check: impl FnOnce()) {
    const MARKER: &str = "ASB_TEXT_TEST_PROCESS";
    let name = format!("{variables:?}");
    if let Ok(own) = std::env::var(MARKER) {
        if own == name {
            check();
        }
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("text::{test}"), "--exact", "--nocapture", "--test-threads=1"])
        .envs(variables.iter().copied())
        .env(MARKER, &name)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && text.contains("1 passed"), "{name}\n{text}");
}

/// The month is 1 to 12, as in the baseline tests.
fn utc(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> f64 {
    js::utc_ms(year, month - 1, day, hour, minute, 0, 0) as f64
}

fn format_clock(ms: f64) -> String {
    activity_text::format_clock(ms).unwrap()
}

fn format_day(ms: f64) -> String {
    activity_text::format_day(ms).unwrap()
}

fn day_line(ms: f64, now_ms: f64) -> String {
    activity_text::day_line(ms, now_ms).unwrap()
}

fn make_buckets(unit: &str, starts_ms: &[f64], first_ms: Option<f64>) -> Buckets {
    Buckets { unit: unit.into(), starts_ms: starts_ms.into(), first_ms, now_ms: None }
}

fn labels(buckets: &Buckets) -> Vec<String> {
    (0..buckets.starts_ms.len()).map(|index| bucket_label(buckets, index).unwrap()).collect()
}

#[test]
fn time_formats_and_day_lines() {
    let now = utc(2026, 10, 26, 0, 5);
    in_zone("UTC", "local_time::time_formats_and_day_lines", || {
        assert_eq!(format_clock(utc(2026, 10, 24, 16, 38) + 59_000.0), "16:38");
        assert_eq!(format_clock(utc(2026, 10, 24, 9, 5)), "09:05");
        assert_eq!(format_day(utc(2026, 10, 24, 12, 0)), "Oct 24");
        assert_eq!(format_day(utc(2026, 10, 4, 12, 0)), "Oct 4");
        assert_eq!(format_day(utc(2026, 1, 31, 0, 0)), "Jan 31");
        assert_eq!(day_line(utc(2026, 10, 26, 0, 0), now), "Today");
        assert_eq!(day_line(utc(2026, 10, 25, 23, 59), now), "Yesterday");
        assert_eq!(day_line(utc(2026, 10, 25, 0, 0), now), "Yesterday");
        assert_eq!(day_line(utc(2026, 10, 24, 23, 59), now), "Oct 24");
    });
    // The day comes from the local calendar.
    in_zone("<-03>3", "local_time::time_formats_and_day_lines", || {
        assert_eq!(day_line(utc(2026, 10, 24, 23, 0), now), "Yesterday");
    });
}

#[test]
fn machines() {
    let hues = [0, 1, 2, 5, 6, 13].map(machine_hue);
    assert_eq!(hues, ["#b692c3", "#7cc48a", "#00898a", "#b4b86c", "#b692c3", "#7cc48a"]);
    let states = ["local", "online", "offline"].map(machine_state_text);
    assert_eq!(states, ["Local", "Connected", "Offline"]);
    in_zone("UTC", "local_time::machines", || {
        let at = utc(2026, 10, 25, 14, 30);
        let report =
            |state: &str, at: f64| machine_last_report(&row(json!({ "state": state, "lastReportAtMs": at }))).unwrap();
        assert_eq!([report("online", at), report("offline", 0.0)], ["", ""]);
        assert_eq!(report("offline", at), "Last report Oct 25, 14:30");
    });
}

#[test]
fn buckets() {
    in_zone("UTC", "local_time::buckets", || {
        let hours = [9, 10, 11, 12].map(|hour| utc(2026, 10, 26, hour, 0));
        assert_eq!(labels(&make_buckets("hour", &hours, None)), ["09:00", "10:00", "11:00", "Now"]);
        let days = [23, 24, 25, 26].map(|day| utc(2026, 10, day, 0, 0));
        assert_eq!(labels(&make_buckets("day", &days, None)), ["Oct 23", "Oct 24", "Oct 25", "Today"]);
    });
}

#[test]
fn message_time() {
    in_zone("UTC", "local_time::message_time", || {
        let now = utc(2026, 10, 26, 16, 40);
        assert_eq!(activity_text::message_time(utc(2026, 10, 26, 16, 28), now, "24h").unwrap(), "16:28");
        assert_eq!(activity_text::message_time(utc(2026, 10, 25, 23, 5), now, "24h").unwrap(), "23:05");
        for period in ["7d", "30d"] {
            let time = |day| activity_text::message_time(utc(2026, 10, day, 9, 12), now, period).unwrap();
            assert_eq!([26, 25, 20, 19].map(time), ["09:12", "Sun 09:12", "Tue 09:12", "Oct 19 09:12"]);
        }
    });
}

#[test]
fn the_current_bucket_names_its_running_part() {
    const NAME: &str = "local_time::the_current_bucket_names_its_running_part";
    in_zone("UTC", NAME, || {
        let hour = utc(2026, 10, 26, 16, 0);
        let (day, month) = (utc(2026, 10, 26, 0, 0), utc(2026, 10, 1, 0, 0));
        let afternoon = utc(2026, 10, 26, 16, 40);
        for (unit, start, now, expected) in [
            ("hour", hour, hour + 28.0 * 60_000.0 + 59_000.0, "minute 29 of 60"),
            ("hour", hour, hour, "minute 1 of 60"),
            ("day", day, afternoon, "hour 17 of 24"),
            ("week", day, afternoon, "day 1 of 7"),
            ("week", day, utc(2026, 11, 1, 23, 59), "day 7 of 7"),
            ("month", month, afternoon, "day 26 of 31"),
            ("month", utc(2026, 2, 1, 0, 0), utc(2026, 2, 3, 0, 0), "day 3 of 28"),
        ] {
            assert_eq!(
                usage_bucket_progress(&make_buckets(unit, &[start - 1.0, start], None), Some(now)).unwrap(),
                expected
            );
        }
        assert_eq!(usage_bucket_progress(&make_buckets("week", &[], None), Some(hour)).unwrap(), "");
        assert_eq!(usage_bucket_progress(&make_buckets("week", &[hour], None), None).unwrap(), "");
    });
    // Daylight saving days: 23 hours in spring and 25 in autumn (local time).
    in_zone("CET-1CEST,M3.5.0,M10.5.0/3", NAME, || {
        let progress = |month: i64, day, elapsed: f64| {
            let start = js::local_ms(2026, month - 1, day, 0, 0, 0, 0) as f64;
            usage_bucket_progress(&make_buckets("day", &[start], None), Some(start + elapsed)).unwrap()
        };
        assert_eq!(progress(3, 29, 5.0 * 3_600_000.0), "hour 6 of 23");
        assert_eq!(progress(10, 25, 24.0 * 3_600_000.0 + 1.0), "hour 25 of 25");
    });
}
