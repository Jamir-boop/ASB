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
fn month_names_do_not_follow_the_locale() {
    in_zone("UTC", "local_time::month_names_do_not_follow_the_locale", || {
        let days: Vec<String> = (1..=12).map(|month| format_day(utc(2026, month, 1, 0, 0))).collect();
        let names = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec";
        assert_eq!(days, names.split(' ').map(|name| format!("{name} 1")).collect::<Vec<_>>());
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

/// The labels of the months. The titles of the tooltip belong to the chart.
#[test]
fn month_bucket_labels_and_tooltip_titles_are_english() {
    in_zone("UTC", "local_time::month_bucket_labels_and_tooltip_titles_are_english", || {
        let months = |months: &[(i64, i64)]| -> Vec<String> {
            let starts: Vec<f64> = months.iter().map(|(year, month)| utc(*year, *month, 1, 0, 0)).collect();
            labels(&make_buckets("month", &starts, None))
        };
        assert_eq!(
            months(&[(2026, 11), (2026, 12), (2027, 1), (2027, 2)]),
            ["Nov 2026", "Dec", "Jan 2027", "This month"]
        );
        assert_eq!(months(&[(2026, 11)]), ["This month"]);
        assert_eq!(months(&[(2026, 7), (2026, 8), (2026, 9), (2026, 10)]), ["Jul 2026", "Aug", "Sep", "This month"]);
    });
}

fn axis_texts(buckets: &Buckets, centers: &[f64], chart_width: f64, step: usize) -> Vec<String> {
    let layout = AxisLayout { centers, chart_width, step, ends: false, end_gap: 16.0 };
    let mut measure = |text: &str| 7.0 * py::char_len(text) as f64;
    usage_axis_labels(buckets, &layout, &mut measure).unwrap().into_iter().map(|label| label.text).collect()
}

/// The labels and the partial first bucket. The titles of the tooltip belong to the chart.
#[test]
fn week_labels_titles_and_a_partial_first_bucket() {
    in_zone("UTC", "local_time::week_labels_titles_and_a_partial_first_bucket", || {
        let starts = [13, 20, 27].map(|day| utc(2026, 7, day, 0, 0));
        let centers = [0.0, 300.0, 600.0];
        let mut weeks = make_buckets("week", &starts, Some(utc(2026, 7, 13, 9, 0)));
        assert_eq!(labels(&weeks), ["Jul 13", "Jul 20", "This week"]);
        assert_eq!(usage_partial_first(&weeks), Ok(false));
        assert_eq!(axis_texts(&weeks, &centers, 600.0, 1), ["Jul 13", "Jul 20", "Jul 27"]);
        // The first record is on Thursday Jul 16: the first week is partial.
        weeks.first_ms = Some(utc(2026, 7, 16, 9, 0));
        assert_eq!(usage_partial_first(&weeks), Ok(true));
        assert_eq!(axis_texts(&weeks, &centers, 600.0, 1), ["From Jul 16", "Jul 20", "Jul 27"]);
        // With a step of 4 the first point is not a step point, and its `From` label still shows.
        let many: Vec<f64> = (0..10).map(|index| starts[0] + f64::from(index) * 7.0 * 86_400_000.0).collect();
        let many = make_buckets("week", &many, weeks.first_ms);
        let centers: Vec<f64> = (0..10).map(|index| f64::from(index) * 100.0).collect();
        assert_eq!(axis_texts(&many, &centers, 900.0, 4), ["From Jul 16", "Aug 17", "Sep 14"]);
        let first = Some(utc(2024, 7, 16, 9, 0));
        let months = make_buckets("month", &[utc(2024, 7, 1, 0, 0), utc(2024, 8, 1, 0, 0)], first);
        assert_eq!(usage_partial_first(&months), Ok(true));
        assert_eq!(axis_texts(&months, &[0.0, 600.0], 600.0, 1), ["From Jul 16, 2024", "Aug"]);
        // A day unit, no first time, and a first record on the first day are never partial.
        let july = [utc(2024, 7, 1, 0, 0)];
        assert_eq!(usage_partial_first(&make_buckets("day", &[starts[0]], Some(utc(2026, 7, 13, 23, 0)))), Ok(false));
        assert_eq!(usage_partial_first(&make_buckets("month", &july, None)), Ok(false));
        assert_eq!(usage_partial_first(&make_buckets("month", &july, Some(utc(2024, 7, 1, 20, 0)))), Ok(false));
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

/// The values are from the baseline. Node.js, and the Rust engine with it, takes the zone of the system for this rule.
#[test]
fn each_window_reads_a_zone_rule_with_no_dates_as_the_c_library() {
    const NOW: f64 = 1_790_000_000_000.0;
    const HOUR: f64 = 3_600_000.0;
    in_zone("CET-1CEST", "local_time::each_window_reads_a_zone_rule_with_no_dates_as_the_c_library", || {
        assert_eq!(local_clock_text(NOW), "4:13 PM");
        assert_eq!(local_end_text(NOW + 9.0 * HOUR, NOW), "Tuesday 1:13 AM");
        let reply = MessagesReply { unit: "day".into(), starts: vec![NOW - 16.0 * HOUR], ..MessagesReply::default() };
        assert_eq!(message_bucket_end(&reply), Ok(Some(1_790_028_000_000.0)));
        assert_eq!(message_bucket_name(NOW, "hour", NOW + 9.0 * HOUR).unwrap(), "Mon 16:13");
        let status = json!({ "enabled": true, "time": "00:13", "keep": 5, "folder": "", "path": "/b", "defaultPath": "/b",
            "nextAtMs": 1_790_028_800_000_i64, "running": false, "files": [], "lastError": null });
        let status = BackupStatus::read(&status).unwrap();
        assert_eq!(backup_next_text(&status, NOW).unwrap(), "Next backup: tomorrow at 00:13.");
        assert_eq!(backup_refresh_delay(NOW + 8.0 * HOUR, NOW), Ok(28_001_000));
        assert_eq!(usage_export_name(NOW + 8.0 * HOUR), "asb-usage-2026-09-22.json");
    });
}

/// The baseline raises these errors, so its window keeps what it shows.
#[test]
fn an_impossible_time_of_a_reply_is_an_error_in_the_messages_window() {
    const YEAR_18029: f64 = 506_804_637_600_000.0;
    in_zone("UTC", "local_time::an_impossible_time_of_a_reply_is_an_error_in_the_messages_window", || {
        let year = "ValueError: year 18029 is out of range";
        let bucket = Bucket { start_ms: YEAR_18029, count: 1, not_sent: 0 };
        assert_eq!(message_bucket_tip(bucket, "day", false).unwrap_err().to_string(), year);
        assert_eq!(message_reply_key(&row(json!({ "nowMs": YEAR_18029 }))).unwrap_err().to_string(), year);
        let thread = message_thread(&[], &Default::default(), &Thread::Time(1e300, 1e300), None);
        assert_eq!(thread.unwrap_err().to_string(), "OverflowError: timestamp out of range for platform time_t");
        let last_day =
            MessagesReply { unit: "day".into(), starts: vec![253_402_214_400_000.0], ..MessagesReply::default() };
        assert_eq!(message_bucket_end(&last_day).unwrap_err().to_string(), "OverflowError: date value out of range");
    });
}
