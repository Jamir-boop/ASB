//! What the board does with a list, a report, and the colors, with no widget and no engine.

use std::time::{Duration, Instant};

use asb_board::board::dashboard::{is_same_list, loading_text};
use asb_board::board::state::{PaletteShare, RefreshQueue, Report, dashboard_route};
use serde_json::json;

const NOW: f64 = 1_790_000_000_000.0;

#[test]
fn test_the_first_request_has_stale_and_a_later_one_does_not() {
    let routes = [
        (false, true, false, "/api/dashboard?stale=1"),
        (true, false, false, "/api/dashboard?force=1"),
        (false, false, false, "/api/dashboard"),
        (true, true, true, "/api/dashboard?force=1&stale=1&text=1"),
        (false, false, true, "/api/dashboard?text=1"),
    ];
    for (is_forced, is_stale, has_text, route) in routes {
        assert_eq!(dashboard_route(is_forced, is_stale, has_text), route);
    }
}

#[test]
fn a_read_waits_for_the_end_of_the_one_that_runs() {
    let queue = RefreshQueue::default();
    assert!(queue.begin(false, false));
    // A tick during a read asks for nothing.
    assert!(!queue.begin(false, false));
    assert_eq!(queue.take(), None);
    assert!(!queue.begin(false, true));
    assert_eq!(queue.take(), Some(false));
    assert!(!queue.begin(true, false) && !queue.begin(false, true));
    assert_eq!(queue.take(), Some(true));
    assert_eq!(queue.take(), None);
}

/// The clock and the connection of `test_ui_reports_exact_fields_coalesce_and_heartbeat_on_304`: no stream
#[test]
fn test_ui_reports_exact_fields_coalesce_and_heartbeat_on_304() {
    let (report, start) = (Report::default(), Instant::now());
    let (first, draft) = (json!({ "dirty": false }), json!({ "dirty": true }));
    let begin = |payload, seconds| report.begin(payload, None, false, start + Duration::from_secs(seconds));
    assert!(begin(&first, 0));
    assert!(!begin(&draft, 0), "one report runs at a time");
    report.end(false);
    assert!(begin(&draft, 0));
    report.end(true);
    // Without a stream, a failed report waits for the usual time too.
    assert!(!begin(&draft, 24));
    assert!(begin(&draft, 25));
    report.end(false);
    assert!(begin(&first, 25));
}

#[test]
fn test_ui_report_has_no_repeat_while_the_event_stream_holds_the_client() {
    let (report, start) = (Report::default(), Instant::now());
    let (one, two) = (json!({ "sourcesRevision": "b" }), json!({ "sourcesRevision": "a" }));
    let begin = |payload, stream, holds_ui, seconds| {
        let is_sent = report.begin(payload, stream, holds_ui, start + Duration::from_secs(seconds));
        if is_sent {
            report.end(false);
        }
        is_sent
    };
    assert!(begin(&one, Some((0, 1)), true, 100));
    // No repeat of the same report on the same connection.
    for seconds in [110, 200, 1000] {
        assert!(!begin(&one, Some((0, 1)), true, seconds));
    }
    // A change, a new connection, and a new stream with the same count each send one report.
    assert!(begin(&two, Some((0, 1)), true, 1000));
    assert!(begin(&two, Some((0, 2)), true, 1000));
    assert!(!begin(&two, Some((0, 2)), true, 1000));
    assert!(begin(&two, Some((1, 2)), true, 1000));
    // A failed report goes again at the next call.
    assert!(report.begin(&one, Some((1, 2)), true, start + Duration::from_secs(1010)));
    report.end(true);
    assert!(report.has_failed.get());
    assert!(begin(&one, Some((1, 2)), true, 1010));
    assert!(!report.has_failed.get());
    // No stream, or an engine that does not hold the client: every 25 s.
    let mut seconds = 1010;
    for stream in [None, Some((1, 3))] {
        if stream.is_some() {
            assert!(begin(&one, stream, false, seconds));
        }
        assert!(!begin(&one, stream, false, seconds + 24));
        assert!(begin(&one, stream, false, seconds + 25));
        seconds += 25;
    }
}

#[test]
fn test_palette_publish_sends_changes_once_and_retries_after_failure() {
    let share = PaletteShare::default();
    let (first, second) = (json!({ "accent": "#f3c66b" }), json!({ "accent": "#ffffff" }));
    assert_eq!(share.begin(first.clone()), Some(first.clone()));
    assert_eq!(share.begin(first.clone()), None);
    assert_eq!(share.begin(second.clone()), None);
    // After an error, the colors that wait go only at the next apply.
    assert!(!share.end(first.clone(), true));
    assert_eq!(share.begin(second.clone()), Some(second.clone()));
    assert!(!share.end(second.clone(), false));
    assert_eq!(share.begin(second.clone()), None);
    // The newest colors go after the ones that were on their way.
    assert_eq!(share.begin(first.clone()), Some(first.clone()));
    assert_eq!(share.begin(second.clone()), None);
    assert!(share.end(first, false));
    assert_eq!(share.begin(second.clone()), Some(second));
}

/// `signature != self.signature or any(type(row.get("sourceCount")) is not type(...))`
#[test]
fn a_list_is_the_same_only_with_equal_values_and_the_same_type_of_source_count() {
    let row = |count| vec![json!({ "id": "a", "updatedAtMs": 5, "sourceCount": count })];
    let one = row(json!(1));
    assert!(is_same_list(&[], &[]) && is_same_list(&one, &one));
    assert!(is_same_list(&one, &[json!({ "sourceCount": 1, "updatedAtMs": 5.0, "id": "a" })]));
    for other in [json!(1.0), json!(true), json!(2), json!("1"), json!(null)] {
        assert!(!is_same_list(&one, &row(other)));
    }
    assert!(is_same_list(&row(json!(null)), &row(json!(null))));
    // A missing key is not equal to a null one.
    assert!(!is_same_list(&row(json!(null)), &[json!({ "id": "a", "updatedAtMs": 5 })]));
    assert!(!is_same_list(&one, &[]) && !is_same_list(&one, &[one.clone(), one.clone()].concat()));
}

#[test]
fn the_loading_line_has_the_age_of_an_old_list() {
    let plain = "Reading sessions…";
    for saved_at in [None, Some(NOW), Some(NOW - 60_000.0), Some(NOW + 1.0)] {
        assert_eq!(loading_text(saved_at, NOW), plain);
    }
    assert_eq!(loading_text(Some(0.0), NOW), format!("{plain} (list from No date)"));
    assert_eq!(loading_text(Some(NOW - 60_001.0), NOW), format!("{plain} (list from 1m ago)"));
    assert_eq!(loading_text(Some(NOW - 3.0 * 3_600_000.0), NOW), format!("{plain} (list from 3h ago)"));
}
