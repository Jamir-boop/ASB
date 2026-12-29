//! The JavaScript semantics, the path rules, and the text helpers against `fixtures/node-values.json`, which
//! `fixtures/make-node-values.mjs` made with Node.js and the baseline modules.

use std::cmp::Ordering;
use std::sync::LazyLock;

use asb_core::js::Lossless;
use asb_core::kitty_window::kitty_window_title;
use asb_core::path::{posix, win32};
use asb_core::platform_paths::strip_windows_verbatim_path;
use asb_core::process::{RunOptions, run_command};
use asb_core::{js, kitty_paste, linux_system, local_http, text};
use jiff::tz::TimeZone;
use serde_json::{Value, json};

#[cfg(target_os = "linux")]
use crate::support::in_own_namespace;
#[cfg(unix)]
use crate::support::in_own_process;

pub static VALUES: LazyLock<Value> = LazyLock::new(|| {
    let default = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/node-values.json");
    let file = std::env::var("ASB_NODE_VALUES").unwrap_or_else(|_| default.into());
    js::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
});
static ZONE: LazyLock<TimeZone> = LazyLock::new(|| TimeZone::get(str(&VALUES["zone"][0][0])).unwrap());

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

fn float(value: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(str(value), 16).unwrap())
}

/// The bits of a number; all NaN values are one.
fn bits(value: f64) -> Value {
    format!("{:x}", if value.is_nan() { 0x7ff8_0000_0000_0000 } else { value.to_bits() }).into()
}

fn sign(ordering: Ordering) -> Value {
    (ordering as i64).into()
}

#[test]
fn numbers_become_text() {
    each("numberText", |row| vec![(js::number_text(float(&row[0])).into(), row[1].clone())]);
}

#[test]
fn text_becomes_a_number() {
    each("parseNumber", |row| {
        vec![
            (bits(js::parse_number(str(&row[0]))), row[1].clone()),
            (bits(js::parse_int(str(&row[0]))), row[2].clone()),
        ]
    });
}

#[test]
fn text_length_trim_and_white_space() {
    each("text", |row| {
        let text = str(&row[0]);
        vec![
            (js::utf16_len(text).into(), row[1].clone()),
            (js::trim(text).into(), row[2].clone()),
            (js::collapse_white_space(text).into(), row[3].clone()),
        ]
    });
    each("slice", |row| {
        let end = row[2].as_i64().map(|end| end as isize);
        vec![(js::utf16_slice(str(&row[0]), row[1].as_i64().unwrap() as isize, end).into(), row[3].clone())]
    });
}

#[test]
fn json_parse_and_stringify() {
    each("json", |row| {
        let value = js::parse(str(&row[0])).ok();
        vec![
            (value.as_ref().map(js::stringify).into(), row[1].clone()),
            (value.as_ref().map(js::stringify_pretty).into(), row[2].clone()),
        ]
    });
}

#[test]
fn date_parse_and_iso_string() {
    each("dateParse", |row| vec![(js::date_parse_in(&ZONE, str(&row[0])).into(), row[1].clone())]);
    each("isoString", |row| vec![(js::to_iso_string(float(&row[0])).into(), row[1].clone())]);
}

#[test]
fn local_dates() {
    each("fields", |row| {
        let f = js::local_fields_in(&ZONE, row[0].as_i64().unwrap()).unwrap();
        vec![(vec![f.year, f.month, f.day, f.weekday, f.hours, f.minutes, f.seconds, f.ms].into(), row[1].clone())]
    });
    // The getters of `new Date(8.64e15 + 1)` give NaN.
    const MAX: i64 = 8_640_000_000_000_000;
    for (time, is_date) in
        [(MAX, true), (-MAX, true), (MAX + 1, false), (-MAX - 1, false), (i64::MAX, false), (i64::MIN, false)]
    {
        assert_eq!((js::local_fields_in(&ZONE, time).is_some(), js::local_fields(time).is_some()), (is_date, is_date));
    }
    each("locals", |row| {
        let a: Vec<i64> = row[0].as_array().unwrap().iter().map(|value| value.as_i64().unwrap()).collect();
        vec![(js::local_ms_in(&ZONE, a[0], a[1], a[2], a[3], a[4], a[5], a[6]).into(), row[1].clone())]
    });
}

