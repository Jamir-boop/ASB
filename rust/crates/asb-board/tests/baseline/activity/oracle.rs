//! Each result of `board-activity.json`.

use std::collections::BTreeSet;

use asb_board::logic::activity_text::{ActivityPalette, activity_palette};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::curve::{self, Point};
use asb_board::logic::messages::labels::{
    LabelText, PIN_RING, label_place, pin_circles, seat_label_offset, seat_label_text,
};
use asb_board::logic::messages::table::{Rect, TableGeometry, segment_inside, status_chord_width};
use asb_board::logic::messages::{
    MESSAGE_SEATS, MessagesReply, Status, buckets, message_reply_key, messages_view, status_colors,
};
use asb_board::logic::row::{BadReply, Row};
use asb_board::logic::usage::number::{self, Number};
use asb_board::logic::usage::{self, Metric, UsageReply};
use asb_board::logic::{backup, colors, py};
use serde_json::{Value, json};

use super::{in_own_process, row};

/// `NOW` of the generator
const NOW: f64 = 1_793_554_200_000.0;

/// Two results are equal: a number has the same value, also in its last digit.
fn check(path: &str, got: &Value, want: &Value) {
    let is_equal = match (got, want) {
        (Value::Array(got), Value::Array(want)) => {
            assert_eq!(got.len(), want.len(), "{path}: the length of {got:?} and {want:?}");
            got.iter()
                .zip(want)
                .enumerate()
                .for_each(|(index, (got, want))| check(&format!("{path}/{index}"), got, want));
            true
        }
        (Value::Object(got), Value::Object(want)) => {
            let names = |row: &Row| row.keys().cloned().collect::<BTreeSet<_>>();
            assert_eq!(names(got), names(want), "{path}");
            got.iter().for_each(|(key, got)| check(&format!("{path}/{key}"), got, &want[key]));
            true
        }
        (Value::Number(got), Value::Number(want)) => got.as_f64() == want.as_f64(),
        _ => got == want,
    };
    assert!(is_equal, "{path}: {got} is not {want}");
}

fn oracle(name: &str) -> Vec<Value> {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-activity.json");
    let all = py::json_loads(&std::fs::read_to_string(file).unwrap()).unwrap();
    all[name].as_array().unwrap().clone()
}

/// Runs a check for each case in a process with the time zone of the file.
fn cases(test: &str, names: &[&str], run: impl Fn(&str, &Value)) {
    if in_own_process(&format!("activity::oracle::{test}"), &[("TZ", "America/New_York")]).is_err() {
        return;
    }
    for name in names {
        let cases = oracle(name);
        assert!(!cases.is_empty());
        cases.iter().enumerate().for_each(|(index, case)| run(&format!("{name}/{index}"), case));
    }
}

fn number(value: &Value) -> f64 {
    py::float_of(value).unwrap()
}

fn numbers(value: &Value) -> Vec<f64> {
    value.as_array().unwrap().iter().map(number).collect()
}

fn point(value: &Value) -> Point {
    (number(&value[0]), number(&value[1]))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|item| text(item).into()).collect()
}

