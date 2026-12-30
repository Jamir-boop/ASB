//! The JavaScript semantics, the path rules, and the text helpers against `fixtures/node-values.json`.

use std::sync::LazyLock;

use asb_core::js::Lossless;
use asb_core::kitty_window::kitty_window_title;
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::{js, kitty_paste, linux_system, local_http, text};
use serde_json::{Value, json};

use crate::support::in_own_process;

pub static VALUES: LazyLock<Value> = LazyLock::new(|| js::parse(include_str!("../fixtures/node-values.json")).unwrap());

/// Runs `check` for each row of a table, and fails with every row whose result differs.
fn each(table: &str, check: impl Fn(&[Value]) -> Vec<(Value, Value)>) {
    let rows = VALUES[table].as_array().unwrap();
    assert!(rows.len() > 5, "{table}");
    let failures: Vec<String> = rows
        .iter()
        .flat_map(|row| {
            let results = check(row.as_array().unwrap());
            results.into_iter().filter(|(got, wanted)| got != wanted).map(move |(got, wanted)| (row, got, wanted))
        })
        .map(|(row, got, wanted)| format!("{row}\n  got    {got}\n  wanted {wanted}"))
        .collect();
    assert!(
        failures.is_empty(),
        "{table}: {} of {} differ\n{}",
        failures.len(),
        rows.len(),
        failures[..failures.len().min(25)].join("\n")
    );
}

fn str(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(str).collect()
}

#[test]
fn text_helpers() {
    each("title", |row| vec![(text::claude_title(str(&row[0])).into(), row[1].clone())]);
    // The table has the results of Linux; Windows comes later.
    #[cfg(unix)]
    each("project", |row| vec![(text::project_name_from_cwd(str(&row[0]), "Fallback").into(), row[1].clone())]);
    each("pastes", |row| vec![(kitty_paste::typed_as_one(str(&row[0]), &strings(&row[1])).into(), row[2].clone())]);
    each("shellText", |row| vec![(linux_system::shell_text(&strings(&row[0])).into(), row[1].clone())]);
    each("gzip", |row| vec![(local_http::accepts_gzip(row[0].as_str()).into(), row[1].clone())]);
    each("verbatim", |row| vec![(strip_windows_verbatim_path(str(&row[0])).into(), row[1].clone())]);
}

#[test]
fn kitty_window_ids_are_compared_as_texts() {
    each("kittyIds", |row| {
        vec![(kitty_window_title(&js::parse(str(&row[0])).unwrap(), str(&row[1])).into(), row[2].clone())]
    });
}