#[test]
fn locale_compare() {
    each("collate", |row| {
        let (a, b) = (str(&row[0]), str(&row[1]));
        vec![
            (sign(js::locale_compare_in("en-US", false, a, b)), row[2].clone()),
            (sign(js::locale_compare_in("en-US", true, a, b)), row[3].clone()),
            (sign(js::locale_compare_in("es", false, a, b)), row[4].clone()),
            (sign(js::locale_compare_in("sv", false, a, b)), row[5].clone()),
            (sign(js::utf16_compare(a, b)), row[6].clone()),
        ]
    });
    each("collateMexican", |row| {
        let compare = |numeric| sign(js::locale_compare_in("es-MX", numeric, str(&row[0]), str(&row[1])));
        vec![(compare(false), row[2].clone()), (compare(true), row[3].clone())]
    });
}

/// D-17: the order in the languages of the owner's computers, from the environment.
#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn the_language_of_the_process_decides_the_order() {
    let name = "node_values::the_language_of_the_process_decides_the_order";
    for language in ["en_US.UTF-8", "es_MX.UTF-8", "C", ""] {
        if in_own_process(name, &[("ASB_TEST_LANG", language)]).is_none() {
            continue;
        }
        let language = std::env::var("ASB_TEST_LANG").unwrap();
        // Nothing else reads the environment in this process: it has only this test.
        unsafe {
            ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().for_each(|name| std::env::remove_var(name));
            if !language.is_empty() {
                std::env::set_var("LANG", &language);
            }
        }
        each(if language.starts_with("es") { "collateMexican" } else { "collate" }, |row| {
            let (a, b) = (str(&row[0]), str(&row[1]));
            vec![
                (sign(js::locale_compare(a, b)), row[2].clone()),
                (sign(js::locale_compare_numeric(a, b)), row[3].clone()),
            ]
        });
        return;
    }
}

