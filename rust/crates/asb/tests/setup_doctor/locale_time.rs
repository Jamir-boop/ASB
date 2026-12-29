//! The dates of `asb group status` and `asb phone status`: the texts of Node.js 24 for the locales of a full Debian PC, for odd names, and for random
//! languages and regions (`make-locale-times.mjs check`).

use asb::group::locale_time::LocaleTimes;
use asb_core::js::{LocalFields, to_iso_string, user_locale};
use serde_json::{Value, json};

use super::env_of;

/// The fields in UTC, so that the test does not depend on the time zone of this PC.
fn utc_fields(ms: f64) -> LocalFields {
    let text = to_iso_string(ms).unwrap();
    let (date, clock) = text.trim_end_matches('Z').split_once('T').unwrap();
    let mut date = date.rsplitn(3, '-').map(|part| part.parse().unwrap());
    let (day, month, year) = (date.next().unwrap(), date.next().unwrap(), date.next().unwrap());
    let clock: Vec<i64> = clock.split([':', '.']).map(|part| part.parse().unwrap()).collect();
    LocalFields {
        year,
        month: month - 1,
        day,
        weekday: 0,
        hours: clock[0],
        minutes: clock[1],
        seconds: clock[2],
        ms: 0,
    }
}

#[test]
fn each_locale_has_the_texts_of_node() {
    let rows: Vec<Value> = serde_json::from_str(include_str!("../fixtures/locale-times.json")).unwrap();
    assert!(rows.len() > 800);
    let mut wrong = Vec::new();
    for row in &rows {
        let env = env_of(&row["env"]);
        let locale = LocaleTimes::of(&user_locale(|name| env.get(name).cloned()));
        for (time, expected) in row["times"].as_array().unwrap().iter().zip(row["texts"].as_array().unwrap()) {
            let time = Some(utc_fields(time.as_f64().unwrap()));
            let own = json!([locale.date_and_time(time), locale.date(time), locale.time(time)]);
            if own != *expected {
                wrong.push(format!("{env:?}: {own} and not {expected}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} texts differ:\n{}", wrong.len(), wrong[..wrong.len().min(40)].join("\n"));
}

#[test]
fn a_date_with_no_time_is_invalid() {
    assert_eq!(LocaleTimes::of("en-US").date_and_time(None), "Invalid Date");
}
