//! `js::Units` against `fixtures/units.json`, which `fixtures/make-units.mjs` made with Node.js and the baseline modules.

use std::sync::LazyLock;

use asb_core::js::{self, Lossless, Units};
use asb_core::kitty_paste;
use serde_json::Value;

static VALUES: LazyLock<Value> = LazyLock::new(|| js::parse(include_str!("../fixtures/units.json")).unwrap());

fn rows(table: &str) -> impl Iterator<Item = &'static Vec<Value>> {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 5, "{table}");
    rows.iter().map(|row| row.as_array().unwrap())
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn from_json(text: &Value) -> Units {
    let Lossless::String(units) = js::parse_lossless(str(text)).unwrap() else { panic!("{text}") };
    units
}

fn to_json(units: &Units) -> Value {
    js::stringify_lossless(&units.clone().into()).into()
}

#[test]
fn a_cut_keeps_half_an_emoji() {
    for row in rows("slices") {
        let index = |value: &Value| value.as_i64().map(|index| index as isize);
        let (start, end) = (index(&row[1]).unwrap(), index(&row[2]));
        assert_eq!(to_json(&from_json(&row[0]).slice(start, end)), row[3], "{row:?}");
        // The same from a normal text, when the text has no lone surrogate.
        if from_json(&row[0]).is_well_formed() {
            let text = js::parse(str(&row[0])).unwrap();
            assert_eq!(to_json(&Units::from(str(&text)).slice(start, end)), row[3], "{row:?}");
        }
    }
}

#[test]
fn a_cut_text_has_the_results_of_node() {
    for row in rows("texts") {
        let units = from_json(&row[0]);
        assert_eq!(to_json(&units), row[0]);
        assert_eq!(units.len() as u64, row[1].as_u64().unwrap(), "{row:?}");
        assert_eq!(units.is_empty(), row[0] == "\"\"", "{row:?}");
        assert_eq!(units.to_string_lossy(), str(&row[2]), "{row:?}");
        assert_eq!(units.is_well_formed(), row[3], "{row:?}");
        assert_eq!(to_json(&units.trim()), row[4], "{row:?}");
        assert_eq!(to_json(&units.between("OC | ", "…")), row[5], "{row:?}");
        match units.encode_uri_component() {
            Ok(text) => assert_eq!(text, row[6], "{row:?}"),
            Err(error) => assert_eq!(error.to_string(), row[6][0], "{row:?}"),
        }
    }
}

#[test]
fn half_an_emoji_matches_each_emoji_with_the_same_half() {
    for row in rows("searches") {
        let (units, screen) = (from_json(&row[0]), str(&row[1]));
        assert_eq!(units.is_in(screen), row[2], "{row:?}");
        assert_eq!(units.is_start_of(screen), row[3], "{row:?}");
        assert_eq!(units.is_end_of(screen), row[4], "{row:?}");
        assert_eq!(units == Units::from(screen), row[5], "{row:?}");
    }
}

#[test]
fn places_of_the_baseline_can_be_written_with_units() {
    for row in rows("windowTitles") {
        let title = Units::from(str(&row[0]));
        let shown = if title.len() > 40 {
            title.slice(0, Some(37)).between("OC | ", "…")
        } else {
            title.between("OC | ", "")
        };
        assert_eq!(to_json(&shown), row[1], "{row:?}");
    }
    for row in rows("relayNames") {
        let name = Units::from(js::trim(str(&row[0]))).slice(0, Some(128)).trim();
        let name = if name.is_empty() { Units::from("claude") } else { name };
        assert_eq!(to_json(&name), row[1], "{row:?}");
    }
    for row in rows("pasted") {
        let zone: Vec<_> = row[1].as_array().unwrap().iter().map(str).collect();
        assert_eq!(kitty_paste::typed_as_one(str(&row[0]), &zone), row[2], "{row:?}");
    }
    for row in rows("pastedHalves") {
        let zone: Vec<_> = row[1].as_array().unwrap().iter().map(str).collect();
        assert_eq!(kitty_paste::typed_as_one(from_json(&row[0]), &zone), row[2], "{row:?}");
    }
}