#[test]
fn paths() {
    each("paths", |row| {
        let parts = strings(&row[2]);
        let (first, rest) = (parts[0], &parts[1..]);
        let result = match (str(&row[0]), str(&row[1])) {
            ("posix", "join") => posix::join(&parts),
            ("posix", "normalize") => posix::normalize(first),
            ("posix", "resolve") => posix::resolve(first, rest),
            ("posix", "basename") => posix::basename(first).into(),
            ("posix", "dirname") => posix::dirname(first).into(),
            ("posix", "extname") => posix::extname(first).into(),
            ("posix", "isAbsolute") => posix::is_absolute(first).to_string(),
            ("win32", "join") => win32::join(&parts),
            ("win32", "normalize") => win32::normalize(first),
            ("win32", "resolve") => win32::resolve(first, rest),
            ("win32", "basename") => win32::basename(first).into(),
            ("win32", "dirname") => win32::dirname(first).into(),
            ("win32", "extname") => win32::extname(first).into(),
            ("win32", "isAbsolute") => win32::is_absolute(first).to_string(),
            other => panic!("{other:?}"),
        };
        vec![(result.into(), row[3].clone())]
    });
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

/// `String(value)`, `Number(value)`, `Boolean(value)`, `Number.isFinite(value)`, and `JSON.stringify(value)` of JSON values. `1e400` is
/// `Infinity`: `null` in a text, but not 0 as a number.
#[test]
fn conversions_of_json_values() {
    each("converted", |row| {
        let value = js::parse(str(&row[0])).unwrap();
        vec![
            (js::string_of(&value).into(), row[1].clone()),
            (bits(js::number_of(&value)), row[2].clone()),
            (js::truthy(&value).into(), row[3].clone()),
            (asb_core::data_cache::finite_number(&value).into(), row[4].clone()),
            (js::stringify(&value).into(), row[5].clone()),
        ]
    });
    // JSON has no text for NaN: the first four are `String`, `Number`, `Boolean`, and `JSON.stringify` of Node.js.
    for (number, text, truthy) in [(f64::NAN, "NaN", false), (f64::NEG_INFINITY, "-Infinity", true)] {
        let value = js::number(number);
        assert_eq!(
            (js::string_of(&value).as_ref(), js::truthy(&value), js::stringify(&value).as_str()),
            (text, truthy, "null")
        );
        assert_eq!(bits(js::number_of(&value)), bits(number));
        assert_eq!((value.as_f64(), value.as_i64(), value.as_str(), value.is_null()), (None, None, None, false));
        assert_eq!(js::string_of(&Value::from(vec![value.clone(), 1.into()])), format!("{text},1"));
        assert_eq!(Lossless::from(value.clone()).to_value(), value);
    }
}

/// `String(value)`, `Number(value)`, and `JSON.stringify(value)`: `null` is a `TypeError`. An object with the key of `js::number(Infinity)` is
/// no number.
#[test]
fn an_object_with_an_own_to_string_is_no_text_and_no_number() {
    each("primitives", |row| {
        let value = js::parse(str(&row[0])).unwrap();
        let lossless = js::parse_lossless(str(&row[0])).unwrap();
        if ["0.5}", "1e300}"].iter().any(|end| str(&row[0]).ends_with(end)) {
            // The accepted difference D-15: only the lossless form keeps this object.
            return vec![
                (js::string_of(&value).into(), "Infinity".into()),
                (js::stringify(&value).into(), "null".into()),
                (js::stringify_lossless(&lossless).into(), row[3].clone()),
            ];
        }
        vec![
            (js::try_string_of(&value).ok().into(), row[1].clone()),
            (js::try_number_of(&value).map_or(Value::Null, bits), row[2].clone()),
            (js::stringify(&value).into(), row[3].clone()),
            (js::stringify(&lossless.to_value()).into(), row[3].clone()),
        ]
    });
    let error = js::try_string_of(&js::parse(r#"{"toString":1}"#).unwrap()).unwrap_err();
    assert_eq!(error.to_string(), "Cannot convert object to primitive value");
}

#[test]
fn kitty_window_ids_are_compared_as_texts() {
    each("kittyIds", |row| {
        vec![(kitty_window_title(&js::parse(str(&row[0])).unwrap(), str(&row[1])).into(), row[2].clone())]
    });
}

#[test]
fn a_sum_of_large_paste_counts_has_no_overflow() {
    each("pasteSums", |row| {
        let zone = str(&row[1]).repeat(row[2].as_u64().unwrap() as usize) + str(&row[3]);
        vec![(kitty_paste::typed_as_one(str(&row[0]), &[&zone]).into(), row[4].clone())]
    });
}

/// `execFile` throws before it starts a program.
#[test]
fn a_nul_or_an_empty_program_name_has_the_error_of_node() {
    each("refusals", |row| {
        let options = &row[2];
        let env = options["env"].as_object().map(|env| {
            env.iter().map(|(name, value)| (name.clone(), str(value).to_owned())).collect::<asb_core::platform::Env>()
        });
        let options = RunOptions { env: env.as_ref(), cwd: options["cwd"].as_str(), ..RunOptions::default() };
        let error = run_command(str(&row[0]), &strings(&row[1]), &options).unwrap_err();
        vec![(error.code.into(), row[3].clone()), (error.message.into(), row[4].clone())]
    });
}

/// `JSON.parse` keeps a lone surrogate, and a Rust text cannot: the length stays the same.
#[test]
fn a_lone_surrogate_is_a_replacement_character() {
    for text in [r#""\ud83d""#, r#""\ude00""#, r#""\ud83dx""#, r#""\ud83d\ud83d\ude00""#] {
        assert!(js::string_of(&js::parse(text).unwrap()).starts_with('\u{fffd}'), "{text}");
    }
    assert_eq!(js::parse(r#""\ud83d\ud83d\ude00""#).unwrap(), "\u{fffd}😀");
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

/// Node.js has the older zone names in its own data, and the system can be without them.
#[cfg(unix)]
#[test]
fn an_older_zone_name_in_tz_gives_the_time_of_node() {
    let zone = std::env::var("TZ").unwrap_or_default();
    for row in VALUES["zones"].as_array().unwrap() {
        let name = str(&row[0]);
        if in_own_process("node_values::an_older_zone_name_in_tz_gives_the_time_of_node", &[("TZ", name)]).is_none()
            || name != zone
        {
            continue;
        }
        for time in row[1].as_array().unwrap() {
            let ms = js::date_parse(str(&time[0]));
            assert_eq!(Value::from(ms), time[1], "{name} {time}");
            let fields = js::local_fields(ms.unwrap()).unwrap();
            let (year, month, day) = (fields.year, fields.month + 1, fields.day);
            let text = format!("{year}-{month:02}-{day:02} {:02}:{:02}", fields.hours, fields.minutes);
            assert!(str(&time[0]).replace('T', " ").starts_with(&text), "{name} {text}");
            let again = js::local_ms(year, month - 1, day, fields.hours, fields.minutes, fields.seconds, 0);
            assert_eq!(Some(again), ms, "{name}");
        }
    }
}

/// The hours of Node.js at 12:00 UTC on a system in Lima (UTC-5). ICU does not take some texts, and then the zone of the system counts, not UTC.
#[cfg(target_os = "linux")]
#[test]
fn a_tz_that_node_refuses_gives_the_zone_of_the_system() {
    let name = "node_values::a_tz_that_node_refuses_gives_the_zone_of_the_system";
    let setup = "mount --bind /usr/share/zoneinfo/America/Lima /etc/localtime";
    for (zone, hour) in [
        ("SystemV/PST8PDT", 7),
        ("CET-1CEST", 7),
        ("EST5EDT4", 7),
        ("AST4ADT", 7),
        ("NZST-12NZDT", 7),
        (":CET-1CEST,M3.5.0,M10.5.0/3", 7),
        ("posix/PST8PDT,M3.2.0,M11.1.0", 7),
        ("America/Bogota123", 7),
        (":<-03>3", 7),
        (":UTC-3:30", 7),
        (":UTC-3", 15),
        (":GMT+3", 9),
        (":JST-9", 21),
        (":EST5", 7),
        ("posix/EST5", 12),
        ("Made/Up", 12),
        (":", 12),
        ("Asia//Tokyo", 21),
        (":Asia//Tokyo", 21),
        ("Asia/./Tokyo", 21),
        ("./Asia/Tokyo", 21),
        ("Asia/../Asia/Tokyo", 21),
        ("../zoneinfo//Asia/Tokyo", 21),
        ("Asia//Kolkata", 17),
        ("Etc//GMT+5", 7),
        ("America//Lima", 7),
        ("Asia//Tokyo2026", 7),
        ("Asia//Tokyo/", 12),
        ("asia//tokyo", 12),
        ("Asia//Made", 12),
        ("Asia", 12),
    ] {
        if in_own_namespace(name, setup, &[("TZ", zone)]).is_none() || std::env::var("TZ").unwrap() != zone {
            continue;
        }
        for noon in [1_782_907_200_000, 1_767_268_800_000] {
            assert_eq!(js::local_fields(noon).unwrap().hours, hour, "{zone} {noon}");
        }
    }
}

/// The hours of Node.js at 12:00 UTC on a system with no `/etc/localtime`: ICU takes the offset of the C library.
#[cfg(target_os = "linux")]
#[test]
fn a_tz_that_node_refuses_gives_its_rule_on_a_system_with_no_zone() {
    let name = "node_values::a_tz_that_node_refuses_gives_its_rule_on_a_system_with_no_zone";
    for (zone, summer, winter) in [
        ("EST5EDT4", 8, 7),
        ("CET-1CEST", 14, 13),
        ("AST4ADT", 9, 8),
        (":CET-1CEST,M3.5.0,M10.5.0/3", 14, 13),
        ("CET-1CEST,M3.5.0,M10.5.0/3", 14, 13),
        ("posix/PST8PDT,M3.2.0,M11.1.0", 12, 12),
        ("<-03>3", 9, 9),
        (":<-03>3", 9, 9),
        (":UTC-3:30", 15, 15),
        ("EST5", 7, 7),
        // Node.js has the winter hour for the whole year (D-18): 0 and 0.
        ("NZST-12NZDT", 1, 0),
        (":NZST-12NZDT", 1, 0),
        ("America/Bogota123", 12, 12),
        ("SystemV/PST8PDT", 12, 12),
    ] {
        if in_own_namespace(name, "mount -t tmpfs none /etc", &[("TZ", zone)]).is_none()
            || std::env::var("TZ").unwrap() != zone
        {
            continue;
        }
        let hours = [1_782_907_200_000, 1_767_268_800_000].map(|noon| js::local_fields(noon).unwrap().hours);
        assert_eq!(hours, [summer, winter], "{zone}");
    }
}

/// The hours of Node.js for a device and a large file. A read of `/dev/zero` has no end: this process has a memory limit. Node.js reads a large file
/// that starts as a zone file to its end, and the system ends its process: here it is that zone.
#[cfg(target_os = "linux")]
#[test]
fn a_zone_file_that_is_a_device_or_a_large_file_is_not_read_to_its_end() {
    use rustix::process::{Resource, Rlimit, setrlimit};
    let name = "node_values::a_zone_file_that_is_a_device_or_a_large_file_is_not_read_to_its_end";
    // Without `TZ`: `/etc/localtime` is a link to the device.
    let link = "mount -t tmpfs none /etc && ln -s /dev/zero /etc/localtime && unset TZ";
    // A digit in a path makes ICU take the zone of the system.
    let large = "mount -t tmpfs none /mnt && mkdir /mnt/a123 && truncate -s 600M /mnt/large /mnt/a123/large \
        && cp /usr/share/zoneinfo/Asia/Tokyo /mnt/tokyo && truncate -s 600M /mnt/tokyo";
    let lima = format!("{large} && mount --bind /usr/share/zoneinfo/America/Lima /etc/localtime");
    let large_link =
        |file: &str| format!("{large} && mount -t tmpfs none /etc && ln -s /mnt/{file} /etc/localtime && unset TZ");
    for (case, setup, zone, hour) in [
        ("path", "true", "/dev/zero", 12),
        ("colon", "true", ":/dev/zero", 12),
        ("random", "true", "/dev/random", 12),
        ("link", link, "", 12),
        ("link and a refused TZ", &link.replace("unset TZ", "export TZ=America/Bogota123"), "", 12),
        ("folder", "true", "/dev", 12),
        ("large", &lima, "/mnt/large", 12),
        ("large, colon", &lima, ":/mnt/large", 12),
        ("large, zone of the system", &lima, "/mnt/a123/large", 7),
        ("large, colon, zone of the system", &lima, ":/mnt/a123/large", 7),
        ("size 0", &lima, "/proc/self/pagemap", 12),
        ("large zone", &lima, "/mnt/tokyo", 21),
        ("link to a large file", &large_link("large"), "", 12),
        ("link to a large zone", &large_link("tokyo"), "", 21),
    ] {
        if in_own_namespace(name, setup, &[("TZ", zone), ("ASB_TEST_CASE", case)]).is_none()
            || std::env::var("ASB_TEST_CASE").unwrap() != case
        {
            continue;
        }
        let limit = Some(1 << 30);
        setrlimit(Resource::As, Rlimit { current: limit, maximum: limit }).unwrap();
        assert_eq!(js::local_fields(1_782_907_200_000).unwrap().hours, hour, "{case}");
        // At the limit, the read gives an error and the hour is right too.
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak = status.lines().find_map(|line| line.strip_prefix("VmHWM:")?.trim().strip_suffix(" kB")).unwrap();
        assert!(peak.parse::<u32>().unwrap() < 100_000, "{case}: {peak} kB");
    }
}

/// The hours of Node.js at 12:00 UTC in Lima for a `TZ` that names a file that is no zone. ICU takes a path as a name, which gives UTC, but not one
/// with a digit that is not at the end, which gives the zone of the system. For a pipe, Node.js waits with no end (D-39).
#[cfg(target_os = "linux")]
#[test]
fn a_tz_that_names_a_file_that_is_no_zone_does_not_wait() {
    let name = "node_values::a_tz_that_names_a_file_that_is_no_zone_does_not_wait";
    let files = "mount -t tmpfs none /mnt && for d in /mnt /mnt/a123; do mkdir -p $d/folder && mkfifo $d/pipe && : > $d/empty \
        && printf junk > $d/junk && ln -s /dev/null $d/null || exit 1; done";
    let lima = format!("{files}; mount --bind /usr/share/zoneinfo/America/Lima /etc/localtime");
    let no_zone = format!("{files}; mount -t tmpfs none /etc");
    for (setup, system) in [(&lima, 7), (&no_zone, 12)] {
        for (path, hour) in [
            ("/dev/null", 12),
            ("/mnt/pipe", 12),
            ("/mnt/empty", 12),
            ("/mnt/missing", 12),
            ("/mnt/null", 12),
            ("/mnt/folder", 12),
            ("/mnt/junk", 12),
            ("/mnt/a123/pipe", 12),
            ("/mnt/a123/empty", system),
            ("/mnt/a123/missing", system),
            ("/mnt/a123/null", system),
            ("/mnt/a123/folder", system),
            ("/mnt/a123/junk", system),
        ] {
            for zone in [path.to_owned(), format!(":{path}")] {
                let case = format!("{zone} {system}");
                if in_own_namespace(name, setup, &[("TZ", &zone), ("ASB_TEST_CASE", &case)]).is_none()
                    || std::env::var("ASB_TEST_CASE").unwrap() != case
                {
                    continue;
                }
                for noon in [1_782_907_200_000, 1_767_268_800_000] {
                    assert_eq!(js::local_fields(noon).unwrap().hours, hour, "{case}");
                }
            }
        }
    }
}

/// The hours of Node.js at 12:00 UTC in Lima for the files behind a name, and for a `TZ` with bytes that are not UTF-8. Node.js waits with no end for a
/// pipe that the C library opens (D-39), and it does not end with the large zone file: here they are UTC and that zone.
#[cfg(target_os = "linux")]
#[test]
fn a_zone_file_behind_a_name_has_the_same_limits() {
    let name = "node_values::a_zone_file_behind_a_name_has_the_same_limits";
    let tokyo = "cp /usr/share/zoneinfo/Asia/Tokyo";
    let bytes = "$(printf '\\377')";
    let long = "a-folder-with-a-long-name-for-a-zone";
    let files = format!(
        "mount -t tmpfs none /mnt && mkdir -p /mnt/zones/Made /mnt/{bytes} /mnt/{long} && {tokyo} /mnt/zones/Made/Good \
        && {tokyo} /mnt/zones/Made/LargeZone && truncate -s 3G /mnt/zones/Made/Large /mnt/zones/Made/LargeZone \
        && mkfifo /mnt/zones/Made/Pipe && ln -s /dev/zero /mnt/zones/Made/Device && {tokyo} /mnt/{bytes}/tokyo && {tokyo} /mnt/{long}/tokyo"
    );
    let lima = "mount --bind /usr/share/zoneinfo/America/Lima /etc/localtime";
    let zones = &format!("{lima} && export TZDIR=/mnt/zones");
    let pipe = "mount -t tmpfs none /etc && mkfifo /etc/localtime";
    for (setup, zone, hour) in [
        (zones.as_str(), "TZ=Made/Good", 21),
        (zones, "TZ=Made/Large", 12),
        (zones, "TZ=Made/LargeZone", 21),
        (zones, "TZ=Made/Pipe", 12),
        (zones, "TZ=:Made/Pipe", 12),
        (zones, "TZ=Made/Device", 12),
        (zones, "TZ=Made/Missing", 12),
        // Not in this folder.
        (zones, "TZ=Asia/Tokyo", 21),
        (&format!("{lima} && export TZDIR="), "TZ=Asia/Tokyo", 21),
        (pipe, "TZ=posix/localtime", 12),
        (pipe, "TZ=localtime", 12),
        (pipe, "TZ=America/Bogota123", 12),
        (pipe, "TZ=; unset TZ", 12),
        (lima, "TZ=", 12),
        (lima, "TZ=UTC-3$(printf '\\377')", 7),
        (lima, "TZ=:UTC-3$(printf '\\377')", 7),
        (lima, "TZ=Made$(printf '\\377')", 12),
        (lima, "TZ=/mnt/$(printf '\\377')/tokyo", 21),
        (lima, "TZ=:/mnt/$(printf '\\377')/tokyo", 21),
        (lima, "TZ=:/mnt/a-folder-with-a-long-name-for-a-zone/tokyo", 21),
    ] {
        let case = format!("{setup} && export {zone}");
        if in_own_namespace(name, &format!("{files} && {case}"), &[("ASB_TEST_CASE", &case)]).is_none()
            || std::env::var("ASB_TEST_CASE").unwrap() != case
        {
            continue;
        }
        crate::support::limit_memory(1 << 30);
        for noon in [1_782_907_200_000, 1_767_268_800_000] {
            assert_eq!(js::local_fields(noon).unwrap().hours, hour, "{case}");
        }
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let peak = status.lines().find_map(|line| line.strip_prefix("VmHWM:")?.trim().strip_suffix(" kB")).unwrap();
        assert!(peak.parse::<u32>().unwrap() < 100_000, "{case}: {peak} kB");
    }
}

/// Some systems also have the zones with leap seconds, below `right/`. Node.js drops this folder of the link: the clock change comes at the full second.
#[cfg(target_os = "linux")]
#[test]
fn a_link_to_a_zone_with_leap_seconds_gives_the_zone_without_them() {
    let name = "node_values::a_link_to_a_zone_with_leap_seconds_gives_the_zone_without_them";
    let zones = "/usr/share/zoneinfo";
    // The file is only a stand-in. A reader that takes it gives the hours of Lima.
    let setup = format!(
        "mount -t tmpfs none /mnt && mkdir -p /mnt/right/America && cp -r {zones}/America /mnt/ \
        && cp {zones}/America/Lima /mnt/right/America/New_York && mount --bind /mnt {zones} && mount -t tmpfs none /etc && ln -s {zones}/right/America/New_York /etc/localtime && unset TZ"
    );
    if in_own_namespace(name, &setup, &[]).is_none() {
        return;
    }
    // Directly before and at the two clock changes of 2026.
    for (time, hour) in [
        (1_772_953_199_999, 1),
        (1_772_953_200_000, 3),
        (1_793_512_799_999, 1),
        (1_793_512_800_000, 1),
        (1_793_516_400_000, 2),
    ] {
        assert_eq!(js::local_fields(time).unwrap().hours, hour, "{time}");
    }
}

/// Node.js has the winter offset of such a name for the whole year (D-18 of the allowed differences): 13 and 13, 7 and 7.
#[cfg(target_os = "linux")]
#[test]
fn a_tz_that_only_the_c_library_opens_has_its_summer_time() {
    let name = "node_values::a_tz_that_only_the_c_library_opens_has_its_summer_time";
    let setup = "mount --bind /usr/share/zoneinfo/America/Lima /etc/localtime";
    for (zone, summer, winter) in [
        ("Europe//Madrid", 14, 13),
        (":Europe//Madrid", 14, 13),
        ("Europe/./Madrid", 14, 13),
        ("./Europe/Madrid", 14, 13),
        ("America//New_York", 8, 7),
    ] {
        if in_own_namespace(name, setup, &[("TZ", zone)]).is_none() || std::env::var("TZ").unwrap() != zone {
            continue;
        }
        let hours = [1_782_907_200_000, 1_767_268_800_000].map(|noon| js::local_fields(noon).unwrap().hours);
        assert_eq!(hours, [summer, winter], "{zone}");
    }
}

/// Node.js reads the zone once, at the first local time, `toISOString`, or `Date` header. The change of `TZ` stands for a new `/etc/localtime`.
#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn the_process_keeps_the_zone_of_its_first_use() {
    const TIME: i64 = 1_767_265_200_000;
    let name = "node_values::the_process_keeps_the_zone_of_its_first_use";
    let first_uses: [(&str, fn(), i64); 6] = [
        ("local", || assert_eq!(js::local_fields(TIME).unwrap().hours, 12), 12),
        ("iso", || assert!(js::to_iso_string(0.0).is_some()), 12),
        ("keep", js::keep_time_zone, 12),
        ("parse local", || assert!(js::date_parse("2026-01-01T12:00").is_some()), 12),
        ("parse UTC", || assert_eq!(js::date_parse("2026-01-01T11:00:00Z"), Some(TIME)), 16),
        ("parse other", || assert!(js::date_parse("2026-01-01").is_some() && js::date_parse("made up").is_none()), 16),
    ];
    for (case, first_use, hours) in first_uses {
        if in_own_process(name, &[("TZ", "Europe/Madrid"), ("ASB_TEST_CASE", case)]).is_none()
            || std::env::var("ASB_TEST_CASE").unwrap() != case
        {
            continue;
        }
        first_use();
        // Nothing else reads the environment in this process: it has only this test.
        unsafe { std::env::set_var("TZ", "Asia/Kolkata") };
        // jiff looks again after 5 minutes, or now.
        jiff::tz::reset_system_time_zone_cache();
        assert_eq!(TimeZone::system().iana_name(), Some("Asia/Kolkata"));
        assert_eq!(js::local_fields(TIME).unwrap().hours, hours, "{case}");
    }
}

/// The names of libuv, and the text of Node.js for a number that libuv does not name (122 is EDQUOT).
#[cfg(target_os = "linux")]
#[test]
fn an_error_of_the_system_has_the_code_of_node() {
    each("errno", |row| {
        let error = std::io::Error::from_raw_os_error(row[0].as_i64().unwrap() as i32);
        vec![(asb_core::process::error_code(&error).into(), row[1].clone())]
    });
    let error = std::io::Error::from_raw_os_error(122);
    assert_eq!(asb_core::process::error_code(&error), "Unknown system error -122");
}

/// The maps that code builds have their index keys first in the text, as a JavaScript object has.
#[test]
fn index_keys_of_a_built_map_come_first() {
    let value = serde_json::json!({ "b": 1.0, "10": f64::NAN, "2": 2.5, "a": [1e21] });
    assert_eq!(js::stringify(&value), r#"{"2":2.5,"10":null,"b":1,"a":[1e+21]}"#);
}
