//! The logic of the usage parts (`logic/usage/{parts, round, chart}.rs`).

use std::collections::HashMap;
#[cfg(unix)]
use std::path::Path;

use asb_board::logic::activity_text::Buckets;
#[cfg(unix)]
use asb_board::logic::py;
use asb_board::logic::usage::chart::ChartState;
use asb_board::logic::usage::number::Number;
use asb_board::logic::usage::parts::{
    BarSegment, BarState, KeyChild, RowWidthsInput, facts_text_for, key_lines_allocate, key_lines_measure_horizontal,
    key_lines_measure_vertical, plain_facts, row_widths, split_facts,
};
use asb_board::logic::usage::round::{NavKey, RingArc, RingState};
#[cfg(unix)]
use asb_core::js;

#[cfg(unix)]
fn in_zone(zone: &str, test: &str, check: impl FnOnce()) {
    const MARKER: &str = "ASB_USAGE_PARTS_PROCESS";
    if std::env::var(MARKER).ok().as_deref() == Some(zone) {
        check();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("usage_parts::{test}"), "--exact", "--nocapture", "--test-threads=1"])
        .env("TZ", zone)
        .env(MARKER, zone)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && text.contains("1 passed"), "{zone}\n{text}");
}

fn segment(value: f64, tip: &str) -> BarSegment {
    BarSegment { value: Number::Float(value), color: "#d97757".into(), tip: Some(tip.into()) }
}

#[test]
fn a_bar_shows_its_parts_with_a_gap_of_1_px() {
    let mut bar = BarState::new(3.0);
    bar.set_segments([segment(1.0, "Codex"), segment(0.0, "None"), segment(3.0, "Claude")], 0.5);
    // The part with no value goes, so 101 px of 202 px hold two parts.
    assert_eq!((bar.segments.len(), bar.filled(202.0)), (2, 101.0));
    let hits = [0.0, 24.9, 25.5, 26.0, 100.9, 101.5].map(|x| bar.segment_at(202.0, x));
    assert_eq!(hits, [Some(0), Some(0), None, Some(1), Some(1), None]);
    let layout = bar.layout(202.0, true);
    let places: Vec<_> = layout.segments.iter().map(|part| (part.x, part.width)).collect();
    assert_eq!(places, [(0.0, 25.0), (26.0, 75.0)]);
    assert_eq!(layout.track.map(|track| (track.x, track.width)), Some((102.0, 100.0)));
    // A small share stays visible, and no share fills nothing.
    bar.set_segments([segment(1.0, "Codex")], 0.001);
    assert_eq!(bar.filled(202.0), 3.0);
    bar.set_segments([segment(1.0, "Codex")], 0.0);
    assert_eq!(bar.filled(202.0), 0.0);
}

#[test]
fn facts_and_keys_wrap_at_the_width() {
    let facts = split_facts("Offline · seen Oct 25 · 3 sessions");
    assert_eq!(plain_facts(&facts), "Offline · seen Oct 25 · 3 sessions");
    // Each letter has 1 px, and a fact stays on one line.
    let text = |width: f64| facts_text_for(&facts, width, |text| text.chars().count() as f64).replace('\u{a0}', " ");
    assert_eq!(text(-1.0), "Offline · seen Oct 25 · 3 sessions");
    assert_eq!(text(23.0), "Offline · seen Oct 25\n3 sessions");
    assert_eq!(text(5.0), "Offline\nseen Oct 25\n3 sessions");

    let key = |index| KeyChild { index, min_width: 20, natural_width: 40, natural_height: 10 };
    let keys = [key(0), key(1), key(2)];
    assert_eq!(key_lines_measure_horizontal(&keys, 10), (20, 140));
    assert_eq!([140, 139].map(|width| key_lines_measure_vertical(&keys, width, 10, 4)), [(10, 10), (24, 24)]);
    let places = key_lines_allocate(&keys, 100, 10, 4);
    let places: Vec<_> = places.iter().map(|place| (place.index, place.x, place.y)).collect();
    // Each line is in the middle.
    assert_eq!(places, [(0, 5, 0), (1, 55, 0), (2, 30, 14)]);
}

#[test]
fn the_cursor_of_the_ring_follows_the_keys_and_the_pointer() {
    let arc = |id: &str, a0: f64, a1: f64| RingArc {
        id: id.into(),
        label: id.into(),
        value: 10.0,
        value_text: "$10.00".into(),
        r0: 109.0,
        r1: 131.0,
        a0,
        a1,
        color: "#b692c3".into(),
        tip: format!("{id}: $10.00"),
        share: "50.0% of total".into(),
    };
    let arcs = || vec![arc("right", -90.0, 88.5), arc("left", 90.0, 268.5)];
    let mut ring = RingState::default();
    assert_eq!(ring.key_step(NavKey::Right), None);
    ring.set_arcs(arcs(), "$20.00".into(), "total".into(), String::new(), false);
    assert_eq!(ring.center(), ("$20.00", "total"));
    let hovers = [NavKey::Left, NavKey::Left, NavKey::Left, NavKey::End, NavKey::Right, NavKey::Home].map(|key| {
        ring.key_step(key).unwrap();
        ring.hover
    });
    assert_eq!(hovers, [Some(1), Some(0), Some(0), Some(1), Some(1), Some(0)]);
    assert_eq!((ring.center(), ring.accessible_label()), (("$10.00", "right"), "right: $10.00"));
    // New data keeps the arc of the keyboard by its ID. The pointer wins over it, and the middle is no arc.
    ring.set_arcs(arcs().into_iter().rev().collect(), "$20.00".into(), "total".into(), String::new(), true);
    assert_eq!(ring.hover, Some(1));
    ring.pointer_motion(160.0 - 120.0, 160.0);
    assert_eq!((ring.hover, ring.tooltip_at(40.0, 160.0, false)), (Some(0), Some("left: $10.00")));
    ring.focus_leave();
    assert_eq!(ring.hover, Some(0));
    ring.pointer_motion(160.0, 160.0);
    assert_eq!(ring.hover, None);
}

