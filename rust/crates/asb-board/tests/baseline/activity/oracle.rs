//! Each result of `board-activity.json`.

use std::collections::BTreeSet;

use asb_board::logic::activity_text::{ActivityPalette, activity_palette};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::curve::Point;
use asb_board::logic::messages::labels::{LabelText, PIN_RING, label_place, pin_circles};
use asb_board::logic::messages::message_reply_key;
use asb_board::logic::messages::table::TableGeometry;
use asb_board::logic::py;
use asb_board::logic::row::Row;
use asb_board::logic::usage::number::Number;
use asb_board::logic::usage::{self, Metric};
use serde_json::{Value, json};

use super::{in_own_process, row};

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

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|item| text(item).into()).collect()
}

/// The last item of a case is the result.
fn check_last(path: &str, case: &Value, got: Value) {
    check(path, &got, case.as_array().unwrap().last().unwrap());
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
        assert_eq!(json!(message_reply_key(base) == message_reply_key(&changed)), item[1], "{}", item[0]);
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

#[test]
fn usage_texts() {
    let names = ["axis", "endLabels", "facts", "prices", "scans", "toggles"];
    cases("usage_texts", &names, |path, case| match path.split('/').next().unwrap() {
        "axis" => {
            let largest = number(&case[0]);
            for (metric, want) in [(Metric::Cost, &case[1]), (Metric::Tokens, &case[2])] {
                let (step, labels) = usage::usage_axis(largest, metric);
                check(path, &json!([step, labels]), want);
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
        "prices" => check_last(path, case, json!(usage::usage_prices_text(case[0].as_object()))),
        "scans" => check_last(path, case, json!(usage::usage_scan_text(case[0].as_object()))),
        _ => {
            let machines_on = texts(&case[0]).into_iter().collect();
            check_last(path, case, json!(usage::usage_toggle(&machines_on, text(&case[1]))));
        }
    });
}