/// The bytes of `JSON.stringify(JSON.parse(text))`, also for a lone surrogate, U+FDD0, and a number above the range.
#[test]
fn json_that_goes_back_has_the_bytes_of_node() {
    each("lossless", |row| {
        let value = js::parse_lossless(str(&row[0])).ok();
        vec![
            (value.as_ref().map(js::stringify_lossless).into(), row[1].clone()),
            (value.as_ref().map(js::stringify_pretty_lossless).into(), row[2].clone()),
        ]
    });
    // Own changes of such a value, and a text of ASB that looks like the marker between the parser and the writer.
    let mut value = js::parse_lossless(r#"{"a":"\ud83d","2":0}"#).unwrap();
    let half = value.get("a").unwrap().clone();
    let Lossless::Object(map) = &mut value else { panic!("an object") };
    map.insert("b".into(), Lossless::from(json!({ "\u{fdd0}d83d": ["é\n\u{fdd0}d83d\u{fdd0}", 1.5, null, true] })));
    let Lossless::String(units) = half else { panic!("a text") };
    map.insert(units.between("k", ""), units.between("", "x").into());
    let expected = "{\"2\":0,\"a\":\"\\ud83d\",\"b\":{\"\u{fdd0}d83d\":[\"é\\n\u{fdd0}d83d\u{fdd0}\",1.5,null,true]},\"k\\ud83d\":\"\\ud83dx\"}";
    assert_eq!(js::stringify_lossless(&value), expected);
    assert_eq!(js::parse_lossless(expected).unwrap(), value);
    assert_eq!(js::stringify(&value.to_value()), js::stringify(&js::parse(expected).unwrap()));
    assert_eq!(value.get("b").unwrap().get("missing"), None);
    // A text of `js::parse` that looks like a marker stays as it is.
    assert_eq!(js::stringify(&js::parse("\"\u{fdd0}d83d\"").unwrap()), "\"\u{fdd0}d83d\"");
}

/// No baseline test: V8 has no limit. A value that is too deep is `null`, and the rest of the text stays readable.
#[test]
fn a_deep_value_is_null_and_its_text_is_still_checked() {
    let arrays = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let objects = |depth: usize| format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
    let line = |deep: &str| format!("{{\"before\":1,\"deep\":{deep},\"after\":[2]}}");
    let check = move || {
        for deep in [arrays, objects] {
            assert_eq!(js::stringify(&js::parse(&deep(1000)).unwrap()), deep(1000));
            // Level 1001 is `null`.
            let cut = js::stringify(&js::parse(&deep(1001)).unwrap());
            assert_eq!(
                (cut.matches("null").count(), cut.len()),
                (1, deep(1000).len() + if deep(1) == "[]" { 4 } else { 3 })
            );
            for depth in [999, 1000, 1001, 100_000] {
                let value = js::parse(&line(&deep(depth))).unwrap();
                assert_eq!((&value["before"], &value["after"][0]), (&1.into(), &2.into()));
                assert_eq!(value.clone(), value);
            }
            // The lossless form refuses it.
            assert!(js::parse_lossless(&deep(1000)).is_ok());
            assert!(js::parse_lossless(&deep(1001)).is_err());
        }
        // Bad text below the limit is an error, as in Node.js.
        let inside = |text: &str| js::parse(&format!("{}{text}{}", "[".repeat(1500), "]".repeat(1500)));
        for good in ["", "1,{}", "{\"a\":[1,\"x\\ud83d\"],\"b\":{\"c\":null}} , true", "[ ],[[ 2 ]]", "-1.5e3"] {
            assert!(inside(good).is_ok(), "{good}");
        }
        for bad in [
            "1,",
            ",1",
            "1 2",
            "{\"a\"}",
            "{\"a\":}",
            "{a:1}",
            "{\"a\":1,}",
            "{\"a\":1]",
            "[1}",
            "\"\\x\"",
            "\"\t\"",
            "01",
            "nul",
            "]",
            "}",
        ] {
            assert!(inside(bad).is_err(), "{bad}");
        }
        assert!(js::parse(&"[".repeat(100_000)).is_err());
        assert!(js::parse(&"{\"a\":".repeat(100_000)).is_err());
        assert!(js::parse(&format!("{}]", arrays(100_000))).is_err());
    };
    // The stack of a thread of tokio and of std. A debug build needs more on Windows.
    let megabytes = if cfg!(all(windows, debug_assertions)) { 8 } else { 2 };
    std::thread::Builder::new().stack_size(megabytes * 1024 * 1024).spawn(check).unwrap().join().unwrap();
}

/// The zone of this process is Lima (UTC-5), so a time with no zone is five hours later in UTC.
#[test]
fn only_iso_texts_have_a_time() {
    const NOON: i64 = 1_782_907_200_000;
    const HOUR: i64 = 3_600_000;
    if in_own_process("node_values::only_iso_texts_have_a_time", &[("TZ", "America/Lima")]).is_none() {
        return;
    }
    for (text, time) in [
        ("2026-07-01T12:00:00Z", Some(NOON)),
        ("2026-07-01T12:00:00.5Z", Some(NOON + 500)),
        ("2026-07-01T12:00:00.123Z", Some(NOON + 123)),
        ("2026-07-01T12:00:00.123999Z", Some(NOON + 123)),
        ("2026-07-01T12:00:00.123456789Z", Some(NOON + 123)),
        ("2026-07-01T14:00:00.123456+02:00", Some(NOON + 123)),
        ("2026-07-01T06:30:00-0530", Some(NOON)),
        ("2026-07-01T12:00Z", Some(NOON)),
        // A date alone is UTC, and a date and time is local.
        ("2026-07-01", Some(NOON - 12 * HOUR)),
        ("2026-07-01T12:00:00", Some(NOON + 5 * HOUR)),
        ("2026-07-01T12:00:00.250", Some(NOON + 5 * HOUR + 250)),
        ("2026-07-01T12:00", Some(NOON + 5 * HOUR)),
        ("2024-02-29", Some(1_709_164_800_000)),
        ("2026-02-29", None),
        ("2026-13-01T00:00:00Z", None),
        ("2026-07-01T24:01:00Z", None),
        ("2026-07-01T12:00:60Z", None),
        ("2026-07-01T12:00:00+99:00", None),
        ("2026-07-01T12:00:00.1234567890Z", None),
        ("2026-07-01T12:00:00Z ", None),
        ("2026-07-01 12:00:00Z", None),
        ("2026-07-01T12:00:00-05:00[America/Lima]", None),
        ("20260701T120000Z", None),
        ("Wed, 01 Jul 2026 12:00:00 GMT", None),
        ("July 1, 2026", None),
        ("2026", None),
        ("123", None),
        ("made up", None),
        ("", None),
    ] {
        assert_eq!(js::date_parse(text), time, "{text}");
    }
    let noon = js::local_fields(NOON).unwrap();
    assert_eq!((noon.day, noon.hours, noon.minutes), (1, 7, 0));
    assert_eq!(js::local_ms(2026, 6, 1, 7, 0, 0, 0), NOON);
}