/// Port of `UsageLogicChecks.test_month_bucket_labels_and_tooltip_titles_are_english` (chart `full_label` half, `asb_native_logic_test.py:1049`).
#[test]
#[cfg(unix)]
fn month_bucket_labels_and_tooltip_titles_are_english() {
    in_zone("UTC", "month_bucket_labels_and_tooltip_titles_are_english", || {
        let utc = |year: i64, month: i64| js::utc_ms(year, month - 1, 1, 0, 0, 0, 0) as f64;
        let starts = vec![utc(2026, 11), utc(2026, 12), utc(2027, 1), utc(2027, 2)];
        let mut chart = ChartState {
            buckets: Buckets { unit: "month".into(), starts_ms: starts, first_ms: None, now_ms: None },
            ..Default::default()
        };
        let titles: Vec<String> = (0..4).map(|idx| chart.full_label(idx)).collect();
        assert_eq!(titles, ["November 2026", "December 2026", "January 2027", "February 2027"]);

        let fixture_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/activity/usage-sample.json");
        let sample = py::json_loads(&std::fs::read_to_string(fixture_path).unwrap()).unwrap();
        let all_buckets = Buckets::of_reply(sample["all"]["buckets"].as_object().unwrap());
        chart.buckets = all_buckets;
        assert_eq!(chart.full_label(3), "October 2026");
    });
}

/// Port of `UsageLogicChecks.test_week_labels_titles_and_a_partial_first_bucket` (chart `full_label` half, `asb_native_logic_test.py:1063`).
#[test]
#[cfg(unix)]
fn week_labels_titles_and_a_partial_first_bucket() {
    in_zone("UTC", "week_labels_titles_and_a_partial_first_bucket", || {
        let utc = |y: i64, m: i64, d: i64, h: i64| js::utc_ms(y, m - 1, d, h, 0, 0, 0) as f64;
        let mut chart = ChartState {
            buckets: Buckets {
                unit: "week".into(),
                starts_ms: vec![utc(2026, 7, 13, 0), utc(2026, 7, 20, 0), utc(2026, 7, 27, 0)],
                first_ms: Some(utc(2026, 7, 13, 9)),
                now_ms: None,
            },
            ..Default::default()
        };
        let titles: Vec<String> = (0..3).map(|idx| chart.full_label(idx)).collect();
        assert_eq!(titles, ["Week of Jul 13", "Week of Jul 20", "Week of Jul 27"]);

        chart.buckets.first_ms = Some(utc(2026, 7, 16, 9));
        assert_eq!(chart.full_label(0), "From Jul 16");

        chart.buckets = Buckets {
            unit: "month".into(),
            starts_ms: vec![utc(2024, 7, 1, 0), utc(2024, 8, 1, 0)],
            first_ms: Some(utc(2024, 7, 16, 9)),
            now_ms: None,
        };
        assert_eq!(chart.full_label(0), "From Jul 16, 2024");
    });
}

/// Direct checks for `UsageRowLayout` inventory numbers (BUS-094, BUS-095, BUS-097, BUS-098, BUS-099) and `UsageChart` step boundaries (BUS-175).
#[test]
fn inventory_boundary_checks() {
    let base = RowWidthsInput {
        small: false,
        scale: 1.0,
        slot_natural: 16.0,
        value_width: 60.0,
        share_zeros_width: 42.0,
        share_natural: 36.0,
    };
    let p = row_widths(&base, 1000.0);
    assert_eq!(
        (
            p.slot.x,
            p.name.x,
            p.name.width,
            p.bar.x,
            p.bar.width,
            p.value.x,
            p.share.x,
            p.share.width,
            p.state.x,
            p.state.width
        ),
        (0.0, 22.0, 622.0, 658.0, 200.0, 874.0, 958.0, 42.0, 22.0, 836.0)
    );
    let p524 = row_widths(&base, 524.0);
    assert_eq!((p524.name.width, p524.bar.width, p524.state.width), (146.0, 200.0, 360.0));
    let p340 = row_widths(&base, 340.0);
    assert_eq!((p340.name.width, p340.bar.width), (72.0, 90.0));
    let p250 = row_widths(&base, 250.0);
    assert_eq!(
        (p250.name.width, p250.bar.x, p250.bar.width, p250.value.x, p250.share.x),
        (72.0, 108.0, 24.0, 140.0, 208.0)
    );
    let p200 = row_widths(&base, 200.0);
    assert_eq!((p200.name.width, p200.value.x, p200.share.x), (22.0, 90.0, 158.0));

    let small = RowWidthsInput { small: true, ..base };
    let p332 = row_widths(&small, 332.0);
    assert_eq!((p332.bar.x, p332.bar.width, p332.value.x, p332.share.x), (102.0, 88.0, 206.0, 290.0));

    let mut chart = ChartState::default();
    for (unit, counts, want) in [
        ("day", [7, 8, 31, 32], [1, 5, 5, 15]),
        ("week", [8, 9, 52, 53], [1, 4, 4, 8]),
        ("month", [12, 13, 36, 37], [1, 3, 3, 12]),
    ] {
        chart.buckets.unit = unit.into();
        for (count, expected) in counts.into_iter().zip(want) {
            chart.bars = vec![HashMap::new(); count];
            assert_eq!(chart.label_step(), expected, "{unit}/{count}");
        }
    }
    chart.buckets.unit = "hour".into();
    chart.bars = vec![HashMap::new(); 24];
    assert_eq!(chart.label_step(), 3);
}