fn count(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

/// The last item of a case is the result.
fn check_last(path: &str, case: &Value, got: Value) {
    check(path, &got, case.as_array().unwrap().last().unwrap());
}

fn palette(value: &Value) -> ActivityPalette {
    let color = |key: &str| text(&value[key]).to_owned();
    let theme = ThemeColors {
        background: color("win"),
        text: color("text"),
        accent: color("accent"),
        muted: color("dim"),
        divider: color("win"),
    };
    ActivityPalette { warn: color("warn"), bad: color("bad"), ..activity_palette(&theme) }
}

/// `null` is a `TypeError` of the baseline: its text has the types of Python.
fn check_error(path: &str, got: Result<(), impl std::fmt::Display>, want: &Value) {
    let got = got.unwrap_err().to_string();
    assert!(want.as_str().is_none_or(|want| want == got), "{path}: {got} is not {want}");
}

#[test]
fn reply_keys() {
    if in_own_process("activity::oracle::reply_keys", &[("TZ", "America/New_York")]).is_err() {
        return;
    }
    let case = oracle("replyKeys");
    let base = row(&case[0]);
    for item in case[1].as_array().unwrap() {
        let mut changed = base.clone();
        changed.extend(row(&item[0]).clone());
        assert_eq!(
            json!(message_reply_key(base).unwrap() == message_reply_key(&changed).unwrap()),
            item[1],
            "{}",
            item[0]
        );
    }
}

#[test]
fn the_nine_places_of_a_label_stand_around_its_pin() {
    let (width, height) = (60.0, 16.0);
    let size = LabelText { width, height, ..LabelText::default() };
    let geometry =
        TableGeometry { cx: 300.0, cy: 300.0, seat_radius: 140.0, angles: vec![0.0], ..TableGeometry::default() };
    let circles = pin_circles(&geometry);
    assert_eq!((circles[0].x, circles[0].y, circles[0].radius), (440.0, 300.0, 16.0 + PIN_RING));
    let place = |place| label_place(&geometry, 0.0, &size, place, 1.0, PIN_RING);
    let side = 30.0 * 0.5f64.sqrt();
    let expected = [
        (440.0 - 50.0 - 11.0 - 30.0, 292.0),
        (410.0, 330.0),
        (410.0, 254.0),
        (350.0, 292.0),
        (470.0, 292.0),
        (440.0 + side, 300.0 + side),
        (380.0 - side, 300.0 + side),
        (440.0 + side, 284.0 - side),
        (380.0 - side, 284.0 - side),
    ];
    for (index, (x, y)) in expected.into_iter().enumerate() {
        let got = place(index);
        assert!((got.0 - x).abs() < 1e-9 && (got.1 - y).abs() < 1e-9, "{index}: {got:?}");
    }
}

/// The number in the form of [`py::json_loads`]
fn value(number: Number) -> Value {
    match number {
        Number::Int(whole) => py::json_loads(&whole.to_string()).unwrap(),
        Number::Float(float) => json_float(float),
    }
}

/// `json!` makes `null` of a number that is not finite.
fn json_float(value: f64) -> Value {
    let special = if value.is_nan() {
        "NaN"
    } else if value > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    };
    if value.is_finite() { json!(value) } else { py::json_loads(special).unwrap() }
}

/// The result, or the `error` of the generator when both have one
fn result_value<T: Into<Value>>(path: &str, got: Result<T, BadReply>, want: &Value) -> Value {
    got.map_or_else(
        |error| {
            assert!(want.is_object(), "{path}: {error} is not {want}");
            check_error(path, Err(error), &want["error"]);
            want.clone()
        },
        Into::into,
    )
}

#[test]
fn usage_texts() {
    let names = ["axis", "endLabels", "facts", "prices", "scans", "toggles"];
    cases("usage_texts", &names, |path, case| match path.split('/').next().unwrap() {
        "axis" => {
            let largest = number(&case[0]);
            for (metric, want) in [(Metric::Cost, &case[1]), (Metric::Tokens, &case[2])] {
                let got = usage::usage_axis(largest, metric).map(|(step, labels)| json!([step, labels]));
                check(path, &result_value(path, got, want), want);
            }
        }
        "endLabels" => {
            let [height, top, bottom] = [1, 2, 3].map(|index| number(&case[index]));
            check_last(path, case, json!(usage::usage_end_label_tops(&numbers(&case[0]), height, top, bottom)));
        }
        "facts" => {
            let facts = texts(&case[0]);
            let facts: Vec<&str> = facts.iter().map(String::as_str).collect();
            let got = usage::facts_lines(&facts, number(&case[1]), |line| py::char_len(line) as f64);
            check_last(path, case, json!(got));
        }
        "prices" => check_last(path, case, json!(usage::usage_prices_text(case[0].as_object()).unwrap())),
        "scans" => check_last(path, case, json!(usage::usage_scan_text(case[0].as_object()))),
        _ => {
            let machines_on = texts(&case[0]).into_iter().collect();
            check_last(path, case, json!(usage::usage_toggle(&machines_on, text(&case[1]))));
        }
    });
}
