//! `js::Units` against `fixtures/units.json`.

use std::sync::LazyLock;

use asb_core::js::{self, Lossless, Units};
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
